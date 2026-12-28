//! Markdown tree observation (HDB-104, HDB-105; isolated in
//! HDB-121): bounded blocking snapshots, the merge planner
//! that either announces a complete bounded per-path sample or
//! one whole-project invalidation, and the adaptive idle
//! cadence with periodic reconciliation. Observation owns no
//! socket or recovery policy: it enqueues notices into the
//! per-directory project worker provided by the transport.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use hodei_boards_store::daemon::MAX_DETAIL_LEN;

use super::transport::WorkerRequest;
use super::Shared;

fn mtime_nanos_of(metadata: &std::fs::Metadata) -> i128 {
    i128::try_from(
        metadata
            .modified()
            .ok()
            .and_then(|moment| moment.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |delta| delta.as_nanos()),
    )
    .unwrap_or(0)
}

/// One entry of a watched tree snapshot: display path, length and
/// modification time in nanoseconds.
type TreeEntry = (String, u64, i128);

/// Metadata of one watched entry. Follows symlinks like before;
/// when following fails because the link dangles (target absent
/// or a loop), the link itself is represented from
/// `symlink_metadata` instead of failing the whole snapshot
/// (HDB-104 review): a missing target is not a folder read
/// failure and must not freeze the tree.
fn entry_metadata(path: &Path) -> Result<std::fs::Metadata, std::io::Error> {
    std::fs::metadata(path).or_else(|_| std::fs::symlink_metadata(path))
}

/// Snapshots the watched tree under `root` (bounded depth, as
/// before). A `read_dir` failure is an error, never a silently
/// smaller snapshot: diffing against a partial walk would
/// announce false deletions for every path the failure merely
/// hid, so callers must fail closed instead (HDB-104). Entries
/// are described by [`entry_metadata`], so a dangling symlink
/// stays an ordinary entry rather than a read failure. The
/// snapshot is sorted by display path (paths are unique: the
/// filesystem walk emits each entry once), which is the index
/// contract [`plan_watch_diff`] merges against (HDB-105).
fn tree_signature(root: &Path) -> Result<Vec<TreeEntry>, std::io::Error> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<TreeEntry>) -> Result<(), std::io::Error> {
        let entries = std::fs::read_dir(dir)?;
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            paths.push(entry?.path());
        }
        for path in paths {
            let metadata = entry_metadata(&path)?;
            out.push((
                path.display().to_string(),
                metadata.len(),
                mtime_nanos_of(&metadata),
            ));
            if metadata.is_dir() && depth < 4 {
                walk(&path, depth + 1, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, 0, &mut out)?;
    out.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(out)
}

/// Runs [`tree_signature`] on Tokio's blocking pool (HDB-105):
/// directory reads, metadata calls and the snapshot sort are
/// blocking filesystem work and must never occupy an async
/// worker. A join failure (pool shutting down) surfaces as a
/// read error so the caller fails closed exactly like an
/// unreadable directory (HDB-104).
async fn tree_signature_blocking(root: &Path) -> Result<Vec<TreeEntry>, std::io::Error> {
    let owned = root.to_path_buf();
    match tokio::task::spawn_blocking(move || tree_signature(&owned)).await {
        Ok(result) => result,
        Err(join_error) => Err(std::io::Error::other(join_error.to_string())),
    }
}

/// Maximum per-path notices one watch cycle may announce
/// (HDB-104). The sample stays bounded on purpose: a burst beyond
/// it invalidates the whole project instead of announcing a
/// partial list that silently drops the remainder.
const MAX_WATCH_NOTICES: usize = 64;
/// Maximum content edits one watch cycle may announce as part of
/// a complete bounded sample (HDB-104). A burst with more content
/// edits — even mixed with creations or deletions in the same
/// cycle — invalidates the whole project.
const MAX_WATCH_CONTENT_SAMPLE: usize = 8;
/// Prefix of the notice detail carrying a whole-project watch
/// invalidation: `watch-invalidate:<reason>:<directory>`. A
/// consumer seeing this detail must rebuild the project from disk
/// instead of applying per-path notices (HDB-104).
const WATCH_INVALIDATE_PREFIX: &str = "watch-invalidate:";

/// Why a watch cycle invalidated the whole project instead of
/// announcing a bounded per-path sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchInvalidationReason {
    /// The change burst exceeded the bounded sample caps, so a
    /// per-path list would have been partial.
    ChangeOverflow,
    /// A watched directory could not be read. An unreadable
    /// directory is not an empty one: no deletions are announced
    /// for paths the failure merely hid.
    ReadError,
}

