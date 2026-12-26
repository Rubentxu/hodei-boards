//! Three-way field merge for distributed task changes (HDB-75 /
//! DIST-SYN3).
//!
//! Integration compares three snapshots of one task: the common base
//! both sides started from, the local candidate and the observed
//! remote state. Fields changed by only one side converge to that
//! side's value; fields changed differently by both sides are
//! reported as conflicts with the base, local and remote values, and
//! no winner is ever picked here (in particular, never by wall-clock
//! time: this module has no clock). A caller may resolve a
//! conflicted field by naming the side to keep; unresolved fields
//! stay conflicted and the caller retains the candidate without
//! applying anything.
//!
//! Comments merge by identity (author, creation stamp and body):
//! a comment present on both sides is kept once, and comments added
//! by either side are kept, so concurrent appends converge instead
//! of overwriting each other. Checklist items merge by criterion
//! identity (the normalized-text hash, never the display index): a
//! check applied to a criterion whose text the other side edited is
//! a `CriterionModified` conflict, because silently carrying the
//! acceptance onto the new text would accredit a criterion nobody
//! accepted. A remote deletion facing a local edit is a
//! `DeleteVsEdit` conflict; deletion over an unchanged local task
//! converges to deleted.
//!
//! Cycles are a property of the merged dependency graph, not of one
//! task: [`cyclic_dependencies`] reports the tasks inside a cycle
//! of an already-merged graph so the caller can retain exactly
//! those tasks while independent tasks keep advancing.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::evidence::criterion_identity;
use crate::evidence::sha256_hex;

/// Schema version of the merge value shapes.
pub const MERGE_SCHEMA_VERSION: u32 = 1;

/// Field names reported by diffs and conflicts, in snapshot order.
/// Resolutions address conflicted fields by these names.
pub const MERGE_FIELDS: [&str; 21] = [
    "title",
    "status",
    "priority",
    "type",
    "project",
    "milestone",
    "due_date",
    "ordinal",
    "assignee",
    "labels",
    "dependencies",
    "references",
    "documentation",
    "modified_files",
    "description",
    "implementation_plan",
    "implementation_notes",
    "final_summary",
    "acceptance_criteria",
    "definition_of_done",
    "comments",
];

/// Field name reported for acceptance criteria diffs and conflicts.
pub const FIELD_ACCEPTANCE_CRITERIA: &str = "acceptance_criteria";
/// Field name reported for Definition of Done conflicts and diffs.
pub const FIELD_DEFINITION_OF_DONE: &str = "definition_of_done";
/// Field name reported for comment union diffs.
pub const FIELD_COMMENTS: &str = "comments";
/// Field name reported for task-level delete-versus-edit conflicts.
pub const FIELD_TASK: &str = "task";

/// One checklist entry in a merge snapshot: text plus checked state.
/// Identity during the merge is the criterion hash of the text, not
/// the position, so renumbering alone never conflicts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeChecklistItem {
    /// Criterion or DoD text as written.
    pub text: String,
    /// Whether the item is checked.
    pub checked: bool,
}

/// One comment in a merge snapshot. The merge identity is the hash
/// of author, creation stamp and body (see [`comment_identity`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeComment {
    /// Stored author, when any.
    pub author: Option<String>,
    /// Stored creation stamp as written.
    pub created_date: String,
    /// Comment body text.
    pub body: String,
}

/// Stable identity of one comment: SHA-256 of author, creation
/// stamp and body. Two appends of the same comment from both sides
/// share an identity and converge to one stored comment.
#[must_use]
pub fn comment_identity(comment: &MergeComment) -> String {
    let seed = format!(
        "{}|{}|{}",
        comment.author.as_deref().unwrap_or(""),
        comment.created_date,
        comment.body
    );
    sha256_hex(seed.as_bytes())
}

/// Field snapshot of one task version: the merge input shape. The
/// backlog adapter translates its parsed tasks into this pure value;
/// this module never sees files, locks or stores.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeTask {
    /// Task title.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// Normalized priority value.
    pub priority: Option<String>,
    /// Task type value.
    pub task_type: Option<String>,
    /// Project name.
    pub project: Option<String>,
    /// Milestone identifier or title.
    pub milestone: Option<String>,
    /// Normalized due date.
    pub due_date: Option<String>,
    /// Ordering ordinal.
    pub ordinal: Option<i64>,
    /// Assignees without a leading @.
    pub assignee: Vec<String>,
    /// Labels.
    pub labels: Vec<String>,
    /// Direct dependency IDs as written.
    pub dependencies: Vec<String>,
    /// Reference URLs or paths.
    pub references: Vec<String>,
    /// Linked documentation entries.
    pub documentation: Vec<String>,
    /// Modified files recorded on the task.
    pub modified_files: Vec<String>,
    /// Description body.
    pub description: String,
    /// Implementation plan body.
    pub implementation_plan: Option<String>,
    /// Implementation notes body.
    pub implementation_notes: Option<String>,
    /// Final summary body.
    pub final_summary: Option<String>,
    /// Acceptance criteria checklist.
    pub acceptance_criteria: Vec<MergeChecklistItem>,
    /// Definition of Done checklist.
    pub definition_of_done: Vec<MergeChecklistItem>,
    /// Task comments.
    pub comments: Vec<MergeComment>,
}

