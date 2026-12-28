//! Optional background sync daemon core (HDB-84 / DIST-DAE1).
//!
//! A per-user daemon process may group bursts of notices, observe
//! Markdown files, receive remote pages and recover missed events by
//! cursor. It is an accelerator composed over the existing durable
//! primitives, never an authority: the operation journal
//! ([`crate::journal`]) and the sync staging ([`crate::sync`]) remain
//! the sources of truth, the direct CLI works identically with the
//! daemon stopped, and no mandatory path goes through this module.
//!
//! The socket lives in a private per-user runtime directory
//! (`<runtime>/hodei-boards/daemon.sock`, directory `0700`, socket
//! `0600`) and starts on demand; installing a user service is a
//! separate explicit action handled by the application layer and is
//! never a side effect of starting the daemon. Each project is
//! processed in isolation so a slow project cannot block the others,
//! and offline projects never open a fetch through the daemon.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hodei_boards_core::{
    decide_fetch, FetchDecision, FetchPage, RemoteEvent, SyncCursor, SyncCursorKey,
};

/// Name of the private per-user daemon directory inside the runtime dir.
pub const DAEMON_DIR_NAME: &str = "hodei-boards";
/// Name of the daemon socket file inside [`DAEMON_DIR_NAME`].
pub const DAEMON_SOCKET_NAME: &str = "daemon.sock";
/// Default quiet window before a burst is flushed as one batch.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(50);
/// Maximum notices coalesced into one batch before an early flush.
pub const MAX_BATCH_EVENTS: usize = 1024;
/// Maximum accepted length of one notice detail.
pub const MAX_DETAIL_LEN: usize = 512;
/// Maximum accepted length of one project key.
pub const MAX_PROJECT_KEY_LEN: usize = 1024;

/// Typed failures of the daemon core. Errors are returned to the
/// caller; nothing in this module panics on daemon stop or cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonError {
    /// Input does not satisfy the daemon contract.
    InvalidInput(&'static str),
    /// The project is offline: no fetch may be opened for it.
    OfflineProject(String),
    /// The remote page jumped past the persisted cursor; only the
    /// contiguous prefix may persist and a rebuild is required.
    Gap {
        /// First sequence that would continue the cursor.
        expected_next: u64,
        /// First sequence the remote still holds.
        earliest_available: u64,
    },
    /// The runtime directory or filesystem failed.
    Io(String),
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(field) => write!(f, "invalid {field}"),
            Self::OfflineProject(project) => {
                write!(f, "project {project} is offline; no fetch opened")
            }
            Self::Gap {
                expected_next,
                earliest_available,
            } => write!(
                f,
                "sync gap: expected next {expected_next}, earliest available {earliest_available}"
            ),
            Self::Io(message) => write!(f, "daemon io failed: {message}"),
        }
    }
}

impl std::error::Error for DaemonError {}

fn io(message: impl fmt::Display) -> DaemonError {
    DaemonError::Io(message.to_string())
}

/// Socket path for a runtime directory, without creating anything.
#[must_use]
pub fn daemon_socket_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(DAEMON_DIR_NAME).join(DAEMON_SOCKET_NAME)
}

/// Creates (or tightens) the private daemon directory
/// `<runtime>/hodei-boards` with owner-only permissions and returns
/// its path. On Unix the directory mode is forced to `0700` even when
/// it already existed with looser permissions.
pub fn ensure_private_runtime_dir(runtime_dir: &Path) -> Result<PathBuf, DaemonError> {
    if runtime_dir.as_os_str().is_empty() {
        return Err(DaemonError::InvalidInput("runtimeDir"));
    }
    let dir = runtime_dir.join(DAEMON_DIR_NAME);
    std::fs::create_dir_all(&dir).map_err(io)?;
    set_private_dir(&dir)?;
    Ok(dir)
}

#[cfg(unix)]
fn set_private_dir(dir: &Path) -> Result<(), DaemonError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(io)
}

#[cfg(not(unix))]
fn set_private_dir(_dir: &Path) -> Result<(), DaemonError> {
    Ok(())
}

/// Resolves the per-user runtime directory: the explicit override
/// when given, else `XDG_RUNTIME_DIR`, else a per-user fallback under
/// the system temporary directory.
pub fn resolve_runtime_dir(explicit: Option<&Path>) -> Result<PathBuf, DaemonError> {
    if let Some(path) = explicit {
        if path.as_os_str().is_empty() {
            return Err(DaemonError::InvalidInput("runtimeDir"));
        }
        return Ok(path.to_path_buf());
    }
    if let Ok(value) = std::env::var("XDG_RUNTIME_DIR") {
        if !value.trim().is_empty() {
            return Ok(PathBuf::from(value));
        }
    }
    Ok(std::env::temp_dir().join(format!("hodei-boards-{}", uid_tag())))
}

