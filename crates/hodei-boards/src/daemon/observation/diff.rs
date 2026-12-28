//! Watch diff (HDB-185): the merge planner that compares
//! two tree signatures and decides between a complete
//! bounded per-path sample and one whole-project
//! invalidation. Extracted verbatim from `observation`;
//! signature capture lives in [`super::signature`] and
//! notice delivery in [`super::notification`].

use super::signature::TreeEntry;

/// Maximum per-path notices one watch cycle may announce
/// (HDB-104). The sample stays bounded on purpose: a burst beyond
/// it invalidates the whole project instead of announcing a
/// partial list that silently drops the remainder.
pub(crate) const MAX_WATCH_NOTICES: usize = 64;
/// Maximum content edits one watch cycle may announce as part of
/// a complete bounded sample (HDB-104). A burst with more content
/// edits — even mixed with creations or deletions in the same
/// cycle — invalidates the whole project.
pub(crate) const MAX_WATCH_CONTENT_SAMPLE: usize = 8;
/// Prefix of the notice detail carrying a whole-project watch
/// invalidation: `watch-invalidate:<reason>:<directory>`. A
/// consumer seeing this detail must rebuild the project from disk
/// instead of applying per-path notices (HDB-104).
pub(crate) const WATCH_INVALIDATE_PREFIX: &str = "watch-invalidate:";

/// Why a watch cycle invalidated the whole project instead of
/// announcing a bounded per-path sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatchInvalidationReason {
    /// The change burst exceeded the bounded sample caps, so a
    /// per-path list would have been partial.
    ChangeOverflow,
    /// A watched directory could not be read. An unreadable
    /// directory is not an empty one: no deletions are announced
    /// for paths the failure merely hid.
    ReadError,
}

impl WatchInvalidationReason {
    pub(super) fn token(self) -> &'static str {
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
pub(crate) enum WatchPlan {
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
/// [`super::signature::tree_signature`]: unique paths, sorted by path. The diff is
/// then a single merge pass over the two indexes (HDB-105): each
/// entry is visited once, no per-entry search and no hash index
/// is built per cycle, and notices come out already sorted. An
/// edit at the very end of the order costs the same merge step
/// as any other position.
pub(crate) fn plan_watch_diff(before: &[TreeEntry], current: &[TreeEntry]) -> WatchPlan {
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
