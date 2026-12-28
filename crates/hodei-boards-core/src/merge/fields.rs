//! Whole-value field picks and the comment union for the merge
//! (HDB-188): `pick_field` decides one scalar or list field over
//! base/local/remote, and `merge_comments` unions comments by
//! identity. Checklist fields live in `super::checklist`; this
//! module never decides checklist acceptance.

use std::collections::BTreeMap;

use super::conflicts::{push_diff, ABSENT};
use super::{
    comment_identity, DiffStatus, FieldConflict, FieldDiff, MergeComment, MergeConflictKind,
    MergeSide,
};

/// Three-way pick for one whole-value field. Returns the taken
/// value, or `None` after recording a `ValueDiverged` conflict.
#[allow(clippy::too_many_arguments)]
pub(super) fn pick_field<T>(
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
pub(super) fn merge_comments(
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