#[cfg(unix)]
fn uid_tag() -> String {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(std::env::temp_dir()).map_or_else(
        |_| "user".to_string(),
        |metadata| metadata.uid().to_string(),
    )
}

#[cfg(not(unix))]
fn uid_tag() -> String {
    "user".to_string()
}

/// One coalesced burst ready for processing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedBatch {
    /// Project key the notices belong to.
    pub project: String,
    /// Notice details in arrival order (bounded by the batch cap).
    pub details: Vec<String>,
    /// Instant the first notice of the burst arrived.
    pub first_at: Instant,
    /// Instant the last notice of the burst arrived.
    pub last_at: Instant,
}

impl CoalescedBatch {
    /// Number of notices grouped into this batch.
    #[must_use]
    pub fn count(&self) -> usize {
        self.details.len()
    }
}

#[derive(Debug)]
struct PendingBatch {
    details: Vec<String>,
    first_at: Instant,
    last_at: Instant,
}

/// Groups bursts of notices per project. A batch becomes ready when
/// no notice for its project arrived during the debounce window, or
/// sooner when it reaches the batch cap. Time is injected by the
/// caller, which keeps grouping deterministic under test.
#[derive(Debug)]
pub struct BurstCoalescer {
    debounce: Duration,
    max_batch: usize,
    pending: BTreeMap<String, PendingBatch>,
}

impl Default for BurstCoalescer {
    fn default() -> Self {
        Self::new(DEFAULT_DEBOUNCE)
    }
}

impl BurstCoalescer {
    /// Creates an empty coalescer with the given quiet window.
    #[must_use]
    pub fn new(debounce: Duration) -> Self {
        Self {
            debounce,
            max_batch: MAX_BATCH_EVENTS,
            pending: BTreeMap::new(),
        }
    }

    /// Replaces the early-flush batch cap (must be at least 1).
    #[must_use]
    pub fn with_max_batch(mut self, max_batch: usize) -> Self {
        self.max_batch = max_batch.max(1);
        self
    }

    /// Records one notice for `project` at instant `now`.
    pub fn push(&mut self, project: &str, detail: &str, now: Instant) -> Result<(), DaemonError> {
        if project.is_empty()
            || project.len() > MAX_PROJECT_KEY_LEN
            || project.chars().any(char::is_control)
        {
            return Err(DaemonError::InvalidInput("project"));
        }
        if detail.len() > MAX_DETAIL_LEN || detail.chars().any(char::is_control) {
            return Err(DaemonError::InvalidInput("detail"));
        }
        let batch = self
            .pending
            .entry(project.to_string())
            .or_insert(PendingBatch {
                details: Vec::new(),
                first_at: now,
                last_at: now,
            });
        batch.details.push(detail.to_string());
        batch.last_at = now;
        Ok(())
    }

    /// Notices currently pending for `project` (0 when none).
    #[must_use]
    pub fn pending_count(&self, project: &str) -> usize {
        self.pending
            .get(project)
            .map_or(0, |batch| batch.details.len())
    }

    /// Total notices pending across all projects.
    #[must_use]
    pub fn total_pending(&self) -> usize {
        self.pending.values().map(|batch| batch.details.len()).sum()
    }

    /// Removes and returns every batch that is ready at `now`: quiet
    /// for at least the debounce window, or at the batch cap.
    pub fn drain_ready(&mut self, now: Instant) -> Vec<CoalescedBatch> {
        let ready: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, batch)| {
                batch.details.len() >= self.max_batch
                    || quiet_for(batch.last_at, now) >= self.debounce
            })
            .map(|(project, _)| project.clone())
            .collect();
        self.take(&ready)
    }

    /// Removes and returns every pending batch (shutdown flush).
    pub fn drain_all(&mut self) -> Vec<CoalescedBatch> {
        let projects: Vec<String> = self.pending.keys().cloned().collect();
        self.take(&projects)
    }

    fn take(&mut self, projects: &[String]) -> Vec<CoalescedBatch> {
        let mut out = Vec::with_capacity(projects.len());
        for project in projects {
            if let Some(batch) = self.pending.remove(project) {
                out.push(CoalescedBatch {
                    project: project.clone(),
                    details: batch.details,
                    first_at: batch.first_at,
                    last_at: batch.last_at,
                });
            }
        }
        out.sort_by_key(|batch| batch.first_at);
        out
    }
}

