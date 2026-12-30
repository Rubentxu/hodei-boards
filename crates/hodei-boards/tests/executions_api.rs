//! HDB-329 / R9-22 execution center over HTTP: deterministic
//! issuance with replay, delivery with a lost response,
//! reconciliation before any re-emission, no duplicated
//! delivery or receipts on retry, the same identity surviving
//! a server restart (fresh reference harness, same journal),
//! honest simulated-provider absence, and task files never
//! touched by the center.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_authz::{
    AccountId, AuthenticationError, Credentials, PrincipalAuthenticator, PrincipalClaims,
    PrincipalId,
};
use hodei_boards::hosted::{HostedAuthorizer, HostedGate, PolicyBundleDraft, TrustedScope};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::sha256_hex;
use hodei_hrn::Hrn;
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
        "hodei-boards-hdb329-{tag}-{}-{nanos}-{counter}",
        process::id()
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
        "\"project_name\": \"Execution Center Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 First criterion holds\n- [ ] #2 Second criterion holds\n<!-- AC:END -->\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn state_for(root: &Path) -> LocalApiState {
    let project = ProjectContext::open(root).expect("project");
    LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
}

async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let payload = body
        .map(|value| Body::from(value.to_string()))
        .unwrap_or_else(Body::empty);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "127.0.0.1:6420")
                .header("content-type", "application/json")
                .body(payload)
                .expect("request"),
        )
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn assert_fabric_honest(fabric: &Value) {
    assert_eq!(
        fabric["enabled"],
        json!(fabric["wireTransport"].as_bool().unwrap_or(false)
            && fabric["endpointConfigured"].as_bool().unwrap_or(false)),
        "fabric availability must mirror wire+endpoint: {fabric}"
    );
    assert_eq!(fabric["cursor"], Value::Null, "{fabric}");
    assert_eq!(fabric["publication"], Value::Null, "{fabric}");
    let note = fabric["note"].as_str().expect("fabric note");
    assert!(note.contains("simulación"), "simulation must be stated: {note}");
}

