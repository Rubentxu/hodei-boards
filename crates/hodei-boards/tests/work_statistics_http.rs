//! Focal contract for the Studio statistics summary and its
//! explained collections (HDB-325 / R9-24):
//!
//! - `GET /api/work/statistics?actor=<name>` serves totals, barred
//!   breakdowns and the attention list computed in Rust: bucket
//!   counts sum to the total by status, shares are finite, and an
//!   empty assignee filter still answers a zero collection (no
//!   division by zero, no NaN share).
//! - `GET /api/work/statistics/collection` returns the concrete
//!   tasks composing an indicator, with the served reason for
//!   belonging: by status, by assignee, by priority, by attention
//!   and by dependent task (blockers). Each collection total
//!   equals its item count and matches the summary bucket.
//! - Without an actor both endpoints answer 400; an empty project
//!   serves total 0 with 0.0 shares.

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
        "hodei-boards-hdb325-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn task_source(
    id: &str,
    title: &str,
    status: &str,
    assignee: &str,
    priority: Option<&str>,
    dependencies: &[&str],
) -> String {
    let priority_line = priority
        .map(|value| format!("priority: {value}\n"))
        .unwrap_or_default();
    let deps = dependencies.join(", ");
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee:\n  - {assignee}\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{priority_line}dependencies: [{deps}]\n---\n\n## Description\n\nBody of {id}.\n\n## Acceptance Criteria\n\n- [ ] Confirmar el resultado al reabrir\n"
    )
}

