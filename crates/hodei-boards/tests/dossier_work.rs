//! HDB-42 (UX-04) integration: the dossier keeps native state,
//! observed execution/coordination and evidence/acceptance apart
//! with source and revision each; an external Done stays visible
//! without an invented acceptance; renumbering keeps fulfillment
//! while editing moves evidence to history without accrediting
//! the new text; an unknown result blocks blind retry until
//! reconciliation; controls appear only when the INT-01
//! reference adapter offers them; handoff conserves candidates
//! and checkpoint without a new claim or re-execution; and the
//! API answers the same authorized view as the CLI with uniform
//! absence across scopes.
//!
//! Split by consumption surface (HDB-218): the shared
//! fixture (project creation, direct binary calls and
//! the in-process API client) stays in this root module;
//! `cli` drives the dossier through the binary and `api`
//! through the local API and the local execution service.
//! One Cargo target.

use std::collections::BTreeSet;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards::task_dossier;
use hodei_boards::task_execution::{current_binding, ExecutionService};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{FocusList, ReferenceExecutor};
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
        "hodei-boards-hdb42-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Dossier Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Dossier Work.md")
}

fn write_task(root: &Path, status: &str, criteria: &[&str]) -> PathBuf {
    let lines: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let content = format!(
        "---\nid: TASK-1\ntitle: Dossier Work\nstatus: {status}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
        lines.join("\n")
    );
    let path = task_path(root);
    fs::write(&path, content).expect("write task");
    path
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn parse_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(output)))
}

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(output.status.success(), "{} {:?}", stderr(&output), args);
    parse_json(&output)
}

fn dossier(root: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["dossier", "TASK-1", "--json"];
    args.extend_from_slice(extra);
    run_json(root, &args)
}

fn add_verified(root: &Path, criterion: &str) -> Value {
    run_json(
        root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            criterion,
            "--producer",
            "runner",
            "--method",
            "cmd:true",
            "--run",
            "true",
            "--json",
        ],
    )
}

fn control<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["controls"]
        .as_array()
        .expect("controls")
        .iter()
        .find(|entry| entry["id"] == json!(id))
        .unwrap_or_else(|| panic!("control {id} missing in {view}"))
}

fn intervention_codes(view: &Value) -> Vec<String> {
    view["interventions"]
        .as_array()
        .expect("interventions")
        .iter()
        .map(|entry| {
            format!(
                "{}:{}",
                entry["kind"].as_str().unwrap_or("?"),
                entry["causeCode"].as_str().unwrap_or("?")
            )
        })
        .collect()
}

fn strip_clock_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("issuedAt");
            map.remove("checkpointIssuedAt");
            for child in map.values_mut() {
                strip_clock_fields(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                strip_clock_fields(child);
            }
        }
        _ => {}
    }
}

async fn api_call(
    app: axum::Router,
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
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[path = "dossier_work/api.rs"]
mod api;
#[path = "dossier_work/cli.rs"]
mod cli;
