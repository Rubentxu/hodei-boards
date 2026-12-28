//! Checklist merge by criterion identity (HDB-188): items match
//! base entries by normalized-text hash, a check facing a text
//! edit conflicts as `CriterionModified`, and additions from
//! both sides union. Whole-value fields live in
//! `super::fields`; this module owns only the checklist rule.

use std::collections::BTreeMap;

use crate::evidence::criterion_identity;

use super::conflicts::{merged_status, push_diff, render_checklist};
use super::{
    DiffStatus, FieldConflict, FieldDiff, MergeChecklistItem, MergeConflictKind, MergeSide,
};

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

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_checklist_field(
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
