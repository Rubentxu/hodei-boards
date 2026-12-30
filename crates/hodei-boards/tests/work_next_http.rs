//! Focal contract for the next-work preview and the claim
//! competition behind the coordination panel (HDB-324 / R9-17):
//!
//! - `GET /api/work/next?actor=<name>` serves the shared
//!   `preview_next` selection and reserves nothing: after the
//!   preview the candidate still reads `free`.
//! - Two actors competing for the same task: only the first
//!   claim succeeds; the loser's claim answers 409 and the loser
//!   can neither renew nor release the winner's reservation (no
//!   lease mutation on either refusal).
//! - A renew fenced with the wrong generation is refused without
//!   moving the lease; the holder's correct release frees the
//!   task for the competing actor.
//! - An expired lease no longer renews for its old holder and
//!   the task can be claimed again by a competing actor.
//! - Without an actor the preview answers 400.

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
        "hodei-boards-hdb324-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn task_source(id: &str, title: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody of {id}.\n\n## Acceptance Criteria\n\n- [ ] Confirmar el resultado al reabrir\n"
    )
}

fn init_project(label: &str) -> PathBuf {
    let root = unique_dir(label);
    for dir in ["backlog/tasks", "backlog/drafts"] {
        fs::create_dir_all(root.join(dir)).expect("create dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"NextTest\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    fs::write(
        root.join("backlog/tasks/task-1 - First.md"),
        task_source("TASK-1", "First"),
    )
    .expect("seed task-1");
    fs::write(
        root.join("backlog/tasks/task-2 - Second.md"),
        task_source("TASK-2", "Second"),
    )
    .expect("seed task-2");
    root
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

async fn eligibility(app: axum::Router, task: &str, actor: &str) -> Value {
    let (status, body) = call(
        app,
        "GET",
        &format!("/api/tasks/{task}/eligibility?actor={actor}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "eligibility 200: {body}");
    body
}

#[tokio::test]
async fn next_preview_reserves_nothing_and_claim_competition_is_fenced() {
    let root = init_project("competition");
    let app = local_app(&root);

    // The preview serves the motor selection and writes nothing.
    let (status, preview) = call(app.clone(), "GET", "/api/work/next?actor=alice", None).await;
    assert_eq!(status, StatusCode::OK, "next preview 200: {preview}");
    assert_eq!(preview["reserved"], json!(false));
    assert_eq!(preview["suggestionDoesNotReserve"], json!(true));
    assert_eq!(preview["actor"], json!("alice"));
    let selected = preview["selected"]["taskId"].as_str().expect("selected");
    let ranked_first = preview["rankedEligible"][0]["taskId"]
        .as_str()
        .expect("ranked first");
    assert_eq!(selected, ranked_first);
    let free = eligibility(app.clone(), selected, "alice").await;
    assert_eq!(free["claimState"], json!("free"), "preview reserved: {free}");
    assert_eq!(free["eligible"], json!(true), "{free}");

    // Without an actor the preview is a 400, never a guess.
    let (status, _) = call(app.clone(), "GET", "/api/work/next", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Alice wins the competition for TASK-1.
    let (status, claimed) = call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/claim",
        Some(json!({"actor": "alice", "leaseTtlSeconds": 3600})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "alice claim 200: {claimed}");
    assert_eq!(claimed["holderSubject"], json!("alice"));
    let generation = claimed["generation"].as_u64().expect("generation");
    let lease = claimed["leaseExpiresAtUnix"].as_i64().expect("lease");

    // Bob's competing claim is a real 409 and changes nothing.
    let (status, refused) = call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/claim",
        Some(json!({"actor": "bob", "leaseTtlSeconds": 3600})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "bob claim refused: {refused}");

    let for_bob = eligibility(app.clone(), "TASK-1", "bob").await;
    assert_eq!(for_bob["claimState"], json!("held-by-other"));
    assert_eq!(for_bob["claimHolderSubject"], json!("alice"));
    assert_eq!(for_bob["eligible"], json!(false));
    let for_alice = eligibility(app.clone(), "TASK-1", "alice").await;
    assert_eq!(for_alice["claimState"], json!("held-by-you"));
    assert_eq!(for_alice["leaseExpiresAtUnix"], json!(lease));

    // The loser can neither release nor renew the winner's lease.
    for (route, body) in [
        (
            "/api/tasks/TASK-1/release",
            json!({"actor": "bob", "generation": generation}),
        ),
        (
            "/api/tasks/TASK-1/renew",
            json!({"actor": "bob", "generation": generation, "leaseTtlSeconds": 3600}),
        ),
    ] {
        let (status, refused) = call(app.clone(), "POST", route, Some(body)).await;
        assert!(
            status == StatusCode::CONFLICT || status == StatusCode::BAD_REQUEST,
            "bob {route} refused: {status} {refused}"
        );
    }
    let after_bob = eligibility(app.clone(), "TASK-1", "alice").await;
    assert_eq!(after_bob["claimState"], json!("held-by-you"));
    assert_eq!(after_bob["leaseExpiresAtUnix"], json!(lease));

    // A renew fenced with the wrong generation moves nothing.
    let (status, _) = call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/renew",
        Some(json!({"actor": "alice", "generation": generation + 9, "leaseTtlSeconds": 3600})),
    )
    .await;
    assert!(status == StatusCode::CONFLICT || status == StatusCode::BAD_REQUEST);
    let after_wrong = eligibility(app.clone(), "TASK-1", "alice").await;
    assert_eq!(after_wrong["leaseExpiresAtUnix"], json!(lease));

    // The holder's correct release frees the task; bob now wins it.
    let (status, released) = call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/release",
        Some(json!({"actor": "alice", "generation": generation})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "alice release 200: {released}");
    let (status, claimed_bob) = call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/claim",
        Some(json!({"actor": "bob", "leaseTtlSeconds": 3600})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bob claim after release: {claimed_bob}");
    assert_eq!(claimed_bob["holderSubject"], json!("bob"));
    let bob_generation = claimed_bob["generation"].as_u64().expect("bob generation");

    // While bob holds TASK-1, alice's next preview skips it.
    let (status, preview2) = call(app.clone(), "GET", "/api/work/next?actor=alice", None).await;
    assert_eq!(status, StatusCode::OK, "second preview: {preview2}");
    let ranked_ids: Vec<&str> = preview2["rankedEligible"]
        .as_array()
        .expect("ranked")
        .iter()
        .filter_map(|entry| entry["taskId"].as_str())
        .collect();
    assert!(!ranked_ids.contains(&"TASK-1"), "held task ranked: {ranked_ids:?}");
    assert_eq!(preview2["selected"]["taskId"], json!("TASK-2"));

    // An expired lease cannot be renewed by its old holder, and
    // the task becomes claimable again.
    let (status, released_bob) = call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/release",
        Some(json!({"actor": "bob", "generation": bob_generation})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bob release: {released_bob}");
    let (status, short) = call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/claim",
        Some(json!({"actor": "alice", "leaseTtlSeconds": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "short claim: {short}");
    let short_generation = short["generation"].as_u64().expect("short generation");
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let expired = eligibility(app.clone(), "TASK-1", "alice").await;
    assert_eq!(expired["claimState"], json!("expired"), "expired: {expired}");
    let (status, _) = call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/renew",
        Some(json!({"actor": "alice", "generation": short_generation, "leaseTtlSeconds": 3600})),
    )
    .await;
    assert!(
        status == StatusCode::CONFLICT || status == StatusCode::BAD_REQUEST,
        "expired renew refused with {status}"
    );
    let still_expired = eligibility(app.clone(), "TASK-1", "alice").await;
    assert_eq!(still_expired["claimState"], json!("expired"));
    let (status, takeover) = call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/claim",
        Some(json!({"actor": "bob", "leaseTtlSeconds": 3600})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "takeover after expiry: {takeover}");
    assert_eq!(takeover["holderSubject"], json!("bob"));

    let _ = fs::remove_dir_all(&root);
}