/// Side a field resolution keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MergeSide {
    /// Keep the local candidate's value.
    Local,
    /// Keep the observed remote value.
    Remote,
}

impl MergeSide {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }
}

/// Why one field could not converge automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MergeConflictKind {
    /// Both sides changed the same field to different values.
    ValueDiverged,
    /// One side accepted (checked) a criterion whose text the other
    /// side modified, or both sides modified the same criterion to
    /// different texts.
    CriterionModified,
    /// One side deleted the task while the other side edited it.
    DeleteVsEdit,
    /// The merged dependency graph cycles through this task.
    DependencyCycle,
}

impl MergeConflictKind {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ValueDiverged => "value-diverged",
            Self::CriterionModified => "criterion-modified",
            Self::DeleteVsEdit => "delete-vs-edit",
            Self::DependencyCycle => "dependency-cycle",
        }
    }
}

/// One field that did not converge, with its three versions rendered
/// for explanation. Rendering is display-only; the typed snapshots
/// remain the data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldConflict {
    /// Field name (see [`MERGE_FIELDS`] and the `FIELD_*` constants).
    pub field: String,
    /// Why the field conflicts.
    pub kind: MergeConflictKind,
    /// Rendered common-base value (`<absent>` when there is none).
    pub base: String,
    /// Rendered local candidate value.
    pub local: String,
    /// Rendered observed remote value (`<deleted>` for tombstones).
    pub remote: String,
}

/// How one field relates across base, local and remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiffStatus {
    /// All three versions agree.
    Base,
    /// Both sides changed the field to the same value, or both
    /// contributed distinct additions (checklists, comments).
    Converged,
    /// Only the local candidate changed the field.
    LocalOnly,
    /// Only the remote changed the field.
    RemoteOnly,
    /// The field conflicts; see the paired conflict kind.
    Conflict,
}

impl DiffStatus {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Converged => "converged",
            Self::LocalOnly => "local-only",
            Self::RemoteOnly => "remote-only",
            Self::Conflict => "conflict",
        }
    }
}

/// Per-field explanation of one three-way comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldDiff {
    /// Field name.
    pub field: String,
    /// Relation across the three versions.
    pub status: DiffStatus,
    /// Conflict kind when `status` is `conflict`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_kind: Option<MergeConflictKind>,
    /// Rendered base value.
    pub base: String,
    /// Rendered local value.
    pub local: String,
    /// Rendered remote value.
    pub remote: String,
    /// Rendered merged value, absent while the field conflicts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged: Option<String>,
}

/// Outcome of merging local into observed remote over a common base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// Every field converged. `None` means the converged state is
    /// "task deleted" (remote tombstone over an unchanged local).
    Converged(Option<Box<MergeTask>>),
    /// At least one field conflicts. Nothing was picked for those
    /// fields; the caller retains the local candidate unchanged.
    Conflicted(Vec<FieldConflict>),
}

impl MergeOutcome {
    /// Whether the merge converged without conflicts.
    #[must_use]
    pub const fn is_converged(&self) -> bool {
        matches!(self, Self::Converged(_))
    }

    /// Conflicts of a conflicted outcome, empty when converged.
    #[must_use]
    pub fn conflicts(&self) -> &[FieldConflict] {
        match self {
            Self::Converged(_) => &[],
            Self::Conflicted(conflicts) => conflicts,
        }
    }
}

const ABSENT: &str = "<absent>";
const NONE: &str = "<none>";
const DELETED: &str = "<deleted>";

#[allow(clippy::ptr_arg)]
fn render_string(value: &String) -> String {
    value.clone()
}

fn render_opt_string(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| NONE.to_string())
}

fn render_opt_i64(value: &Option<i64>) -> String {
    value.map_or_else(|| NONE.to_string(), |number| number.to_string())
}

#[allow(clippy::ptr_arg)]
fn render_list(value: &Vec<String>) -> String {
    value.join(", ")
}

