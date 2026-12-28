//! Markdown tree observation (HDB-104, HDB-105; isolated in
//! HDB-121): bounded blocking snapshots, the merge planner
//! that either announces a complete bounded per-path sample or
//! one whole-project invalidation, and the adaptive idle
//! cadence with periodic reconciliation. Observation owns no
//! socket or recovery policy: it enqueues notices into the
//! per-directory project worker provided by the transport.
//! Split in HDB-185 by reason to change into private
//! submodules: `signature` (bounded tree snapshots and their
//! blocking execution), `diff` (the merge planner and its
//! caps) and `notification` (notice details and delivery to
//! the project worker). This facade keeps the coordination:
//! the per-directory state, the adaptive cadence and the poll
//! that orders snapshot, plan and delivery, so surface,
//! order, errors and effects are unchanged, and no submodule
//! depends on the facade or on a sibling that depends back
//! on it.

mod diff;
mod notification;
mod signature;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::transport::WorkerRequest;
use super::Shared;

pub(super) use diff::{plan_watch_diff, WatchInvalidationReason, WatchPlan};
#[cfg(test)]
#[allow(unused_imports)]
pub(super) use diff::{MAX_WATCH_CONTENT_SAMPLE, MAX_WATCH_NOTICES, WATCH_INVALIDATE_PREFIX};
pub(super) use notification::{enqueue_watch_details, enqueue_watch_invalidation, watch_detail};
#[cfg(test)]
pub(super) use signature::tree_signature;
pub(super) use signature::{tree_signature_blocking, TreeEntry};

/// Base watch poll interval: the cadence right after activity
/// (HDB-105). An unchanged directory doubles its interval per
/// idle cycle up to `WATCH_MAX_INTERVAL`; the first edit after a
/// long idle spell is therefore detected within one max interval
/// plus the walk itself, and sustained editing runs at this base
/// cadence.
const WATCH_BASE_INTERVAL: Duration = Duration::from_millis(250);
/// Cap of the adaptive idle interval (HDB-105): eight times the
/// base interval. Periodic reconciliation never stops — it only
/// slows — so detection survives any lost event by construction:
/// there is no event channel to lose.
const WATCH_MAX_INTERVAL: Duration = Duration::from_millis(2000);

/// Next idle interval after one poll (HDB-105). Any cycle that
/// was not cleanly idle — changes announced, an invalidation
/// sent, a frozen snapshot awaiting retry, or the first poll of
/// a read-error episode — resets to the base interval. Only
/// cleanly unchanged cycles (including silent repeats inside a
/// read-error episode) back off, doubling up to the cap.
fn next_idle_interval(current: Duration, changed: bool) -> Duration {
    if changed {
        WATCH_BASE_INTERVAL
    } else {
        current.saturating_mul(2).min(WATCH_MAX_INTERVAL)
    }
}

/// Per-directory watch state: the last snapshot whose changes
/// were fully announced (or compensated by an invalidation),
/// whether an unreadable-directory episode was already
/// announced, and the adaptive idle cadence (`idle_interval`
/// plus the instant the directory is next due, HDB-105).
struct WatchDirState {
    signature: Vec<TreeEntry>,
    read_failed: bool,
    idle_interval: Duration,
    next_due: Instant,
}

impl WatchDirState {
    fn new(signature: Vec<TreeEntry>) -> Self {
        Self {
            signature,
            read_failed: false,
            idle_interval: WATCH_BASE_INTERVAL,
            next_due: Instant::now(),
        }
    }

    /// Records the outcome of one poll in the adaptive cadence:
    /// cleanly idle cycles back off, everything else resets to
    /// the base interval and reschedules from now (HDB-105).
    fn record_outcome(&mut self, changed: bool) {
        self.idle_interval = next_idle_interval(self.idle_interval, changed);
        self.next_due = Instant::now() + self.idle_interval;
    }
}

