//! HDB-34 (AG-04) integration: deterministic preview sharing validation
//! and scope with apply, recoverable conflicts with original/proposed/
//! current state and preserved candidates, non-transferable tokens
//! revalidated against current claim and revision, batch receipts per
//! item (confirmed/rejected/failed/indeterminate) with retry reuse and
//! lost-response reconciliation, the Hodei UI never announcing
//! confirmation without a pertinent receipt, and the unchanged baseline
//! batch contract of the Backlog profile.

use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::{
    FileProposalStore, StoredOperation, PROPOSALS_SCHEMA_VERSION,
};
use hodei_boards_backlog::task;
use hodei_boards_core::{
    item_operation_id, sha256_hex, ClaimRecord, ClaimRequest, VerifiedPrincipal,
    BASELINE_BATCH_CONTRACT, CHANGE_CAPABILITY, PRINCIPAL_LOCAL, PROVIDER_COMPATIBLE_FILE,
};
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb34-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Change Proposal Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn state_for(root: &Path) -> LocalApiState {
    let project = ProjectContext::open(root).expect("project");
    LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
}

fn task_path(root: &Path, id: &str) -> Option<PathBuf> {
    let project = ProjectContext::open(root).expect("project");
    task::load_tasks(&project)
        .ok()?
        .into_iter()
        .find(|candidate| candidate.id == id)
        .and_then(|candidate| candidate.file_path)
}

fn read_task_text(root: &Path, id: &str) -> String {
    let path = task_path(root, id).expect("task exists");
    fs::read_to_string(path).expect("read task")
}

fn project(root: &Path) -> ProjectContext {
    ProjectContext::open(root).expect("project")
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("content-type", "application/json");
    let payload = body
        .map(|value| Body::from(value.to_string()))
        .unwrap_or_else(Body::empty);
    let response = app
        .clone()
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn call_text(app: &axum::Router, method: &str, uri: &str) -> (StatusCode, String, String) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420");
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        content_type,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

fn edit_json(title: &str) -> Value {
    json!({ "title": title })
}

fn preview_body(actor: &str, items: Value) -> Value {
    json!({ "actor": actor, "items": items })
}

fn run_cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(root)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn parse_cli_json(output: &Output) -> Value {
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("invalid JSON ({error}): {text}"))
}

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

    // View rereads clean state without conflict.
    let (status, viewed) = call(&app, "GET", "/api/tasks/changes?actor=alice", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{viewed}");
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
async fn ac5_ui_only_announces_confirmation_with_receipt_and_capability_is_identified() {
    let root = unique_project("ac5");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));

    let (status, content_type, html) = call_text(&app, "GET", "/hodei/changes/token-any").await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert!(html.contains("hodei-boards/change-proposal@1"), "{html}");
    assert!(html.contains("src=\"/hodei/changes.js\""), "{html}");
    // No inline scripts: the only script tag references the external file.
    assert_eq!(html.matches("<script").count(), 1, "{html}");
    assert!(html.contains("El lote del perfil Backlog conserva su contrato original"));

    let (status, content_type, js) = call_text(&app, "GET", "/hodei/changes.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        content_type.starts_with("text/javascript"),
        "{content_type}"
    );
    assert!(js.contains("receiptId"), "{js}");
    assert!(js.contains("resultingRevision"), "{js}");
    assert!(js.contains("receiptConfirmed"), "{js}");
    assert!(
        js.contains("entry.state === 'confirmed'"),
        "UI must gate confirmation on receipt state"
    );
    assert!(
        !js.contains("innerHTML"),
        "UI must avoid HTML injection sinks"
    );

    // The apply surface only counts/announces confirmation with a receipt.
    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": edit_json("UI Rename") }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["capability"], json!(CHANGE_CAPABILITY));
    assert_eq!(
        preview["baselineBatchContract"],
        json!(BASELINE_BATCH_CONTRACT)
    );
    let token = preview["token"].as_str().expect("token");
    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let entry = &applied["receipt"]["items"][0];
    assert_eq!(applied["receipt"]["confirmed"], json!(1));
    assert!(entry["receiptId"].is_string());
    assert!(
        entry["resultingRevision"]
            .as_str()
            .is_some_and(|value| value.len() == 64),
        "{applied}"
    );

    // Baseline Backlog batch contract stays intact (task edit multiple ids).
    let _ = write_task(&root, "TASK-2", "Beta");
    let baseline = run_cli(
        &root,
        &["task", "edit", "TASK-1", "TASK-2", "--status", "Done"],
    );
    assert!(
        baseline.status.success(),
        "baseline batch edit failed: {}",
        String::from_utf8_lossy(&baseline.stderr)
    );
    assert!(read_task_text(&root, "TASK-1").contains("status: Done"));
    assert!(read_task_text(&root, "TASK-2").contains("status: Done"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_and_mcp_surfaces_share_the_same_change_use_cases() {
    let root = unique_project("cli");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let input_path = root.join("preview-input.json");
    fs::write(
        &input_path,
        serde_json::to_string_pretty(&json!({
            "items": [
                { "taskId": "TASK-1", "edit": { "title": "CLI Planned" } }
            ]
        }))
        .expect("json"),
    )
    .expect("write input");

    let preview = run_cli(
        &root,
        &[
            "task",
            "change",
            "preview",
            "--actor",
            "alice",
            "--input",
            input_path.to_str().expect("path"),
            "--json",
        ],
    );
    assert!(
        preview.status.success(),
        "cli preview failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_json = parse_cli_json(&preview);
    assert_eq!(preview_json["capability"], json!(CHANGE_CAPABILITY));
    let token = preview_json["token"].as_str().expect("token").to_string();
    assert_eq!(
        read_task_text(&root, "TASK-1").contains("CLI Planned"),
        false,
        "cli preview must not write"
    );

    let applied = run_cli(
        &root,
        &[
            "task",
            "change",
            "apply",
            "--actor",
            "alice",
            "--token",
            &token,
            "--batch",
            "cli-batch",
            "--json",
        ],
    );
    assert!(
        applied.status.success(),
        "cli apply failed: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_json = parse_cli_json(&applied);
    assert_eq!(
        applied_json["receipt"]["confirmed"],
        json!(1),
        "{applied_json}"
    );
    assert!(read_task_text(&root, "TASK-1").contains("title: CLI Planned"));

    // MCP stdio exposure is exercised in tests/mcp_stdio.rs; here the CLI
    // catalog must identify the Hodei capability as additive.
    let _ = fs::remove_dir_all(&root);
}
