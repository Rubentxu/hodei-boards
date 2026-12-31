//! HDB-34 (AG-04) integration: deterministic preview sharing validation
//! and scope with apply, recoverable conflicts with original/proposed/
//! current state and preserved candidates, non-transferable tokens
//! revalidated against current claim and revision, batch receipts per
//! item (confirmed/rejected/failed/indeterminate) with retry reuse and
//! lost-response reconciliation, the Hodei UI never announcing
//! confirmation without a pertinent receipt, and the unchanged baseline
//! batch contract of the Backlog profile.
//!
//! The cases are split by responsibility under `task_changes/`:
//! preview (deterministic preview sharing validation and scope
//! without reserving), apply (conflict states with preserved
//! candidates and redo, plus non-transferable tokens
//! revalidated against the current claim), receipts (per-item
//! batch receipts, retry reuse and lost-response
//! reconciliation) and parity (UI confirmation gated on a
//! receipt, the baseline batch contract and the CLI/MCP
//! surfaces sharing the same use cases). The shared fixtures
//! stay in this root module.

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

#[path = "task_changes/apply.rs"]
mod apply;
#[path = "task_changes/parity.rs"]
mod parity;
#[path = "task_changes/preview.rs"]
mod preview;
#[path = "task_changes/receipts.rs"]
mod receipts;
#[path = "task_changes/review.rs"]
mod review;
#[path = "task_changes/patch_matrix.rs"]
mod patch_matrix;
