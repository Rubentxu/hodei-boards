//! Focal contract for the decision revision fence (HDB-326 / R9-14):
//!
//! - `GET /api/decisions/{id}` serves `revision`, the SHA-256 of the
//!   stored file bytes — the same digest `expectedRevision` is
//!   checked against on update (mirrors documents/HDB-322).
//! - `PUT /api/decisions/{id}` (review and supersession alike) with
//!   the served revision writes and answers 200 with the new
//!   revision; with a stale revision it answers 409 and the file
//!   stays byte-for-byte unchanged — the fence is revalidated inside
//!   the store under the record lock, so a change between opening
//!   the panel and confirming never overwrites silently. Without a
//!   revision (absent or null) the legacy unfenced write still
//!   works; a non-string revision answers 400 without writing.
//! - A correct fenced write is contrasted against the stored record
//!   (status, link and reason); the browser journeys contrast the
//!   same write against `decision view` by CLI.
//!
//! Declared legacy treatment: direct API callers (and the classic
//! pages, CLI and MCP tools, which never send a revision) keep the
//! unfenced write. The Studio decisions panel always sends the
//! served revision and refuses fail-closed when none was served.

use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::decisions::{DecisionCreateInput, DecisionStore};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::project::ProjectContext;
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb326-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn init_project(label: &str) -> PathBuf {
    let root = unique_dir(label);
    for dir in ["backlog/tasks", "backlog/docs", "backlog/decisions"] {
        fs::create_dir_all(root.join(dir)).expect("create dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"DecisionRevisionTest\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn seed_decision(root: &Path, title: &str) -> String {
    let project = ProjectContext::open(root).expect("load project");
    let store = DecisionStore::from_project(&project);
    let decision = store
        .create_decision(DecisionCreateInput {
            title: title.to_string(),
            status: None,
            context: Some("Contexto semilla.\n".to_string()),
            decision: Some("Decision semilla.\n".to_string()),
            consequences: Some("Consecuencias semilla.\n".to_string()),
            alternatives: None,
        })
        .expect("seed decision");
    decision.id
}

fn decision_file_bytes(root: &Path, id: &str) -> Vec<u8> {
    let project = ProjectContext::open(root).expect("load project");
    let store = DecisionStore::from_project(&project);
    let decision = store
        .get_decision(id)
        .expect("get decision")
        .expect("decision must exist");
    fs::read(store.file_path(&decision)).expect("read decision file")
}

fn stored_decision(root: &Path, id: &str) -> hodei_boards_backlog::decisions::Decision {
    let project = ProjectContext::open(root).expect("load project");
    let store = DecisionStore::from_project(&project);
    store
        .get_decision(id)
        .expect("get decision")
        .expect("decision must exist")
}

fn local_app(root: &Path) -> axum::Router {
    let project = ProjectContext::open(root).expect("load project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    local_router(state)
}

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1");
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let response = app
        .oneshot(
            builder
                .body(Body::from(
                    body.map(|value| value.to_string()).unwrap_or_default(),
                ))
                .expect("body"),
        )
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[tokio::test]
async fn served_revision_fences_review_and_supersession_puts() {
    let root = init_project("fence");
    assert_eq!(seed_decision(&root, "Decision cercada"), "decision-1");
    assert_eq!(seed_decision(&root, "Decision candidata"), "decision-2");
    let app = local_app(&root);

    // The read serves the revision of the stored bytes.
    let (status, read) = call(app.clone(), "GET", "/api/decisions/decision-1", None).await;
    assert_eq!(status, StatusCode::OK, "GET answers 200: {read}");
    let served = read["revision"].as_str().expect("revision served");
    assert_eq!(served, sha256_hex(&decision_file_bytes(&root, "decision-1")));
    assert_eq!(read["status"].as_str(), Some("proposed"));

    // A stale fence answers 409 and writes nothing (SHA before/after).
    let before = decision_file_bytes(&root, "decision-1");
    let (status, conflict) = call(
        app.clone(),
        "PUT",
        "/api/decisions/decision-1",
        Some(json!({
            "status": "accepted",
            "resolutionReason": "Motivo cercado",
            "expectedRevision": "0".repeat(64),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "stale PUT answers 409: {conflict}");
    assert!(
        conflict.to_string().contains("changed concurrently"),
        "409 names the concurrent change: {conflict}"
    );
    assert_eq!(
        decision_file_bytes(&root, "decision-1"),
        before,
        "409 must not write a byte"
    );
    assert_eq!(stored_decision(&root, "decision-1").status, "proposed");

    // The served fence writes and the response carries the new one.
    let (status, written) = call(
        app.clone(),
        "PUT",
        "/api/decisions/decision-1",
        Some(json!({
            "status": "accepted",
            "resolutionReason": "Motivo cercado",
            "expectedRevision": served,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "fenced PUT answers 200: {written}");
    assert_eq!(
        written["revision"].as_str().expect("new revision served"),
        sha256_hex(&decision_file_bytes(&root, "decision-1"))
    );
    assert_ne!(decision_file_bytes(&root, "decision-1"), before);
    // Contrast against the stored record (the CLI `decision view`
    // contrast over the same fields runs in the browser journeys).
    let stored = stored_decision(&root, "decision-1");
    assert_eq!(stored.status, "accepted");
    assert_eq!(stored.resolution_reason.as_deref(), Some("Motivo cercado"));

    // Supersession is fenced too: stale answers 409 without writing,
    // the served revision substitutes.
    let (status, reread) = call(app.clone(), "GET", "/api/decisions/decision-1", None).await;
    assert_eq!(status, StatusCode::OK, "GET answers 200: {reread}");
    let fence = reread["revision"].as_str().expect("revision served");
    let before_supersede = decision_file_bytes(&root, "decision-1");
    let (status, _) = call(
        app.clone(),
        "PUT",
        "/api/decisions/decision-1",
        Some(json!({
            "status": "superseded",
            "supersededBy": "decision-2",
            "resolutionReason": "Sustituida cercada",
            "expectedRevision": "0".repeat(64),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "stale supersede answers 409");
    assert_eq!(
        decision_file_bytes(&root, "decision-1"),
        before_supersede,
        "409 must not write a byte"
    );
    let (status, written) = call(
        app.clone(),
        "PUT",
        "/api/decisions/decision-1",
        Some(json!({
            "status": "superseded",
            "supersededBy": "decision-2",
            "resolutionReason": "Sustituida cercada",
            "expectedRevision": fence,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "fenced supersede answers 200: {written}");
    let stored = stored_decision(&root, "decision-1");
    assert_eq!(stored.status, "superseded");
    assert_eq!(stored.superseded_by.as_deref(), Some("decision-2"));

    // Legacy unfenced writes still work, absent or null revision
    // (declared compatibility; the Studio panel never sends these).
    let (status, _) = call(
        app.clone(),
        "PUT",
        "/api/decisions/decision-2",
        Some(json!({ "status": "accepted", "resolutionReason": "Aceptada legacy" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "legacy PUT without revision writes");
    let (status, _) = call(
        app,
        "PUT",
        "/api/decisions/decision-2",
        Some(json!({
            "resolutionReason": "Motivo legacy nulo",
            "expectedRevision": Value::Null,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "legacy PUT with null revision writes");
    assert_eq!(
        stored_decision(&root, "decision-2")
            .resolution_reason
            .as_deref(),
        Some("Motivo legacy nulo")
    );
}

#[tokio::test]
async fn non_string_expected_revision_answers_400_without_writing() {
    let root = init_project("badtype");
    assert_eq!(seed_decision(&root, "Decision tipo"), "decision-1");
    let app = local_app(&root);
    let before = decision_file_bytes(&root, "decision-1");
    let (status, body) = call(
        app,
        "PUT",
        "/api/decisions/decision-1",
        Some(json!({ "status": "accepted", "expectedRevision": 123 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "typed fence answers 400: {body}");
    assert_eq!(
        decision_file_bytes(&root, "decision-1"),
        before,
        "400 must not write a byte"
    );
}
