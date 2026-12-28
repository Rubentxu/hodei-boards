//! HDB-173 characterization of the daemon recovery surface: the
//! progress of a fast source while a slow source is still being
//! fetched, and the prompt cancellation of a recovery cycle whose
//! admitted fetches are blocked on a slow source, through the
//! public API only (`run_server_with_providers`, the per-source
//! `PageProvider` registry, the private socket status/resume ops
//! and the durable store). This file pins, before `daemon/recovery.rs`
//! is split into the private `cursor`, `pages`, `scheduling` and
//! `metrics` submodules behind its facade, the visible outcomes:
//! a slow provider occupies one admission slot without blocking
//! the others, no key is admitted after shutdown, the shutdown
//! stops promptly, skipped keys confirm no cursor, and recovered
//! keys keep theirs. The refactor must keep every assertion here
//! green unchanged.

#![cfg(unix)]

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_boards::daemon::{
    request_sync, run_server_with_providers, DaemonConfig, PageProvider, PageProviderError,
};
use hodei_boards_core::{FetchPage, RemoteEvent, SourceRevision, SyncCursorKey};
use hodei_boards_store::{SqliteOperationStore, SyncStore};
use serde_json::{json, Value};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |delta| {
            i64::try_from(delta.as_secs()).unwrap_or(i64::MAX)
        })
}

fn temp_base(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |delta| delta.as_nanos());
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "hdb173-recovery-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

fn cursor_key(account: &str, name: &str) -> SyncCursorKey {
    let hrn = hodei_hrn::Hrn::new("hodei", "boards", "global", account, "BacklogSource", name)
        .expect("source hrn");
    SyncCursorKey::new(account, hrn, "refs/heads/main").expect("cursor key")
}

fn up(seq: u64, item: &str, content: &str) -> RemoteEvent {
    RemoteEvent::upsert(seq, item, content).expect("event")
}

/// Provider held by the test: counts calls, sleeps a fixed delay
/// inside the fetch, then answers the events after the cursor.
struct DelayedRemote {
    events: Vec<RemoteEvent>,
    revision_seq: u64,
    delay: Duration,
    calls: AtomicUsize,
}

impl DelayedRemote {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PageProvider for DelayedRemote {
    async fn fetch_after(
        &self,
        _key: &SyncCursorKey,
        after_sequence: u64,
    ) -> Result<FetchPage, PageProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let events: Vec<RemoteEvent> = self
            .events
            .iter()
            .filter(|event| event.sequence() > after_sequence)
            .cloned()
            .collect();
        let earliest = events.first().map_or(0, RemoteEvent::sequence);
        let revision = SourceRevision::git_sha(format!("{:064x}", self.revision_seq), "HEAD")
            .map_err(|error| PageProviderError::Unavailable(error.to_string()))?;
        FetchPage::new(revision, None, earliest, events, true, now_unix())
            .map_err(|error| PageProviderError::Unavailable(error.to_string()))
    }
}

fn test_config(socket_path: PathBuf, state_db_path: PathBuf, concurrency: usize) -> DaemonConfig {
    DaemonConfig {
        socket_path,
        state_db_path,
        debounce: Duration::from_millis(50),
        recovery_interval: Duration::from_millis(50),
        recovery_concurrency: concurrency,
        watch_dirs: Vec::new(),
        offline_projects: HashSet::new(),
        project_delays: HashMap::new(),
    }
}

fn status(socket: &PathBuf) -> Option<Value> {
    request_sync(socket, &json!({ "op": "status" })).ok()
}

fn resume(socket: &PathBuf, key: &SyncCursorKey) -> Option<Value> {
    request_sync(
        socket,
        &json!({
            "op": "resume",
            "account": key.account(),
            "source": key.source_key(),
            "ref": key.ref_name(),
            "after": 0,
        }),
    )
    .ok()
}

fn metric(status: &Value, field: &str) -> u64 {
    status["metrics"][field].as_u64().unwrap_or(0)
}

