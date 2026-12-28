//! Cursor recovery (HDB-103, HDB-120; isolated in HDB-121):
//! applying fetched pages through the ordinary sync staging,
//! recovering one cursor through its registered page provider
//! under a bounded fetch, and the periodic recovery cycle with
//! bounded, gradual admission. The persisted cursor stays the
//! resume authority; reading a cursor alone never counts as a
//! recovery. Recovery depends on injected clock, provider,
//! store and metrics ([`recover_key_with`]), never on the
//! socket transport, so it is provable without one.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hodei_boards_core::{FetchPage, RemoteEvent, SourceRevision, SyncCursor, SyncCursorKey};
use hodei_boards_store::daemon::{plan_recovery, DaemonMetrics, RecoveryAction};
use hodei_boards_store::{SqliteOperationStore, SyncStore};
use serde_json::{json, Value};

use super::{err_json, invalid, latency_ms, req_str, DaemonError, PageProvider, Shared};

/// Source of the current unix time for recovery persists
/// (HDB-121): production uses the wall clock ([`SystemClock`]);
/// tests inject a fixed or manually advanced clock so the
/// recovery path is provable with no socket and no wall-clock
/// waits. The timestamp lands in the persisted cursor
/// (`observed_at_unix`), which makes clock use directly
/// observable by callers.
pub(super) trait RecoveryClock: Send + Sync {
    /// Current unix time in seconds.
    fn now_unix(&self) -> i64;
}

/// Wall-clock [`RecoveryClock`] used by the running daemon.
pub(super) struct SystemClock;

impl RecoveryClock for SystemClock {
    fn now_unix(&self) -> i64 {
        super::now_unix()
    }
}

/// Recovers one cursor through an explicitly injected provider,
/// clock, store and metrics sink (HDB-121): the whole recovery
/// decision — offline refusal before any provider call, cursor
/// load (a read, never a recovery by itself), bounded fetch,
/// apply through the ordinary sync staging — runs with no
/// socket, no `Shared` state and no wall-clock reading beyond
/// the injected `clock`. Only an applied page that inserted at
/// least one new event counts as an effective recovery: an
/// up-to-date confirmation or an empty gap prefix inserts
/// nothing, so idle cycles never grow `recoveries_total`. A
/// provider, timeout or persist failure counts as a failed
/// recovery and leaves the cursor unmoved, so the next attempt
/// retries the same position and staged events are never
/// duplicated. Without a provider the attempt only records the
/// cursor read. The fetch is bounded by `fetch_bound` raised to
/// the one-second floor (at least one second), and a timeout
/// counts as a failed recovery like any error.
pub(super) async fn recover_key_with(
    store: &SqliteOperationStore,
    metrics: &Mutex<DaemonMetrics>,
    clock: &dyn RecoveryClock,
    offline: bool,
    provider: Option<Arc<dyn PageProvider>>,
    fetch_bound: Duration,
    key: &SyncCursorKey,
) {
    if offline {
        if let Ok(mut metrics) = metrics.lock() {
            metrics.record_offline_refusal();
        }
        return;
    }
    let cursor = match store.load_cursor(key).await {
        Ok(cursor) => {
            if let Ok(mut metrics) = metrics.lock() {
                metrics.record_cursor_read();
            }
            cursor
        }
        Err(_) => {
            // A failed read is a failed recovery attempt only when a
            // provider recovery was actually going to run; without
            // one, nothing was attempted and nothing is counted.
            if provider.is_some() {
                if let Ok(mut metrics) = metrics.lock() {
                    metrics.record_recovery_failure();
                }
            }
            return;
        }
    };
    let Some(provider) = provider else {
        return;
    };
    let after = cursor.as_ref().map_or(0, SyncCursor::sequence);
    // A hung provider must not stall this and later attempts: the
    // fetch is bounded below, and a timeout counts as a failed
    // recovery like any error.
    let fetch_timeout = fetch_bound.max(Duration::from_secs(1));
    let page = match tokio::time::timeout(fetch_timeout, provider.fetch_after(key, after)).await {
        Ok(Ok(page)) => page,
        Ok(Err(_)) | Err(_) => {
            if let Ok(mut metrics) = metrics.lock() {
                metrics.record_recovery_failure();
            }
            return;
        }
    };
    match apply_fetched_page(store, key, cursor.as_ref(), &page, clock.now_unix()).await {
        Ok(applied) => {
            if let Ok(mut metrics) = metrics.lock() {
                if applied.decision == "gap" {
                    metrics.record_gap();
                }
                metrics.record_fetch();
                if applied.inserted > 0 {
                    metrics.record_recovery_success();
                }
            }
        }
        Err(_) => {
            if let Ok(mut metrics) = metrics.lock() {
                metrics.record_recovery_failure();
            }
        }
    }
}

