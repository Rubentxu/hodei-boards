//! Observation tests (HDB-104, HDB-105; moved verbatim in
//! HDB-185): the bounded-sample planner, the adaptive idle
//! cadence and the poll outcomes, through the observation
//! facade this submodule hangs from.

use super::super::{metrics_of, shared_with, temp_state};
use super::*;
use hodei_boards_store::SqliteOperationStore;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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
fn drain_notify_details(receiver: &mut tokio::sync::mpsc::Receiver<WorkerRequest>) -> Vec<String> {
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
            Some((_, before_len, before_mtime)) if before_len != len || before_mtime != mtime => {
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
    let mut state =
        WatchDirState::new(tree_signature(&dir).expect("baseline signature with dangling symlink"));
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
