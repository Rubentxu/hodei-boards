//! Batch receipts: every item is receipted by state
//! (confirmed, rejected, failed, indeterminate), a retry
//! reuses the confirmed receipt without duplicating effects,
//! and a lost response is reconciled by operation identity
//! before repeating any effect.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn ac4_batch_receipts_every_state_and_retry_reuses_confirmed_without_duplicates() {
    let root = unique_project("ac4");
    for id in ["TASK-1", "TASK-2", "TASK-3", "TASK-4"] {
        let _ = write_task(&root, id, &format!("Title {id}"));
    }
    let app = local_router(state_for(&root));
    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([
                { "taskId": "TASK-1", "edit": { "title": "New One", "commentsAppend": ["retry-note"] } },
                { "taskId": "TASK-2", "edit": edit_json("New Two") },
                { "taskId": "TASK-3", "edit": edit_json("New Three") },
                { "taskId": "TASK-4", "edit": edit_json("New Four") }
            ]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let token = preview["token"].as_str().expect("token").to_string();

    // TASK-2: external change -> rejected conflict.
    let external2 = edit_task(
        &project(&root),
        "TASK-2",
        EditTaskInput {
            title: Some("External Two".to_string()),
            ..EditTaskInput::default()
        },
    )
    .expect("external edit 2");
    // TASK-3: deleted -> failed.
    let path3 = task_path(&root, "TASK-3").expect("path3");
    fs::remove_file(&path3).expect("delete TASK-3");
    // TASK-4: prepared attempt from a lost response plus later divergence
    // -> indeterminate, never guessed as applied.
    let store = FileProposalStore::for_project(&project(&root));
    let stored = store
        .load_preview(&token)
        .expect("load preview")
        .expect("preview present");
    let item4 = &stored.items[3];
    let op4 = item_operation_id("batch-states", "TASK-4", &item4.expected_revision);
    store
        .save_operation(&StoredOperation {
            schema_version: PROPOSALS_SCHEMA_VERSION,
            operation_id: op4.clone(),
            batch_id: "batch-states".to_string(),
            token: token.clone(),
            binding: stored.binding.clone(),
            task_id: "TASK-4".to_string(),
            expected_revision: item4.expected_revision.clone(),
            proposed_revision: item4.proposed_revision.clone().expect("proposed revision"),
            edit: item4.edit.clone(),
            proposed_content: item4.proposed_content.clone(),
            state: "prepared".to_string(),
            receipt: None,
            updated_at_unix: 100,
        })
        .expect("seed prepared operation");
    let _ = edit_task(
        &project(&root),
        "TASK-4",
        EditTaskInput {
            title: Some("External Four".to_string()),
            ..EditTaskInput::default()
        },
    )
    .expect("external edit 4");

    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token, "batchId": "batch-states" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let receipt = &applied["receipt"];
    assert_eq!(receipt["confirmed"], json!(1), "{applied}");
    assert_eq!(receipt["rejected"], json!(1), "{applied}");
    assert_eq!(receipt["failed"], json!(1), "{applied}");
    assert_eq!(receipt["indeterminate"], json!(1), "{applied}");
    assert_eq!(receipt["items"].as_array().expect("items").len(), 4);
    let states: Vec<(&str, &str)> = receipt["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|entry| {
            (
                entry["taskId"].as_str().expect("task"),
                entry["state"].as_str().expect("state"),
            )
        })
        .collect();
    assert_eq!(
        states,
        vec![
            ("TASK-1", "confirmed"),
            ("TASK-2", "rejected"),
            ("TASK-3", "failed"),
            ("TASK-4", "indeterminate"),
        ]
    );
    let confirmed_entry = &receipt["items"][0];
    let receipt_id = confirmed_entry["receiptId"]
        .as_str()
        .expect("confirmed has receipt")
        .to_string();
    assert!(confirmed_entry["resultingRevision"].is_string());
    for index in [1usize, 2, 3] {
        assert!(receipt["items"][index]["receiptId"].is_null(), "{applied}");
        assert!(receipt["items"][index]["resultingRevision"].is_null());
    }
    assert_eq!(receipt["items"][1]["code"], json!("TASK_CHANGED"));
    assert_eq!(receipt["items"][2]["code"], json!("TASK_NOT_FOUND"));
    assert_eq!(
        receipt["items"][3]["code"],
        json!("OPERATION_INDETERMINATE")
    );
    assert_eq!(receipt["items"][3]["reconciled"], json!(true));
    let conflict_task = applied["conflicts"][0]["taskId"]
        .as_str()
        .expect("conflict");
    assert_eq!(conflict_task, "TASK-2");
    assert_eq!(
        applied["conflicts"][0]["current"],
        json!(fs::read_to_string(&external2.file_path).expect("external2"))
    );

    // Confirmed edit applied once; rejected/failed/indeterminate untouched.
    let first_task = read_task_text(&root, "TASK-1");
    assert!(first_task.contains("title: New One"), "{first_task}");
    assert_eq!(first_task.matches("retry-note").count(), 1, "{first_task}");
    assert!(read_task_text(&root, "TASK-2").contains("title: External Two"));
    assert!(read_task_text(&root, "TASK-4").contains("title: External Four"));

    // Retry the same batch: confirmed receipt is reused, no duplicate effect.
    let (status, retried) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token, "batchId": "batch-states" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    let retry_receipt = &retried["receipt"];
    assert_eq!(retry_receipt["confirmed"], json!(1), "{retried}");
    assert_eq!(retry_receipt["rejected"], json!(1), "{retried}");
    assert_eq!(retry_receipt["failed"], json!(1), "{retried}");
    assert_eq!(retry_receipt["indeterminate"], json!(1), "{retried}");
    assert_eq!(retry_receipt["items"][0]["receiptId"], json!(receipt_id));
    assert_eq!(retry_receipt["items"][0]["reconciled"], json!(false));
    let retried_task = read_task_text(&root, "TASK-1");
    assert_eq!(
        retried_task, first_task,
        "retry must not duplicate the confirmed edit"
    );
    assert_eq!(
        retried_task.matches("retry-note").count(),
        1,
        "{retried_task}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn ac4_lost_response_is_reconciled_by_operation_identity_before_repeating() {
    let root = unique_project("lost");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));
    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": { "title": "Lost Applied", "commentsAppend": ["lost-note"] } }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let token = preview["token"].as_str().expect("token").to_string();
    let proposed = preview["items"][0]["proposed"]
        .as_str()
        .expect("proposed")
        .to_string();
    let proposed_revision = preview["items"][0]["proposedRevision"]
        .as_str()
        .expect("revision")
        .to_string();

    // Simulate a lost response: the operation is recorded as prepared and
    // the file already holds the proposed content, but no receipt exists.
    let store = FileProposalStore::for_project(&project(&root));
    let stored = store
        .load_preview(&token)
        .expect("load preview")
        .expect("preview present");
    let item = &stored.items[0];
    let op_id = item_operation_id("batch-lost", "TASK-1", &item.expected_revision);
    store
        .save_operation(&StoredOperation {
            schema_version: PROPOSALS_SCHEMA_VERSION,
            operation_id: op_id.clone(),
            batch_id: "batch-lost".to_string(),
            token: token.clone(),
            binding: stored.binding.clone(),
            task_id: "TASK-1".to_string(),
            expected_revision: item.expected_revision.clone(),
            proposed_revision: proposed_revision.clone(),
            edit: item.edit.clone(),
            proposed_content: item.proposed_content.clone(),
            state: "prepared".to_string(),
            receipt: None,
            updated_at_unix: 100,
        })
        .expect("seed prepared operation");
    let path = task_path(&root, "TASK-1").expect("path");
    fs::write(&path, &proposed).expect("simulate completed write with lost response");

    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token, "batchId": "batch-lost" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let entry = &applied["receipt"]["items"][0];
    assert_eq!(entry["state"], json!("confirmed"), "{applied}");
    assert_eq!(entry["reconciled"], json!(true), "{applied}");
    assert_eq!(entry["resultingRevision"], json!(proposed_revision));
    let receipt_id = entry["receiptId"].as_str().expect("receipt");
    assert!(receipt_id.starts_with("rcpt-"));
    let current_path = task_path(&root, "TASK-1").expect("current path");
    let content = fs::read_to_string(current_path).expect("read");
    assert_eq!(
        content, proposed,
        "reconciliation must not repeat the effect"
    );
    assert_eq!(content.matches("lost-note").count(), 1, "{content}");
    let operation = store
        .load_operation(&op_id)
        .expect("load")
        .expect("operation present");
    assert_eq!(operation.state, "done");
    assert_eq!(
        operation.receipt.expect("receipt").receipt_id.as_deref(),
        Some(receipt_id)
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn hdb227_mixed_batch_projects_unrevised_as_indeterminate_and_empty_batch_fails() {
    use hodei_boards::task_changes::{recipe_receipts, RecipeReceiptsRequest};
    use hodei_boards_core::CODE_RECEIPT_MISSING_EVIDENCE;

    let root = unique_project("hdb227");
    let _ = write_task(&root, "TASK-1", "Valid One");
    let _ = write_task(&root, "TASK-2", "Unrevised Two");
    let app = local_router(state_for(&root));

    // Empty batch must never credit success.
    let (empty_status, empty_body) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body("alice", json!([]))),
    )
    .await;
    assert_eq!(empty_status, StatusCode::BAD_REQUEST, "{empty_body}");

    // Mixed batch preview and apply.
    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([
                { "taskId": "TASK-1", "edit": { "title": "Updated One", "commentsAppend": ["once-note"] } },
                { "taskId": "TASK-2", "edit": { "title": "Updated Two" } }
            ]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let token = preview["token"].as_str().expect("token").to_string();

    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token, "batchId": "batch-hdb227" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["receipt"]["confirmed"], json!(2), "{applied}");

    // Reread document after apply: exact single effect.
    let task1_after = read_task_text(&root, "TASK-1");
    assert!(task1_after.contains("title: Updated One"), "{task1_after}");
    assert_eq!(task1_after.matches("once-note").count(), 1, "{task1_after}");

    // Repeating the same batchId does not duplicate the effect.
    let (status, retried) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token, "batchId": "batch-hdb227" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(read_task_text(&root, "TASK-1"), task1_after);

    // Corrupt TASK-2's persisted receipt to simulate a confirmed entry
    // lacking resultingRevision. Agent reads must project it as
    // indeterminate in both items and batchReceipt totals, while TASK-1
    // remains confirmed.
    let store = FileProposalStore::for_project(&project(&root));
    let stored = store
        .load_preview(&token)
        .expect("load preview")
        .expect("preview present");
    let item2 = &stored.items[1];
    let op2 = item_operation_id("batch-hdb227", "TASK-2", &item2.expected_revision);
    let mut loaded_op2 = store
        .load_operation(&op2)
        .expect("load op2")
        .expect("op2 present");
    loaded_op2
        .receipt
        .as_mut()
        .expect("op2 receipt")
        .resulting_revision = None;
    store.save_operation(&loaded_op2).expect("save corrupted op2");

    let agent_view = recipe_receipts(&RecipeReceiptsRequest {
        project_root: root.clone(),
        actor: "alice".to_string(),
        token: token.clone(),
        batch_id: Some("batch-hdb227".to_string()),
        catalog_version: 1,
        now_unix: 100,
    })
    .expect("recipe_receipts");

    assert_eq!(agent_view["complete"], json!(true), "{agent_view}");
    assert_eq!(
        agent_view["items"][0]["receipt"]["state"],
        json!("confirmed"),
        "{agent_view}"
    );
    assert_eq!(
        agent_view["items"][1]["receipt"]["state"],
        json!("indeterminate"),
        "{agent_view}"
    );
    assert_eq!(
        agent_view["items"][1]["receipt"]["code"],
        json!(CODE_RECEIPT_MISSING_EVIDENCE),
        "{agent_view}"
    );
    assert!(agent_view["items"][1]["receipt"]["receiptId"].is_null());
    assert!(agent_view["items"][1]["receipt"]["resultingRevision"].is_null());

    let batch_receipt = &agent_view["batchReceipt"];
    assert_eq!(batch_receipt["confirmed"], json!(1), "{batch_receipt}");
    assert_eq!(batch_receipt["rejected"], json!(0), "{batch_receipt}");
    assert_eq!(batch_receipt["failed"], json!(0), "{batch_receipt}");
    assert_eq!(batch_receipt["indeterminate"], json!(1), "{batch_receipt}");
    assert_eq!(
        batch_receipt["items"][0]["state"],
        json!("confirmed"),
        "{batch_receipt}"
    );
    assert_eq!(
        batch_receipt["items"][1]["state"],
        json!("indeterminate"),
        "{batch_receipt}"
    );
    assert_eq!(
        batch_receipt["items"][1]["code"],
        json!(CODE_RECEIPT_MISSING_EVIDENCE),
        "{batch_receipt}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn comment_timestamp_uses_the_frozen_preview_clock() {
    let root = unique_project("frozen-comment");
    let path = write_task(&root, "TASK-1", "Original");
    let project = project(&root);
    let at = hodei_boards_backlog::locks::format_utc_seconds(1_700_000_000);
    let input = || EditTaskInput {
        comments_append: vec!["first".into(), "second".into()],
        frozen_updated_date: Some(at.clone()),
        ..EditTaskInput::default()
    };
    let preview = hodei_boards_backlog::mutate::preview_edit_task_with_visible_ids(
        &project,
        "TASK-1",
        input(),
        None,
    )
    .expect("preview comments");
    assert_eq!(preview.task.comments.len(), 2);
    for comment in &preview.task.comments {
        assert_eq!(comment.created_date, at);
    }
    let mut edit = input();
    edit.expected_revision = Some(preview.original_revision);
    let _written = edit_task(&project, "TASK-1", edit).expect("apply comments");
    let actual = fs::read_to_string(path).expect("persisted task");
    assert_eq!(Some(actual), preview.proposed_content);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn proposal_confirms_after_the_second_crosses_with_and_without_comments() {
    use hodei_boards::task_changes::{
        apply_change, local_binding, preview_changes, FileClaimSource, PreviewItemRequest,
    };

    let root = unique_project("frozen-batch-clock");
    let _ = write_task(&root, "TASK-1", "Original One");
    let _ = write_task(&root, "TASK-2", "Original Two");
    let proj = project(&root);
    let binding = local_binding(&proj, "alice");
    let claims = FileClaimSource::for_project(&proj);
    let items: Vec<PreviewItemRequest> = serde_json::from_value(json!([
        { "taskId": "TASK-1", "edit": { "title": "New One", "commentsAppend": ["clock-note"] } },
        { "taskId": "TASK-2", "edit": { "title": "New Two" } }
    ]))
    .expect("preview items");
    let preview = preview_changes(&proj, &binding, &items, &claims, 1_700_000_000, None)
        .expect("preview batch");
    let token = preview["token"].as_str().expect("token").to_string();
    let frozen = preview["frozenUpdatedDate"]
        .as_str()
        .expect("frozen date")
        .to_string();
    assert_eq!(
        frozen,
        hodei_boards_backlog::locks::format_utc_seconds(1_700_000_000)
    );

    // A different actor cannot apply the preview (negative control).
    let other_actor = local_binding(&proj, "bob");
    assert!(apply_change(
        &proj,
        &token,
        &other_actor,
        Some("batch-clock"),
        &claims,
        1_700_000_002,
        None,
    )
    .is_err());

    // Let the live wall clock cross a second boundary, as in the
    // reloj.py probe: without the frozen reuse the applied comment
    // date would diverge from the previewed bytes.
    std::thread::sleep(std::time::Duration::from_millis(1100));

    // Apply after the wall clock crossed several seconds: the frozen
    // preview date still governs updated_date and the comment date.
    let applied = apply_change(
        &proj,
        &token,
        &binding,
        Some("batch-clock"),
        &claims,
        1_700_000_005,
        None,
    )
    .expect("apply batch after second boundary");
    assert_eq!(applied["receipt"]["confirmed"], json!(2), "{applied}");
    let first = read_task_text(&root, "TASK-1");
    assert!(first.contains(&frozen), "{first}");
    assert_eq!(first.matches("clock-note").count(), 1, "{first}");
    assert!(read_task_text(&root, "TASK-2").contains("title: New Two"));

    // Retrying the same batch reuses the confirmation and does not
    // duplicate the comment.
    let retried = apply_change(
        &proj,
        &token,
        &binding,
        Some("batch-clock"),
        &claims,
        1_700_000_009,
        None,
    )
    .expect("retry batch");
    assert_eq!(retried["receipt"]["confirmed"], json!(2), "{retried}");
    let first_after_retry = read_task_text(&root, "TASK-1");
    assert_eq!(first_after_retry.matches("clock-note").count(), 1);
    assert_eq!(first_after_retry, first);
    let _ = fs::remove_dir_all(&root);
}