fn quiet_for(last_at: Instant, now: Instant) -> Duration {
    if now >= last_at {
        now.duration_since(last_at)
    } else {
        Duration::ZERO
    }
}

/// What a reconnecting daemon must do with one fetched page against
/// the persisted cursor. Mirrors the pure `decide_fetch` rule so the
/// daemon and a direct fetch advance agree exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    /// Contiguous fresh events ready to persist.
    Apply {
        /// Fresh events strictly after the cursor.
        events: Vec<RemoteEvent>,
        /// Page events skipped as already persisted.
        duplicates_skipped: usize,
    },
    /// Nothing fresh: every page event is at or below the cursor.
    UpToDate {
        /// Cursor sequence the page was compared against.
        cursor_sequence: u64,
        /// Page events skipped as already persisted.
        duplicates_skipped: usize,
    },
    /// The retained window jumped past the cursor. Only `prefix`
    /// is contiguous; the caller persists it with the rebuild flag
    /// set and an authorized rebuild must follow.
    Gap {
        /// First sequence that would continue the cursor.
        expected_next: u64,
        /// First sequence the remote still holds.
        earliest_available: u64,
        /// Contiguous fresh prefix (possibly empty).
        prefix: Vec<RemoteEvent>,
        /// Page events skipped as already persisted.
        duplicates_skipped: usize,
    },
}

/// Plans recovery of one fetched `page` against the persisted
/// `cursor` (`None` before the first fetch). Pure: the caller owns
/// downloading the page and persisting the planned events, and the
/// persisted cursor in the store stays the resume authority across
/// daemon restarts.
pub fn plan_recovery(
    cursor: Option<&SyncCursor>,
    page: &FetchPage,
) -> Result<RecoveryAction, DaemonError> {
    match decide_fetch(cursor, page).map_err(|_| DaemonError::InvalidInput("fetchPage"))? {
        FetchDecision::Apply {
            events,
            duplicates_skipped,
        } => Ok(RecoveryAction::Apply {
            events,
            duplicates_skipped,
        }),
        FetchDecision::UpToDate {
            cursor_sequence,
            duplicates_skipped,
        } => Ok(RecoveryAction::UpToDate {
            cursor_sequence,
            duplicates_skipped,
        }),
        FetchDecision::Gap {
            expected_next,
            earliest_available,
            prefix,
            duplicates_skipped,
        } => Ok(RecoveryAction::Gap {
            expected_next,
            earliest_available,
            prefix,
            duplicates_skipped,
        }),
    }
}

/// Events strictly after `after_sequence`, in order: the missed
/// events a reconnecting client recovers from the staged replica.
#[must_use]
pub fn missed_after(events: &[RemoteEvent], after_sequence: u64) -> Vec<RemoteEvent> {
    events
        .iter()
        .filter(|event| event.sequence() > after_sequence)
        .cloned()
        .collect()
}

/// Failure of one remote page fetch through a [`PageProvider`].
/// A failed fetch persists nothing: the caller leaves the cursor
/// unmoved and counts no recovery, so a later cycle can retry the
/// same position without duplicating staged events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageProviderError {
    /// The remote could not be read (unavailable, refused or timed
    /// out); the message describes the failure without secrets.
    Unavailable(String),
}

impl fmt::Display for PageProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(message) => write!(f, "remote page unavailable: {message}"),
        }
    }
}

impl std::error::Error for PageProviderError {}

/// Per-source remote page provider used by periodic recovery
/// (HDB-103): given a sync cursor key and the persisted cursor
/// sequence, it returns the remote page of changes after that
/// position. The provider only reads the remote; persisting goes
/// through [`plan_recovery`] and the sync store, so the durable
/// cursor stays the resume authority and a provider failure can
/// never advance it.
#[async_trait]
pub trait PageProvider: Send + Sync {
    /// Fetches the remote page strictly after `after_sequence` for
    /// `key` (0 before the first fetch). Implementations may repeat
    /// events at or below the cursor; the recovery planner skips
    /// them as duplicates. The page must state a truthful
    /// `earliest_available` so a retained-window jump is planned
    /// as a gap instead of silently applying past the cursor.
    async fn fetch_after(
        &self,
        key: &SyncCursorKey,
        after_sequence: u64,
    ) -> Result<FetchPage, PageProviderError>;
}