#[tokio::test(flavor = "multi_thread")]
async fn issue_replay_lost_response_reconcile_without_duplication() {
    let root = unique_project("center");
    let task1 = write_task(&root, "TASK-1", "Alpha");
    let _task2 = write_task(&root, "TASK-2", "Beta");
    let before = sha256_hex(&fs::read(&task1).expect("task bytes"));
    let app = local_router(state_for(&root));

    // Issue: deterministic identity, pending, task untouched.
    let (status, issued) = call(
        &app,
        "POST",
        "/api/executions/issue",
        Some(json!({ "taskId": "TASK-1", "criterionIndex": 1, "actor": "alice" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{issued}");
    let request_id = issued["request"]["requestId"].as_str().expect("requestId").to_string();
    assert!(request_id.starts_with("exec-"), "{request_id}");
    assert_eq!(issued["replayed"], json!(false));
    assert_eq!(issued["projection"]["state"], json!("pending"));
    assert_eq!(issued["fabric"]["simulation"], json!(true));
    assert_fabric_honest(&issued["fabric"]);

    // Re-issue: same identity, replayed, no second request.
    let (status, replayed) = call(
        &app,
        "POST",
        "/api/executions/issue",
        Some(json!({ "taskId": "TASK-1", "criterionIndex": 1, "actor": "alice" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(replayed["request"]["requestId"], json!(request_id));
    assert_eq!(replayed["replayed"], json!(true));

    // A request bound to TASK-2 cannot be delivered as TASK-1.
    let (status, other) = call(
        &app,
        "POST",
        "/api/executions/issue",
        Some(json!({ "taskId": "TASK-2", "criterionIndex": 1, "actor": "alice" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{other}");
    let other_id = other["request"]["requestId"].as_str().expect("other id").to_string();
    let (status, crossed) = call(
        &app,
        "POST",
        "/api/executions/deliver",
        Some(json!({ "taskId": "TASK-1", "requestId": other_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{crossed}");

    // Lost response: attempt journaled, unknown-result, no receipts.
    let (status, lost) = call(
        &app,
        "POST",
        "/api/executions/deliver",
        Some(json!({ "taskId": "TASK-1", "requestId": request_id, "loseResponse": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lost}");
    assert_eq!(lost["delivery"]["responseLost"], json!(true));
    assert_eq!(lost["projection"]["state"], json!("unknown-result"));
    assert_eq!(lost["projection"]["deliveryAttempts"], json!(1));
    assert_eq!(lost["projection"]["receipts"].as_array().expect("receipts").len(), 0);
    assert_eq!(lost["harness"]["effects"], json!(1));

    // Reconcile in the same process: lookup ingests without a
    // new attempt, a new effect or a re-emission.
    let (status, reconciled) = call(
        &app,
        "POST",
        "/api/executions/reconcile",
        Some(json!({ "taskId": "TASK-1", "requestId": request_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reconciled}");
    assert_eq!(reconciled["reconcile"]["reconciled"], json!(true));
    assert_eq!(reconciled["reemitted"], json!(false));
    assert_eq!(reconciled["delivery"], Value::Null);
    assert_eq!(reconciled["projection"]["state"], json!("admitted"));
    assert_eq!(reconciled["projection"]["deliveryAttempts"], json!(1));
    assert_eq!(reconciled["projection"]["receipts"].as_array().expect("receipts").len(), 2);
    assert_eq!(reconciled["harness"]["effects"], json!(1));
    let run_id = reconciled["projection"]["currentResult"]["runRef"]["runId"]
        .as_str()
        .expect("runRef")
        .to_string();
    assert!(run_id.starts_with("run:reference:"), "{run_id}");

    // Retry delivery: duplicates only, receipts stay unique.
    let (status, retried) = call(
        &app,
        "POST",
        "/api/executions/deliver",
        Some(json!({ "taskId": "TASK-1", "requestId": request_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    let verdicts = retried["delivery"]["verdicts"].as_array().expect("verdicts");
    assert!(!verdicts.is_empty() && verdicts.iter().all(|v| v["verdict"] == "duplicate"), "{retried}");
    assert_eq!(retried["projection"]["receipts"].as_array().expect("receipts").len(), 2);
    assert_eq!(
        retried["projection"]["currentResult"]["runRef"]["runId"],
        json!(run_id)
    );

    // List: the issued request with its full history.
    let (status, list) = call(&app, "GET", "/api/executions", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let executions = list["executions"].as_array().expect("executions");
    let mine: Vec<&Value> = executions.iter().filter(|e| e["taskId"] == "TASK-1").collect();
    assert_eq!(mine.len(), 1, "{list}");
    assert_eq!(mine[0]["requestId"], json!(request_id));
    assert_eq!(mine[0]["projection"]["receipts"].as_array().expect("receipts").len(), 2);
    assert_fabric_honest(&list["fabric"]);

    // Negatives: missing actor, unknown request, unknown task.
    let (status, _) = call(
        &app,
        "POST",
        "/api/executions/issue",
        Some(json!({ "taskId": "TASK-1", "criterionIndex": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "POST",
        "/api/executions/deliver",
        Some(json!({ "taskId": "TASK-1", "requestId": "exec-nopegarbage" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "GET", "/api/executions/exec-x?taskId=TASK-9", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert_eq!(sha256_hex(&fs::read(&task1).expect("task bytes")), before);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_reappears_same_identity_and_reconciles_openly() {
    let root = unique_project("restart");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let first = local_router(state_for(&root));
    let (status, issued) = call(
        &first,
        "POST",
        "/api/executions/issue",
        Some(json!({ "taskId": "TASK-1", "criterionIndex": 2, "actor": "alice" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{issued}");
    let request_id = issued["request"]["requestId"].as_str().expect("requestId").to_string();
    let (status, lost) = call(
        &first,
        "POST",
        "/api/executions/deliver",
        Some(json!({ "taskId": "TASK-1", "requestId": request_id, "loseResponse": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lost}");
    assert_eq!(lost["projection"]["state"], json!("unknown-result"));

    // Fresh server process over the same journal: same identity,
    // same journaled attempt, still unknown-result.
    let second = local_router(state_for(&root));
    let (status, read) = call(
        &second,
        "GET",
        &format!("/api/executions/{request_id}?taskId=TASK-1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["request"]["requestId"], json!(request_id));
    assert_eq!(read["projection"]["state"], json!("unknown-result"));
    assert_eq!(read["projection"]["deliveryAttempts"], json!(1));
    assert_eq!(read["harness"]["effects"], json!(0), "fresh harness holds nothing: {read}");

    // Reconcile consults first (empty), then re-emits openly once.
    let (status, reconciled) = call(
        &second,
        "POST",
        "/api/executions/reconcile",
        Some(json!({ "taskId": "TASK-1", "requestId": request_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reconciled}");
    assert_eq!(reconciled["reemitted"], json!(true), "{reconciled}");
    assert_eq!(reconciled["reconcile"]["reconciled"], json!(true));
    assert_eq!(reconciled["projection"]["state"], json!("admitted"));
    assert_eq!(reconciled["projection"]["deliveryAttempts"], json!(2));
    let receipts = reconciled["projection"]["receipts"].as_array().expect("receipts");
    assert_eq!(receipts.len(), 2, "{reconciled}");
    assert_eq!(receipts[0]["receipt"]["sequence"], json!(1));
    assert_eq!(receipts[1]["receipt"]["sequence"], json!(2));

    // A further delivery after restart replays the consumer's
    // original receipts as duplicates: the attempt is journaled
    // (at-least-once), but receipts stay unique and the result
    // is still the single stored publication.
    let (status, retried) = call(
        &second,
        "POST",
        "/api/executions/deliver",
        Some(json!({ "taskId": "TASK-1", "requestId": request_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    let verdicts = retried["delivery"]["verdicts"].as_array().expect("verdicts");
    assert!(!verdicts.is_empty() && verdicts.iter().all(|v| v["verdict"] == "duplicate"), "{retried}");
    assert_eq!(retried["projection"]["receipts"].as_array().expect("receipts").len(), 2);
    assert_eq!(retried["projection"]["deliveryAttempts"], json!(3));
    let _ = fs::remove_dir_all(&root);
}

// --- Hosted gate focal (corrector de HDB-329) ---------------------
// In-process oneshot over the gated local router, the same pattern
// as the hosted suite (task_changes_hosted): with
// HODEI_BOARDS_HOSTED_MODE=1 the local binary does not even start
// (fail-closed at startup), so this coverage is in-process only and
// claims no executed HTTP coverage.

struct GateAuthenticator;

fn gate_claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}"))
            .expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

#[async_trait]
impl PrincipalAuthenticator for GateAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        match token {
            "alice" => Ok(gate_claims_for("acme", "User", "alice")),
            "carol" => Ok(gate_claims_for("other", "User", "carol")),
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

const GATE_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
"#;

fn gate_for_executions() -> Arc<HostedGate> {
    let bundle = PolicyBundleDraft::new("rev1", None, GATE_POLICY)
        .publish()
        .expect("valid bundle");
    let source = Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-main",
    )
    .expect("source hrn");
    let scope = TrustedScope::new("acme", None, source).expect("trusted scope");
    Arc::new(HostedGate::new(
        Arc::new(GateAuthenticator),
        Arc::new(HostedAuthorizer::new(bundle)),
        scope,
    ))
}

fn journal_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else if let Ok(bytes) = fs::read(&path) {
                out.insert(
                    path.strip_prefix(base)
                        .expect("under root")
                        .to_string_lossy()
                        .replace('\\', "/"),
                    sha256_hex(&bytes),
                );
            }
        }
    }
    let base = root.join(".hodei-boards");
    let mut out = BTreeMap::new();
    walk(&base, root, &mut out);
    out
}

async fn call_with_token(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value, String) {
    let payload = body
        .map(|value| Body::from(value.to_string()))
        .unwrap_or_else(Body::empty);
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let raw = String::from_utf8_lossy(&bytes).into_owned();
    let doc = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, doc, raw)
}

#[tokio::test(flavor = "multi_thread")]
async fn hosted_gate_uniform_404_and_journal_untouched() {
    let root = unique_project("hosted-gate");
    let _ = write_task(&root, "TASK-1", "Alpha");

    // Seed a real journal entry through the local (ungated) profile.
    let local = local_router(state_for(&root));
    let (status, issued) = call(
        &local,
        "POST",
        "/api/executions/issue",
        Some(json!({ "taskId": "TASK-1", "criterionIndex": 1, "actor": "alice" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{issued}");
    let request_id = issued["request"]["requestId"]
        .as_str()
        .expect("requestId")
        .to_string();

    // Same project, hosted gate composed: in-process oneshot only.
    let project = ProjectContext::open(&root).expect("project");
    let gated_state =
        LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
            .with_hosted_gate(gate_for_executions());
    let gated = local_router(gated_state);

    let before = journal_snapshot(&root);
    assert!(!before.is_empty(), "seed journal must exist: {before:?}");

    let routes: Vec<(&str, String, Option<Value>)> = vec![
        ("GET", "/api/executions".to_string(), None),
        (
            "GET",
            format!("/api/executions/{request_id}?taskId=TASK-1"),
            None,
        ),
        (
            "POST",
            "/api/executions/issue".to_string(),
            Some(json!({ "taskId": "TASK-1", "criterionIndex": 1, "actor": "alice" })),
        ),
        (
            "POST",
            "/api/executions/deliver".to_string(),
            Some(json!({ "taskId": "TASK-1", "requestId": request_id })),
        ),
        (
            "POST",
            "/api/executions/reconcile".to_string(),
            Some(json!({ "taskId": "TASK-1", "requestId": request_id })),
        ),
    ];

    // Exact gate behaviour, measured in-process: without
    // credentials the gate authentication middleware rejects with
    // 401 before any handler runs. With an authenticated principal
    // every executions route answers the same uniform 404 (another
    // tenant without any permit is stopped at the gate middleware;
    // a principal holding read and write permits reaches the
    // handler gate, which answers the JSON uniform not-found
    // without exposing the local journal center). No path mutates
    // the journal.
    let mut no_context_body: Option<String> = None;
    for (method, uri, body) in &routes {
        let (status, doc, raw) = call_with_token(&gated, method, uri, None, body.clone()).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {uri} sin contexto: {doc} raw={raw:?}"
        );
        if let Some(seen) = &no_context_body {
            assert_eq!(&raw, seen, "{method} {uri} sin contexto body must be uniform");
        } else {
            no_context_body = Some(raw);
        }
    }
    eprintln!(
        "HOSTED-GATE token=none status=401 routes={} uniform_body={:?}",
        routes.len(),
        no_context_body.expect("routes non-empty")
    );
    for token in ["carol", "alice"] {
        let mut uniform_body: Option<String> = None;
        for (method, uri, body) in &routes {
            let (status, doc, raw) =
                call_with_token(&gated, method, uri, Some(token), body.clone()).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{method} {uri} token={token}: {doc} raw={raw:?}"
            );
            // carol (no permit anywhere) is stopped by the gate
            // middleware with its plain uniform body; alice (read
            // and write permits) reaches the handler gate, which
            // answers the JSON uniform not-found.
            if token == "carol" {
                assert_eq!(raw, "Not Found", "{method} {uri} token=carol: raw={raw:?}");
            } else {
                assert_eq!(
                    doc.get("error"),
                    Some(&json!("Task not found")),
                    "{method} {uri} token=alice: doc={doc} raw={raw:?}"
                );
            }
            if let Some(seen) = &uniform_body {
                assert_eq!(&raw, seen, "{method} {uri} token={token} body must be uniform");
            } else {
                uniform_body = Some(raw);
            }
        }
        eprintln!(
            "HOSTED-GATE token={token} status=404 routes={} uniform_body={:?}",
            routes.len(),
            uniform_body.expect("routes non-empty")
        );
    }

    let after = journal_snapshot(&root);
    assert_eq!(before, after, "hosted gate must not mutate the journal");
    let _ = fs::remove_dir_all(&root);
}