/// Recovers one known cursor through its registered page provider
/// (HDB-103), adapting the shared daemon state to
/// [`recover_key_with`]: the offline verdict comes from the
/// configuration and the provider from the registry, so the
/// periodic cycle and this adapter share exactly one recovery
/// implementation.
pub(super) async fn recover_key(shared: &Arc<Shared>, key: &SyncCursorKey) {
    let offline = {
        let source_key = key.source_key();
        shared
            .config
            .is_offline(key.account(), &source_key, key.ref_name())
    };
    let provider = shared.provider_for(key);
    recover_key_with(
        &shared.store,
        &shared.metrics,
        &*shared.clock,
        offline,
        provider,
        shared.config.recovery_interval,
        key,
    )
    .await;
}

/// One remote page received over the socket, ready to persist by cursor.
#[derive(Debug)]
pub(super) struct RecoverJob {
    pub(super) account: String,
    pub(super) source_key: String,
    pub(super) ref_name: String,
    pub(super) revision: SourceRevision,
    pub(super) complete: bool,
    pub(super) events: Vec<RemoteEvent>,
}

pub(super) fn parse_recover(request: &Value) -> Result<RecoverJob, DaemonError> {
    let account = req_str(request, "account")?.to_string();
    let source = req_str(request, "source")?;
    let hrn = hodei_hrn::Hrn::parse(source).map_err(|_| invalid("source"))?;
    let source_key = hrn.canonical();
    let ref_name = req_str(request, "ref")?.to_string();
    // Validate the cursor triple before queueing any work.
    SyncCursorKey::new(account.clone(), hrn, ref_name.clone()).map_err(|_| invalid("cursorKey"))?;
    let revision = if let Some(hex) = request.get("revision_hex").and_then(Value::as_str) {
        SourceRevision::git_sha(hex.to_string(), "HEAD").map_err(|_| invalid("revision"))?
    } else if let Some(seq) = request.get("revision_seq").and_then(Value::as_u64) {
        SourceRevision::git_sha(format!("{seq:064x}"), "HEAD").map_err(|_| invalid("revision"))?
    } else {
        return Err(invalid("revision"));
    };
    let complete = request
        .get("complete")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let raw_events = request
        .get("events")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("events"))?;
    let mut events = Vec::with_capacity(raw_events.len());
    for raw in raw_events {
        let sequence = raw
            .get("sequence")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("sequence"))?;
        let item = req_str(raw, "item")?.to_string();
        let tombstone = raw
            .get("tombstone")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let event = if tombstone {
            RemoteEvent::tombstone(sequence, item)
        } else {
            let content = req_str(raw, "content")?.to_string();
            RemoteEvent::upsert(sequence, item, content)
        };
        events.push(event.map_err(|_| invalid("event"))?);
    }
    Ok(RecoverJob {
        account,
        source_key,
        ref_name,
        revision,
        complete,
        events,
    })
}

