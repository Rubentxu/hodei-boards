//! Shared rendering and diff/conflict recording for the merge
//! (HDB-188): the rendered three-version value strings and the
//! `FieldDiff` / `FieldConflict` builders every field step
//! records through, so the wording of a rendered value lives in
//! exactly one place.

use super::{
    DiffStatus, FieldConflict, FieldDiff, MergeChecklistItem, MergeComment, MergeConflictKind,
    MergeTask, FIELD_TASK,
};

pub(super) const ABSENT: &str = "<absent>";
pub(super) const NONE: &str = "<none>";
pub(super) const DELETED: &str = "<deleted>";

#[allow(clippy::ptr_arg)]
pub(super) fn render_string(value: &String) -> String {
    value.clone()
}

pub(super) fn render_opt_string(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| NONE.to_string())
}

pub(super) fn render_opt_i64(value: &Option<i64>) -> String {
    value.map_or_else(|| NONE.to_string(), |number| number.to_string())
}

#[allow(clippy::ptr_arg)]
pub(super) fn render_list(value: &Vec<String>) -> String {
    value.join(", ")
}

pub(super) fn render_checklist(value: &[MergeChecklistItem]) -> String {
    value
        .iter()
        .map(|item| format!("- [{}] {}", if item.checked { "x" } else { " " }, item.text))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn render_comments(value: &[MergeComment]) -> String {
    value
        .iter()
        .map(|comment| comment.body.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_diff(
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

pub(super) fn merged_status<T: PartialEq>(
    merged: &[T],
    base: &[T],
    local: &[T],
    remote: &[T],
) -> DiffStatus {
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

pub(super) fn delete_vs_edit_conflict(base: &MergeTask, local: &MergeTask) -> FieldConflict {
    FieldConflict {
        field: FIELD_TASK.to_string(),
        kind: MergeConflictKind::DeleteVsEdit,
        base: base.title.clone(),
        local: local.title.clone(),
        remote: DELETED.to_string(),
    }
}
