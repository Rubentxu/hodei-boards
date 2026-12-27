//! HDB-100 (DIST-HIS1) journey over the public core API: two
//! sessions consult which operation and revision changed a
//! criterion inside their authorized scope (a foreign session
//! sees an anonymous withheld count and no content at all);
//! publishing only the chosen lot leaves every other pending
//! change independent and warns before publishing when a
//! dependency is missing; and a draft saved before a remote
//! change restores afterwards with the diff recomputed against
//! the new revision, conflicts shown, and neither side
//! overwritten.

use hodei_boards_core::{
    apply_operation_batch_plan, build_field_history, criterion_identity, plan_operation_batch,
    restore_recoverable_draft, save_recoverable_draft, DiffStatus, HistoryError,
    HistoryOperationInput, MergeChecklistItem, MergeTask, PendingOperationInput,
};

fn recorded_history() -> Vec<HistoryOperationInput> {
    vec![
        HistoryOperationInput {
            operation_id: "op-add-widget".to_string(),
            receipt_id: Some("rcpt-add-widget".to_string()),
            sequence: 1,
            scope: "acme/proj".to_string(),
            field: "acceptance_criteria".to_string(),
            revision_before: "rev-1".to_string(),
            revision_after: "rev-2".to_string(),
            previous_text: None,
            current_text: Some("The widget renders within 100 ms".to_string()),
            previous_checked: None,
            current_checked: Some(false),
        },
        HistoryOperationInput {
            operation_id: "op-tighten-widget".to_string(),
            receipt_id: Some("rcpt-tighten-widget".to_string()),
            sequence: 2,
            scope: "acme/proj".to_string(),
            field: "acceptance_criteria".to_string(),
            revision_before: "rev-2".to_string(),
            revision_after: "rev-3".to_string(),
            previous_text: Some("The widget renders within 100 ms".to_string()),
            current_text: Some("The widget renders within 50 ms".to_string()),
            previous_checked: Some(false),
            current_checked: Some(false),
        },
        HistoryOperationInput {
            operation_id: "op-secret-retitle".to_string(),
            receipt_id: Some("rcpt-secret-retitle".to_string()),
            sequence: 3,
            scope: "other/proj".to_string(),
            field: "acceptance_criteria".to_string(),
            revision_before: "rev-9".to_string(),
            revision_after: "rev-10".to_string(),
            previous_text: Some("classified wording".to_string()),
            current_text: Some("reworded elsewhere".to_string()),
            previous_checked: Some(false),
            current_checked: Some(true),
        },
    ]
}