fn cursor_key_for(job: &RecoverJob) -> Result<SyncCursorKey, DaemonError> {
    let hrn = hodei_hrn::Hrn::parse(&job.source_key).map_err(|_| invalid("source"))?;
    SyncCursorKey::new(job.account.clone(), hrn, job.ref_name.clone())
        .map_err(|_| invalid("cursorKey"))
}

/// Outcome of applying one fetched page through the recovery plan.
struct AppliedPage {
    decision: &'static str,
    inserted: usize,
    duplicates: usize,
    cursor_sequence: u64,
    needs_rebuild: bool,
    expected_next: Option<u64>,
    earliest_available: Option<u64>,
    prefix_persisted: usize,
}

/// Why applying a fetched page failed. An invalid page and a store
/// failure stay distinguishable for socket clients; both leave the
/// cursor unmoved, so no caller may count a recovery for either.
enum AppliedPageError {
    /// The page does not satisfy the recovery plan contract.
    InvalidPage(String),
    /// The sync store failed; its transaction rolled back.
    Backend(String),
}

/// Plans one fetched `page` against the persisted `cursor` and
/// persists the result through the ordinary sync staging (HDB-73):
/// fresh events and their cursor advance commit together, a gap
/// persists only its contiguous prefix with the rebuild flag, and
/// an up-to-date page records only the observation. Shared by the
/// socket push path and the periodic provider recovery (HDB-103).
async fn apply_fetched_page(
    store: &SqliteOperationStore,
    key: &SyncCursorKey,
    cursor: Option<&SyncCursor>,
    page: &FetchPage,
    now: i64,
) -> Result<AppliedPage, AppliedPageError> {
    let plan = plan_recovery(cursor, page)
        .map_err(|error| AppliedPageError::InvalidPage(error.to_string()))?;
    let revision = page.revision();
    let digest = page.content_digest();
    let complete = page.complete();
    match plan {
        RecoveryAction::Apply {
            events,
            duplicates_skipped,
        } => {
            let outcome = store
                .persist_fetch(key, &events, revision, digest, now, complete, false)
                .await
                .map_err(|error| AppliedPageError::Backend(error.to_string()))?;
            Ok(AppliedPage {
                decision: "apply",
                inserted: outcome.inserted,
                duplicates: duplicates_skipped + outcome.duplicates,
                cursor_sequence: outcome.cursor.sequence(),
                needs_rebuild: outcome.cursor.needs_rebuild(),
                expected_next: None,
                earliest_available: None,
                prefix_persisted: outcome.inserted,
            })
        }
        RecoveryAction::UpToDate {
            cursor_sequence,
            duplicates_skipped,
        } => {
            let persisted = store
                .record_observation(key, revision, digest, now, complete, false)
                .await
                .map_err(|error| AppliedPageError::Backend(error.to_string()))?;
            Ok(AppliedPage {
                decision: "up-to-date",
                inserted: 0,
                duplicates: duplicates_skipped,
                cursor_sequence,
                needs_rebuild: persisted.needs_rebuild(),
                expected_next: None,
                earliest_available: None,
                prefix_persisted: 0,
            })
        }
        RecoveryAction::Gap {
            expected_next,
            earliest_available,
            prefix,
            duplicates_skipped,
        } => {
            let prefix_count = prefix.len();
            let cursor_sequence = if prefix.is_empty() {
                store
                    .record_observation(key, revision, digest, now, complete, true)
                    .await
                    .map_err(|error| AppliedPageError::Backend(error.to_string()))?
                    .sequence()
            } else {
                store
                    .persist_fetch(key, &prefix, revision, digest, now, complete, true)
                    .await
                    .map_err(|error| AppliedPageError::Backend(error.to_string()))?
                    .cursor
                    .sequence()
            };
            Ok(AppliedPage {
                decision: "gap",
                inserted: prefix_count,
                duplicates: duplicates_skipped,
                cursor_sequence,
                needs_rebuild: true,
                expected_next: Some(expected_next),
                earliest_available: Some(earliest_available),
                prefix_persisted: prefix_count,
            })
        }
    }
}