/// Counters and last-batch latency of one daemon process. Memory is
/// deliberately not kept here: the process owner reads its own RSS
/// (see the application layer status) so this core stays portable.
///
/// Cursor reads and effective recoveries are counted separately
/// (HDB-103): loading a persisted cursor never counts as a recovery.
/// Only a provider page fetched after the cursor and applied with
/// at least one newly inserted event increments `recoveries_total`;
/// confirming an up-to-date page (no insertions) is not a recovery,
/// however many idle cycles repeat it. A failed page increments
/// `recovery_failures_total` and leaves the cursor unmoved.
///
/// Watch invalidations are counted separately too (HDB-104): when
/// the bounded watch sample cannot cover a change burst, or a
/// watched directory cannot be read, the watcher emits one
/// whole-project invalidation instead of a partial notice list.
/// Each successfully enqueued invalidation increments
/// `watch_invalidations_total`; ordinary per-path notices never do.
///
/// Recovery admission is bounded too (HDB-120): the scheduler only
/// admits as many per-key tasks as its shared concurrency budget
/// allows, so `recovery_active_max` never exceeds that budget and
/// `recovery_pending` reports how many known keys still wait for
/// admission during a cycle. A task aborted by shutdown counts in
/// `recovery_tasks_cancelled_total` (together with keys never
/// admitted because shutdown stopped admission), and a task that
/// ends in an internal failure (a panic, as opposed to a handled
/// provider or store failure, which still counts in
/// `recovery_failures_total`) counts in
/// `recovery_worker_failures_total`. A cycle with any cancelled or
/// internally failed task is not a completed cycle: it increments
/// `recovery_cycles_interrupted_total` instead of
/// `recovery_cycles`, so a failed cycle never reads as clean
/// success. Keys skipped by a cancelled or failed task keep their
/// persisted cursor unmoved and are retried by a later cycle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonMetrics {
    requests_total: u64,
    notifies_total: u64,
    batches_total: u64,
    coalesced_events: u64,
    fetches_total: u64,
    offline_refusals: u64,
    gap_refusals: u64,
    recovery_cycles: u64,
    recovery_cycles_interrupted_total: u64,
    recovery_tasks_cancelled_total: u64,
    recovery_worker_failures_total: u64,
    recovery_active_max: u64,
    recovery_pending: u64,
    cursor_reads_total: u64,
    recoveries_total: u64,
    recovery_failures_total: u64,
    watch_invalidations_total: u64,
    last_batch_latency_ms: u64,
    max_batch_latency_ms: u64,
}

impl DaemonMetrics {
    /// Requests served since start.
    #[must_use]
    pub fn requests_total(&self) -> u64 {
        self.requests_total
    }

    /// Notices received since start.
    #[must_use]
    pub fn notifies_total(&self) -> u64 {
        self.notifies_total
    }

    /// Batches flushed since start.
    #[must_use]
    pub fn batches_total(&self) -> u64 {
        self.batches_total
    }

    /// Notices grouped beyond the first in their batch.
    #[must_use]
    pub fn coalesced_events(&self) -> u64 {
        self.coalesced_events
    }

    /// Remote fetches opened (persisted pages) since start. Offline
    /// refusals never increment this counter.
    #[must_use]
    pub fn fetches_total(&self) -> u64 {
        self.fetches_total
    }

    /// Recover requests refused because the project is offline.
    #[must_use]
    pub fn offline_refusals(&self) -> u64 {
        self.offline_refusals
    }

    /// Pages that reported a sequence gap since start.
    #[must_use]
    pub fn gap_refusals(&self) -> u64 {
        self.gap_refusals
    }

    /// Periodic recovery scheduler cycles completed since start.
    /// One cycle scans every known cursor; it is not by itself an
    /// effective recovery (see `recoveries_total`). Cycles whose
    /// tasks were cancelled or failed internally are excluded and
    /// counted in `recovery_cycles_interrupted_total` instead.
    #[must_use]
    pub fn recovery_cycles(&self) -> u64 {
        self.recovery_cycles
    }

    /// Recovery cycles interrupted by task cancellation or an
    /// internal worker failure since start (HDB-120). These cycles
    /// are not counted in `recovery_cycles`.
    #[must_use]
    pub fn recovery_cycles_interrupted_total(&self) -> u64 {
        self.recovery_cycles_interrupted_total
    }