#[test]
fn two_sessions_query_criterion_provenance_only_inside_authorized_scope() {
    let operations = recorded_history();

    // Session A is authorized for acme/proj: it can attribute
    // the current criterion text to op-tighten-widget at rev-3,
    // with its receipt, and trace the text it replaced to rev-2.
    let session_a = build_field_history(&operations, &["acme/proj".to_string()])
        .expect("session A builds its history");
    assert_eq!(session_a.status, "present");
    assert_eq!(session_a.withheld_operations, 1);
    let current_hash = criterion_identity("The widget renders within 50 ms");
    let hits = session_a.entries_for_criterion_hash(&current_hash);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].operation_id, "op-tighten-widget");
    assert_eq!(hits[0].revision_before, "rev-2");
    assert_eq!(hits[0].revision_after, "rev-3");
    assert_eq!(hits[0].receipt_id.as_deref(), Some("rcpt-tighten-widget"));

    // The replaced text traces back to the operation that
    // introduced it: add at rev-2, then replaced at rev-3.
    let previous_hash = criterion_identity("The widget renders within 100 ms");
    let chain = session_a.entries_for_criterion_hash(&previous_hash);
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0].operation_id, "op-add-widget");
    assert_eq!(chain[0].revision_after, "rev-2");
    assert_eq!(chain[1].operation_id, "op-tighten-widget");
    assert_eq!(chain[1].revision_after, "rev-3");
    let encoded_a = serde_json::to_string(&session_a).expect("encode session A history");
    assert!(!encoded_a.contains("op-secret-retitle"));
    assert!(!encoded_a.contains("classified wording"));
    assert!(!encoded_a.contains("rev-10"));

    // Session B holds no acme/proj scope: the same recorded
    // slice answers not-visible with an anonymous count only.
    let session_b = build_field_history(&operations, &["unrelated".to_string()])
        .expect("session B builds its history");
    assert_eq!(session_b.status, "not-visible");
    assert!(session_b.entries.is_empty());
    assert_eq!(session_b.withheld_operations, 3);
    let encoded_b = serde_json::to_string(&session_b).expect("encode session B history");
    for leaked in [
        "op-add-widget",
        "op-tighten-widget",
        "rcpt-tighten-widget",
        "50 ms",
        "rev-3",
    ] {
        assert!(!encoded_b.contains(leaked), "session B leaked {leaked}");
    }

    // Session C is authorized for the other scope instead: it
    // sees its own attribution and none of session A's.
    let session_c = build_field_history(&operations, &["other/proj".to_string()])
        .expect("session C builds its history");
    assert_eq!(session_c.status, "present");
    assert_eq!(session_c.withheld_operations, 2);
    assert_eq!(session_c.entries.len(), 1);
    assert_eq!(session_c.entries[0].operation_id, "op-secret-retitle");
}

fn pending_operation(id: &str, depends_on: &[&str]) -> PendingOperationInput {
    PendingOperationInput {
        operation_id: id.to_string(),
        depends_on: depends_on
            .iter()
            .map(|dependency| dependency.to_string())
            .collect(),
    }
}