/// Processes one received remote page through the ordinary sync
/// staging: cursor load, pure recovery plan, persist. Offline
/// projects are refused before any fetch counter moves.
pub(super) async fn process_recover(shared: &Shared, job: &RecoverJob) -> Value {
    let started = Instant::now();
    if shared
        .config
        .is_offline(&job.account, &job.source_key, &job.ref_name)
    {
        if let Ok(mut metrics) = shared.metrics.lock() {
            metrics.record_offline_refusal();
        }
        return err_json(
            "OFFLINE_PROJECT",
            format!("project {} is offline; no fetch opened", job.source_key),
        );
    }
    let delay = shared.config.delay_for(&job.source_key, &job.source_key);
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let key = match cursor_key_for(job) {
        Ok(key) => key,
        Err(error) => return err_json("INVALID_INPUT", error),
    };
    if let Ok(mut keys) = shared.known_keys.lock() {
        keys.insert(key.clone());
    }
    let cursor = match shared.store.load_cursor(&key).await {
        Ok(cursor) => cursor,
        Err(error) => return err_json("BACKEND", error),
    };
    let earliest = job.events.first().map_or(0, RemoteEvent::sequence);
    let page = match FetchPage::new(
        job.revision.clone(),
        None,
        earliest,
        job.events.clone(),
        job.complete,
        shared.clock.now_unix(),
    ) {
        Ok(page) => page,
        Err(error) => return err_json("INVALID_INPUT", error),
    };
    // The fetch is counted only after its page persisted: a failed
    // page (invalid or backend) moves no counter and no cursor.
    match apply_fetched_page(
        &shared.store,
        &key,
        cursor.as_ref(),
        &page,
        shared.clock.now_unix(),
    )
    .await
    {
        Ok(applied) => {
            if let Ok(mut metrics) = shared.metrics.lock() {
                if applied.decision == "gap" {
                    metrics.record_gap();
                }
                metrics.record_fetch();
            }
            let mut response = json!({
                "ok": true, "op": "recover", "decision": applied.decision,
                "inserted": applied.inserted,
                "duplicates": applied.duplicates,
                "cursor_sequence": applied.cursor_sequence,
                "needs_rebuild": applied.needs_rebuild,
                "latency_ms": latency_ms(started),
            });
            if let Some(expected_next) = applied.expected_next {
                response["expected_next"] = json!(expected_next);
            }
            if let Some(earliest_available) = applied.earliest_available {
                response["earliest_available"] = json!(earliest_available);
            }
            if applied.decision == "gap" {
                response["prefix_persisted"] = json!(applied.prefix_persisted);
            }
            response
        }
        Err(AppliedPageError::InvalidPage(message)) => err_json("INVALID_INPUT", message),
        Err(AppliedPageError::Backend(message)) => err_json("BACKEND", message),
    }
}