    /// Per-key recovery tasks cancelled since start (HDB-120):
    /// admitted tasks aborted on shutdown, plus known keys that
    /// were never admitted because shutdown stopped the cycle.
    /// Their cursors stay unmoved for a later cycle to retry.
    #[must_use]
    pub fn recovery_tasks_cancelled_total(&self) -> u64 {
        self.recovery_tasks_cancelled_total
    }

    /// Per-key recovery tasks that ended in an internal failure
    /// since start (HDB-120), such as a panic inside the worker.
    /// Handled provider or store failures are counted separately
    /// in `recovery_failures_total` and never land here.
    #[must_use]
    pub fn recovery_worker_failures_total(&self) -> u64 {
        self.recovery_worker_failures_total
    }

    /// Highest number of recovery tasks admitted at once since
    /// start (HDB-120). The scheduler budget bounds this value;
    /// spawned-but-waiting recovery tasks never exceed it either,
    /// because admission is gradual.
    #[must_use]
    pub fn recovery_active_max(&self) -> u64 {
        self.recovery_active_max
    }

    /// Known keys waiting for admission right now (HDB-120): the
    /// not-yet-admitted backlog of a running cycle. It is zero
    /// outside a cycle and drains to zero as admission proceeds.
    #[must_use]
    pub fn recovery_pending(&self) -> u64 {
        self.recovery_pending
    }

    /// Persisted cursors loaded by periodic recovery since start.
    /// A cursor read only re-anchors on the durable resume position;
    /// it never fetches, persists or recovers by itself.
    #[must_use]
    pub fn cursor_reads_total(&self) -> u64 {
        self.cursor_reads_total
    }

    /// Effective periodic recoveries since start: a provider page
    /// fetched after the cursor and applied with at least one newly
    /// inserted event. Idle cycles that only confirm the remote is
    /// already staged insert nothing and never increment this
    /// counter, nor do failed pages or cursor reads.
    #[must_use]
    pub fn recoveries_total(&self) -> u64 {
        self.recoveries_total
    }

    /// Periodic recovery attempts that failed since start (provider
    /// error or timeout, invalid page or persist failure). The cursor
    /// is left unmoved, so a later cycle retries the same position.
    #[must_use]
    pub fn recovery_failures_total(&self) -> u64 {
        self.recovery_failures_total
    }

    /// Latency of the most recent batch, in milliseconds.
    #[must_use]
    pub fn last_batch_latency_ms(&self) -> u64 {
        self.last_batch_latency_ms
    }

    /// Slowest batch latency since start, in milliseconds.
    #[must_use]
    pub fn max_batch_latency_ms(&self) -> u64 {
        self.max_batch_latency_ms
    }

    /// Records one served request.
    pub fn record_request(&mut self) {
        self.requests_total += 1;
    }

    /// Records one received notice.
    pub fn record_notify(&mut self) {
        self.notifies_total += 1;
    }

    /// Records one flushed batch of `count` notices that took
    /// `latency`. Coalesced events are every notice beyond the first.
    pub fn record_batch(&mut self, count: usize, latency: Duration) {
        self.batches_total += 1;
        self.coalesced_events += u64::try_from(count.saturating_sub(1)).unwrap_or(0);
        let ms = u64::try_from(latency.as_millis()).unwrap_or(u64::MAX);
        self.last_batch_latency_ms = ms;
        self.max_batch_latency_ms = self.max_batch_latency_ms.max(ms);
    }

    /// Records one opened fetch (a page decided for persistence).
    pub fn record_fetch(&mut self) {
        self.fetches_total += 1;
    }

    /// Records one offline refusal.
    pub fn record_offline_refusal(&mut self) {
        self.offline_refusals += 1;
    }

    /// Records one observed sequence gap.
    pub fn record_gap(&mut self) {
        self.gap_refusals += 1;
    }

    /// Records one completed periodic recovery scheduler cycle.
    /// Callers must not present this as an effective recovery: use
    /// [`Self::record_recovery_success`] for that. Cycles with
    /// cancelled or internally failed tasks must be recorded with
    /// [`Self::record_recovery_cycle_interrupted`] instead.
    pub fn record_recovery_cycle(&mut self) {
        self.recovery_cycles += 1;
    }

    /// Records one recovery cycle interrupted by cancellation or
    /// an internal worker failure (HDB-120).
    pub fn record_recovery_cycle_interrupted(&mut self) {
        self.recovery_cycles_interrupted_total += 1;
    }

    /// Records `count` per-key recovery tasks cancelled by
    /// shutdown (HDB-120), including keys never admitted.
    pub fn record_recovery_tasks_cancelled(&mut self, count: u64) {
        self.recovery_tasks_cancelled_total += count;
    }

