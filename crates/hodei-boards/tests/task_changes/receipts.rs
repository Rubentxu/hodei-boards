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
