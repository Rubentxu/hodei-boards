//! Recovery tests (HDB-103, HDB-120, HDB-121; moved verbatim in
//! HDB-173): provider recovery, metric separation, the admission
//! budget, cancellation and the injected-clock contract, through
//! the recovery facade this submodule hangs from.

use super::super::{
    metrics_of, now_unix, shared_with, shared_with_concurrency, temp_state, DaemonConfig,
    PageProvider, PageProviderError, Shared, DEFAULT_RECOVERY_CONCURRENCY,
};
use super::*;
use async_trait::async_trait;
use hodei_boards_core::{FetchPage, RemoteEvent, SourceRevision, SyncCursorKey};
use hodei_boards_store::daemon::DaemonMetrics;
use hodei_boards_store::{SqliteOperationStore, SyncStore};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Manually controlled [`RecoveryClock`] for HDB-121 tests:
/// reports exactly the instant the test sets, advancing only
/// when the test says so. No wall clock is ever read.
struct FixedClock {
    now: AtomicI64,
}

impl FixedClock {
    fn new(now: i64) -> Self {
        Self {
            now: AtomicI64::new(now),
        }
    }

    fn advance_to(&self, now: i64) {
        self.now.store(now, Ordering::SeqCst);
    }
}

impl RecoveryClock for FixedClock {
    fn now_unix(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}

/// In-memory remote held by a test provider: every event the
/// "remote" owns, plus failure and delay switches. This is the
/// real per-source provider wired into recovery, not a socket
/// injection: recovery must discover the missed page by asking
/// after the persisted cursor.
struct FakeRemote {
    events: Vec<RemoteEvent>,
    revision_seq: u64,
    calls: AtomicUsize,
    last_after: Mutex<u64>,
    fail: AtomicBool,
    delay: Duration,
}

impl FakeRemote {
    fn new(events: Vec<RemoteEvent>, revision_seq: u64) -> Self {
        Self {
            events,
            revision_seq,
            calls: AtomicUsize::new(0),
            last_after: Mutex::new(0),
            fail: AtomicBool::new(false),
            delay: Duration::ZERO,
        }
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PageProvider for FakeRemote {
    async fn fetch_after(
        &self,
        _key: &SyncCursorKey,
        after_sequence: u64,
    ) -> Result<FetchPage, PageProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut seen) = self.last_after.lock() {
            *seen = after_sequence;
        }
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(PageProviderError::Unavailable(
                "remote refused the page".to_string(),
            ));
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

fn cursor_key(account: &str, name: &str) -> SyncCursorKey {
    let hrn = hodei_hrn::Hrn::new("hodei", "boards", "global", account, "BacklogSource", name)
        .expect("source hrn");
    SyncCursorKey::new(account, hrn, "refs/heads/main").expect("cursor key")
}

fn revision(seq: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{seq:064x}"), "HEAD").expect("revision")
}

fn up(seq: u64, item: &str, content: &str) -> RemoteEvent {
    RemoteEvent::upsert(seq, item, content).expect("event")
}

async fn staged_seqs(store: &SqliteOperationStore, key: &SyncCursorKey) -> Vec<u64> {
    store
        .staged_events(key)
        .await
        .expect("staged events")
        .iter()
        .map(RemoteEvent::sequence)
        .collect()
}

/// AC1 (HDB-103): a remote notice that never arrived over the
/// socket is recovered on the next reconnect cycle through the
/// registered per-source provider — no manual socket injection.
#[tokio::test]
async fn omitted_remote_notice_is_recovered_on_reconnect_without_socket_push() {
    let db = temp_state("omitted");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let key = cursor_key("acme", "src-omitted");
    // Earlier sync already staged sequences 1..=2.
    store
        .persist_fetch(
            &key,
            &[up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
            &revision(2),
            None,
            now_unix(),
            true,
            false,
        )
        .await
        .expect("seed fetch");
    // The remote then published 3 (its notice over the socket was
    // omitted) and 4. Recovery must ask after cursor 2.
    let remote = Arc::new(FakeRemote::new(
        vec![
            up(1, "HDB-1", "doc-1"),
            up(2, "HDB-2", "doc-2"),
            up(3, "HDB-3", "doc-3-omitted"),
            RemoteEvent::tombstone(4, "HDB-4").expect("tombstone"),
        ],
        4,
    ));
    let shared = shared_with(store.clone(), HashSet::new());
    shared.register_provider(key.clone(), remote.clone());

    run_recovery_cycle(Arc::clone(&shared)).await;

    assert_eq!(remote.calls(), 1, "provider asked once");
    assert_eq!(*remote.last_after.lock().expect("after"), 2);
    let cursor = store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .expect("cursor persisted");
    assert_eq!(cursor.sequence(), 4, "cursor advanced past the omission");
    assert_eq!(staged_seqs(&store, &key).await, vec![1, 2, 3, 4]);
    let staged = store.staged_events(&key).await.expect("staged");
    assert_eq!(staged[2].kind().content(), Some("doc-3-omitted"));
    let metrics = metrics_of(&shared);
    assert_eq!(metrics.recoveries_total(), 1);
    assert_eq!(metrics.recovery_failures_total(), 0);
    assert_eq!(metrics.cursor_reads_total(), 1);
    assert_eq!(metrics.fetches_total(), 1);

    // A second cycle finds nothing fresh and duplicates nothing;
    // confirming up-to-date inserts nothing, so the recovery
    // count stays at one while reads and fetches still advance.
    run_recovery_cycle(Arc::clone(&shared)).await;
    assert_eq!(staged_seqs(&store, &key).await, vec![1, 2, 3, 4]);
    let idle_metrics = metrics_of(&shared);
    assert_eq!(idle_metrics.recoveries_total(), 1);
    assert_eq!(idle_metrics.cursor_reads_total(), 2);
    assert_eq!(idle_metrics.fetches_total(), 2);
    let _ = std::fs::remove_file(&db);
}

/// HDB-103 metric fix: idle cycles against a healthy, already
/// staged provider still ask and confirm each cycle, but insert
/// nothing — so `recoveries_total` must not grow while cycles,
/// cursor reads and fetches do.
#[tokio::test]
async fn idle_cycles_with_healthy_provider_never_grow_recoveries() {
    let db = temp_state("idle");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let key = cursor_key("acme", "src-idle");
    store
        .persist_fetch(
            &key,
            &[up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
            &revision(2),
            None,
            now_unix(),
            true,
            false,
        )
        .await
        .expect("seed fetch");
    let remote = Arc::new(FakeRemote::new(
        vec![up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
        2,
    ));
    let shared = shared_with(store.clone(), HashSet::new());
    shared.register_provider(key.clone(), remote.clone());

    for _ in 0..4 {
        run_recovery_cycle(Arc::clone(&shared)).await;
    }

    assert_eq!(remote.calls(), 4, "the provider is still asked each cycle");
    assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);
    let metrics = metrics_of(&shared);
    assert_eq!(metrics.recovery_cycles(), 4);
    assert_eq!(metrics.cursor_reads_total(), 4);
    assert_eq!(metrics.fetches_total(), 4);
    assert_eq!(
        metrics.recoveries_total(),
        0,
        "confirming up-to-date is not a recovery"
    );
    assert_eq!(metrics.recovery_failures_total(), 0);
    let _ = std::fs::remove_file(&db);
}

/// HDB-103 metric fix: a gap whose contiguous prefix is empty
/// persists nothing new, so it counts as a gap (and a fetch)
/// but never as a recovery, and the cursor stays put.
#[tokio::test]
async fn gap_without_prefix_never_counts_as_recovery() {
    let db = temp_state("gapempty");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let key = cursor_key("acme", "src-gap");
    store
        .persist_fetch(
            &key,
            &[up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
            &revision(2),
            None,
            now_unix(),
            true,
            false,
        )
        .await
        .expect("seed fetch");
    // The retained remote window jumped to 5, past cursor+1=3.
    let remote = Arc::new(FakeRemote::new(vec![up(5, "HDB-5", "doc-5")], 5));
    let shared = shared_with(store.clone(), HashSet::new());
    shared.register_provider(key.clone(), remote.clone());

    run_recovery_cycle(Arc::clone(&shared)).await;

    let cursor = store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .expect("cursor persisted");
    assert_eq!(cursor.sequence(), 2, "empty gap prefix moves no cursor");
    assert!(cursor.needs_rebuild());
    assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);
    let metrics = metrics_of(&shared);
    assert_eq!(metrics.gap_refusals(), 1);
    assert_eq!(metrics.recoveries_total(), 0);
    assert_eq!(metrics.recovery_failures_total(), 0);
    let _ = std::fs::remove_file(&db);
}

/// HDB-103 minor: a provider slower than the fetch bound fails
/// the attempt without stalling the cycle or moving the cursor,
/// so later cycles still run.
#[tokio::test]
async fn provider_slower_than_fetch_timeout_fails_without_moving_cursor() {
    let db = temp_state("timeout");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let key = cursor_key("acme", "src-timeout");
    let remote = Arc::new(
        FakeRemote::new(vec![up(1, "HDB-1", "doc-1")], 1).with_delay(Duration::from_secs(3)),
    );
    let shared = shared_with(store.clone(), HashSet::new());
    shared.register_provider(key.clone(), remote.clone());

    // The test config interval is 200 ms, so the fetch bound is
    // the one-second floor: far below the provider delay.
    let started = Instant::now();
    run_recovery_cycle(Arc::clone(&shared)).await;
    let elapsed = started.elapsed();

    assert_eq!(remote.calls(), 1);
    assert!(
        elapsed >= Duration::from_millis(800),
        "the cycle waited for the fetch bound: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(2500),
        "the cycle must not wait for the full provider delay: {elapsed:?}"
    );
    assert!(store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .is_none());
    let metrics = metrics_of(&shared);
    assert_eq!(metrics.recovery_failures_total(), 1);
    assert_eq!(metrics.recoveries_total(), 0);
    assert_eq!(metrics.fetches_total(), 0);
    let _ = std::fs::remove_file(&db);
}

/// Reading a cursor without a provider is recorded as a read,
/// never as a recovery (HDB-103 metric separation).
#[tokio::test]
async fn cursor_read_without_provider_never_counts_as_recovery() {
    let db = temp_state("readonly");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let key = cursor_key("acme", "src-readonly");
    let shared = shared_with(store, HashSet::new());
    if let Ok(mut keys) = shared.known_keys.lock() {
        keys.insert(key);
    }
    run_recovery_cycle(Arc::clone(&shared)).await;
    let metrics = metrics_of(&shared);
    assert_eq!(metrics.cursor_reads_total(), 1);
    assert_eq!(metrics.recoveries_total(), 0);
    assert_eq!(metrics.recovery_failures_total(), 0);
    assert_eq!(metrics.recovery_cycles(), 1);
    let _ = std::fs::remove_file(&db);
}

/// AC2 (HDB-103): a failed page advances no cursor and counts no
/// successful recovery; after a restart the retry recovers the
/// events exactly once, and repeating the cycle duplicates none.
#[tokio::test]
async fn failed_page_leaves_cursor_unmoved_and_retry_never_duplicates() {
    let db = temp_state("failed");
    let key = cursor_key("acme", "src-failed");
    let remote = Arc::new(FakeRemote::new(
        vec![up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
        2,
    ));
    remote.fail.store(true, Ordering::SeqCst);

    // First daemon life: the provider page fails.
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let shared = shared_with(store.clone(), HashSet::new());
    shared.register_provider(key.clone(), remote.clone());
    run_recovery_cycle(Arc::clone(&shared)).await;
    assert!(
        store
            .load_cursor(&key)
            .await
            .expect("load cursor")
            .is_none(),
        "failed page must not create or advance a cursor"
    );
    assert!(staged_seqs(&store, &key).await.is_empty());
    let metrics = metrics_of(&shared);
    assert_eq!(metrics.recoveries_total(), 0, "failure is no recovery");
    assert_eq!(metrics.recovery_failures_total(), 1);
    assert_eq!(metrics.fetches_total(), 0);
    drop(shared);
    drop(store);

    // Restart over the same durable store; the remote now answers.
    remote.fail.store(false, Ordering::SeqCst);
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("reopen store"));
    let shared = shared_with(store.clone(), HashSet::new());
    shared.register_provider(key.clone(), remote.clone());
    run_recovery_cycle(Arc::clone(&shared)).await;
    let cursor = store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .expect("cursor after retry");
    assert_eq!(cursor.sequence(), 2);
    assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);

    // Repeating after the restart still duplicates nothing; the
    // repeat only confirms up-to-date, so no new recovery counts.
    run_recovery_cycle(Arc::clone(&shared)).await;
    assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);
    let metrics = metrics_of(&shared);
    assert_eq!(metrics.recovery_failures_total(), 0);
    assert_eq!(metrics.recoveries_total(), 1);
    let _ = std::fs::remove_file(&db);
}

/// AC3 offline (HDB-103): an offline source makes zero provider
/// calls across cycles and keeps no cursor.
#[tokio::test]
async fn offline_source_makes_zero_provider_calls() {
    let db = temp_state("offline");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let key = cursor_key("acme", "src-offline");
    let remote = Arc::new(FakeRemote::new(vec![up(1, "HDB-1", "doc-1")], 1));
    let shared = shared_with(store.clone(), HashSet::from([key.source_key()]));
    shared.register_provider(key.clone(), remote.clone());
    run_recovery_cycle(Arc::clone(&shared)).await;
    run_recovery_cycle(Arc::clone(&shared)).await;
    assert_eq!(remote.calls(), 0, "offline must never call the provider");
    assert!(store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .is_none());
    let metrics = metrics_of(&shared);
    assert_eq!(metrics.recoveries_total(), 0);
    assert_eq!(metrics.offline_refusals(), 2);
    let _ = std::fs::remove_file(&db);
}

/// AC3 isolation (HDB-103): a slow tenant's provider does not
/// stop the other tenant's recovery in the same cycle.
#[tokio::test]
async fn slow_tenant_provider_does_not_block_other_tenant_recovery() {
    let db = temp_state("slow");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let slow_key = cursor_key("acme", "src-slow");
    let fast_key = cursor_key("acme", "src-fast");
    let slow = Arc::new(
        FakeRemote::new(vec![up(1, "SLOW-1", "slow-doc")], 1)
            .with_delay(Duration::from_millis(600)),
    );
    let fast = Arc::new(FakeRemote::new(vec![up(1, "FAST-1", "fast-doc")], 1));
    let shared = shared_with(store.clone(), HashSet::new());
    shared.register_provider(slow_key.clone(), slow);
    shared.register_provider(fast_key.clone(), fast);

    let cycle = tokio::spawn(run_recovery_cycle(Arc::clone(&shared)));
    // While the slow provider still sleeps, the fast tenant must
    // already be recovered.
    let deadline = Instant::now() + Duration::from_millis(400);
    let mut fast_recovered = false;
    while Instant::now() < deadline {
        if staged_seqs(&store, &fast_key).await == vec![1] {
            fast_recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        fast_recovered,
        "fast tenant must recover while the slow one is pending"
    );
    assert!(
        staged_seqs(&store, &slow_key).await.is_empty(),
        "slow tenant is still fetching"
    );
    cycle.await.expect("cycle task");
    assert_eq!(staged_seqs(&store, &slow_key).await, vec![1]);
    assert_eq!(metrics_of(&shared).recoveries_total(), 2);
    let _ = std::fs::remove_file(&db);
}

/// HDB-120 measuring provider: counts concurrent fetches and
/// their historical peak, sleeps a fixed delay inside the
/// fetch, then answers sequence 1 for every key.
struct CountingRemote {
    active: AtomicUsize,
    max_active: AtomicUsize,
    calls: AtomicUsize,
    delay: Duration,
}

impl CountingRemote {
    fn max_active(&self) -> usize {
        self.max_active.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PageProvider for CountingRemote {
    async fn fetch_after(
        &self,
        _key: &SyncCursorKey,
        after_sequence: u64,
    ) -> Result<FetchPage, PageProviderError> {
        let now_active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(now_active, Ordering::SeqCst);
        self.calls.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        let events = if after_sequence == 0 {
            vec![up(1, "HDB-1", "doc-1")]
        } else {
            Vec::new()
        };
        let earliest = events.first().map_or(0, RemoteEvent::sequence);
        let revision = SourceRevision::git_sha(format!("{:064x}", 1), "HEAD")
            .map_err(|error| PageProviderError::Unavailable(error.to_string()))?;
        FetchPage::new(revision, None, earliest, events, true, now_unix())
            .map_err(|error| PageProviderError::Unavailable(error.to_string()))
    }
}

/// AC1 (HDB-120): with 1000 known cursors and a budget of 8,
/// at most 8 provider fetches (and at most 8 admitted tasks)
/// are ever active at once, while the not-yet-admitted keys
/// stay observable through the pending gauge and drain to
/// zero. Every key is still recovered exactly once.
#[tokio::test]
async fn thousand_cursors_never_exceed_eight_active_recoveries() {
    let db = temp_state("thousand122");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let counting = Arc::new(CountingRemote {
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
        calls: AtomicUsize::new(0),
        delay: Duration::from_millis(20),
    });
    let shared = shared_with_concurrency(store.clone(), HashSet::new(), 8);
    let mut keys = Vec::new();
    for index in 0..1000 {
        let key = cursor_key("acme", &format!("src-bulk-{index:04}"));
        shared.register_provider(key.clone(), Arc::clone(&counting) as Arc<dyn PageProvider>);
        keys.push(key);
    }

    let cycle = tokio::spawn(run_recovery_cycle(Arc::clone(&shared)));
    let mut pending_peak = 0_u64;
    while !cycle.is_finished() {
        pending_peak = pending_peak.max(metrics_of(&shared).recovery_pending());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    cycle.await.expect("cycle task");

    let provider_max = counting.max_active();
    let metrics = metrics_of(&shared);
    eprintln!(
        "AC1 keys=1000 limit=8 provider_max_active={} scheduler_active_max={} pending_peak_observed={} calls={} recoveries={}",
        provider_max,
        metrics.recovery_active_max(),
        pending_peak,
        counting.calls.load(Ordering::SeqCst),
        metrics.recoveries_total()
    );
    assert!(
        provider_max <= 8,
        "provider fetches bounded: {provider_max}"
    );
    assert_eq!(provider_max, 8, "the budget is actually used");
    assert_eq!(metrics.recovery_active_max(), 8);
    assert!(
        (1..=1000).contains(&pending_peak),
        "pending stayed observable and within the key count: {pending_peak}"
    );
    assert_eq!(metrics.recovery_pending(), 0, "pending drains to zero");
    assert_eq!(counting.calls.load(Ordering::SeqCst), 1000);
    assert_eq!(metrics.recoveries_total(), 1000);
    assert_eq!(metrics.recovery_cycles(), 1);
    assert_eq!(metrics.recovery_cycles_interrupted_total(), 0);
    assert_eq!(metrics.recovery_tasks_cancelled_total(), 0);
    assert_eq!(metrics.recovery_worker_failures_total(), 0);
    assert_eq!(metrics.recovery_failures_total(), 0);
    for key in [&keys[0], &keys[500], &keys[999]] {
        assert_eq!(
            store
                .load_cursor(key)
                .await
                .expect("load cursor")
                .expect("cursor persisted")
                .sequence(),
            1
        );
        assert_eq!(staged_seqs(&store, key).await, vec![1]);
    }
    let _ = std::fs::remove_file(&db);
}

/// AC2 fairness (HDB-120): one slow source occupies a single
/// admission slot and cannot monopolise the turns — with a
/// budget of 2, fast keys keep being admitted and recovered
/// while the slow fetch is still pending.
#[tokio::test]
async fn slow_source_does_not_monopolise_recovery_turns() {
    let db = temp_state("fair120");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    // `src-aaa-slow` sorts first, so it is admitted in the
    // first window and holds one of the two slots.
    let slow_key = cursor_key("acme", "src-aaa-slow");
    let slow = Arc::new(
        FakeRemote::new(vec![up(1, "SLOW-1", "slow-doc")], 1)
            .with_delay(Duration::from_millis(700)),
    );
    let fast_remote = Arc::new(CountingRemote {
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
        calls: AtomicUsize::new(0),
        delay: Duration::ZERO,
    });
    let shared = shared_with_concurrency(store.clone(), HashSet::new(), 2);
    shared.register_provider(slow_key.clone(), slow);
    let mut fast_keys = Vec::new();
    for index in 0..20 {
        let key = cursor_key("acme", &format!("src-fast-{index:02}"));
        shared.register_provider(
            key.clone(),
            Arc::clone(&fast_remote) as Arc<dyn PageProvider>,
        );
        fast_keys.push(key);
    }

    let cycle = tokio::spawn(run_recovery_cycle(Arc::clone(&shared)));
    let deadline = Instant::now() + Duration::from_millis(400);
    let mut fast_done = 0_usize;
    while Instant::now() < deadline {
        fast_done = 0;
        for key in &fast_keys {
            if store.load_cursor(key).await.expect("load cursor").is_some() {
                fast_done += 1;
            }
        }
        if fast_done >= 10 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    eprintln!(
        "AC2 fairness fast_done_while_slow_pending={fast_done}/20 slow_staged_empty={}",
        staged_seqs(&store, &slow_key).await.is_empty()
    );
    assert!(
        fast_done >= 10,
        "fast keys must keep recovering while the slow one is pending: {fast_done}"
    );
    assert!(
        staged_seqs(&store, &slow_key).await.is_empty(),
        "slow source is still fetching"
    );
    cycle.await.expect("cycle task");
    assert_eq!(staged_seqs(&store, &slow_key).await, vec![1]);
    let metrics = metrics_of(&shared);
    assert_eq!(metrics.recoveries_total(), 21);
    assert_eq!(metrics.recovery_cycles(), 1);
    assert_eq!(metrics.recovery_active_max(), 2);
    assert_eq!(metrics.recovery_worker_failures_total(), 0);
    assert_eq!(metrics.recovery_tasks_cancelled_total(), 0);
    let _ = std::fs::remove_file(&db);
}

/// AC2 cancellation (HDB-120): shutdown aborts the admitted
/// tasks, stops admission, and counts every skipped key as
/// cancelled — separately from the completed-cycle counter,
/// which does not move. No cursor is confirmed.
#[tokio::test]
async fn shutdown_cancels_recovery_tasks_without_completing_cycle() {
    let db = temp_state("cancel120");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let blocking = Arc::new(
        FakeRemote::new(vec![up(1, "HDB-1", "doc-1")], 1).with_delay(Duration::from_secs(5)),
    );
    let shared = shared_with_concurrency(store.clone(), HashSet::new(), 2);
    let mut keys = Vec::new();
    for index in 0..10 {
        let key = cursor_key("acme", &format!("src-block-{index:02}"));
        shared.register_provider(key.clone(), blocking.clone());
        keys.push(key);
    }
    let cycle = tokio::spawn(run_recovery_cycle(Arc::clone(&shared)));
    let deadline = Instant::now() + Duration::from_secs(2);
    while blocking.calls() < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(blocking.calls(), 2, "both budget slots are fetching");

    let stopped_at = Instant::now();
    shared.shutdown.send_modify(|value| *value = true);
    tokio::time::timeout(Duration::from_secs(3), cycle)
        .await
        .expect("cycle must stop promptly after shutdown")
        .expect("cycle task");
    let elapsed = stopped_at.elapsed();

    let metrics = metrics_of(&shared);
    eprintln!(
        "AC2 cancellation elapsed_after_shutdown_ms={} cancelled={} interrupted={} completed={} calls={}",
        elapsed.as_millis(),
        metrics.recovery_tasks_cancelled_total(),
        metrics.recovery_cycles_interrupted_total(),
        metrics.recovery_cycles(),
        blocking.calls()
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown aborted promptly: {elapsed:?}"
    );
    assert_eq!(blocking.calls(), 2, "no key was admitted after shutdown");
    assert_eq!(metrics.recovery_tasks_cancelled_total(), 10);
    assert_eq!(metrics.recovery_worker_failures_total(), 0);
    assert_eq!(metrics.recovery_failures_total(), 0);
    assert_eq!(metrics.recoveries_total(), 0);
    assert_eq!(
        metrics.recovery_cycles(),
        0,
        "cancelled cycle is no completed cycle"
    );
    assert_eq!(metrics.recovery_cycles_interrupted_total(), 1);
    assert_eq!(metrics.recovery_pending(), 0);
    for key in &keys {
        assert!(store.load_cursor(key).await.expect("load cursor").is_none());
    }
    let _ = std::fs::remove_file(&db);
}

/// HDB-120 internal-failure provider: panics for the source
/// whose name contains `panic`, answers sequence 1 otherwise.
/// A panic inside the fetch propagates out of the per-key
/// recovery task, simulating a worker internal failure.
struct PanicRemote;

#[async_trait]
impl PageProvider for PanicRemote {
    async fn fetch_after(
        &self,
        key: &SyncCursorKey,
        _after_sequence: u64,
    ) -> Result<FetchPage, PageProviderError> {
        if key.source_key().contains("panic") {
            panic!("simulated internal worker failure");
        }
        let revision = SourceRevision::git_sha(format!("{:064x}", 1), "HEAD")
            .map_err(|error| PageProviderError::Unavailable(error.to_string()))?;
        FetchPage::new(
            revision,
            None,
            1,
            vec![up(1, "HDB-1", "doc-1")],
            true,
            now_unix(),
        )
        .map_err(|error| PageProviderError::Unavailable(error.to_string()))
    }
}

/// AC2 internal failure (HDB-120): a panicking worker task
/// counts as a worker failure, separated from the completed
/// cycle (which does not move) and from handled recovery
/// failures (which stay at zero). Healthy keys in the same
/// cycle still recover; the panicked key confirms no cursor.
#[tokio::test]
async fn internal_worker_failure_is_counted_separately_from_completed_cycle() {
    let db = temp_state("panic120");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let shared = shared_with(store.clone(), HashSet::new());
    let panic_key = cursor_key("acme", "src-panic");
    let ok_one = cursor_key("acme", "src-ok-one");
    let ok_two = cursor_key("acme", "src-ok-two");
    for key in [&panic_key, &ok_one, &ok_two] {
        shared.register_provider(key.clone(), Arc::new(PanicRemote) as Arc<dyn PageProvider>);
    }

    run_recovery_cycle(Arc::clone(&shared)).await;

    let metrics = metrics_of(&shared);
    eprintln!(
        "AC2 internal worker_failures={} cancelled={} completed={} interrupted={} handled_failures={} recoveries={}",
        metrics.recovery_worker_failures_total(),
        metrics.recovery_tasks_cancelled_total(),
        metrics.recovery_cycles(),
        metrics.recovery_cycles_interrupted_total(),
        metrics.recovery_failures_total(),
        metrics.recoveries_total()
    );
    assert_eq!(metrics.recovery_worker_failures_total(), 1);
    assert_eq!(metrics.recovery_tasks_cancelled_total(), 0);
    assert_eq!(metrics.recovery_failures_total(), 0);
    assert_eq!(metrics.recovery_cycles(), 0);
    assert_eq!(metrics.recovery_cycles_interrupted_total(), 1);
    assert_eq!(metrics.recoveries_total(), 2);
    assert!(store
        .load_cursor(&panic_key)
        .await
        .expect("load cursor")
        .is_none());
    for key in [&ok_one, &ok_two] {
        assert_eq!(staged_seqs(&store, key).await, vec![1]);
    }
    let _ = std::fs::remove_file(&db);
}

/// AC3 (HDB-120, preserving HDB-103): stopping after a failed
/// page and resuming over the same durable store keeps the
/// seeded cursor unmoved by the failure — the failed page is
/// never confirmed — and the retry after the restart recovers
/// each missed event exactly once. The offline source makes
/// zero provider calls in both lives.
#[tokio::test]
async fn stop_and_resume_keeps_cursor_and_offline_makes_zero_calls() {
    let db = temp_state("resume120");
    let key = cursor_key("acme", "src-resume");
    let offline_key = cursor_key("acme", "src-resume-offline");
    let remote = Arc::new(FakeRemote::new(
        vec![
            up(1, "HDB-1", "doc-1"),
            up(2, "HDB-2", "doc-2"),
            up(3, "HDB-3", "doc-3"),
        ],
        3,
    ));
    let offline_remote = Arc::new(FakeRemote::new(vec![up(1, "OFF-1", "off-doc")], 1));
    let offline = HashSet::from([offline_key.source_key()]);

    // First life: seed cursor 2, then the page after it fails.
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    store
        .persist_fetch(
            &key,
            &[up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
            &revision(2),
            None,
            now_unix(),
            true,
            false,
        )
        .await
        .expect("seed fetch");
    remote.fail.store(true, Ordering::SeqCst);
    let shared = shared_with(store.clone(), offline.clone());
    shared.register_provider(key.clone(), remote.clone());
    shared.register_provider(offline_key.clone(), offline_remote.clone());
    run_recovery_cycle(Arc::clone(&shared)).await;
    assert_eq!(
        store
            .load_cursor(&key)
            .await
            .expect("load cursor")
            .expect("seeded cursor")
            .sequence(),
        2,
        "the failed page must not confirm or move the cursor"
    );
    assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);
    let first = metrics_of(&shared);
    assert_eq!(first.recoveries_total(), 0);
    assert_eq!(first.recovery_failures_total(), 1);
    assert_eq!(first.fetches_total(), 0);
    assert_eq!(offline_remote.calls(), 0);
    assert_eq!(first.offline_refusals(), 1);
    drop(shared);
    drop(store);

    // Stop and resume: a fresh daemon over the same store,
    // the remote healthy again. The retry asks after cursor 2
    // and recovers sequence 3 exactly once; offline still
    // makes zero provider calls.
    remote.fail.store(false, Ordering::SeqCst);
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("reopen store"));
    let shared = shared_with(store.clone(), offline);
    shared.register_provider(key.clone(), remote.clone());
    shared.register_provider(offline_key.clone(), offline_remote.clone());
    run_recovery_cycle(Arc::clone(&shared)).await;
    assert_eq!(
        *remote.last_after.lock().expect("after"),
        2,
        "the retry resumes from the conserved cursor"
    );
    assert_eq!(
        store
            .load_cursor(&key)
            .await
            .expect("load cursor")
            .expect("cursor after resume")
            .sequence(),
        3
    );
    assert_eq!(staged_seqs(&store, &key).await, vec![1, 2, 3]);
    assert_eq!(
        offline_remote.calls(),
        0,
        "offline never calls the provider"
    );
    assert!(store
        .load_cursor(&offline_key)
        .await
        .expect("load cursor")
        .is_none());
    let second = metrics_of(&shared);
    assert_eq!(second.recoveries_total(), 1);
    assert_eq!(second.recovery_failures_total(), 0);
    assert_eq!(second.offline_refusals(), 1);
    assert_eq!(second.recovery_cycles(), 1);
    let _ = std::fs::remove_file(&db);
}

/// Provider that never answers: used with paused Tokio time
/// to prove the fetch bound without any wall-clock wait.
struct PendingProvider;

#[async_trait]
impl PageProvider for PendingProvider {
    async fn fetch_after(
        &self,
        _key: &SyncCursorKey,
        _after_sequence: u64,
    ) -> Result<FetchPage, PageProviderError> {
        std::future::pending().await
    }
}

/// Builds shared state whose recovery clock is the injected
/// one, so the periodic cycle path (not only the direct
/// `recover_key_with` call) is provable under a fixed clock.
fn shared_with_clock(
    store: Arc<SqliteOperationStore>,
    clock: Arc<dyn RecoveryClock>,
) -> Arc<Shared> {
    let (shutdown, _) = tokio::sync::watch::channel(false);
    Arc::new(Shared {
        config: DaemonConfig {
            socket_path: PathBuf::from("/nonexistent/daemon.sock"),
            state_db_path: PathBuf::from("/nonexistent/state.db"),
            debounce: Duration::from_millis(50),
            recovery_interval: Duration::from_millis(200),
            recovery_concurrency: DEFAULT_RECOVERY_CONCURRENCY,
            watch_dirs: Vec::new(),
            offline_projects: HashSet::new(),
            project_delays: HashMap::new(),
        },
        store,
        metrics: Arc::new(Mutex::new(DaemonMetrics::default())),
        workers: Arc::new(Mutex::new(HashMap::new())),
        known_keys: Arc::new(Mutex::new(HashSet::new())),
        providers: Arc::new(Mutex::new(HashMap::new())),
        batch_counter: Arc::new(AtomicU64::new(0)),
        recovery_rotation: Arc::new(AtomicUsize::new(0)),
        pending_notifies: Arc::new(AtomicUsize::new(0)),
        started: Instant::now(),
        clock,
        shutdown,
    })
}

/// AC1 (HDB-121): `recover_key` logic proven with a controlled
/// clock and provider and no socket: the direct
/// `recover_key_with` call takes no `Shared`, opens no
/// socket and reads no wall clock — the persisted cursor
/// carries exactly the fixed instant, and the provider was
/// asked after the persisted cursor. Tokio time is paused,
/// so even the fetch bound cannot consume wall time.
#[tokio::test(start_paused = true)]
async fn recover_key_with_fixed_clock_and_provider_without_socket_or_wall_waits() {
    let db = temp_state("fixedclock");
    let store = SqliteOperationStore::open_local(&db).expect("open store");
    let key = cursor_key("acme", "src-fixedclock");
    store
        .persist_fetch(
            &key,
            &[up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
            &revision(2),
            None,
            1_600_000_000,
            true,
            false,
        )
        .await
        .expect("seed fetch");
    let remote = Arc::new(FakeRemote::new(
        vec![
            up(1, "HDB-1", "doc-1"),
            up(2, "HDB-2", "doc-2"),
            up(3, "HDB-3", "doc-3"),
        ],
        3,
    ));
    let provider: Arc<dyn PageProvider> = remote.clone();
    let metrics = Mutex::new(DaemonMetrics::default());
    let clock = FixedClock::new(1_700_000_123);

    recover_key_with(
        &store,
        &metrics,
        &clock,
        false,
        Some(provider),
        Duration::from_secs(5),
        &key,
    )
    .await;

    assert_eq!(remote.calls(), 1);
    assert_eq!(*remote.last_after.lock().expect("last after"), 2);
    let cursor = store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .expect("cursor after recovery");
    assert_eq!(cursor.sequence(), 3);
    assert_eq!(
        cursor.observed_at_unix(),
        1_700_000_123,
        "the persisted observation must carry the injected clock instant"
    );
    assert_eq!(staged_seqs(&store, &key).await, vec![1, 2, 3]);
    let metrics = metrics.lock().expect("metrics");
    assert_eq!(metrics.cursor_reads_total(), 1);
    assert_eq!(metrics.fetches_total(), 1);
    assert_eq!(metrics.recoveries_total(), 1);
    assert_eq!(metrics.recovery_failures_total(), 0);
    let _ = std::fs::remove_file(&db);
}

/// AC1 (HDB-121) through the periodic cycle: a `Shared` wired
/// with a fixed clock recovers under `run_recovery_cycle`,
/// and advancing the clock moves only the next observation,
/// never the recovery counters.
#[tokio::test(start_paused = true)]
async fn recovery_cycle_uses_injected_clock_without_wall_waits() {
    let db = temp_state("cycleclock");
    let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
    let key = cursor_key("acme", "src-cycleclock");
    let clock = Arc::new(FixedClock::new(1_700_100_000));
    let shared = shared_with_clock(store.clone(), clock.clone());
    let remote = Arc::new(FakeRemote::new(vec![up(1, "HDB-1", "doc-1")], 1));
    shared.register_provider(key.clone(), remote.clone());

    run_recovery_cycle(Arc::clone(&shared)).await;
    let cursor = store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .expect("cursor after cycle");
    assert_eq!(cursor.observed_at_unix(), 1_700_100_000);
    assert_eq!(metrics_of(&shared).recoveries_total(), 1);

    clock.advance_to(1_700_200_000);
    run_recovery_cycle(Arc::clone(&shared)).await;
    let cursor = store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .expect("cursor after idle cycle");
    assert_eq!(cursor.observed_at_unix(), 1_700_200_000);
    assert_eq!(
        metrics_of(&shared).recoveries_total(),
        1,
        "an up-to-date confirmation is no new recovery"
    );
    let _ = std::fs::remove_file(&db);
}

/// AC1 (HDB-121) timeout path with no wall waits: a provider
/// that never answers is cut by the fetch bound under paused
/// Tokio time, counts as a failed recovery and moves no
/// cursor.
#[tokio::test(start_paused = true)]
async fn hung_provider_times_out_under_paused_time_without_moving_cursor() {
    let db = temp_state("pausedtimeout");
    let store = SqliteOperationStore::open_local(&db).expect("open store");
    let key = cursor_key("acme", "src-pausedtimeout");
    let provider: Arc<dyn PageProvider> = Arc::new(PendingProvider);
    let metrics = Mutex::new(DaemonMetrics::default());
    let clock = FixedClock::new(1_700_300_000);

    recover_key_with(
        &store,
        &metrics,
        &clock,
        false,
        Some(provider),
        Duration::from_secs(5),
        &key,
    )
    .await;

    assert!(store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .is_none());
    let metrics = metrics.lock().expect("metrics");
    assert_eq!(metrics.recovery_failures_total(), 1);
    assert_eq!(metrics.recoveries_total(), 0);
    assert_eq!(metrics.fetches_total(), 0);
    let _ = std::fs::remove_file(&db);
}

/// AC1 (HDB-121) offline path with injected dependencies: an
/// offline verdict makes zero provider calls and records
/// only the refusal.
#[tokio::test(start_paused = true)]
async fn recover_key_with_offline_makes_zero_provider_calls() {
    let db = temp_state("fixedoffline");
    let store = SqliteOperationStore::open_local(&db).expect("open store");
    let key = cursor_key("acme", "src-fixedoffline");
    let remote = Arc::new(FakeRemote::new(vec![up(1, "HDB-1", "doc-1")], 1));
    let provider: Arc<dyn PageProvider> = remote.clone();
    let metrics = Mutex::new(DaemonMetrics::default());
    let clock = FixedClock::new(1_700_400_000);

    recover_key_with(
        &store,
        &metrics,
        &clock,
        true,
        Some(provider),
        Duration::from_secs(5),
        &key,
    )
    .await;

    assert_eq!(remote.calls(), 0);
    assert!(store
        .load_cursor(&key)
        .await
        .expect("load cursor")
        .is_none());
    let metrics = metrics.lock().expect("metrics");
    assert_eq!(metrics.offline_refusals(), 1);
    assert_eq!(metrics.recoveries_total(), 0);
    let _ = std::fs::remove_file(&db);
}