fn init_project(label: &str, seed: bool) -> PathBuf {
    let root = unique_dir(label);
    for dir in ["backlog/tasks", "backlog/drafts"] {
        fs::create_dir_all(root.join(dir)).expect("create dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"StatsTest\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\npriorities: [\"High\", \"Low\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    if seed {
        fs::write(
            root.join("backlog/tasks/task-1 - First.md"),
            task_source("TASK-1", "First", "To Do", "alice", Some("high"), &["TASK-2"]),
        )
        .expect("seed task-1");
        fs::write(
            root.join("backlog/tasks/task-2 - Second.md"),
            task_source("TASK-2", "Second", "To Do", "bob", Some("low"), &[]),
        )
        .expect("seed task-2");
        fs::write(
            root.join("backlog/tasks/task-3 - Third.md"),
            task_source("TASK-3", "Third", "Done", "alice", Some("High"), &[]),
        )
        .expect("seed task-3");
    }
    root
}

fn local_app(root: &Path) -> axum::Router {
    let project = ProjectContext::open(root).expect("load project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    local_router(state)
}

async fn call(app: axum::Router, uri: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header(header::HOST, "127.0.0.1")
                .body(Body::empty())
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

fn bucket<'a>(summary: &'a Value, section: &str, key: &str) -> &'a Value {
    summary[section]
        .as_array()
        .expect("section array")
        .iter()
        .find(|entry| entry["key"] == json!(key))
        .unwrap_or_else(|| panic!("bucket {section}/{key} in {summary}"))
}

fn collection_ids(collection: &Value) -> Vec<String> {
    collection["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["taskId"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn statistics_summary_and_explained_collections_match() {
    let root = init_project("summary", true);
    let app = local_app(&root);

    // The summary is computed in Rust: counts, shares, attention.
    let (status, summary) = call(app.clone(), "/api/work/statistics?actor=alice").await;
    assert_eq!(status, StatusCode::OK, "summary 200: {summary}");
    assert_eq!(summary["coverageStatus"], json!("complete"));
    assert_eq!(summary["partial"], json!(false));
    assert_eq!(summary["total"], json!(3));
    assert_eq!(bucket(&summary, "statuses", "To Do")["count"], json!(2));
    assert_eq!(bucket(&summary, "statuses", "Done")["count"], json!(1));
    assert_eq!(bucket(&summary, "statuses", "In Progress")["count"], json!(0));
    assert_eq!(bucket(&summary, "assignees", "alice")["count"], json!(2));
    assert_eq!(bucket(&summary, "assignees", "bob")["count"], json!(1));
    assert_eq!(bucket(&summary, "priorities", "High")["count"], json!(2));
    assert_eq!(bucket(&summary, "priorities", "Low")["count"], json!(1));
    for section in ["statuses", "priorities", "assignees"] {
        for entry in summary[section].as_array().expect("buckets") {
            let share = entry["sharePercent"].as_f64().expect("finite share");
            assert!(share.is_finite(), "share must be finite: {entry}");
        }
    }
    // TASK-1 waits on the unfinished TASK-2: served attention.
    let attention = summary["attention"].as_array().expect("attention");
    assert_eq!(attention.len(), 1, "{summary}");
    assert_eq!(attention[0]["taskId"], json!("TASK-1"));
    assert_eq!(attention[0]["blockers"], json!(["TASK-2"]));
    assert_eq!(attention[0]["reasons"], json!(["Espera a TASK-2"]));

    // Without an actor both endpoints are a clean 400.
    for uri in ["/api/work/statistics", "/api/work/statistics/collection"] {
        let (status, _) = call(app.clone(), uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
    }

    // By status: the collection matches the summary bucket exactly.
    let (status, collection) =
        call(app.clone(), "/api/work/statistics/collection?actor=alice&status=To%20Do").await;
    assert_eq!(status, StatusCode::OK, "status collection: {collection}");
    assert_eq!(collection["total"], json!(2));
    assert_eq!(collection_ids(&collection), vec!["TASK-1", "TASK-2"]);
    assert_eq!(collection["origin"], json!("Estado: To Do"));
    for item in collection["items"].as_array().expect("items") {
        assert_eq!(item["reason"], json!("Estado: To Do"), "{item}");
    }

    // By assignee.
    let (status, collection) =
        call(app.clone(), "/api/work/statistics/collection?actor=alice&assignee=alice").await;
    assert_eq!(status, StatusCode::OK, "assignee collection: {collection}");
    assert_eq!(collection["total"], json!(2));
    assert_eq!(collection_ids(&collection), vec!["TASK-1", "TASK-3"]);
    assert_eq!(collection["items"][0]["reason"], json!("Responsable: alice"));

    // By priority (stored spelling differs in case from the label).
    let (status, collection) =
        call(app.clone(), "/api/work/statistics/collection?actor=alice&priority=High").await;
    assert_eq!(status, StatusCode::OK, "priority collection: {collection}");
    assert_eq!(collection["total"], json!(2));
    assert_eq!(collection_ids(&collection), vec!["TASK-1", "TASK-3"]);

    // By attention.
    let (status, collection) =
        call(app.clone(), "/api/work/statistics/collection?actor=alice&attention=true").await;
    assert_eq!(status, StatusCode::OK, "attention collection: {collection}");
    assert_eq!(collection["total"], json!(1));
    assert_eq!(collection_ids(&collection), vec!["TASK-1"]);
    assert_eq!(collection["items"][0]["reason"], json!("Espera a TASK-2"));

    // By dependent task: itself plus its unfinished blocker.
    let (status, collection) =
        call(app.clone(), "/api/work/statistics/collection?actor=alice&task=TASK-1").await;
    assert_eq!(status, StatusCode::OK, "blockers collection: {collection}");
    assert_eq!(collection["total"], json!(2));
    assert_eq!(collection_ids(&collection), vec!["TASK-1", "TASK-2"]);
    assert_eq!(
        collection["items"][1]["reason"],
        json!("Bloquea a TASK-1 · Estado: To Do")
    );

    // An assignee nobody has serves a true zero collection.
    let (status, collection) = call(
        app.clone(),
        "/api/work/statistics/collection?actor=alice&assignee=nobody",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "empty collection: {collection}");
    assert_eq!(collection["total"], json!(0));
    assert_eq!(collection["coverageStatus"], json!("complete"));
    assert!(collection["items"].as_array().expect("items").is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn statistics_empty_project_serves_finite_zero_shares() {
    let root = init_project("empty", false);
    let app = local_app(&root);

    let (status, summary) = call(app.clone(), "/api/work/statistics?actor=alice").await;
    assert_eq!(status, StatusCode::OK, "empty summary: {summary}");
    assert_eq!(summary["total"], json!(0));
    assert_eq!(summary["coverageStatus"], json!("complete"));
    assert_eq!(bucket(&summary, "statuses", "To Do")["count"], json!(0));
    assert_eq!(
        bucket(&summary, "statuses", "To Do")["sharePercent"],
        json!(0.0)
    );
    assert!(summary["assignees"].as_array().expect("assignees").is_empty());
    assert!(summary["attention"].as_array().expect("attention").is_empty());

    let (status, collection) = call(
        app.clone(),
        "/api/work/statistics/collection?actor=alice&status=To%20Do",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "empty collection: {collection}");
    assert_eq!(collection["total"], json!(0));

    let _ = fs::remove_dir_all(&root);
}