/// Runs one watch poll for one directory (HDB-104). The snapshot
/// advances only when the cycle was fully announced: a complete
/// bounded sample, or a single whole-project invalidation
/// compensating an over-cap burst. A failed enqueue freezes the
/// snapshot, so the next poll re-derives and re-announces the
/// same changes without waiting for another edit. An unreadable
/// directory also freezes the snapshot, announces one read-error
/// invalidation per episode, and never announces deletions for
/// paths the failure merely hid. The snapshot itself is taken
/// off the async workers (`tree_signature_blocking`, HDB-105),
/// and every outcome is recorded in the adaptive idle cadence:
/// cleanly unchanged cycles back off, anything else (including
/// a frozen retry) resets to the base interval.
async fn poll_watch_dir(
    shared: &Shared,
    state: &mut WatchDirState,
    directory: &Path,
    sender: &tokio::sync::mpsc::Sender<WorkerRequest>,
) {
    let current = match tree_signature_blocking(directory).await {
        Ok(current) => current,
        Err(_) => {
            // The first poll of a read-error episode announces (or
            // tries to announce) and keeps the base cadence; silent
            // repeats inside the episode back off like idle cycles.
            let changed = !state.read_failed;
            if !state.read_failed
                && enqueue_watch_invalidation(
                    shared,
                    sender,
                    WatchInvalidationReason::ReadError,
                    directory,
                )
                .await
            {
                state.read_failed = true;
            }
            state.record_outcome(changed);
            return;
        }
    };
    state.read_failed = false;
    let mut changed = false;
    match plan_watch_diff(&state.signature, &current) {
        WatchPlan::Unchanged => {}
        WatchPlan::Notices(paths) => {
            changed = true;
            let details: Vec<String> = paths.iter().map(|path| watch_detail(path)).collect();
            if enqueue_watch_details(shared, sender, &details).await {
                state.signature = current;
            } else if enqueue_watch_invalidation(
                shared,
                sender,
                WatchInvalidationReason::ChangeOverflow,
                directory,
            )
            .await
            {
                // A send lost mid-sample is compensated by a full
                // invalidation: the consumer action is the same
                // rebuild either way.
                state.signature = current;
            }
            // Both sends lost: keep the previous snapshot; the
            // next poll retries the same diff on its own.
        }
        WatchPlan::Invalidate(reason) => {
            changed = true;
            if enqueue_watch_invalidation(shared, sender, reason, directory).await {
                state.signature = current;
            }
            // Lost invalidation: freeze and retry next poll.
        }
    }
    state.record_outcome(changed);
}

/// Polls the configured Markdown directories and enqueues one
/// noticed change per changed path into that directory's project
/// worker, where bursts coalesce like client notices. A cycle
/// whose burst exceeds the bounded sample instead enqueues a
/// single whole-project invalidation; see `poll_watch_dir`.
///
/// The loop wakes on the base tick but only polls directories
/// whose adaptive cadence is due (HDB-105): an idle directory
/// is walked at its backed-off interval, never skipped for
/// good. Snapshots themselves run on the blocking pool via
/// `poll_watch_dir`, so no walk occupies a Tokio worker.
pub(super) async fn run_watch(shared: Arc<Shared>) {
    if shared.config.watch_dirs.is_empty() {
        return;
    }
    let watch_dirs = shared.config.watch_dirs.clone();
    let mut states: HashMap<PathBuf, WatchDirState> = HashMap::new();
    for dir in &watch_dirs {
        let signature = tree_signature_blocking(dir).await.unwrap_or_default();
        states.insert(dir.clone(), WatchDirState::new(signature));
    }
    loop {
        tokio::time::sleep(WATCH_BASE_INTERVAL).await;
        let now = Instant::now();
        for dir in &watch_dirs {
            let Some(state) = states.get_mut(dir) else {
                continue;
            };
            if now < state.next_due {
                continue;
            }
            let project = dir.display().to_string();
            let sender = shared.worker_for(&project).await;
            poll_watch_dir(&shared, state, dir, &sender).await;
        }
    }
}
