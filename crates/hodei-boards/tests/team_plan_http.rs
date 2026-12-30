//! Focal contract for the team-plan HTTP routes (HDB-323 / R9-15):
//!
//! - `POST /api/work/team-plan/preview` answers the planning
//!   motor's forecast (per-task from/to iteration, team and
//!   milestone) and writes no byte.
//! - `POST /api/work/team-plan/apply` with the previewed revisions
//!   applies the same forecast; an omitted milestone selection
//!   (`Keep`, the serde default) preserves each task's milestone.
//! - An apply fenced with a stale revision degrades only that
//!   task to a `conflict` entry and leaves its file untouched.
//! - An HTTP apply without `expectedRevisions` for every
//!   requested task is a 400 and writes nothing, even over a
//!   concurrent edit (the engine's internal apply-start fallback
//!   never applies on this route).
//! - An empty team string is a 400, never a silent clear.

use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb323-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn task_source(id: &str, title: &str, milestone: &str, iteration: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nmilestone: {milestone}\nhodei:\n  schemaVersion: 1\n  planning:\n    iteration: '{iteration}'\n---\n\n## Description\n\nBody of {id}.\n"
    )
}

fn init_project(label: &str) -> PathBuf {
    let root = unique_dir(label);
    for dir in ["backlog/tasks", "backlog/drafts"] {
        fs::create_dir_all(root.join(dir)).expect("create dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"PlanTest\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    fs::write(
        root.join("backlog/tasks/task-1 - Parent.md"),
        task_source("TASK-1", "Parent", "m-0", "2026-11"),
    )
    .expect("seed task-1");
    fs::write(
        root.join("backlog/tasks/task-2 - Other.md"),
        task_source("TASK-2", "Other", "m-1", "2026-11"),
    )
    .expect("seed task-2");
    root
}

fn task_bytes(root: &Path, file: &str) -> Vec<u8> {
    fs::read(root.join("backlog/tasks").join(file)).expect("read task file")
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
async fn preview_writes_nothing_and_apply_keeps_omitted_milestone() {
    let root = init_project("keep");
    let app = local_app(&root);
    let before1 = task_bytes(&root, "task-1 - Parent.md");

    // Milestone omitted entirely: the serde default is Keep.
    let request = json!({
        "requestedIds": ["TASK-1"],
        "targetIteration": "2027-01",
        "team": "platform",
    });
    let (status, preview) = call(
        app.clone(),
        "POST",
        "/api/work/team-plan/preview",
        Some(request.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "preview answers 200: {preview}");
    assert_eq!(preview["previewOnly"], json!(true));
    assert_eq!(preview["milestoneChange"]["mode"], json!("keep"));
    let entry = &preview["entries"][0];
    assert_eq!(entry["taskId"], json!("TASK-1"));
    assert_eq!(entry["action"], json!("apply"));
    assert_eq!(entry["fromIteration"], json!("2026-11"));
    assert_eq!(entry["toIteration"], json!("2027-01"));
    assert_eq!(entry["toTeam"], json!("platform"));
    assert_eq!(entry["fromMilestone"], json!("m-0"));
    assert_eq!(entry["toMilestone"], json!("m-0"));
    assert_eq!(entry["milestonePreserved"], json!(true));
    assert_eq!(
        task_bytes(&root, "task-1 - Parent.md"),
        before1,
        "preview must write nothing"
    );

    // Apply fenced with the previewed revision: same forecast lands.
    let revision = entry["currentRevision"].as_str().expect("revision served");
    let mut apply_request = request.clone();
    apply_request["expectedRevisions"] = json!({ "TASK-1": revision });
    let (status, applied) = call(
        app.clone(),
        "POST",
        "/api/work/team-plan/apply",
        Some(apply_request),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "apply answers 200: {applied}");
    assert_eq!(applied["previewOnly"], json!(false));
    let entry = &applied["entries"][0];
    assert_eq!(entry["action"], json!("applied"));
    assert_eq!(entry["toIteration"], preview["entries"][0]["toIteration"]);
    assert_eq!(entry["toTeam"], preview["entries"][0]["toTeam"]);
    assert_eq!(entry["milestonePreserved"], json!(true));

    let after = String::from_utf8_lossy(&task_bytes(&root, "task-1 - Parent.md")).to_string();
    assert!(after.contains("milestone: m-0"), "milestone kept: {after}");
    assert!(after.contains("iteration: '2027-01'"), "cycle moved: {after}");
    assert!(after.contains("team: 'platform'"), "team assigned: {after}");
}

#[tokio::test]
async fn stale_revision_degrades_to_conflict_and_writes_nothing() {
    let root = init_project("stale");
    let app = local_app(&root);
    let before = task_bytes(&root, "task-2 - Other.md");

    let (status, applied) = call(
        app.clone(),
        "POST",
        "/api/work/team-plan/apply",
        Some(json!({
            "requestedIds": ["TASK-2"],
            "targetIteration": "2027-02",
            "expectedRevisions": { "TASK-2": "0".repeat(64) },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "apply answers 200: {applied}");
    let entry = &applied["entries"][0];
    assert_eq!(entry["action"], json!("conflict"), "stale task conflicts: {applied}");
    assert_eq!(
        task_bytes(&root, "task-2 - Other.md"),
        before,
        "conflict must not write a byte"
    );

    // An empty team string is rejected, never read as a clear.
    let (status, _) = call(
        app,
        "POST",
        "/api/work/team-plan/preview",
        Some(json!({
            "requestedIds": ["TASK-2"],
            "targetIteration": "2027-02",
            "team": "",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "empty team answers 400");
}

#[tokio::test]
async fn apply_without_expected_revisions_is_400_and_writes_nothing() {
    let root = init_project("omit");
    let app = local_app(&root);
    let before1 = task_bytes(&root, "task-1 - Parent.md");
    let before2 = task_bytes(&root, "task-2 - Other.md");

    // No expectedRevisions at all: 400, and neither file moves.
    let (status, body) = call(
        app.clone(),
        "POST",
        "/api/work/team-plan/apply",
        Some(json!({
            "requestedIds": ["TASK-1", "TASK-2"],
            "targetIteration": "2027-03",
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "apply without revisions answers 400: {body}"
    );
    assert_eq!(
        task_bytes(&root, "task-1 - Parent.md"),
        before1,
        "unfenced apply must write nothing (task-1)"
    );
    assert_eq!(
        task_bytes(&root, "task-2 - Other.md"),
        before2,
        "unfenced apply must write nothing (task-2)"
    );

    // A fence for only one of the two tasks is still incomplete.
    let (status, body) = call(
        app.clone(),
        "POST",
        "/api/work/team-plan/apply",
        Some(json!({
            "requestedIds": ["TASK-1", "TASK-2"],
            "targetIteration": "2027-03",
            "expectedRevisions": { "TASK-1": "0".repeat(64) },
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "partially fenced apply answers 400: {body}"
    );
    assert_eq!(task_bytes(&root, "task-1 - Parent.md"), before1);
    assert_eq!(task_bytes(&root, "task-2 - Other.md"), before2);

    // Preview, then a concurrent edit lands on disk; an unfenced
    // apply must still refuse (400) instead of applying over it.
    let (status, preview) = call(
        app.clone(),
        "POST",
        "/api/work/team-plan/preview",
        Some(json!({
            "requestedIds": ["TASK-1"],
            "targetIteration": "2027-03",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "preview answers 200: {preview}");
    let path = root.join("backlog/tasks/task-1 - Parent.md");
    let concurrent = String::from_utf8_lossy(&before1)
        .replace("title: Parent", "title: Parent concurrent");
    fs::write(&path, &concurrent).expect("write concurrent edit");
    let (status, body) = call(
        app,
        "POST",
        "/api/work/team-plan/apply",
        Some(json!({
            "requestedIds": ["TASK-1"],
            "targetIteration": "2027-03",
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "unfenced apply over a concurrent edit answers 400: {body}"
    );
    let after = String::from_utf8_lossy(&task_bytes(&root, "task-1 - Parent.md")).to_string();
    assert_eq!(after, concurrent, "concurrent edit stands untouched");
    assert!(
        !after.contains("2027-03"),
        "unfenced apply must not move the iteration: {after}"
    );
}
