//! Apply-time revalidation: conflicts surface the original,
//! proposed and current states with the candidate preserved
//! for redo, and a preview token stays bound to its actor and
//! to the claim state it was previewed against.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn ac2_conflict_shows_three_states_preserves_candidate_and_allows_redo() {
    let root = unique_project("ac2");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));

    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": edit_json("Proposed Title") }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let token = preview["token"].as_str().expect("token").to_string();
    let proposed = preview["items"][0]["proposed"]
        .as_str()
        .expect("proposed")
        .to_string();
    let original = preview["items"][0]["original"]
        .as_str()
        .expect("original")
        .to_string();

    // Another writer changes the task between preview and apply.
    let external = edit_task(
        &project(&root),
        "TASK-1",
        EditTaskInput {
            title: Some("External Title".to_string()),
            description: Some("External body change.".to_string()),
            ..EditTaskInput::default()
        },
    )
    .expect("external edit");
    let external_content = fs::read_to_string(&external.file_path).expect("read external");
    drop(external);

    // Apply refuses before overwriting and reports original/proposed/current.
    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token, "batchId": "batch-conflict" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let receipt = &applied["receipt"];
    assert_eq!(receipt["confirmed"], json!(0), "{applied}");
    assert_eq!(receipt["rejected"], json!(1), "{applied}");
    let entry = &receipt["items"][0];
    assert_eq!(entry["state"], json!("rejected"));
    assert_eq!(entry["code"], json!("TASK_CHANGED"));
    assert!(entry["receiptId"].is_null(), "{applied}");
    let conflict = &applied["conflicts"][0];
    assert_eq!(conflict["code"], json!("TASK_CHANGED"));
    assert_eq!(conflict["original"], json!(original));
    assert_eq!(conflict["proposed"], json!(proposed));
    assert_eq!(conflict["current"], json!(external_content));
    assert_eq!(conflict["preservedCandidate"], json!(true));
    assert_eq!(conflict["canRedo"], json!(true));
    assert_eq!(
        read_task_text(&root, "TASK-1"),
        external_content,
        "external change must not be overwritten"
    );

    // Candidate is preserved locally in the sidecar store.
    let store = FileProposalStore::for_project(&project(&root));
    let draft = store
        .latest_draft(&token, "TASK-1")
        .expect("latest")
        .expect("draft preserved");
    assert_eq!(draft.proposed_content, proposed);
    assert_eq!(draft.reason, "conflict");

    // Re-read shows the same conflict view for the person.
    let (status, viewed) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token}?actor=alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{viewed}");
    let view_item = &viewed["items"][0];
    assert_eq!(view_item["conflict"]["original"], json!(original));
    assert_eq!(view_item["conflict"]["proposed"], json!(proposed));
    assert_eq!(view_item["conflict"]["current"], json!(external_content));
    assert_eq!(view_item["preservedCandidate"], json!(true));

    // The person can redo the proposal from the current state.
    let (status, redone) = call(
        &app,
        "POST",
        "/api/tasks/changes/redo",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{redone}");
    let new_token = redone["token"].as_str().expect("new token").to_string();
    assert_ne!(new_token, token);
    assert_eq!(redone["replacesToken"], json!(token));
    let redone_original = redone["items"][0]["original"]
        .as_str()
        .expect("original")
        .to_string();
    assert_eq!(redone_original, external_content);
    let redone_proposed = redone["items"][0]["proposed"]
        .as_str()
        .expect("proposed")
        .to_string();
    assert!(
        redone_proposed.contains("title: Proposed Title"),
        "{redone_proposed}"
    );
    assert!(
        redone_proposed.contains("External body change."),
        "{redone_proposed}"
    );

    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": new_token, "batchId": "batch-redo" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["receipt"]["confirmed"], json!(1), "{applied}");
    let final_content = read_task_text(&root, "TASK-1");
    assert!(
        final_content.contains("title: Proposed Title"),
        "{final_content}"
    );
    assert!(
        final_content.contains("External body change."),
        "{final_content}"
    );

    // Candidate preserved when an effect fails (target deleted after preview).
    let _ = write_task(&root, "TASK-9", "To Delete");
    let (status, preview9) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-9", "edit": edit_json("Deleted Proposal") }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview9}");
    let token9 = preview9["token"].as_str().expect("token").to_string();
    let path9 = task_path(&root, "TASK-9").expect("path9");
    fs::remove_file(&path9).expect("delete task file");
    let (status, applied9) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token9, "batchId": "batch-fail" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied9}");
    assert_eq!(applied9["receipt"]["failed"], json!(1), "{applied9}");
    assert_eq!(
        applied9["receipt"]["items"][0]["code"],
        json!("TASK_NOT_FOUND")
    );
    assert!(
        store
            .latest_draft(&token9, "TASK-9")
            .expect("latest")
            .is_some(),
        "candidate must be preserved on failure"
    );

    let _ = fs::remove_dir_all(&root);
}