/// Progress with a slow source: with a budget of two, the fast
/// source recovers while the slow fetch is still pending, and the
/// slow source completes afterwards without disturbing it.
#[tokio::test(flavor = "multi_thread")]
async fn slow_source_progress_lets_fast_source_recover_first() {
    let base = temp_base("progress");
    let socket = base.join("run").join("hodei-boards").join("daemon.sock");
    let state = base.join("state").join("daemon.db");
    let slow_key = cursor_key("acme", "src-slow");
    let fast_key = cursor_key("acme", "src-fast");
    let slow = Arc::new(DelayedRemote {
        events: vec![up(1, "SLOW-1", "slow-doc")],
        revision_seq: 1,
        delay: Duration::from_millis(700),
        calls: AtomicUsize::new(0),
    });
    let fast = Arc::new(DelayedRemote {
        events: vec![up(1, "FAST-1", "fast-doc")],
        revision_seq: 1,
        delay: Duration::ZERO,
        calls: AtomicUsize::new(0),
    });
    let mut providers: HashMap<SyncCursorKey, Arc<dyn PageProvider>> = HashMap::new();
    providers.insert(slow_key.clone(), slow.clone());
    providers.insert(fast_key.clone(), fast.clone());
    let server = tokio::spawn(run_server_with_providers(
        test_config(socket.clone(), state, 2),
        providers,
    ));

    // The fast source must recover while the slow fetch is still
    // pending: its cursor advances and the slow source has staged
    // and confirmed nothing yet.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut fast_recovered_while_slow_pending = false;
    while Instant::now() < deadline {
        if let (Some(fast_resume), Some(slow_resume)) =
            (resume(&socket, &fast_key), resume(&socket, &slow_key))
        {
            if fast_resume["cursor_sequence"] == json!(1)
                && slow_resume["cursor_sequence"].is_null()
                && slow_resume["missed_count"] == json!(0)
            {
                fast_recovered_while_slow_pending = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        fast_recovered_while_slow_pending,
        "fast source must recover while the slow fetch is pending"
    );

    // The slow source then completes in the same life: both
    // recoveries are counted and both cursors stand at 1.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut completed = false;
    while Instant::now() < deadline {
        if let Some(current) = status(&socket) {
            if metric(&current, "recoveries_total") >= 2 {
                completed = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(completed, "both sources must recover in the same life");
    assert_eq!(
        resume(&socket, &slow_key).expect("slow resume")["cursor_sequence"],
        json!(1)
    );
    let final_status = status(&socket).expect("status before shutdown");
    assert_eq!(metric(&final_status, "recovery_failures_total"), 0);
    assert_eq!(
        metric(&final_status, "recovery_cycles_interrupted_total"),
        0
    );
    assert!(slow.calls() >= 1 && fast.calls() >= 1);

    request_sync(&socket, &json!({ "op": "shutdown" })).expect("shutdown op");
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .expect("server must stop promptly after shutdown")
        .expect("server task")
        .expect("server stopped cleanly");
    let _ = std::fs::remove_dir_all(&base);
}

/// Cancellation with a slow source: with a budget of two and ten
/// keys blocked behind a five-second fetch, shutdown stops the
/// cycle promptly, admits no further key, and no skipped key
/// confirms a cursor.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_cancels_blocked_cycle_without_admitting_more_keys() {
    let base = temp_base("cancel");
    let socket = base.join("run").join("hodei-boards").join("daemon.sock");
    let state = base.join("state").join("daemon.db");
    let blocking = Arc::new(DelayedRemote {
        events: vec![up(1, "HDB-1", "doc-1")],
        revision_seq: 1,
        delay: Duration::from_secs(5),
        calls: AtomicUsize::new(0),
    });
    let mut providers: HashMap<SyncCursorKey, Arc<dyn PageProvider>> = HashMap::new();
    let mut keys = Vec::new();
    for index in 0..10 {
        let key = cursor_key("acme", &format!("src-block-{index:02}"));
        providers.insert(key.clone(), blocking.clone());
        keys.push(key);
    }
    let server = tokio::spawn(run_server_with_providers(
        test_config(socket.clone(), state.clone(), 2),
        providers,
    ));

    // Both budget slots fill with blocked fetches; the remaining
    // eight keys wait as observable pending work.
    let deadline = Instant::now() + Duration::from_secs(3);
    while blocking.calls() < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(blocking.calls(), 2, "both budget slots are fetching");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut pending_observed = false;
    while Instant::now() < deadline {
        if let Some(current) = status(&socket) {
            if metric(&current, "recovery_pending") == 8 {
                pending_observed = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(pending_observed, "waiting keys stay observable as pending");

    let stopped_at = Instant::now();
    request_sync(&socket, &json!({ "op": "shutdown" })).expect("shutdown op");
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .expect("cycle must stop promptly after shutdown")
        .expect("server task")
        .expect("server stopped cleanly");
    let elapsed = stopped_at.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown aborted promptly: {elapsed:?}"
    );
    assert_eq!(blocking.calls(), 2, "no key was admitted after shutdown");

    // No skipped or cancelled key confirmed a cursor: the durable
    // store still has none for any of the ten keys.
    let store = SqliteOperationStore::open_local(&state).expect("reopen store");
    for key in &keys {
        assert!(
            store.load_cursor(key).await.expect("load cursor").is_none(),
            "cancelled key {} must confirm no cursor",
            key.source_key()
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}