impl WatchInvalidationReason {
    fn token(self) -> &'static str {
        match self {
            Self::ChangeOverflow => "change_overflow",
            Self::ReadError => "read_error",
        }
    }
}

/// What one watch poll may announce for a directory (HDB-104).
/// Every cycle is either a complete bounded sample or a single
/// whole-project invalidation; a partial sample is never produced.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchPlan {
    /// Nothing changed.
    Unchanged,
    /// Complete bounded sample: every changed path, within caps.
    Notices(Vec<String>),
    /// The burst does not fit the bounded sample: invalidate the
    /// whole project with this reason instead of listing paths.
    Invalidate(WatchInvalidationReason),
}

/// Plans one watch cycle from the previous and current snapshots.
/// Creations, deletions and content edits are considered together
/// in every cycle, so a burst that creates one file and edits
/// twenty more is never reduced to just the creation. The
/// per-path sample is complete only while the total number of
/// changed paths stays within `MAX_WATCH_NOTICES` and the number
/// of content edits within `MAX_WATCH_CONTENT_SAMPLE`; beyond
/// either cap the plan is a whole-project invalidation, so no
/// change is ever dropped in silence.
///
/// Both snapshots must satisfy the index contract of
/// [`tree_signature`]: unique paths, sorted by path. The diff is
/// then a single merge pass over the two indexes (HDB-105): each
/// entry is visited once, no per-entry search and no hash index
/// is built per cycle, and notices come out already sorted. An
/// edit at the very end of the order costs the same merge step
/// as any other position.
fn plan_watch_diff(before: &[TreeEntry], current: &[TreeEntry]) -> WatchPlan {
    fn over_cap(notices: usize, modified: usize) -> bool {
        notices > MAX_WATCH_NOTICES || modified > MAX_WATCH_CONTENT_SAMPLE
    }
    let mut notices: Vec<String> = Vec::new();
    let mut modified = 0_usize;
    let (mut before_index, mut current_index) = (0_usize, 0_usize);
    while before_index < before.len() && current_index < current.len() {
        let (before_path, before_len, before_mtime) = &before[before_index];
        let (current_path, current_len, current_mtime) = &current[current_index];
        match before_path.cmp(current_path) {
            std::cmp::Ordering::Less => {
                // Only in the previous snapshot: a deletion.
                notices.push(before_path.clone());
                before_index += 1;
            }
            std::cmp::Ordering::Greater => {
                // Only in the current snapshot: a creation.
                notices.push(current_path.clone());
                current_index += 1;
            }
            std::cmp::Ordering::Equal => {
                if before_len != current_len || before_mtime != current_mtime {
                    modified += 1;
                    notices.push(current_path.clone());
                }
                before_index += 1;
                current_index += 1;
            }
        }
        if over_cap(notices.len(), modified) {
            return WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow);
        }
    }
    while before_index < before.len() {
        notices.push(before[before_index].0.clone());
        before_index += 1;
        if over_cap(notices.len(), modified) {
            return WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow);
        }
    }
    while current_index < current.len() {
        notices.push(current[current_index].0.clone());
        current_index += 1;
        if over_cap(notices.len(), modified) {
            return WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow);
        }
    }
    if notices.is_empty() {
        WatchPlan::Unchanged
    } else {
        WatchPlan::Notices(notices)
    }
}

