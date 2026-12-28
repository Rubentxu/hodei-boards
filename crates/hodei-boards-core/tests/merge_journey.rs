//! Characterization of the deletion-versus-edit and cycle journeys
//! through the public API only (HDB-188): a remote deletion facing
//! a local edit must stay a `DeleteVsEdit` conflict while the same
//! deletion over an unchanged local converges to deleted, removing
//! a checklist item in front of a check applied on the other side
//! must conflict as `CriterionModified` while the same removal over
//! an unchanged item converges, and a dependency cycle must report
//! only the tasks inside the cycle, never the rest of the graph.
//! This file pins, before `merge.rs` is split into the private
//! `fields`, `checklist`, `dependencies` and `conflicts` submodules
//! behind its facade, the visible outcomes of those journeys; the
//! refactor must keep every assertion here green unchanged.

use std::collections::{BTreeMap, BTreeSet};

use hodei_boards_core::merge::{
    cyclic_dependencies, diff_fields, merge_tasks, DiffStatus, MergeChecklistItem, MergeComment,
    MergeConflictKind, MergeOutcome, MergeTask, FIELD_ACCEPTANCE_CRITERIA, FIELD_TASK,
};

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

fn converged_present(outcome: &MergeOutcome) -> MergeTask {
    match outcome {
        MergeOutcome::Converged(Some(task)) => (**task).clone(),
        other => panic!("expected a converged present task, got {other:?}"),
    }
}

#[test]
fn remote_deletion_converges_over_unchanged_local_and_conflicts_over_edit() {
    let base = base_task();

    // Unchanged local accepts the remote deletion.
    let outcome = merge_tasks(Some(&base), &base, None);
    assert_eq!(outcome, MergeOutcome::Converged(None));
    let diffs = diff_fields(Some(&base), &base, None);
    assert_eq!(diffs.len(), 1);
    assert_eq!(diffs[0].field, FIELD_TASK);
    assert_eq!(diffs[0].status, DiffStatus::RemoteOnly);
    assert_eq!(diffs[0].conflict_kind, None);
    assert_eq!(diffs[0].remote, "<deleted>");
    assert_eq!(diffs[0].merged.as_deref(), Some("<absent>"));

    // A local edit in front of the same deletion conflicts and
    // picks no winner: base, local and remote stay visible.
    let mut local = base.clone();
    local.title = "Beta".to_string();
    let outcome = merge_tasks(Some(&base), &local, None);
    assert!(!outcome.is_converged());
    let conflicts = outcome.conflicts();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(conflicts[0].field, FIELD_TASK);
    assert_eq!(conflicts[0].kind, MergeConflictKind::DeleteVsEdit);
    assert_eq!(conflicts[0].base, "Alpha");
    assert_eq!(conflicts[0].local, "Beta");
    assert_eq!(conflicts[0].remote, "<deleted>");
    let diffs = diff_fields(Some(&base), &local, None);
    assert_eq!(diffs.len(), 1);
    assert_eq!(diffs[0].status, DiffStatus::Conflict);
    assert_eq!(
        diffs[0].conflict_kind,
        Some(MergeConflictKind::DeleteVsEdit)
    );
    assert_eq!(diffs[0].merged, None);

    // No common base: the local creation stands over no remote.
    let outcome = merge_tasks(None, &local, None);
    assert_eq!(converged_present(&outcome), local);
    let diffs = diff_fields(None, &local, None);
    assert_eq!(diffs[0].status, DiffStatus::LocalOnly);
    assert_eq!(diffs[0].merged.as_deref(), Some("Beta"));
}

#[test]
fn checklist_removal_facing_a_check_conflicts_and_facing_unchanged_converges() {
    let base = base_task();
    let mut remote = base.clone();
    remote.acceptance_criteria.remove(0);

    // Local checked the criterion the remote removed: conflict.
    let mut local = base.clone();
    local.acceptance_criteria[0].checked = true;
    let outcome = merge_tasks(Some(&base), &local, Some(&remote));
    assert!(!outcome.is_converged());
    let conflicts = outcome.conflicts();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(conflicts[0].field, FIELD_ACCEPTANCE_CRITERIA);
    assert_eq!(conflicts[0].kind, MergeConflictKind::CriterionModified);
    assert!(conflicts[0].local.contains("[x] criterion one"));
    assert!(!conflicts[0].remote.contains("criterion one"));
    let diffs = diff_fields(Some(&base), &local, Some(&remote));
    let field = diffs
        .iter()
        .find(|d| d.field == FIELD_ACCEPTANCE_CRITERIA)
        .expect("acceptance criteria diff");
    assert_eq!(field.status, DiffStatus::Conflict);
    assert_eq!(
        field.conflict_kind,
        Some(MergeConflictKind::CriterionModified)
    );
    assert_eq!(field.merged, None);

    // The same removal over an unchanged local converges: the
    // criterion disappears and the rest of the checklist remains.
    let merged = converged_present(&merge_tasks(Some(&base), &base, Some(&remote)));
    assert_eq!(merged.acceptance_criteria.len(), 1);
    assert_eq!(merged.acceptance_criteria[0].text, "criterion two");

    // Removal facing a text edit on the other side converges to
    // the edited item; the check state is never inherited.
    let mut local_edit = base.clone();
    local_edit.acceptance_criteria[0].text = "criterion one revised".to_string();
    let merged = converged_present(&merge_tasks(Some(&base), &local_edit, Some(&remote)));
    assert_eq!(merged.acceptance_criteria.len(), 2);
    assert_eq!(merged.acceptance_criteria[0].text, "criterion one revised");
    assert!(!merged.acceptance_criteria[0].checked);
}

#[test]
fn cycle_reports_only_cycle_members_not_the_rest_of_the_graph() {
    let graph: BTreeMap<String, Vec<String>> = [
        ("TASK-1".to_string(), vec!["TASK-2".to_string()]),
        ("TASK-2".to_string(), vec!["TASK-1".to_string()]),
        // Feeds the cycle but is not part of it.
        ("TASK-3".to_string(), vec!["TASK-1".to_string()]),
        ("TASK-4".to_string(), Vec::new()),
        // Acyclic chain beside the cycle.
        ("TASK-5".to_string(), vec!["TASK-6".to_string()]),
        ("TASK-6".to_string(), Vec::new()),
        // Edge to an ID outside the graph cannot close a cycle.
        ("TASK-7".to_string(), vec!["TASK-EXT".to_string()]),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        cyclic_dependencies(&graph),
        BTreeSet::from(["TASK-1".to_string(), "TASK-2".to_string()])
    );

    // A self-loop is a cycle of one, and its feeder stays out.
    let self_graph: BTreeMap<String, Vec<String>> = [
        ("TASK-9".to_string(), vec!["TASK-9".to_string()]),
        ("TASK-10".to_string(), vec!["TASK-9".to_string()]),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        cyclic_dependencies(&self_graph),
        BTreeSet::from(["TASK-9".to_string()])
    );

    // Without any cycle the report is empty, not the whole graph.
    let acyclic: BTreeMap<String, Vec<String>> = [
        ("TASK-1".to_string(), vec!["TASK-2".to_string()]),
        ("TASK-2".to_string(), vec!["TASK-3".to_string()]),
        ("TASK-3".to_string(), Vec::new()),
    ]
    .into_iter()
    .collect();
    assert!(cyclic_dependencies(&acyclic).is_empty());
}
