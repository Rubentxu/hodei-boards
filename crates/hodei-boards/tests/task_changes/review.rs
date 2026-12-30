//! Bandeja review (HDB-328 / R9-20): cross-actor list and review
//! reads in the local profile, review transfer (take-review)
//! re-binding the proposal to the reviewer under a new token
//! while preserving the original proposer in the stored preview
//! (HDB-328 corrector: `previousProposerActor`), withdraw
//! without applying (kept readable, never applicable afterwards),
//! stale apply preserving the candidate, and redo superseding
//! the previous proposal. The strict HDB-34 binding still
//! governs direct view/apply: another actor cannot apply the
//! proposer's token as-is.

use super::*;

async fn preview_title(app: &axum::Router, actor: &str, title: &str) -> String {
    let (status, preview) = call(
        app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            actor,
            json!([{ "taskId": "TASK-1", "edit": edit_json(title) }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    preview["token"].as_str().expect("token").to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn bandeja_cross_actor_review_transfer_and_apply_receipt() {
    let root = unique_project("r9-20-apply");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));
    let token = preview_title(&app, "alice", "Reviewed Title").await;

    // Bandeja list: visible to another actor with derived state.
    let (status, list) = call(
        &app,
        "GET",
        "/api/tasks/changes?actor=bob",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let proposals = list["proposals"].as_array().expect("proposals");
    assert_eq!(proposals.len(), 1, "{list}");
    assert_eq!(proposals[0]["token"], json!(token));
    assert_eq!(proposals[0]["state"], json!("pending"));
    assert_eq!(proposals[0]["proposerActor"], json!("alice"));
    assert_eq!(
        proposals[0]["items"][0]["proposedTitle"],
        json!("Reviewed Title")
    );

    // Review read by the other actor: legible field comparison.
    let (status, review) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token}/review?actor=bob"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["state"], json!("pending"));
    assert_eq!(review["viewerIsProposer"], json!(false));
    assert_eq!(review["proposerActor"], json!("alice"));
    let title_diff = review["items"][0]["fieldDiff"]
        .as_array()
        .expect("fieldDiff")
        .iter()
        .find(|diff| diff["field"] == "title")
        .expect("title diff")
        .clone();
    assert_eq!(title_diff["base"], json!("Alpha"));
    assert_eq!(title_diff["local"], json!("Reviewed Title"));

    // Direct apply with the proposer's token stays non-transferable.
    let (status, stolen) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "bob", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{stolen}");
    assert_eq!(stolen["code"], json!("PREVIEW_TOKEN_NOT_TRANSFERABLE"));
    assert!(read_task_text(&root, "TASK-1").contains("title: Alpha"));

    // Take-review re-binds server-side under a new token; the old
    // token stops resolving.
    let (status, taken) = call(
        &app,
        "POST",
        &format!("/api/tasks/changes/{token}/take-review"),
        Some(json!({ "actor": "bob" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{taken}");
    assert_eq!(taken["transferred"], json!(true));
    assert_eq!(taken["replacesToken"], json!(token));
    // The re-bound preview preserves the original proposer
    // (alice) while the binding names the taker (bob).
    assert_eq!(taken["proposerActor"], json!("alice"));
    assert_eq!(taken["originalProposerActor"], json!("alice"));
    assert_eq!(taken["previousProposerActor"], json!("alice"));
    assert_eq!(taken["previousToken"], json!(token));
    assert!(taken["replacedAtUnix"].as_i64().expect("replacedAtUnix") > 0);
    assert_eq!(taken["binding"]["actor"], json!("bob"));
    let new_token = taken["token"].as_str().expect("new token").to_string();
    assert_ne!(new_token, token);
    let (status, _) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token}/review?actor=bob"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The reviewer applies under the strict binding and gets a
    // pertinent receipt; a retry reuses it without duplicating.
    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "bob", "token": new_token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let receipt = applied["receipt"]["items"][0].clone();
    assert_eq!(receipt["state"], json!("confirmed"));
    assert!(receipt["receiptId"]
        .as_str()
        .expect("receiptId")
        .starts_with("rcpt-"));
    assert!(read_task_text(&root, "TASK-1").contains("title: Reviewed Title"));

    let (status, retried) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "bob", "token": new_token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(
        retried["receipt"]["items"][0]["receiptId"],
        receipt["receiptId"]
    );

    // The bandeja now reads applied, with the linked receipt.
    let (status, review) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{new_token}/review?actor=bob"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["state"], json!("applied"));
    // After bob took and applied alice's proposal, the review
    // still names alice as the original proposer and bob as the
    // current binding holder.
    assert_eq!(review["proposerActor"], json!("alice"));
    assert_eq!(review["originalProposerActor"], json!("alice"));
    assert_eq!(review["previousProposerActor"], json!("alice"));
    assert_eq!(review["binding"]["actor"], json!("bob"));
    assert_eq!(review["viewerIsProposer"], json!(true));
    assert_eq!(
        review["items"][0]["receipt"]["receiptId"],
        receipt["receiptId"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bandeja_withdraw_keeps_proposal_readable_and_never_applies() {
    let root = unique_project("r9-20-withdraw");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));
    let token = preview_title(&app, "alice", "Withdrawn Title").await;
    let before = read_task_text(&root, "TASK-1");

    let (status, withdrawn) = call(
        &app,
        "POST",
        "/api/tasks/changes/withdraw",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{withdrawn}");
    assert_eq!(withdrawn["state"], json!("withdrawn"));
    assert_eq!(withdrawn["withdrawn"]["byActor"], json!("alice"));
    // Idempotent: a second withdraw reports the same state.
    let (status, again) = call(
        &app,
        "POST",
        "/api/tasks/changes/withdraw",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["state"], json!("withdrawn"));

    // Applying a withdrawn proposal is refused without writing.
    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{applied}");
    assert_eq!(read_task_text(&root, "TASK-1"), before);

    // Still legible for another actor, in withdrawn state.
    let (status, review) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token}/review?actor=bob"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["state"], json!("withdrawn"));
    let title_diff = review["items"][0]["fieldDiff"]
        .as_array()
        .expect("fieldDiff")
        .iter()
        .find(|diff| diff["field"] == "title")
        .expect("title diff")
        .clone();
    assert_eq!(title_diff["local"], json!("Withdrawn Title"));
}

#[tokio::test(flavor = "multi_thread")]
async fn bandeja_stale_revision_rejects_apply_and_preserves_candidate() {
    let root = unique_project("r9-20-stale");
    let path = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));
    let token = preview_title(&app, "alice", "Stale Proposal").await;

    // Concurrent edit of the current document after previewing.
    let current = fs::read_to_string(&path).expect("task text");
    fs::write(&path, current.replace("title: Alpha", "title: Concurrent"))
        .expect("concurrent write");

    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let receipt = applied["receipt"]["items"][0].clone();
    assert_eq!(receipt["state"], json!("rejected"));
    assert_eq!(receipt["code"], json!("TASK_CHANGED"));
    assert_eq!(applied["conflicts"][0]["code"], json!("TASK_CHANGED"));
    assert_eq!(
        applied["conflicts"][0]["preservedCandidate"],
        json!(true)
    );
    // Nothing was applied in silence: the concurrent text stands.
    assert!(read_task_text(&root, "TASK-1").contains("title: Concurrent"));
    assert!(!read_task_text(&root, "TASK-1").contains("Stale Proposal"));

    // The bandeja reads conflict with the candidate preserved.
    let (status, review) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token}/review?actor=bob"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["state"], json!("conflict"));
    assert_eq!(review["items"][0]["preservedCandidate"], json!(true));
    let preserved = &review["items"][0]["preservedDraft"];
    assert_eq!(preserved["reason"], json!("conflict"));
    assert!(preserved["proposedContent"]
        .as_str()
        .expect("candidate")
        .contains("title: Stale Proposal"));
}

#[tokio::test(flavor = "multi_thread")]
async fn bandeja_redo_supersedes_and_applied_cannot_withdraw() {
    let root = unique_project("r9-20-redo");
    let path = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));
    let token = preview_title(&app, "alice", "Redone Title").await;
    let current = fs::read_to_string(&path).expect("task text");
    fs::write(&path, current.replace("title: Alpha", "title: Concurrent"))
        .expect("concurrent write");

    let (status, redone) = call(
        &app,
        "POST",
        "/api/tasks/changes/redo",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{redone}");
    assert_eq!(redone["replacesToken"], json!(token));
    let new_token = redone["token"].as_str().expect("new token").to_string();

    let (status, list) = call(&app, "GET", "/api/tasks/changes?actor=alice", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let proposals = list["proposals"].as_array().expect("proposals");
    let state_of = |tok: &str| {
        proposals
            .iter()
            .find(|p| p["token"] == tok)
            .map(|p| p["state"].as_str().expect("state").to_string())
    };
    assert_eq!(state_of(&token).as_deref(), Some("superseded"));
    assert_eq!(state_of(&new_token).as_deref(), Some("pending"));

    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": new_token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["receipt"]["items"][0]["state"], json!("confirmed"));

    let (status, withdrawn) = call(
        &app,
        "POST",
        "/api/tasks/changes/withdraw",
        Some(json!({ "actor": "alice", "token": new_token })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{withdrawn}");
}

/// HDB-328 corrector (F4): a third party ("Mallory") who takes
/// alice's proposal into review must not erase who originally
/// proposed it. The re-bound preview persisted in the sidecar,
/// the bandeja list and every later review name alice as the
/// original proposer (`previousProposerActor`) alongside Mallory
/// as the current binding holder.
#[tokio::test(flavor = "multi_thread")]
async fn bandeja_third_party_take_preserves_original_proposer() {
    let root = unique_project("r9-20-provenance");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));
    let token = preview_title(&app, "alice", "Mallory Reviewed").await;

    let (status, taken) = call(
        &app,
        "POST",
        &format!("/api/tasks/changes/{token}/take-review"),
        Some(json!({ "actor": "mallory" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{taken}");
    assert_eq!(taken["transferred"], json!(true));
    assert_eq!(taken["replacesToken"], json!(token));
    assert_eq!(taken["previousProposerActor"], json!("alice"));
    assert_eq!(taken["originalProposerActor"], json!("alice"));
    assert_eq!(taken["proposerActor"], json!("alice"));
    assert_eq!(taken["previousToken"], json!(token));
    assert!(taken["replacedAtUnix"].as_i64().expect("replacedAtUnix") > 0);
    assert_eq!(taken["binding"]["actor"], json!("mallory"));
    let new_token = taken["token"].as_str().expect("new token").to_string();
    assert_ne!(new_token, token);

    // The predecessor is persisted in the sidecar preview file.
    let previews_dir = root.join("backlog/.proposals/previews");
    let stored = fs::read_dir(&previews_dir)
        .expect("previews dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter_map(|path| fs::read_to_string(path).ok())
        .find(|text| text.contains(&new_token))
        .expect("stored re-bound preview");
    let stored_doc: Value =
        serde_json::from_str(&stored).expect("stored preview is JSON");
    assert_eq!(stored_doc["previousProposerActor"], json!("alice"));
    assert!(
        stored_doc["replacedAtUnix"].as_i64().expect("replacedAtUnix") > 0
    );
    assert_eq!(stored_doc["previousToken"], json!(token));
    assert_eq!(stored_doc["binding"]["actor"], json!("mallory"));

    // The bandeja list names both actors for any later reader.
    let (status, list) = call(&app, "GET", "/api/tasks/changes?actor=alice", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let entry = list["proposals"]
        .as_array()
        .expect("proposals")
        .iter()
        .find(|p| p["token"] == new_token)
        .expect("taken proposal in list")
        .clone();
    assert_eq!(entry["proposerActor"], json!("alice"));
    assert_eq!(entry["previousProposerActor"], json!("alice"));
    assert_eq!(entry["binding"]["actor"], json!("mallory"));

    // The review read names both, for the taker and for the
    // original proposer alike.
    for actor in ["mallory", "alice"] {
        let (status, review) = call(
            &app,
            "GET",
            &format!("/api/tasks/changes/{new_token}/review?actor={actor}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{review}");
        assert_eq!(review["previousProposerActor"], json!("alice"), "{actor}");
        assert_eq!(review["proposerActor"], json!("alice"), "{actor}");
        assert_eq!(review["binding"]["actor"], json!("mallory"), "{actor}");
    }
    let (status, review) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{new_token}/review?actor=mallory"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["viewerIsProposer"], json!(true));

    // Mallory applies under her own binding; the applied review
    // still names alice as the original proposer.
    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "mallory", "token": new_token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["receipt"]["items"][0]["state"], json!("confirmed"));
    let (status, review) = call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{new_token}/review?actor=alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["state"], json!("applied"));
    assert_eq!(review["previousProposerActor"], json!("alice"));
    assert_eq!(review["proposerActor"], json!("alice"));
    assert_eq!(review["binding"]["actor"], json!("mallory"));
}
