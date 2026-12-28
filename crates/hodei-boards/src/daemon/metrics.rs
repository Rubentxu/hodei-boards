//! Daemon metrics presentation (HDB-182): process RSS
//! reporting and the `Shared` impl that records requests and
//! renders the status payload every ping/status answer carries.
//! Extracted verbatim from `daemon/mod.rs`; the counters
//! themselves live in the store's `DaemonMetrics`.

use std::sync::atomic::Ordering;

use hodei_boards_store::daemon::DaemonMetrics;
use serde_json::{json, Value};

use super::lifecycle::Shared;

/// Resident set size of this process in KiB, when the OS reports it.
#[must_use]
pub fn rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let value = rest.trim().strip_suffix("kB")?.trim();
            return value.parse::<u64>().ok();
        }
    }
    None
}

impl Shared {
    pub(crate) fn record_request(&self) {
        if let Ok(mut metrics) = self.metrics.lock() {
            metrics.record_request();
        }
    }

    pub(crate) fn status_json(&self, op: &str) -> Value {
        let metrics = self
            .metrics
            .lock()
            .map_or_else(|_| DaemonMetrics::default(), |locked| locked.clone());
        let known_cursors = self.known_keys.lock().map_or(0, |keys| keys.len());
        json!({
            "ok": true,
            "op": op,
            "pid": std::process::id(),
            "uptime_secs": self.started.elapsed().as_secs(),
            "socket": self.config.socket_path.display().to_string(),
            "state_db": self.config.state_db_path.display().to_string(),
            "rss_kb": rss_kb(),
            "pending_notifies": self.pending_notifies.load(Ordering::SeqCst),
            "known_cursors": known_cursors,
            "watch_dirs": self.config.watch_dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>(),
            "offline_projects": self.config.offline_projects.iter().collect::<Vec<_>>(),
            "metrics": {
                "requests_total": metrics.requests_total(),
                "notifies_total": metrics.notifies_total(),
                "batches_total": metrics.batches_total(),
                "coalesced_events": metrics.coalesced_events(),
                "fetches_total": metrics.fetches_total(),
                "offline_refusals": metrics.offline_refusals(),
                "gap_refusals": metrics.gap_refusals(),
                "recovery_cycles": metrics.recovery_cycles(),
                "recovery_cycles_interrupted_total": metrics.recovery_cycles_interrupted_total(),
                "recovery_tasks_cancelled_total": metrics.recovery_tasks_cancelled_total(),
                "recovery_worker_failures_total": metrics.recovery_worker_failures_total(),
                "recovery_active_max": metrics.recovery_active_max(),
                "recovery_pending": metrics.recovery_pending(),
                "cursor_reads_total": metrics.cursor_reads_total(),
                "recoveries_total": metrics.recoveries_total(),
                "recovery_failures_total": metrics.recovery_failures_total(),
                "watch_invalidations_total": metrics.watch_invalidations_total(),
                "last_batch_latency_ms": metrics.last_batch_latency_ms(),
                "max_batch_latency_ms": metrics.max_batch_latency_ms(),
            },
        })
    }
}
