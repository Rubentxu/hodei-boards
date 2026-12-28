//! Watch notification (HDB-185): notice details and their
//! delivery into the per-directory project worker.
//! Extracted verbatim from `observation`; the planner that
//! decides what to announce lives in [`super::diff`] and
//! the facade poll coordinates both sides.

use std::path::Path;
use std::sync::atomic::Ordering;

use hodei_boards_store::daemon::MAX_DETAIL_LEN;

use super::super::transport::WorkerRequest;
use super::super::Shared;
use super::diff::{WatchInvalidationReason, WATCH_INVALIDATE_PREFIX};

/// Notice detail for one changed path, within the daemon detail
/// contract (bounded length, no control characters).
pub(crate) fn watch_detail(path: &str) -> String {
    path.chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_DETAIL_LEN)
        .collect()
}

/// Notice detail of a whole-project invalidation for `directory`:
/// `watch-invalidate:<reason>:<directory>`, sanitized and bounded
/// like every other detail. Consumers key the rebuild decision on
/// the `WATCH_INVALIDATE_PREFIX` prefix and the reason token.
fn watch_invalidation_detail(reason: WatchInvalidationReason, directory: &Path) -> String {
    watch_detail(&format!(
        "{}{}:{}",
        WATCH_INVALIDATE_PREFIX,
        reason.token(),
        directory.display()
    ))
}

/// Enqueues watch notice details for one directory's project
/// worker, counting each successfully handed-off notice. Returns
/// false when any send failed (the worker stopped): the caller
/// must then compensate with an invalidation or keep the previous
/// snapshot so the next poll retries — never advance silently
/// past changes nobody received (HDB-104).
pub(crate) async fn enqueue_watch_details(
    shared: &Shared,
    sender: &tokio::sync::mpsc::Sender<WorkerRequest>,
    details: &[String],
) -> bool {
    let mut all_sent = true;
    for detail in details {
        let (reply_tx, _reply_rx) = tokio::sync::oneshot::channel();
        match sender
            .send(WorkerRequest::Notify {
                detail: detail.clone(),
                reply: reply_tx,
            })
            .await
        {
            Ok(()) => {
                if let Ok(mut metrics) = shared.metrics.lock() {
                    metrics.record_notify();
                }
                shared.pending_notifies.fetch_add(1, Ordering::SeqCst);
            }
            Err(_) => all_sent = false,
        }
    }
    all_sent
}

/// Enqueues the single whole-project invalidation notice for one
/// directory, counting it (notice plus invalidation) only when
/// the worker accepted it, so the metric never claims a lost
/// recovery signal.
pub(crate) async fn enqueue_watch_invalidation(
    shared: &Shared,
    sender: &tokio::sync::mpsc::Sender<WorkerRequest>,
    reason: WatchInvalidationReason,
    directory: &Path,
) -> bool {
    let detail = watch_invalidation_detail(reason, directory);
    let (reply_tx, _reply_rx) = tokio::sync::oneshot::channel();
    if sender
        .send(WorkerRequest::Notify {
            detail,
            reply: reply_tx,
        })
        .await
        .is_err()
    {
        return false;
    }
    if let Ok(mut metrics) = shared.metrics.lock() {
        metrics.record_notify();
        metrics.record_watch_invalidation();
    }
    shared.pending_notifies.fetch_add(1, Ordering::SeqCst);
    true
}