    /// Records `count` per-key recovery tasks that failed
    /// internally (HDB-120), such as a worker panic. Handled
    /// provider or store failures use
    /// [`Self::record_recovery_failure`] instead.
    pub fn record_recovery_worker_failures(&mut self, count: u64) {
        self.recovery_worker_failures_total += count;
    }

    /// Observes `active` admitted recovery tasks (HDB-120) and
    /// keeps the historical peak in `recovery_active_max`.
    pub fn observe_recovery_active(&mut self, active: usize) {
        let active = u64::try_from(active).unwrap_or(u64::MAX);
        self.recovery_active_max = self.recovery_active_max.max(active);
    }

    /// Sets how many known keys still wait for admission
    /// (HDB-120). The scheduler calls this on every admission
    /// change and resets it to zero when the cycle ends.
    pub fn set_recovery_pending(&mut self, pending: usize) {
        self.recovery_pending = u64::try_from(pending).unwrap_or(u64::MAX);
    }

    /// Records one persisted cursor loaded by periodic recovery.
    /// Reading a cursor is never a recovery by itself.
    pub fn record_cursor_read(&mut self) {
        self.cursor_reads_total += 1;
    }

    /// Records one effective periodic recovery: a provider page was
    /// fetched after the cursor and applied with at least one newly
    /// inserted event. Callers must not record this for an
    /// up-to-date confirmation that inserted nothing.
    pub fn record_recovery_success(&mut self) {
        self.recoveries_total += 1;
    }

    /// Records one failed periodic recovery attempt. The caller
    /// must leave the cursor unmoved so the next cycle retries.
    pub fn record_recovery_failure(&mut self) {
        self.recovery_failures_total += 1;
    }

    /// Whole-project watch invalidations enqueued since start
    /// (HDB-104): the bounded watch sample could not cover a
    /// change burst (`change_overflow`), or a watched directory
    /// could not be read (`read_error`), so consumers must rebuild
    /// the project instead of applying a partial notice list.
    #[must_use]
    pub fn watch_invalidations_total(&self) -> u64 {
        self.watch_invalidations_total
    }

    /// Records one successfully enqueued whole-project watch
    /// invalidation. Callers must record it only after the
    /// invalidation notice was actually handed to the worker, so
    /// the counter never claims a recovery signal that was lost.
    pub fn record_watch_invalidation(&mut self) {
        self.watch_invalidations_total += 1;
    }
}

/// One project batch handed to the isolated runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBatch {
    /// Project key the batch belongs to.
    pub project: String,
    /// Notice details of the batch.
    pub details: Vec<String>,
}

impl ProjectBatch {
    /// Notices in this batch.
    #[must_use]
    pub fn count(&self) -> usize {
        self.details.len()
    }
}

/// Outcome of processing one project batch in isolation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRunOutcome {
    /// Project key that was processed.
    pub project: String,
    /// Whether the handler accepted the batch.
    pub ok: bool,
    /// Handler error or panic description when not accepted.
    pub message: String,
    /// Processing time of this batch alone.
    pub duration: Duration,
}

/// Runs each batch on its own thread so a slow or failing project
/// cannot block the others: every batch gets an outcome, in input
/// order, and a handler panic is reported instead of propagated.
pub fn run_project_batches(
    batches: Vec<ProjectBatch>,
    handler: &Arc<dyn Fn(&ProjectBatch) -> Result<(), String> + Send + Sync>,
) -> Vec<ProjectRunOutcome> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = batches
            .iter()
            .map(|batch| {
                let handler = Arc::clone(handler);
                scope.spawn(move || {
                    let started = Instant::now();
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(batch)));
                    let duration = started.elapsed();
                    match result {
                        Ok(Ok(())) => ProjectRunOutcome {
                            project: batch.project.clone(),
                            ok: true,
                            message: String::new(),
                            duration,
                        },
                        Ok(Err(message)) => ProjectRunOutcome {
                            project: batch.project.clone(),
                            ok: false,
                            message,
                            duration,
                        },
                        Err(_) => ProjectRunOutcome {
                            project: batch.project.clone(),
                            ok: false,
                            message: "handler panicked".to_string(),
                            duration,
                        },
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| match handle.join() {
                Ok(outcome) => outcome,
                Err(_) => ProjectRunOutcome {
                    project: String::new(),
                    ok: false,
                    message: "handler panicked".to_string(),
                    duration: Duration::ZERO,
                },
            })
            .collect()
    })
}