/// Runs one periodic recovery cycle with bounded, gradual
/// admission (HDB-120): known cursors are visited in a sorted
/// order rotated by one admission window per cycle, and a new
/// per-key task is spawned only when a slot of the shared budget
/// (`recovery_concurrency`, default 8) frees. Spawned-but-waiting
/// tasks therefore never exceed the budget — the remaining keys
/// wait as plain work items in `pending`, observable through the
/// `recovery_pending` gauge — and a slow provider occupies at
/// most one slot, so it cannot monopolise the turns of the other
/// keys: every completion immediately admits the next key in
/// round-robin order. Every task outcome is classified instead
/// of discarded: a cancelled task (shutdown aborted it, or its
/// key was never admitted because shutdown stopped admission)
/// counts in `recovery_tasks_cancelled_total`, an internal
/// failure such as a panic counts in
/// `recovery_worker_failures_total`, and a cycle with either is
/// recorded as interrupted rather than completed, so it never
/// reads as clean success. Handled provider or store failures
/// keep their own counter inside `recover_key` and do not
/// interrupt the cycle. Skipped keys keep their persisted
/// cursor unmoved, so a later cycle retries the same position.
async fn run_recovery_cycle(shared: Arc<Shared>) {
    let mut keys: Vec<SyncCursorKey> = shared
        .known_keys
        .lock()
        .map_or_else(|_| Vec::new(), |keys| keys.iter().cloned().collect());
    keys.sort_by_cached_key(|key| {
        (
            key.account().to_string(),
            key.source_key(),
            key.ref_name().to_string(),
        )
    });
    let limit = shared.config.effective_recovery_concurrency();
    if !keys.is_empty() {
        let offset = shared.recovery_rotation.fetch_add(limit, Ordering::SeqCst) % keys.len();
        if offset > 0 {
            keys.rotate_left(offset);
        }
    }
    let mut pending: VecDeque<SyncCursorKey> = keys.into();
    let mut tasks = tokio::task::JoinSet::new();
    let mut shutdown_rx = shared.shutdown.subscribe();
    let mut cancelled: u64 = 0;
    let mut worker_failures: u64 = 0;
    let mut shutting_down = false;
    let publish_pending = |shared: &Shared, count: usize| {
        if let Ok(mut metrics) = shared.metrics.lock() {
            metrics.set_recovery_pending(count);
        }
    };
    publish_pending(&shared, pending.len());
    loop {
        while !shutting_down && tasks.len() < limit {
            if *shutdown_rx.borrow() {
                shutting_down = true;
                break;
            }
            let Some(key) = pending.pop_front() else {
                break;
            };
            publish_pending(&shared, pending.len());
            let task_shared = Arc::clone(&shared);
            tasks.spawn(async move {
                recover_key(&task_shared, &key).await;
            });
            if let Ok(mut metrics) = shared.metrics.lock() {
                metrics.observe_recovery_active(tasks.len());
            }
        }
        if tasks.is_empty() {
            if shutting_down || pending.is_empty() {
                break;
            }
            if *shutdown_rx.borrow() {
                shutting_down = true;
                continue;
            }
            break;
        }
        tokio::select! {
            joined = tasks.join_next() => {
                match joined {
                    Some(Ok(())) => {}
                    Some(Err(error)) if error.is_cancelled() => cancelled += 1,
                    Some(Err(_)) => worker_failures += 1,
                    None => {}
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_ok() && *shutdown_rx.borrow() {
                    shutting_down = true;
                    tasks.abort_all();
                }
            }
        }
    }
    if shutting_down {
        cancelled += u64::try_from(pending.len()).unwrap_or(u64::MAX);
    }
    publish_pending(&shared, 0);
    if let Ok(mut metrics) = shared.metrics.lock() {
        if cancelled > 0 {
            metrics.record_recovery_tasks_cancelled(cancelled);
        }
        if worker_failures > 0 {
            metrics.record_recovery_worker_failures(worker_failures);
        }
        if cancelled > 0 || worker_failures > 0 {
            metrics.record_recovery_cycle_interrupted();
        } else {
            metrics.record_recovery_cycle();
        }
    }
}

/// Periodic recovery loop: each tick runs one recovery cycle over
/// the durable cursors so a restart or a long idle period resumes
/// from the persisted positions instead of process memory.
pub(super) async fn run_recovery(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(
            shared
                .config
                .recovery_interval
                .max(Duration::from_millis(10)),
        )
        .await;
        run_recovery_cycle(Arc::clone(&shared)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        metrics_of, now_unix, shared_with, shared_with_concurrency, temp_state, DaemonConfig,
        PageProviderError, DEFAULT_RECOVERY_CONCURRENCY,
    };
    use super::*;
    use async_trait::async_trait;
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize};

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
}