#[test]
fn publishing_only_the_chosen_lot_leaves_the_rest_intact_and_warns_on_missing_dependency() {
    let pending = vec![
        pending_operation("op-a", &[]),
        pending_operation("op-b", &["op-a"]),
        pending_operation("op-c", &["op-b"]),
        pending_operation("op-d", &[]),
    ];
    let pending_before = pending.clone();

    // Choosing op-c alone warns before publishing: op-b is not
    // in the lot and not already published.
    let blocked = plan_operation_batch(&pending, &["op-c".to_string()], &[])
        .expect("blocked plan still describes the warning");
    assert_eq!(blocked.status, "blocked-missing-dependency");
    assert!(!blocked.publishable);
    assert_eq!(blocked.missing_dependencies[0].operation_id, "op-c");
    assert_eq!(blocked.missing_dependencies[0].depends_on, "op-b");
    assert_eq!(
        apply_operation_batch_plan(&pending, &blocked),
        Err(HistoryError::NotPublishable)
    );

    // Choosing op-a + op-b publishes exactly that lot, in
    // dependency order, and leaves op-c and op-d independent
    // and byte-for-byte the operations they were.
    let plan = plan_operation_batch(&pending, &["op-b".to_string(), "op-a".to_string()], &[])
        .expect("ready plan builds");
    assert!(plan.publishable);
    assert_eq!(
        plan.publish
            .iter()
            .map(|operation| operation.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op-a", "op-b"]
    );
    let (published, remaining) =
        apply_operation_batch_plan(&pending, &plan).expect("ready plan applies");
    assert_eq!(published, plan.publish);
    assert_eq!(remaining, plan.remaining);
    assert_eq!(
        remaining,
        vec![
            pending_operation("op-c", &["op-b"]),
            pending_operation("op-d", &[]),
        ]
    );
    assert_eq!(pending, pending_before, "planning mutated the pending set");
}

fn merge_task(title: &str, criteria: &[(&str, bool)]) -> MergeTask {
    MergeTask {
        title: title.to_string(),
        acceptance_criteria: criteria
            .iter()
            .map(|(text, checked)| MergeChecklistItem {
                text: text.to_string(),
                checked: *checked,
            })
            .collect(),
        ..MergeTask::default()
    }
}

#[test]
fn draft_saved_before_a_remote_change_restores_with_recomputed_diff_and_conflicts() {
    let base = merge_task(
        "Widget work",
        &[
            ("The widget renders within 100 ms", false),
            ("The widget fits the layout", false),
        ],
    );
    let mut edited = base.clone();
    edited.acceptance_criteria[0].checked = true;

    // Save the draft, then round-trip it as an adapter would
    // across a restart before restoring.
    let draft = save_recoverable_draft(
        "draft-widget",
        "acme/proj",
        "rev-1",
        base.clone(),
        edited.clone(),
        1_900_000_000,
    )
    .expect("draft saves");
    let stored = serde_json::to_string(&draft).expect("draft serializes");
    let recovered: hodei_boards_core::RecoverableDraft =
        serde_json::from_str(&stored).expect("draft recovers verbatim");
    assert_eq!(recovered, draft);

    // The remote moved to rev-2 and edited the very criterion
    // the draft checked.
    let mut remote = base.clone();
    remote.acceptance_criteria[0].text = "The widget renders within 50 ms".to_string();
    let remote_before = remote.clone();

    let restored = restore_recoverable_draft(&recovered, &remote, "rev-2")
        .expect("restore recomputes against the new revision");
    assert_eq!(restored.base_revision, "rev-1");
    assert_eq!(restored.remote_revision, "rev-2");
    assert_eq!(restored.status, "conflicts");
    assert!(restored.restored.is_none());
    assert_eq!(restored.conflicts.len(), 1);
    assert_eq!(restored.conflicts[0].field, "acceptance_criteria");
    assert!(
        restored.conflicts[0].remote.contains("50 ms"),
        "conflict shows the new remote value: {}",
        restored.conflicts[0].remote
    );
    let criterion_diff = restored
        .diffs
        .iter()
        .find(|diff| diff.field == "acceptance_criteria")
        .expect("diff was recomputed against rev-2");
    assert_eq!(criterion_diff.status, DiffStatus::Conflict);
    assert!(criterion_diff.remote.contains("50 ms"));
    assert!(criterion_diff.merged.is_none());

    // Nothing was overwritten: the remote is untouched, the
    // recovered draft still holds the user's edit, and the
    // restore outcome says so explicitly.
    assert_eq!(remote, remote_before);
    assert_eq!(recovered.edited, edited);
    assert_eq!(restored.retained_edited, edited);
    assert!(!restored.overwrites_remote);
    assert!(!restored.overwrites_draft);
}

#[test]
fn draft_restores_cleanly_when_the_remote_moved_elsewhere() {
    let base = merge_task("Widget work", &[("Criterion A", false)]);
    let mut edited = base.clone();
    edited.acceptance_criteria[0].checked = true;
    let draft = save_recoverable_draft(
        "draft-widget-2",
        "acme/proj",
        "rev-1",
        base.clone(),
        edited,
        1_900_000_000,
    )
    .expect("draft saves");

    let mut remote = base;
    remote.title = "Widget work (retitled remotely)".to_string();
    let restored =
        restore_recoverable_draft(&draft, &remote, "rev-2").expect("restore against rev-2 builds");
    assert_eq!(restored.status, "rebased");
    assert!(restored.conflicts.is_empty());
    let candidate = restored.restored.expect("rebased draft converges");
    assert_eq!(candidate.title, "Widget work (retitled remotely)");
    assert!(candidate.acceptance_criteria[0].checked);
    let title_diff = restored
        .diffs
        .iter()
        .find(|diff| diff.field == "title")
        .expect("diff names the retitle");
    assert_eq!(title_diff.status, DiffStatus::RemoteOnly);
    assert!(!restored.overwrites_remote && !restored.overwrites_draft);
}