fn local_claim(root: &Path, task_id: &str, actor: &str) -> ClaimRecord {
    FileClaimStore::for_project(&project(root))
        .claim(ClaimRequest {
            scope: task_id.to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            principal: VerifiedPrincipal {
                subject: actor.to_string(),
                kind: PRINCIPAL_LOCAL.to_string(),
                account: None,
            },
            lease_ttl_secs: 3_600,
            now_unix: hodei_boards_backlog::claims::now_unix(),
            observed_revision: None,
            delegation: None,
            delegator_may: false,
        })
        .expect("claim")
}

#[tokio::test(flavor = "multi_thread")]
async fn ac3_token_is_not_transferable_and_revalidates_current_claim() {
    let root = unique_project("ac3");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));

    let claim = local_claim(&root, "TASK-1", "alice");
    let claim_token = claim.token().expect("claim token");

    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": edit_json("Claimed Rename") }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let token = preview["token"].as_str().expect("token").to_string();
    assert_eq!(preview["items"][0]["claim"]["wasActive"], json!(true));
    assert_eq!(
        preview["items"][0]["claim"]["holderSubject"],
        json!("alice")
    );
    assert_eq!(preview["items"][0]["claim"]["generation"], json!(1));

    // Token moved to another actor fails closed without effects.
    let before = read_task_text(&root, "TASK-1");
    let (status, stolen_view) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token}?actor=bob"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{stolen_view}");
    assert_eq!(stolen_view["code"], json!("PREVIEW_TOKEN_NOT_TRANSFERABLE"));
    let (status, stolen_apply) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "bob", "token": token, "batchId": "batch-stolen" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{stolen_apply}");
    assert_eq!(
        stolen_apply["code"],
        json!("PREVIEW_TOKEN_NOT_TRANSFERABLE")
    );
    assert_eq!(read_task_text(&root, "TASK-1"), before);

    // Claim released between preview and apply: claim vigente changed.
    FileClaimStore::for_project(&project(&root))
        .release(&claim_token)
        .expect("release claim");
    let (status, viewed) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token}?actor=alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{viewed}");
    assert_eq!(viewed["code"], json!("CLAIM_CHANGED"));
    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token, "batchId": "batch-claim" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["receipt"]["confirmed"], json!(0), "{applied}");
    assert_eq!(applied["receipt"]["rejected"], json!(1), "{applied}");
    let entry = &applied["receipt"]["items"][0];
    assert_eq!(entry["state"], json!("rejected"));
    assert_eq!(entry["code"], json!("CLAIM_CHANGED"));
    assert!(entry["receiptId"].is_null());
    assert_eq!(read_task_text(&root, "TASK-1"), before);

    // A claim that appeared after preview also invalidates it.
    let (status, claims_after) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": edit_json("Unclaimed Preview") }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claims_after}");
    let token_after = claims_after["token"].as_str().expect("token").to_string();
    let _ = local_claim(&root, "TASK-1", "bob");
    let (status, applied_after) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token_after, "batchId": "batch-late-claim" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied_after}");
    assert_eq!(applied_after["receipt"]["rejected"], json!(1));
    assert_eq!(
        applied_after["receipt"]["items"][0]["code"],
        json!("CLAIM_CHANGED")
    );
    assert_eq!(read_task_text(&root, "TASK-1"), before);

    let _ = fs::remove_dir_all(&root);
}
