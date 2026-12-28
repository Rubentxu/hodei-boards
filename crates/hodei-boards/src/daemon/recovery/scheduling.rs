//! Per-key provider recovery and the periodic recovery cycle
//! (HDB-103, HDB-120, HDB-173): recovering one cursor through its
//! registered page provider under a bounded fetch, and admitting
//! the known keys gradually inside the shared concurrency budget
//! with classified task outcomes. Page application itself lives
//! in [`super::pages`]; counter recording lives in
//! [`super::metrics`]; this submodule coordinates neither and
//! duplicates no rule of theirs.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hodei_boards_core::{SyncCursor, SyncCursorKey};
use hodei_boards_store::daemon::DaemonMetrics;
use hodei_boards_store::{SqliteOperationStore, SyncStore};

use super::super::{PageProvider, Shared};
use super::cursor::RecoveryClock;
use super::metrics;
use super::pages::apply_fetched_page;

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
pub(crate) async fn recover_key_with(
    store: &SqliteOperationStore,
    metrics: &Mutex<DaemonMetrics>,
    clock: &dyn RecoveryClock,
    offline: bool,
    provider: Option<Arc<dyn PageProvider>>,
    fetch_bound: Duration,
    key: &SyncCursorKey,
) {
    if offline {
        metrics::record_offline_refusal(metrics);
        return;
    }
    let cursor = match store.load_cursor(key).await {
        Ok(cursor) => {
            metrics::record_cursor_read(metrics);
            cursor
        }
        Err(_) => {
            // A failed read is a failed recovery attempt only when a
            // provider recovery was actually going to run; without
            // one, nothing was attempted and nothing is counted.
            if provider.is_some() {
                metrics::record_recovery_failure(metrics);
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
            metrics::record_recovery_failure(metrics);
            return;
        }
    };
    match apply_fetched_page(store, key, cursor.as_ref(), &page, clock.now_unix()).await {
        Ok(applied) => {
            metrics::record_provider_applied(metrics, applied.decision, applied.inserted);
        }
        Err(_) => {
            metrics::record_recovery_failure(metrics);
        }
    }
}

/// Recovers one known cursor through its registered page provider
/// (HDB-103), adapting the shared daemon state to
/// [`recover_key_with`]: the offline verdict comes from the
/// configuration and the provider from the registry, so the
/// periodic cycle and this adapter share exactly one recovery
/// implementation.
pub(crate) async fn recover_key(shared: &Arc<Shared>, key: &SyncCursorKey) {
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
pub(crate) async fn run_recovery_cycle(shared: Arc<Shared>) {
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
    metrics::publish_recovery_pending(&shared.metrics, pending.len());
    loop {
        while !shutting_down && tasks.len() < limit {
            if *shutdown_rx.borrow() {
                shutting_down = true;
                break;
            }
            let Some(key) = pending.pop_front() else {
                break;
            };
            metrics::publish_recovery_pending(&shared.metrics, pending.len());
            let task_shared = Arc::clone(&shared);
            tasks.spawn(async move {
                recover_key(&task_shared, &key).await;
            });
            metrics::observe_recovery_active(&shared.metrics, tasks.len());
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
    metrics::publish_recovery_pending(&shared.metrics, 0);
    metrics::record_cycle_outcome(&shared.metrics, cancelled, worker_failures);
}

/// Periodic recovery loop: each tick runs one recovery cycle over
/// the durable cursors so a restart or a long idle period resumes
/// from the persisted positions instead of process memory.
pub(crate) async fn run_recovery(shared: Arc<Shared>) {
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
