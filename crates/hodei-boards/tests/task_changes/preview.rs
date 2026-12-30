//! Preview determinism: a preview shares validation and scope
//! with apply without writing the task or reserving locks or
//! claims, and the applied bytes match the proposed revision.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn ac1_preview_and_apply_share_validation_and_scope_without_reserving() {
    let root = unique_project("ac1");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let _ = write_task(&root, "TASK-2", "Beta");
    let before_path = task_path(&root, "TASK-1").expect("path");
    let before_bytes = fs::read(&before_path).expect("read before");
    let before_revision = sha256_hex(&before_bytes);
    let before_content = String::from_utf8(before_bytes.clone()).expect("utf8");

    let app = local_router(state_for(&root));

    // Invalid edits are rejected by the same validation as apply/edit.
    let invalid_input = EditTaskInput {
        status: Some("Nope".to_string()),
        ..EditTaskInput::default()
    };
    let direct_error = edit_task(&project(&root), "TASK-1", invalid_input)
        .expect_err("invalid status is refused by the shared edit pipeline")
        .to_string();
    let (status, invalid) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": { "status": "Nope" } }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    assert_eq!(invalid["code"], json!("VALIDATION"), "{invalid}");
    assert_eq!(invalid["error"], json!(direct_error), "{invalid}");

    // Deterministic preview: no task write, no lock or claim reserved.
    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": edit_json("Alpha Renamed") }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["capability"], json!(CHANGE_CAPABILITY));
    assert_eq!(
        preview["baselineBatchContract"],
        json!(BASELINE_BATCH_CONTRACT)
    );
    let token = preview["token"].as_str().expect("token").to_string();
    assert!(token.starts_with("hdbprev1-"), "{token}");
    let item = &preview["items"][0];
    assert_eq!(item["taskId"], json!("TASK-1"));
    assert_eq!(item["expectedRevision"], json!(before_revision));
    assert_eq!(item["original"], json!(before_content));
    let proposed = item["proposed"].as_str().expect("proposed").to_string();
    assert!(proposed.contains("title: Alpha Renamed"), "{proposed}");
    let proposed_revision = item["proposedRevision"]
        .as_str()
        .expect("proposedRevision")
        .to_string();
    assert_eq!(proposed_revision, sha256_hex(proposed.as_bytes()));
    assert_eq!(item["changedFields"], json!(["title"]));
    assert!(
        fs::read(&before_path).expect("read after") == before_bytes,
        "preview must not write the task file"
    );
    assert!(
        !root.join("backlog/.locks").exists(),
        "preview must not reserve locks or claims"
    );
    let claims = FileClaimStore::for_project(&project(&root));
    assert!(claims.current("TASK-1").expect("claim current").is_none());

    // Apply reruns the same validation/scope and writes the proposed bytes.
    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token, "batchId": "batch-ac1" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["capability"], json!(CHANGE_CAPABILITY));
    assert_eq!(
        applied["baselineBatchContract"],
        json!(BASELINE_BATCH_CONTRACT)
    );
    let receipt = &applied["receipt"];
    assert_eq!(receipt["confirmed"], json!(1), "{applied}");
    assert_eq!(receipt["rejected"], json!(0));
    let entry = &receipt["items"][0];
    assert_eq!(entry["state"], json!("confirmed"));
    assert_eq!(entry["resultingRevision"], json!(proposed_revision));
    assert!(entry["receiptId"]
        .as_str()
        .expect("receipt id")
        .starts_with("rcpt-"));
    let after = task_path(&root, "TASK-1").expect("renamed task");
    let after_bytes = fs::read(&after).expect("read after apply");
    assert_eq!(sha256_hex(&after_bytes), proposed_revision);
    assert_eq!(String::from_utf8(after_bytes).expect("utf8"), proposed);

    // View rereads clean state without conflict. The bare
    // collection route is the HDB-328 bandeja list (applied here).
    let (status, listed) = call(&app, "GET", "/api/tasks/changes?actor=alice", None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["proposals"][0]["token"], json!(token));
    assert_eq!(listed["proposals"][0]["state"], json!("applied"));
    let (status, viewed) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token}?actor=alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{viewed}");
    assert_eq!(viewed["items"][0]["conflict"], Value::Null);
    assert_eq!(
        viewed["items"][0]["currentRevision"],
        json!(proposed_revision)
    );

    let _ = fs::remove_dir_all(&root);
}