/// Notice detail for one changed path, within the daemon detail
/// contract (bounded length, no control characters).
fn watch_detail(path: &str) -> String {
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
async fn enqueue_watch_details(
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
async fn enqueue_watch_invalidation(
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

#[cfg(test)]
mod tests {
    use super::super::{metrics_of, shared_with, temp_state};
    use super::*;
    use hodei_boards_store::SqliteOperationStore;
    use std::collections::HashSet;
    use std::sync::atomic::AtomicUsize;
    use std::time::SystemTime;

    // --- HDB-104 watch invalidation -----------------------------------
    //
    // A watch cycle either announces a complete bounded sample or
    // one whole-project invalidation. The consumer model below is
    // deliberately independent of the daemon walker: it rebuilds
    // the expected view straight from disk and compares it field by
    // field (path -> content) with the view obtained by applying
    // the announced plan to the stale view.

    fn tree_entry(path: &str, len: u64, mtime: i128) -> TreeEntry {
        (path.to_string(), len, mtime)
    }

    fn temp_watch_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |delta| delta.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "hdb104-watch-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("watch dir");
        dir
    }

    fn write_file(path: &Path, content: &str) {
        std::fs::write(path, content).expect("write file");
    }

    /// Drains the notify details a poll enqueued, in order.
    fn drain_notify_details(
        receiver: &mut tokio::sync::mpsc::Receiver<WorkerRequest>,
    ) -> Vec<String> {
        let mut details = Vec::new();
        while let Ok(WorkerRequest::Notify { detail, .. }) = receiver.try_recv() {
            details.push(detail);
        }
        details
    }

    /// Independent reconstruction of the consumer view from disk.
    fn reconstruct_view(root: &Path) -> std::collections::BTreeMap<String, String> {
        fn walk(dir: &Path, out: &mut std::collections::BTreeMap<String, String>) {
            for entry in std::fs::read_dir(dir).expect("read dir") {
                let path = entry.expect("dir entry").path();
                let key = path.display().to_string();
                if path.is_dir() {
                    out.insert(key, "<dir>".to_string());
                    walk(&path, out);
                } else {
                    out.insert(key, std::fs::read_to_string(&path).expect("read file"));
                }
            }
        }
        let mut view = std::collections::BTreeMap::new();
        walk(root, &mut view);
        view
    }

    /// Applies one announced plan to a stale consumer view the way
    /// a consumer must: listed paths are refreshed in place, an
    /// invalidation rebuilds the whole project from disk.
    fn apply_plan_to_view(
        view: &mut std::collections::BTreeMap<String, String>,
        plan: &WatchPlan,
        root: &Path,
    ) {
        match plan {
            WatchPlan::Unchanged => {}
            WatchPlan::Notices(paths) => {
                for path in paths {
                    let on_disk = PathBuf::from(path);
                    if on_disk.is_dir() {
                        view.insert(path.clone(), "<dir>".to_string());
                    } else if on_disk.exists() {
                        view.insert(
                            path.clone(),
                            std::fs::read_to_string(&on_disk).expect("read file"),
                        );
                    } else {
                        view.remove(path);
                    }
                }
            }
            WatchPlan::Invalidate(_) => *view = reconstruct_view(root),
        }
    }

    #[test]
    fn planner_reports_creates_edits_and_deletes_together() {
        // Snapshots follow the sorted-by-path index contract.
        let before = vec![
            tree_entry("/w/edit.md", 2, 2),
            tree_entry("/w/gone.md", 3, 3),
            tree_entry("/w/keep.md", 1, 1),
        ];
        let current = vec![
            tree_entry("/w/edit.md", 9, 9),
            tree_entry("/w/keep.md", 1, 1),
            tree_entry("/w/new.md", 4, 4),
        ];
        assert_eq!(
            plan_watch_diff(&before, &current),
            WatchPlan::Notices(vec![
                "/w/edit.md".to_string(),
                "/w/gone.md".to_string(),
                "/w/new.md".to_string(),
            ]),
            "a mixed burst announces every change kind, not only creates/deletes"
        );
        assert_eq!(plan_watch_diff(&before, &before), WatchPlan::Unchanged);
    }

    #[test]
    fn planner_sample_boundaries_invalidate_beyond_the_caps() {
        let edited = |count: usize| {
            let before: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/e{index}.md"), 10, 1))
                .collect();
            let current: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/e{index}.md"), 11, 2))
                .collect();
            (before, current)
        };
        // Exactly at the content cap: complete sample.
        let (before, current) = edited(MAX_WATCH_CONTENT_SAMPLE);
        assert!(matches!(
            plan_watch_diff(&before, &current),
            WatchPlan::Notices(ref paths) if paths.len() == MAX_WATCH_CONTENT_SAMPLE
        ));
        // One past the content cap: whole-project invalidation.
        let (before, current) = edited(MAX_WATCH_CONTENT_SAMPLE + 1);
        assert_eq!(
            plan_watch_diff(&before, &current),
            WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow)
        );
        // Exactly at the total cap with creates: complete sample.
        let mut created: Vec<TreeEntry> = (0..MAX_WATCH_NOTICES)
            .map(|index| tree_entry(&format!("/w/c{index:02}.md"), 1, 1))
            .collect();
        created.sort_by(|left, right| left.0.cmp(&right.0));
        assert!(matches!(
            plan_watch_diff(&[], &created),
            WatchPlan::Notices(ref paths) if paths.len() == MAX_WATCH_NOTICES
        ));
        // One past the total cap: invalidation, never a 64-of-65 list.
        let mut created_over = created.clone();
        created_over.push(tree_entry("/w/c-overflow.md", 1, 1));
        created_over.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(
            plan_watch_diff(&[], &created_over),
            WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow)
        );
        // Mixed burst within both caps reports every path.
        let (before, mut current) = edited(MAX_WATCH_CONTENT_SAMPLE);
        current.push(tree_entry("/w/new.md", 5, 5));
        assert!(matches!(
            plan_watch_diff(&before, &current),
            WatchPlan::Notices(ref paths) if paths.len() == MAX_WATCH_CONTENT_SAMPLE + 1
        ));
    }

    // --- HDB-105 index comparison and idle cadence -------------------
    //
    // The merge planner is pinned against a linear-search
    // reference oracle that reproduces the pre-index semantics
    // result for result, and the adaptive idle interval is pinned
    // as a state machine over poll outcomes.

    /// Linear-search reference planner: the pre-index semantics
    /// (HDB-105 AC2 oracle). Deliberately quadratic — every lookup
    /// scans the whole snapshot vec — so equality with the merge
    /// planner is evidence the index comparison changed no result.
    fn plan_watch_diff_linear_reference(before: &[TreeEntry], current: &[TreeEntry]) -> WatchPlan {
        let mut notices: Vec<String> = Vec::new();
        let mut modified = 0_usize;
        for (path, len, mtime) in current {
            match before.iter().find(|(other, _, _)| other == path) {
                None => notices.push(path.clone()),
                Some((_, before_len, before_mtime))
                    if before_len != len || before_mtime != mtime =>
                {
                    modified += 1;
                    notices.push(path.clone());
                }
                Some(_) => {}
            }
        }
        for (path, _, _) in before {
            if !current.iter().any(|(other, _, _)| other == path) {
                notices.push(path.clone());
            }
        }
        if notices.is_empty() {
            return WatchPlan::Unchanged;
        }
        if notices.len() > MAX_WATCH_NOTICES || modified > MAX_WATCH_CONTENT_SAMPLE {
            return WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow);
        }
        notices.sort();
        WatchPlan::Notices(notices)
    }

    fn sorted_entries(mut entries: Vec<TreeEntry>) -> Vec<TreeEntry> {
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        entries
    }

    fn assert_plans_match(before: Vec<TreeEntry>, current: Vec<TreeEntry>) {
        let before = sorted_entries(before);
        let current = sorted_entries(current);
        assert_eq!(
            plan_watch_diff(&before, &current),
            plan_watch_diff_linear_reference(&before, &current),
        );
    }

    /// Deterministic pseudo-random source for the planner fuzz
    /// legs (no external crates, same sequence on every run).
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    /// AC2 (HDB-105): the index (merge) planner returns exactly
    /// the linear planner's result in every scenario — including
    /// an edit to the very last entry of a 10,000-entry snapshot,
    /// which the old search found only after scanning the whole
    /// order per entry.
    #[test]
    fn index_planner_matches_linear_reference_across_scenarios() {
        // Unchanged, empty and non-empty.
        assert_plans_match(vec![], vec![]);
        let same: Vec<TreeEntry> = (0..50)
            .map(|index| tree_entry(&format!("/w/f{index:03}.md"), 10, 1))
            .collect();
        assert_plans_match(same.clone(), same.clone());

        // Edit at the end of a 10,000-entry order: one notice.
        let base: Vec<TreeEntry> = (0..10_000)
            .map(|index| tree_entry(&format!("/w/f{index:05}.md"), 10, 1))
            .collect();
        let mut edited_end = base.clone();
        let last = edited_end.len() - 1;
        edited_end[last] = tree_entry(&edited_end[last].0.clone(), 99, 9);
        let last_path = edited_end[last].0.clone();
        assert_eq!(
            plan_watch_diff(&base, &edited_end),
            WatchPlan::Notices(vec![last_path.clone()]),
            "editing the final entry announces exactly that path"
        );
        assert_plans_match(base.clone(), edited_end);

        // Edit at the start of the same order.
        let mut edited_start = base.clone();
        edited_start[0] = tree_entry(&edited_start[0].0.clone(), 99, 9);
        assert_plans_match(base.clone(), edited_start);

        // Creates only, deletes only, and a mixed burst.
        assert_plans_match(vec![], same.clone());
        assert_plans_match(same.clone(), vec![]);
        let mut mixed = same.clone();
        mixed[3] = tree_entry(&mixed[3].0.clone(), 11, 2);
        mixed.retain(|(path, _, _)| path != "/w/f010.md");
        mixed.push(tree_entry("/w/zz-new.md", 5, 5));
        assert_plans_match(same.clone(), mixed);

        // Cap boundaries: both sides of each cap must agree.
        let edited = |count: usize| {
            let before: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/e{index:03}.md"), 10, 1))
                .collect();
            let current: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/e{index:03}.md"), 11, 2))
                .collect();
            (before, current)
        };
        for count in [
            MAX_WATCH_CONTENT_SAMPLE - 1,
            MAX_WATCH_CONTENT_SAMPLE,
            MAX_WATCH_CONTENT_SAMPLE + 1,
        ] {
            let (before, current) = edited(count);
            assert_plans_match(before, current);
        }
        for count in [
            MAX_WATCH_NOTICES - 1,
            MAX_WATCH_NOTICES,
            MAX_WATCH_NOTICES + 1,
        ] {
            let created: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/c{index:03}.md"), 1, 1))
                .collect();
            assert_plans_match(vec![], created);
        }
        // Mixed burst exactly at the total cap, and one past it.
        let (before, mut current) = edited(MAX_WATCH_CONTENT_SAMPLE);
        current.extend(
            (0..MAX_WATCH_NOTICES - MAX_WATCH_CONTENT_SAMPLE)
                .map(|index| tree_entry(&format!("/w/m{index:03}.md"), 1, 1)),
        );
        assert_plans_match(before.clone(), current.clone());
        current.push(tree_entry("/w/m-overflow.md", 1, 1));
        assert_plans_match(before, current);

        // Deterministic pseudo-random mutations across sizes.
        for seed in [1_u64, 7, 42, 2026] {
            for size in [0_usize, 1, 17, 250] {
                let mut rng = Lcg(seed.wrapping_mul(1_000_003).wrapping_add(size as u64));
                let before: Vec<TreeEntry> = (0..size)
                    .map(|index| tree_entry(&format!("/w/u{index:04}.md"), 10, 1))
                    .collect();
                let mut current: Vec<TreeEntry> = Vec::new();
                for entry in &before {
                    match rng.next() % 10 {
                        0 => {}                                         // deleted
                        1 => current.push(tree_entry(&entry.0, 77, 7)), // edited
                        _ => current.push(entry.clone()),
                    }
                }
                for extra in 0..(rng.next() % 20) {
                    current.push(tree_entry(&format!("/w/x{seed}-{extra}.md"), 3, 3));
                }
                assert_plans_match(before, current);
            }
        }
    }

    /// HDB-105: the idle interval doubles per cleanly unchanged
    /// cycle up to the cap and resets to the base on any change.
    #[test]
    fn idle_interval_doubles_to_cap_and_resets_on_change() {
        assert_eq!(
            next_idle_interval(WATCH_BASE_INTERVAL, false),
            Duration::from_millis(500)
        );
        assert_eq!(
            next_idle_interval(Duration::from_millis(1000), false),
            WATCH_MAX_INTERVAL
        );
        assert_eq!(
            next_idle_interval(WATCH_MAX_INTERVAL, false),
            WATCH_MAX_INTERVAL,
            "the cap holds"
        );
        assert_eq!(
            next_idle_interval(WATCH_MAX_INTERVAL, true),
            WATCH_BASE_INTERVAL,
            "any change resets to the base cadence"
        );
        assert_eq!(
            next_idle_interval(WATCH_BASE_INTERVAL, true),
            WATCH_BASE_INTERVAL
        );
    }

    /// AC3 (HDB-105): unchanged polls back off to the cap, and the
    /// first edit after a long idle gap — changes that happened
    /// while no poll ran, the polling analogue of lost events —
    /// is still detected by the next reconciliation poll, which
    /// also resets the cadence. A frozen retry (lost send) keeps
    /// the base cadence so recovery is not delayed by backoff.
    #[tokio::test]
    async fn idle_backoff_caps_then_first_edit_after_gap_is_detected() {
        let dir = temp_watch_dir("idle");
        for name in ["a.md", "b.md", "c.md"] {
            write_file(&dir.join(name), &format!("# {name}\n"));
        }
        let db = temp_state("idle");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(tree_signature(&dir).expect("baseline signature"));
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);

        // Cleanly unchanged polls: 500 -> 1000 -> 2000 -> 2000 (cap).
        for expected_ms in [500_u64, 1000, 2000, 2000] {
            poll_watch_dir(&shared, &mut state, &dir, &sender).await;
            assert_eq!(
                state.idle_interval,
                Duration::from_millis(expected_ms),
                "idle interval after unchanged poll"
            );
            assert!(
                state.next_due > Instant::now(),
                "next poll is scheduled in the future"
            );
            assert!(drain_notify_details(&mut receiver).is_empty());
        }

        // Edits while no poll runs: nothing is announced yet, and
        // nothing needs to be — the next poll reconciles from
        // disk, so there is no event to lose.
        write_file(&dir.join("new.md"), "# New\nbrand new\n");
        write_file(&dir.join("a.md"), "# a.md\nversion two, longer\n");
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 2, "both changes detected: {details:?}");
        assert!(
            details.iter().any(|detail| detail.ends_with("a.md")),
            "{details:?}"
        );
        assert!(
            details.iter().any(|detail| detail.ends_with("new.md")),
            "{details:?}"
        );
        assert_eq!(
            state.idle_interval, WATCH_BASE_INTERVAL,
            "cadence reset on change"
        );

        // Quiet again: backoff resumes from the base.
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        assert_eq!(state.idle_interval, Duration::from_millis(500));

        // Frozen retry leg: a lost send freezes the snapshot and
        // keeps the base cadence (no backoff while recovery is owed).
        let frozen = state.signature.clone();
        write_file(&dir.join("b.md"), "# b.md\nversion two, longer\n");
        let (dead_sender, dead_receiver) = tokio::sync::mpsc::channel(1);
        drop(dead_receiver);
        poll_watch_dir(&shared, &mut state, &dir, &dead_sender).await;
        assert_eq!(state.signature, frozen, "lost send freezes the snapshot");
        assert_eq!(
            state.idle_interval, WATCH_BASE_INTERVAL,
            "frozen retry must not back off"
        );
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(
            details.len(),
            1,
            "retry announces without a new edit: {details:?}"
        );
        assert!(details[0].ends_with("b.md"), "{}", details[0]);

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }

    /// AC1 (HDB-104): creating one file and editing twenty others
    /// in the same cycle yields a view identical, field by field,
    /// to a full reconstruction — via the single invalidation the
    /// cycle emits instead of a partial sample.
    #[tokio::test]
    async fn create_plus_twenty_edits_one_cycle_matches_reconstruction() {
        let dir = temp_watch_dir("ac1");
        for index in 0..20 {
            write_file(
                &dir.join(format!("f{index:02}.md")),
                &format!("# F{index}\nversion one\n"),
            );
        }
        let db = temp_state("ac1");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(tree_signature(&dir).expect("baseline signature"));
        let mut view = reconstruct_view(&dir);

        // One cycle: one creation plus twenty content edits.
        write_file(&dir.join("new.md"), "# New\nbrand new\n");
        for index in 0..20 {
            write_file(
                &dir.join(format!("f{index:02}.md")),
                &format!("# F{index}\nversion two with a longer body {index}\n"),
            );
        }
        let current = tree_signature(&dir).expect("current signature");
        let plan = plan_watch_diff(&state.signature, &current);
        assert_eq!(
            plan,
            WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow)
        );

        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 1, "one invalidation, no partial list");
        assert!(
            details[0].starts_with(WATCH_INVALIDATE_PREFIX),
            "{}",
            details[0]
        );
        assert!(details[0].contains("change_overflow"), "{}", details[0]);
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 1);

        apply_plan_to_view(&mut view, &plan, &dir);
        assert_eq!(
            view,
            reconstruct_view(&dir),
            "consumer view after the cycle must equal a full reconstruction field by field"
        );

        // The invalidation compensated the burst: the snapshot
        // advanced and the next poll stays silent.
        assert_eq!(state.signature, current);
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        assert!(
            drain_notify_details(&mut receiver).is_empty(),
            "no repeat announcement without new changes"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }

    /// AC2 (HDB-104): changing one hundred files and losing the
    /// send leaves the snapshot frozen; the next poll — with no
    /// further edit — re-announces the recovery signal on its own.
    /// The same freeze-and-retry covers a lost bounded sample.
    #[tokio::test]
    async fn lost_send_freezes_snapshot_and_next_poll_recovers_without_new_edits() {
        let dir = temp_watch_dir("ac2");
        write_file(&dir.join("seed.md"), "# Seed\nversion one\n");
        let db = temp_state("ac2");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(tree_signature(&dir).expect("baseline signature"));
        let baseline = state.signature.clone();
        let mut view = reconstruct_view(&dir);

        for index in 0..100 {
            write_file(
                &dir.join(format!("bulk{index:03}.md")),
                &format!("# Bulk {index}\n"),
            );
        }
        let current = tree_signature(&dir).expect("current signature");
        let plan = plan_watch_diff(&state.signature, &current);
        assert_eq!(
            plan,
            WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow)
        );

        // The send is lost (worker gone): nothing is announced,
        // nothing is counted, and the snapshot must not advance
        // past changes nobody received.
        let (dead_sender, dead_receiver) = tokio::sync::mpsc::channel(1);
        drop(dead_receiver);
        poll_watch_dir(&shared, &mut state, &dir, &dead_sender).await;
        assert_eq!(state.signature, baseline, "lost send freezes the snapshot");
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 0);

        // No further filesystem edit: the very next poll retries
        // the same diff and emits the recovery signal by itself.
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(
            details.len(),
            1,
            "recovery signal re-emitted without a new edit"
        );
        assert!(
            details[0].starts_with(WATCH_INVALIDATE_PREFIX),
            "{}",
            details[0]
        );
        assert!(details[0].contains("change_overflow"), "{}", details[0]);
        assert_eq!(
            state.signature, current,
            "snapshot advances only after the signal lands"
        );
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 1);

        apply_plan_to_view(&mut view, &plan, &dir);
        assert_eq!(view, reconstruct_view(&dir));

        // Bounded-sample leg: a lost send also freezes, and the
        // retry re-announces the exact path with no new edit.
        let frozen = state.signature.clone();
        write_file(&dir.join("seed.md"), "# Seed\nversion two, longer\n");
        poll_watch_dir(&shared, &mut state, &dir, &dead_sender).await;
        assert_eq!(state.signature, frozen, "lost bounded send freezes too");
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 1);
        assert!(
            details[0].ends_with("seed.md"),
            "bounded retry re-announces the edited path: {}",
            details[0]
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }

    /// AC3 (HDB-104): an unreadable watched directory is not an
    /// empty one. While reading fails, no deletions are announced
    /// for the paths the failure hides — exactly one read-error
    /// invalidation per episode. Once the directory is readable
    /// and truly empty, the real deletions are announced.
    #[tokio::test]
    async fn unreadable_dir_is_not_empty_and_announces_no_false_deletions() {
        let dir = temp_watch_dir("ac3");
        for name in ["a.md", "b.md", "c.md"] {
            write_file(&dir.join(name), &format!("# {name}\n"));
        }
        let db = temp_state("ac3");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(tree_signature(&dir).expect("baseline signature"));
        let baseline = state.signature.clone();
        let mut view = reconstruct_view(&dir);
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);

        // Replace the directory with a regular file: reading it as
        // a directory fails for every user, root included.
        std::fs::remove_dir_all(&dir).expect("remove watch dir");
        write_file(&dir, "not a directory\n");

        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 1, "exactly one announcement for the episode");
        assert!(
            details[0].starts_with(WATCH_INVALIDATE_PREFIX),
            "{}",
            details[0]
        );
        assert!(details[0].contains("read_error"), "{}", details[0]);
        assert!(
            !details.iter().any(|detail| detail.ends_with("b.md")),
            "no false deletion announced: {details:?}"
        );
        assert_eq!(
            state.signature, baseline,
            "snapshot frozen while unreadable"
        );
        assert!(state.read_failed);
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 1);

        // Same episode, next poll: still silent (one per episode).
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        assert!(drain_notify_details(&mut receiver).is_empty());

        // Readable and truly empty again: the three real deletions
        // are now announced as an ordinary bounded sample, which
        // a consumer applies to the exact empty reconstruction.
        std::fs::remove_file(&dir).expect("remove placeholder");
        std::fs::create_dir_all(&dir).expect("recreate empty dir");
        let plan = plan_watch_diff(
            &state.signature,
            &tree_signature(&dir).expect("empty signature"),
        );
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(
            details.len(),
            3,
            "true deletions announced once readable: {details:?}"
        );
        assert!(details.iter().any(|detail| detail.ends_with("a.md")));
        assert!(details.iter().any(|detail| detail.ends_with("b.md")));
        assert!(details.iter().any(|detail| detail.ends_with("c.md")));
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 1);
        apply_plan_to_view(&mut view, &plan, &dir);
        assert_eq!(view, reconstruct_view(&dir));
        assert!(
            view.is_empty(),
            "empty folder is empty, unlike the unreadable one"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }

    /// HDB-104 review blocker: a dangling symlink (target does not
    /// exist) is an entry, not an unreadable folder. Its presence
    /// must not freeze the tree: edits elsewhere are still
    /// announced, and removing the symlink is announced as a
    /// deletion. Only `read_dir` failures reserve the read-error
    /// invalidation.
    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_symlink_does_not_freeze_tree_and_its_removal_is_announced() {
        let dir = temp_watch_dir("dangling");
        write_file(&dir.join("seed.md"), "# Seed\nversion one\n");
        std::os::unix::fs::symlink("nowhere.md", dir.join("dangling.md"))
            .expect("create dangling symlink");
        let db = temp_state("dangling");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(
            tree_signature(&dir).expect("baseline signature with dangling symlink"),
        );
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);

        // Editing another file is announced while the dangling
        // symlink exists: the tree is not frozen and no read-error
        // invalidation fires.
        write_file(&dir.join("seed.md"), "# Seed\nversion two, longer\n");
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(
            details.len(),
            1,
            "edit announced despite dangling symlink: {details:?}"
        );
        assert!(details[0].ends_with("seed.md"), "{}", details[0]);
        assert!(!state.read_failed, "dangling symlink is not a read failure");
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 0);

        // Removing the symlink is an ordinary announced deletion.
        std::fs::remove_file(dir.join("dangling.md")).expect("remove dangling symlink");
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 1, "symlink removal announced: {details:?}");
        assert!(details[0].ends_with("dangling.md"), "{}", details[0]);
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 0);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }
}
