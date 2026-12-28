//! Counter recording for cursor recovery (HDB-173): every
//! `DaemonMetrics` update of the recovery paths lives here, under
//! exactly one lock and in the original order, so the page and
//! scheduling submodules share one recording rule instead of
//! duplicating it. Recording never panics on a poisoned lock: the
//! original `if let Ok(...)` behaviour is preserved verbatim.

use std::sync::Mutex;

use hodei_boards_store::daemon::DaemonMetrics;

/// Records an offline refusal: no fetch was opened for the key.
pub(crate) fn record_offline_refusal(metrics: &Mutex<DaemonMetrics>) {
    if let Ok(mut metrics) = metrics.lock() {
        metrics.record_offline_refusal();
    }
}

/// Records one cursor read. A read alone never counts as a recovery.
pub(crate) fn record_cursor_read(metrics: &Mutex<DaemonMetrics>) {
    if let Ok(mut metrics) = metrics.lock() {
        metrics.record_cursor_read();
    }
}

/// Records one failed recovery attempt; the cursor stays unmoved.
pub(crate) fn record_recovery_failure(metrics: &Mutex<DaemonMetrics>) {
    if let Ok(mut metrics) = metrics.lock() {
        metrics.record_recovery_failure();
    }
}

/// Records one applied provider page: a gap decision first, then
/// the fetch, then a recovery only when the page inserted at
/// least one new event.
pub(crate) fn record_provider_applied(
    metrics: &Mutex<DaemonMetrics>,
    decision: &str,
    inserted: usize,
) {
    if let Ok(mut metrics) = metrics.lock() {
        if decision == "gap" {
            metrics.record_gap();
        }
        metrics.record_fetch();
        if inserted > 0 {
            metrics.record_recovery_success();
        }
    }
}

/// Records one applied socket page: a gap decision first, then
/// the fetch. Socket pushes never count as provider recoveries.
pub(crate) fn record_socket_applied(metrics: &Mutex<DaemonMetrics>, decision: &str) {
    if let Ok(mut metrics) = metrics.lock() {
        if decision == "gap" {
            metrics.record_gap();
        }
        metrics.record_fetch();
    }
}

/// Publishes how many known keys still wait for an admission slot.
pub(crate) fn publish_recovery_pending(metrics: &Mutex<DaemonMetrics>, count: usize) {
    if let Ok(mut metrics) = metrics.lock() {
        metrics.set_recovery_pending(count);
    }
}

/// Observes the admitted-task high-water mark of this cycle.
pub(crate) fn observe_recovery_active(metrics: &Mutex<DaemonMetrics>, active: usize) {
    if let Ok(mut metrics) = metrics.lock() {
        metrics.observe_recovery_active(active);
    }
}

/// Records the classified outcome of one recovery cycle: skipped
/// or failed tasks interrupt it, so it never reads as clean
/// success; handled per-key failures keep their own counters.
pub(crate) fn record_cycle_outcome(
    metrics: &Mutex<DaemonMetrics>,
    cancelled: u64,
    worker_failures: u64,
) {
    if let Ok(mut metrics) = metrics.lock() {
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