fn render_checklist(value: &[MergeChecklistItem]) -> String {
    value
        .iter()
        .map(|item| format!("- [{}] {}", if item.checked { "x" } else { " " }, item.text))
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_comments(value: &[MergeComment]) -> String {
    value
        .iter()
        .map(|comment| comment.body.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

#[allow(clippy::too_many_arguments)]
fn push_diff(
    diffs: &mut Vec<FieldDiff>,
    field: &str,
    status: DiffStatus,
    kind: Option<MergeConflictKind>,
    base: &str,
    local: &str,
    remote: &str,
    merged: Option<String>,
) {
    diffs.push(FieldDiff {
        field: field.to_string(),
        status,
        conflict_kind: kind,
        base: base.to_string(),
        local: local.to_string(),
        remote: remote.to_string(),
        merged,
    });
}

/// Three-way pick for one whole-value field. Returns the taken
/// value, or `None` after recording a `ValueDiverged` conflict.
#[allow(clippy::too_many_arguments)]
fn pick_field<T>(
    field: &'static str,
    base: Option<&T>,
    local: &T,
    remote: &T,
    render: fn(&T) -> String,
    resolutions: &BTreeMap<String, MergeSide>,
    conflicts: &mut Vec<FieldConflict>,
    diffs: &mut Vec<FieldDiff>,
) -> Option<T>
where
    T: Clone + PartialEq,
{
    let base_rendered = base.map_or_else(|| ABSENT.to_string(), render);
    let local_rendered = render(local);
    let remote_rendered = render(remote);
    if local == remote {
        let status = if base == Some(local) {
            DiffStatus::Base
        } else {
            DiffStatus::Converged
        };
        push_diff(
            diffs,
            field,
            status,
            None,
            &base_rendered,
            &local_rendered,
            &remote_rendered,
            Some(local_rendered.clone()),
        );
        return Some(local.clone());
    }
    if base.is_some_and(|value| value == local) {
        push_diff(
            diffs,
            field,
            DiffStatus::RemoteOnly,
            None,
            &base_rendered,
            &local_rendered,
            &remote_rendered,
            Some(remote_rendered.clone()),
        );
        return Some(remote.clone());
    }
    if base.is_some_and(|value| value == remote) {
        push_diff(
            diffs,
            field,
            DiffStatus::LocalOnly,
            None,
            &base_rendered,
            &local_rendered,
            &remote_rendered,
            Some(local_rendered.clone()),
        );
        return Some(local.clone());
    }
    match resolutions.get(field) {
        Some(MergeSide::Local) => {
            push_diff(
                diffs,
                field,
                DiffStatus::Converged,
                None,
                &base_rendered,
                &local_rendered,
                &remote_rendered,
                Some(local_rendered.clone()),
            );
            Some(local.clone())
        }
        Some(MergeSide::Remote) => {
            push_diff(
                diffs,
                field,
                DiffStatus::Converged,
                None,
                &base_rendered,
                &local_rendered,
                &remote_rendered,
                Some(remote_rendered.clone()),
            );
            Some(remote.clone())
        }
        None => {
            conflicts.push(FieldConflict {
                field: field.to_string(),
                kind: MergeConflictKind::ValueDiverged,
                base: base_rendered.clone(),
                local: local_rendered.clone(),
                remote: remote_rendered.clone(),
            });
            push_diff(
                diffs,
                field,
                DiffStatus::Conflict,
                Some(MergeConflictKind::ValueDiverged),
                &base_rendered,
                &local_rendered,
                &remote_rendered,
                None,
            );
            None
        }
    }
}

fn merged_status<T: PartialEq>(merged: &[T], base: &[T], local: &[T], remote: &[T]) -> DiffStatus {
    if merged == local && merged == remote {
        if merged == base {
            DiffStatus::Base
        } else {
            DiffStatus::Converged
        }
    } else if merged == local {
        DiffStatus::LocalOnly
    } else if merged == remote {
        DiffStatus::RemoteOnly
    } else {
        DiffStatus::Converged
    }
}

fn merge_checked(base: bool, local: bool, remote: bool) -> bool {
    if local == remote {
        local
    } else if local == base {
        remote
    } else {
        local
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SideState {
    Exact(usize),
    Edited(usize),
    Absent,
}

struct SideMatch {
    states: Vec<SideState>,
    /// Side items consumed by an exact match or an edit pairing.
    used: Vec<bool>,
}

fn match_side(base: &[MergeChecklistItem], side: &[MergeChecklistItem]) -> SideMatch {
    let mut used = vec![false; side.len()];
    let mut states = vec![SideState::Absent; base.len()];
    for (index, item) in base.iter().enumerate() {
        let identity = criterion_identity(&item.text);
        for (side_index, side_item) in side.iter().enumerate() {
            if !used[side_index] && criterion_identity(&side_item.text) == identity {
                states[index] = SideState::Exact(side_index);
                used[side_index] = true;
                break;
            }
        }
    }
    let unmatched_base: Vec<usize> = states
        .iter()
        .enumerate()
        .filter_map(|(index, state)| (*state == SideState::Absent).then_some(index))
        .collect();
    let unmatched_side: Vec<usize> = used
        .iter()
        .enumerate()
        .filter_map(|(index, taken)| (!*taken).then_some(index))
        .collect();
    // Pair leftover base items with leftover side items in order as
    // text edits, but only when both sides left the same count: a
    // lone addition beside a removal stays removal plus addition.
    // The pairing only changes outcomes when the other side touched
    // the base item, which is exactly the criterion-modified case.
    if !unmatched_base.is_empty() && unmatched_base.len() == unmatched_side.len() {
        for (position, base_index) in unmatched_base.iter().enumerate() {
            let side_index = unmatched_side[position];
            states[*base_index] = SideState::Edited(side_index);
            used[side_index] = true;
        }
    }
    SideMatch { states, used }
}

/// Merges one checklist by criterion identity. See the module docs
/// for the acceptance rule; both lists share this algorithm.
fn merge_checklist(
    base: &[MergeChecklistItem],
    local: &[MergeChecklistItem],
    remote: &[MergeChecklistItem],
) -> Result<Vec<MergeChecklistItem>, MergeConflictKind> {
    let local_match = match_side(base, local);
    let remote_match = match_side(base, remote);
    let mut result: Vec<MergeChecklistItem> = Vec::new();
    for (index, base_item) in base.iter().enumerate() {
        let local_state = local_match.states[index];
        let remote_state = remote_match.states[index];
        let merged = match (local_state, remote_state) {
            (SideState::Exact(li), SideState::Exact(ri)) => Some(MergeChecklistItem {
                text: base_item.text.clone(),
                checked: merge_checked(base_item.checked, local[li].checked, remote[ri].checked),
            }),
            (SideState::Edited(li), SideState::Exact(_)) => {
                if remote_match
                    .states
                    .get(index)
                    .is_some_and(|state| matches!(state, SideState::Exact(ri) if remote[*ri].checked != base_item.checked))
                {
                    return Err(MergeConflictKind::CriterionModified);
                }
                Some(local[li].clone())
            }
            (SideState::Exact(_), SideState::Edited(ri)) => {
                if local_match
                    .states
                    .get(index)
                    .is_some_and(|state| matches!(state, SideState::Exact(li) if local[*li].checked != base_item.checked))
                {
                    return Err(MergeConflictKind::CriterionModified);
                }
                Some(remote[ri].clone())
            }
            (SideState::Edited(li), SideState::Edited(ri)) => {
                if criterion_identity(&local[li].text) != criterion_identity(&remote[ri].text) {
                    return Err(MergeConflictKind::CriterionModified);
                }
                Some(MergeChecklistItem {
                    text: local[li].text.clone(),
                    checked: merge_checked(
                        base_item.checked,
                        local[li].checked,
                        remote[ri].checked,
                    ),
                })
            }
            (SideState::Edited(li), SideState::Absent) => Some(local[li].clone()),
            (SideState::Absent, SideState::Edited(ri)) => Some(remote[ri].clone()),
            (SideState::Exact(li), SideState::Absent) => {
                if local[li].checked != base_item.checked {
                    return Err(MergeConflictKind::CriterionModified);
                }
                None
            }
            (SideState::Absent, SideState::Exact(ri)) => {
                if remote[ri].checked != base_item.checked {
                    return Err(MergeConflictKind::CriterionModified);
                }
                None
            }
            (SideState::Absent, SideState::Absent) => None,
        };
        if let Some(item) = merged {
            result.push(item);
        }
    }
    for (side, side_match) in [(local, &local_match), (remote, &remote_match)] {
        for (side_index, item) in side.iter().enumerate() {
            if side_match.used[side_index] {
                continue;
            }
            let identity = criterion_identity(&item.text);
            if let Some(existing) = result
                .iter_mut()
                .find(|entry| criterion_identity(&entry.text) == identity)
            {
                existing.checked = existing.checked || item.checked;
            } else {
                result.push(item.clone());
            }
        }
    }
    Ok(result)
}

fn comment_additions(base: &[MergeComment], side: &[MergeComment]) -> Vec<MergeComment> {
    let mut used = vec![false; base.len()];
    let mut additions = Vec::new();
    for comment in side {
        let identity = comment_identity(comment);
        let mut matched = false;
        for (index, base_comment) in base.iter().enumerate() {
            if !used[index] && comment_identity(base_comment) == identity {
                used[index] = true;
                matched = true;
                break;
            }
        }
        if !matched {
            additions.push(comment.clone());
        }
    }
    additions
}

/// Unions comments by identity: base comments kept by both sides
/// survive in base order, then each side's additions follow once.
fn merge_comments(
    base: &[MergeComment],
    local: &[MergeComment],
    remote: &[MergeComment],
) -> Vec<MergeComment> {
    let mut local_counts: BTreeMap<String, usize> = BTreeMap::new();
    for comment in local {
        *local_counts.entry(comment_identity(comment)).or_default() += 1;
    }
    let mut remote_counts: BTreeMap<String, usize> = BTreeMap::new();
    for comment in remote {
        *remote_counts.entry(comment_identity(comment)).or_default() += 1;
    }
    let mut result: Vec<MergeComment> = Vec::new();
    for comment in base {
        let identity = comment_identity(comment);
        let local_left = local_counts.get(&identity).copied().unwrap_or(0);
        let remote_left = remote_counts.get(&identity).copied().unwrap_or(0);
        if local_left > 0 && remote_left > 0 {
            local_counts.insert(identity.clone(), local_left - 1);
            remote_counts.insert(identity, remote_left - 1);
            result.push(comment.clone());
        }
    }
    for addition in comment_additions(base, local)
        .into_iter()
        .chain(comment_additions(base, remote))
    {
        let identity = comment_identity(&addition);
        if !result
            .iter()
            .any(|entry| comment_identity(entry) == identity)
        {
            result.push(addition);
        }
    }
    result
}

struct MergeParts {
    diffs: Vec<FieldDiff>,
    conflicts: Vec<FieldConflict>,
    merged: Option<MergeTask>,
}

#[allow(clippy::too_many_arguments)]
fn merge_checklist_field(
    field: &'static str,
    base: &[MergeChecklistItem],
    local: &[MergeChecklistItem],
    remote: &[MergeChecklistItem],
    resolutions: &BTreeMap<String, MergeSide>,
    conflicts: &mut Vec<FieldConflict>,
    diffs: &mut Vec<FieldDiff>,
) -> Option<Vec<MergeChecklistItem>> {
    let base_rendered = render_checklist(base);
    let local_rendered = render_checklist(local);
    let remote_rendered = render_checklist(remote);
    match merge_checklist(base, local, remote) {
        Ok(merged) => {
            push_diff(
                diffs,
                field,
                merged_status(&merged, base, local, remote),
                None,
                &base_rendered,
                &local_rendered,
                &remote_rendered,
                Some(render_checklist(&merged)),
            );
            Some(merged)
        }
        Err(kind) => match resolutions.get(field) {
            Some(MergeSide::Local) => {
                push_diff(
                    diffs,
                    field,
                    DiffStatus::Converged,
                    None,
                    &base_rendered,
                    &local_rendered,
                    &remote_rendered,
                    Some(local_rendered.clone()),
                );
                Some(local.to_vec())
            }
            Some(MergeSide::Remote) => {
                push_diff(
                    diffs,
                    field,
                    DiffStatus::Converged,
                    None,
                    &base_rendered,
                    &local_rendered,
                    &remote_rendered,
                    Some(remote_rendered.clone()),
                );
                Some(remote.to_vec())
            }
            None => {
                conflicts.push(FieldConflict {
                    field: field.to_string(),
                    kind,
                    base: base_rendered.clone(),
                    local: local_rendered.clone(),
                    remote: remote_rendered.clone(),
                });
                push_diff(
                    diffs,
                    field,
                    DiffStatus::Conflict,
                    Some(kind),
                    &base_rendered,
                    &local_rendered,
                    &remote_rendered,
                    None,
                );
                None
            }
        },
    }
}

fn merge_present(
    base: Option<&MergeTask>,
    local: &MergeTask,
    remote: &MergeTask,
    resolutions: &BTreeMap<String, MergeSide>,
) -> MergeParts {
    let mut diffs: Vec<FieldDiff> = Vec::new();
    let mut conflicts: Vec<FieldConflict> = Vec::new();
    macro_rules! pick {
        ($field:literal, $access:ident, $render:ident) => {
            pick_field(
                $field,
                base.map(|task| &task.$access),
                &local.$access,
                &remote.$access,
                $render,
                resolutions,
                &mut conflicts,
                &mut diffs,
            )
        };
    }
    let title = pick!("title", title, render_string);
    let status = pick!("status", status, render_string);
    let priority = pick!("priority", priority, render_opt_string);
    let task_type = pick!("type", task_type, render_opt_string);
    let project = pick!("project", project, render_opt_string);
    let milestone = pick!("milestone", milestone, render_opt_string);
    let due_date = pick!("due_date", due_date, render_opt_string);
    let ordinal = pick!("ordinal", ordinal, render_opt_i64);
    let assignee = pick_field(
        "assignee",
        base.map(|task| &task.assignee),
        &local.assignee,
        &remote.assignee,
        render_list,
        resolutions,
        &mut conflicts,
        &mut diffs,
    );
    let labels = pick_field(
        "labels",
        base.map(|task| &task.labels),
        &local.labels,
        &remote.labels,
        render_list,
        resolutions,
        &mut conflicts,
        &mut diffs,
    );
    let dependencies = pick_field(
        "dependencies",
        base.map(|task| &task.dependencies),
        &local.dependencies,
        &remote.dependencies,
        render_list,
        resolutions,
        &mut conflicts,
        &mut diffs,
    );
    let references = pick_field(
        "references",
        base.map(|task| &task.references),
        &local.references,
        &remote.references,
        render_list,
        resolutions,
        &mut conflicts,
        &mut diffs,
    );
    let documentation = pick_field(
        "documentation",
        base.map(|task| &task.documentation),
        &local.documentation,
        &remote.documentation,
        render_list,
        resolutions,
        &mut conflicts,
        &mut diffs,
    );
    let modified_files = pick_field(
        "modified_files",
        base.map(|task| &task.modified_files),
        &local.modified_files,
        &remote.modified_files,
        render_list,
        resolutions,
        &mut conflicts,
        &mut diffs,
    );
    let description = pick!("description", description, render_string);
    let implementation_plan = pick!(
        "implementation_plan",
        implementation_plan,
        render_opt_string
    );
    let implementation_notes = pick!(
        "implementation_notes",
        implementation_notes,
        render_opt_string
    );
    let final_summary = pick!("final_summary", final_summary, render_opt_string);
    let empty: &[MergeChecklistItem] = &[];
    let acceptance_criteria = merge_checklist_field(
        FIELD_ACCEPTANCE_CRITERIA,
        base.map_or(empty, |task| &task.acceptance_criteria),
        &local.acceptance_criteria,
        &remote.acceptance_criteria,
        resolutions,
        &mut conflicts,
        &mut diffs,
    );
    let definition_of_done = merge_checklist_field(
        FIELD_DEFINITION_OF_DONE,
        base.map_or(empty, |task| &task.definition_of_done),
        &local.definition_of_done,
        &remote.definition_of_done,
        resolutions,
        &mut conflicts,
        &mut diffs,
    );
    let empty_comments: &[MergeComment] = &[];
    let base_comments = base.map_or(empty_comments, |task| &task.comments);
    let comments = merge_comments(base_comments, &local.comments, &remote.comments);
    push_diff(
        &mut diffs,
        FIELD_COMMENTS,
        merged_status(&comments, base_comments, &local.comments, &remote.comments),
        None,
        &render_comments(base_comments),
        &render_comments(&local.comments),
        &render_comments(&remote.comments),
        Some(render_comments(&comments)),
    );
    // When any conflict exists the defaults below are unreachable;
    // they keep assembly total without panicking on conflicted data.
    let merged = conflicts.is_empty().then(|| MergeTask {
        title: title.unwrap_or_default(),
        status: status.unwrap_or_default(),
        priority: priority.unwrap_or_default(),
        task_type: task_type.unwrap_or_default(),
        project: project.unwrap_or_default(),
        milestone: milestone.unwrap_or_default(),
        due_date: due_date.unwrap_or_default(),
        ordinal: ordinal.unwrap_or_default(),
        assignee: assignee.unwrap_or_default(),
        labels: labels.unwrap_or_default(),
        dependencies: dependencies.unwrap_or_default(),
        references: references.unwrap_or_default(),
        documentation: documentation.unwrap_or_default(),
        modified_files: modified_files.unwrap_or_default(),
        description: description.unwrap_or_default(),
        implementation_plan: implementation_plan.unwrap_or_default(),
        implementation_notes: implementation_notes.unwrap_or_default(),
        final_summary: final_summary.unwrap_or_default(),
        acceptance_criteria: acceptance_criteria.unwrap_or_default(),
        definition_of_done: definition_of_done.unwrap_or_default(),
        comments,
    });
    MergeParts {
        diffs,
        conflicts,
        merged,
    }
}

fn delete_vs_edit_conflict(base: &MergeTask, local: &MergeTask) -> FieldConflict {
    FieldConflict {
        field: FIELD_TASK.to_string(),
        kind: MergeConflictKind::DeleteVsEdit,
        base: base.title.clone(),
        local: local.title.clone(),
        remote: DELETED.to_string(),
    }
}

/// Merges `local` against the observed `remote` over the common
/// `base` (`None` base means both sides created the task; `None`
/// remote means the remote deleted it). No resolution is applied:
/// divergent fields conflict.
#[must_use]
pub fn merge_tasks(
    base: Option<&MergeTask>,
    local: &MergeTask,
    remote: Option<&MergeTask>,
) -> MergeOutcome {
    merge_tasks_with_resolutions(base, local, remote, &BTreeMap::new())
}

/// Merges like [`merge_tasks`], except fields named in
/// `resolutions` take the chosen side's value instead of
/// conflicting. Fields not named still conflict when divergent, so
/// a partial resolution never publishes half-decided silently: the
/// outcome stays conflicted until every divergent field resolves.
#[must_use]
pub fn merge_tasks_with_resolutions(
    base: Option<&MergeTask>,
    local: &MergeTask,
    remote: Option<&MergeTask>,
    resolutions: &BTreeMap<String, MergeSide>,
) -> MergeOutcome {
    match remote {
        None => match base {
            None => MergeOutcome::Converged(Some(Box::new(local.clone()))),
            Some(base_task) => {
                if local == base_task {
                    MergeOutcome::Converged(None)
                } else {
                    MergeOutcome::Conflicted(vec![delete_vs_edit_conflict(base_task, local)])
                }
            }
        },
        Some(remote_task) => {
            let parts = merge_present(base, local, remote_task, resolutions);
            match parts.merged {
                Some(merged) => MergeOutcome::Converged(Some(Box::new(merged))),
                None => MergeOutcome::Conflicted(parts.conflicts),
            }
        }
    }
}

/// Explains one three-way comparison field by field, with the
/// rendered values of all three versions and the merged value
/// where the field converges. A remote deletion facing a local
/// edit reports a single `task` field conflict.
#[must_use]
pub fn diff_fields(
    base: Option<&MergeTask>,
    local: &MergeTask,
    remote: Option<&MergeTask>,
) -> Vec<FieldDiff> {
    match remote {
        None => {
            let (status, kind, base_rendered, merged) = match base {
                None => (
                    DiffStatus::LocalOnly,
                    None,
                    ABSENT.to_string(),
                    Some(local.title.clone()),
                ),
                Some(base_task) if local == base_task => (
                    DiffStatus::RemoteOnly,
                    None,
                    base_task.title.clone(),
                    Some(ABSENT.to_string()),
                ),
                Some(base_task) => (
                    DiffStatus::Conflict,
                    Some(MergeConflictKind::DeleteVsEdit),
                    base_task.title.clone(),
                    None,
                ),
            };
            vec![FieldDiff {
                field: FIELD_TASK.to_string(),
                status,
                conflict_kind: kind,
                base: base_rendered,
                local: local.title.clone(),
                remote: DELETED.to_string(),
                merged,
            }]
        }
        Some(remote_task) => merge_present(base, local, remote_task, &BTreeMap::new()).diffs,
    }
}

/// Tasks inside a dependency cycle of an already-merged graph.
/// `graph` maps each task ID to the dependency IDs it points at;
/// edges to IDs outside the graph cannot close a cycle here.
/// Deterministic: traversal follows the map's sorted order.
#[must_use]
pub fn cyclic_dependencies(graph: &BTreeMap<String, Vec<String>>) -> BTreeSet<String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mark {
        Visiting,
        Done,
    }
    fn visit(
        node: &str,
        graph: &BTreeMap<String, Vec<String>>,
        marks: &mut BTreeMap<String, Mark>,
        stack: &mut Vec<String>,
        cyclic: &mut BTreeSet<String>,
    ) {
        marks.insert(node.to_string(), Mark::Visiting);
        stack.push(node.to_string());
        if let Some(edges) = graph.get(node) {
            for next in edges.clone() {
                if !graph.contains_key(&next) {
                    continue;
                }
                match marks.get(&next) {
                    Some(Mark::Visiting) => {
                        if let Some(position) = stack.iter().position(|entry| entry == &next) {
                            cyclic.extend(stack[position..].iter().cloned());
                        }
                    }
                    Some(Mark::Done) => {}
                    None => visit(&next, graph, marks, stack, cyclic),
                }
            }
        }
        stack.pop();
        marks.insert(node.to_string(), Mark::Done);
    }
    let mut marks: BTreeMap<String, Mark> = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut cyclic: BTreeSet<String> = BTreeSet::new();
    for node in graph.keys() {
        if !marks.contains_key(node) {
            visit(node, graph, &mut marks, &mut stack, &mut cyclic);
        }
    }
    cyclic
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_task() -> MergeTask {
        MergeTask {
            title: "Alpha".to_string(),
            status: "To Do".to_string(),
            acceptance_criteria: vec![
                MergeChecklistItem {
                    text: "criterion one".to_string(),
                    checked: false,
                },
                MergeChecklistItem {
                    text: "criterion two".to_string(),
                    checked: false,
                },
            ],
            comments: vec![MergeComment {
                author: Some("alice".to_string()),
                created_date: "2026-01-02 10:00".to_string(),
                body: "base note".to_string(),
            }],
            ..MergeTask::default()
        }
    }

    fn comment(author: &str, date: &str, body: &str) -> MergeComment {
        MergeComment {
            author: Some(author.to_string()),
            created_date: date.to_string(),
            body: body.to_string(),
        }
    }

    fn converged(outcome: &MergeOutcome) -> Option<MergeTask> {
        match outcome {
            MergeOutcome::Converged(task) => task.as_deref().cloned(),
            MergeOutcome::Conflicted(conflicts) => {
                panic!("expected converged, got conflicts: {conflicts:?}")
            }
        }
    }

    #[test]
    fn distinct_fields_converge_without_a_winner() {
        let base = base_task();
        let mut local = base.clone();
        local.title = "Beta".to_string();
        let mut remote = base.clone();
        remote.status = "In Progress".to_string();
        let merged = converged(&merge_tasks(Some(&base), &local, Some(&remote))).expect("present");
        assert_eq!(merged.title, "Beta");
        assert_eq!(merged.status, "In Progress");
        let diffs = diff_fields(Some(&base), &local, Some(&remote));
        let title = diffs.iter().find(|d| d.field == "title").expect("title");
        assert_eq!(title.status, DiffStatus::LocalOnly);
        assert_eq!(title.base, "Alpha");
        assert_eq!(title.local, "Beta");
        assert_eq!(title.remote, "Alpha");
        assert_eq!(title.merged.as_deref(), Some("Beta"));
        let status = diffs.iter().find(|d| d.field == "status").expect("status");
        assert_eq!(status.status, DiffStatus::RemoteOnly);
        assert_eq!(status.merged.as_deref(), Some("In Progress"));
    }

    #[test]
    fn two_edits_of_same_title_show_all_three_versions() {
        let base = base_task();
        let mut local = base.clone();
        local.title = "Beta".to_string();
        let mut remote = base.clone();
        remote.title = "Gamma".to_string();
        let outcome = merge_tasks(Some(&base), &local, Some(&remote));
        assert!(!outcome.is_converged());
        let conflicts = outcome.conflicts();
        assert_eq!(conflicts.len(), 1);
        let conflict = &conflicts[0];
        assert_eq!(conflict.field, "title");
        assert_eq!(conflict.kind, MergeConflictKind::ValueDiverged);
        assert_eq!(conflict.base, "Alpha");
        assert_eq!(conflict.local, "Beta");
        assert_eq!(conflict.remote, "Gamma");
        let diffs = diff_fields(Some(&base), &local, Some(&remote));
        let title = diffs.iter().find(|d| d.field == "title").expect("title");
        assert_eq!(title.status, DiffStatus::Conflict);
        assert_eq!(title.conflict_kind, Some(MergeConflictKind::ValueDiverged));
        assert_eq!(title.merged, None);
    }

    #[test]
    fn comments_with_identity_converge_as_a_union() {
        let base = base_task();
        let shared = comment("alice", "2026-01-03 10:00", "shared note");
        let mut local = base.clone();
        local
            .comments
            .push(comment("alice", "2026-01-03 11:00", "local note"));
        local.comments.push(shared.clone());
        let mut remote = base.clone();
        remote
            .comments
            .push(comment("bob", "2026-01-03 12:00", "remote note"));
        remote.comments.push(shared);
        let merged = converged(&merge_tasks(Some(&base), &local, Some(&remote))).expect("present");
        let bodies: Vec<&str> = merged.comments.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(
            bodies,
            vec!["base note", "local note", "shared note", "remote note"]
        );
        // Remote authorship survives the merge untouched.
        let remote_note = merged
            .comments
            .iter()
            .find(|c| c.body == "remote note")
            .expect("remote note");
        assert_eq!(remote_note.author.as_deref(), Some("bob"));
        assert_eq!(remote_note.created_date, "2026-01-03 12:00");
    }

    #[test]
    fn deletion_over_edit_blocks_but_over_unchanged_converges() {
        let base = base_task();
        let mut local = base.clone();
        local.title = "Beta".to_string();
        let outcome = merge_tasks(Some(&base), &local, None);
        let conflicts = outcome.conflicts();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].field, FIELD_TASK);
        assert_eq!(conflicts[0].kind, MergeConflictKind::DeleteVsEdit);
        assert_eq!(conflicts[0].remote, "<deleted>");
        // Unchanged local accepts the deletion.
        let outcome = merge_tasks(Some(&base), &base, None);
        assert_eq!(outcome, MergeOutcome::Converged(None));
        // No remote at all with no local base: local creation stands.
        let outcome = merge_tasks(None, &local, None);
        assert_eq!(converged(&outcome), Some(local.clone()));
    }

    #[test]
    fn acceptance_of_a_modified_criterion_conflicts() {
        let base = base_task();
        // Local checks criterion one; remote edits its text.
        let mut local = base.clone();
        local.acceptance_criteria[0].checked = true;
        let mut remote = base.clone();
        remote.acceptance_criteria[0].text = "criterion one revised".to_string();
        let outcome = merge_tasks(Some(&base), &local, Some(&remote));
        let conflicts = outcome.conflicts();
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].field, FIELD_ACCEPTANCE_CRITERIA);
        assert_eq!(conflicts[0].kind, MergeConflictKind::CriterionModified);
        assert!(conflicts[0].base.contains("criterion one"));
        assert!(conflicts[0].local.contains("[x] criterion one"));
        assert!(conflicts[0].remote.contains("criterion one revised"));

        // Check alone converges when the other side leaves text alone.
        let merged =
            converged(&merge_tasks(Some(&base), &local, Some(&base.clone()))).expect("present");
        assert!(merged.acceptance_criteria[0].checked);
        assert_eq!(merged.acceptance_criteria[0].text, "criterion one");

        // Text edit alone converges and does not inherit a check.
        let merged = converged(&merge_tasks(Some(&base), &base, Some(&remote))).expect("present");
        assert_eq!(merged.acceptance_criteria[0].text, "criterion one revised");
        assert!(!merged.acceptance_criteria[0].checked);

        // Both sides edit the same criterion differently: conflict.
        let mut local_edit = base.clone();
        local_edit.acceptance_criteria[0].text = "local wording".to_string();
        let outcome = merge_tasks(Some(&base), &local_edit, Some(&remote));
        assert_eq!(
            outcome.conflicts()[0].kind,
            MergeConflictKind::CriterionModified
        );
    }

    #[test]
    fn checklist_additions_from_both_sides_union() {
        let base = base_task();
        let mut local = base.clone();
        local.acceptance_criteria.push(MergeChecklistItem {
            text: "local criterion".to_string(),
            checked: false,
        });
        let mut remote = base.clone();
        remote.acceptance_criteria.push(MergeChecklistItem {
            text: "remote criterion".to_string(),
            checked: true,
        });
        let merged = converged(&merge_tasks(Some(&base), &local, Some(&remote))).expect("present");
        let texts: Vec<&str> = merged
            .acceptance_criteria
            .iter()
            .map(|item| item.text.as_str())
            .collect();
        assert_eq!(
            texts,
            vec![
                "criterion one",
                "criterion two",
                "local criterion",
                "remote criterion"
            ]
        );
        assert!(merged.acceptance_criteria[3].checked);
    }

    #[test]
    fn resolution_picks_a_side_and_partial_resolution_stays_conflicted() {
        let base = base_task();
        let mut local = base.clone();
        local.title = "Beta".to_string();
        local.status = "Local Status".to_string();
        // Rename the status the way the pipeline accepts it.
        local.status = "Done".to_string();
        let mut remote = base.clone();
        remote.title = "Gamma".to_string();
        remote.status = "In Progress".to_string();
        let mut resolutions = BTreeMap::new();
        resolutions.insert("title".to_string(), MergeSide::Local);
        let outcome =
            merge_tasks_with_resolutions(Some(&base), &local, Some(&remote), &resolutions);
        assert!(!outcome.is_converged());
        assert_eq!(outcome.conflicts().len(), 1);
        assert_eq!(outcome.conflicts()[0].field, "status");
        resolutions.insert("status".to_string(), MergeSide::Remote);
        let merged = converged(&merge_tasks_with_resolutions(
            Some(&base),
            &local,
            Some(&remote),
            &resolutions,
        ))
        .expect("present");
        assert_eq!(merged.title, "Beta");
        assert_eq!(merged.status, "In Progress");
    }

    #[test]
    fn cyclic_dependencies_report_cycle_members_only() {
        let graph: BTreeMap<String, Vec<String>> = [
            ("TASK-1".to_string(), vec!["TASK-2".to_string()]),
            ("TASK-2".to_string(), vec!["TASK-1".to_string()]),
            ("TASK-3".to_string(), vec!["TASK-1".to_string()]),
            ("TASK-4".to_string(), vec![]),
            ("TASK-5".to_string(), vec!["TASK-6".to_string()]),
        ]
        .into_iter()
        .collect();
        let cyclic = cyclic_dependencies(&graph);
        assert_eq!(
            cyclic,
            BTreeSet::from(["TASK-1".to_string(), "TASK-2".to_string()])
        );
        // A self-loop is a cycle of one.
        let self_graph: BTreeMap<String, Vec<String>> =
            [("TASK-9".to_string(), vec!["TASK-9".to_string()])]
                .into_iter()
                .collect();
        assert_eq!(
            cyclic_dependencies(&self_graph),
            BTreeSet::from(["TASK-9".to_string()])
        );
    }
}
