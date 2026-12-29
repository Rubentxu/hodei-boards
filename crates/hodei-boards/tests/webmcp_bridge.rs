//! HDB-288 integration: the WebMCP bridge over the served GUI API.
//!
//! Positive and negative contract over the real project router (no
//! browser with `navigator.modelContext` is available in CI, so the
//! browser half is covered by the served-shell/shim assertions and
//! the shim degrades to a no-op there): session issuance under the
//! same web principal, explicit single-use consent per mutation
//! bound to the exact arguments, read-back of every mutation, and
//! invalidation of prior tool authorizations after a scope change
//! or a session close (AC2). No credential is ever served in the
//! shell or the shim.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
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
use hodei_boards_backlog::task;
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
        "hodei-boards-hdb288-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"WebMCP Bridge Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    fs::write(
        root.join(format!("backlog/tasks/{slug} - {title}.md")),
        content,
    )
    .expect("write task");
}

fn state_for(root: &Path) -> LocalApiState {
    let project = ProjectContext::open(root).expect("project");
    LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
}

fn corpus_titles(root: &Path) -> Vec<String> {
    let project = ProjectContext::open(root).expect("project");
    task::load_tasks(&project)
        .unwrap_or_default()
        .into_iter()
        .map(|task| task.title)
        .collect()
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

async fn call_text(app: &axum::Router, uri: &str) -> (StatusCode, String) {
    let builder = Request::builder()
        .method("GET")
        .uri(uri)
        .header("host", "127.0.0.1:6420");
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn issue_session(app: &axum::Router) -> String {
    let (status, body) = call(app, "POST", "/api/webmcp/session", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["sessionToken"]
        .as_str()
        .expect("session token issued over the authenticated channel")
        .to_string()
}

async fn consent(
    app: &axum::Router,
    token: &str,
    tool: &str,
    arguments: &Value,
    consented: bool,
) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/api/webmcp/consent",
        Some(json!({
            "sessionToken": token,
            "tool": tool,
            "arguments": arguments,
            "consented": consented,
        })),
    )
    .await
}

async fn execute(
    app: &axum::Router,
    token: &str,
    tool: &str,
    arguments: &Value,
    consent_id: Option<&str>,
) -> (StatusCode, Value) {
    let mut body = json!({
        "sessionToken": token,
        "tool": tool,
        "arguments": arguments,
    });
    if let Some(consent_id) = consent_id {
        body["consentId"] = json!(consent_id);
    }
    call(app, "POST", "/api/webmcp/execute", Some(body)).await
}

#[tokio::test]
async fn session_issue_and_tool_listing_carry_no_credentials() {
    let root = unique_project("session");
    let app = local_router(state_for(&root));

    let (status, session) = call(&app, "POST", "/api/webmcp/session", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let token = session["sessionToken"].as_str().expect("token");
    assert_eq!(token.len(), 64, "32 random bytes as hex: {token}");
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()), "{token}");
    assert_eq!(session["generation"], json!(1));
    assert_eq!(session["principal"], json!("local-single-user"));
    assert_eq!(
        session["tools"],
        json!(["create_task", "search_tasks", "update_task_status"])
    );

    let (status, listing) = call(&app, "GET", "/api/webmcp/tools", None).await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    assert_eq!(listing["consentRequiredForMutations"], json!(true));
    let tools = listing["tools"].as_array().expect("tools");
    let by_name: std::collections::HashMap<&str, &Value> = tools
        .iter()
        .map(|tool| (tool["name"].as_str().expect("name"), tool))
        .collect();
    assert_eq!(by_name["create_task"]["mutating"], json!(true));
    assert_eq!(by_name["create_task"]["consentRequired"], json!(true));
    assert_eq!(
        by_name["update_task_status"]["consentRequired"],
        json!(true)
    );
    assert_eq!(by_name["search_tasks"]["mutating"], json!(false));
    assert_eq!(by_name["search_tasks"]["consentRequired"], json!(false));
    let rendered = listing.to_string().to_ascii_lowercase();
    for needle in ["bearer", "password", "api_key"] {
        assert!(!rendered.contains(needle), "descriptor leak: {needle}");
    }
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn create_without_consent_writes_nothing_then_consented_create_rereads() {
    let root = unique_project("create");
    let app = local_router(state_for(&root));
    let token = issue_session(&app).await;
    let arguments = json!({ "title": "Bridge created this", "status": "To Do" });

    // Negative: no consent, no write (AC1 consent gate).
    let (status, refused) = execute(&app, &token, "create_task", &arguments, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], json!("webmcp-consent-required"));
    assert!(
        !corpus_titles(&root)
            .iter()
            .any(|t| t == "Bridge created this"),
        "unconsented create must write nothing: {:?}",
        corpus_titles(&root)
    );

    // An explicit refusal grants nothing (403) and writes nothing.
    let (status, denied) = consent(&app, &token, "create_task", &arguments, false).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["code"], json!("webmcp-consent-denied"));

    // Positive: explicit consent for the exact arguments, then the
    // mutation runs and the response re-reads the record (AC1).
    let (status, granted) = consent(&app, &token, "create_task", &arguments, true).await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    let permit = granted["consentId"]
        .as_str()
        .expect("permit id")
        .to_string();
    let (status, created) = execute(&app, &token, "create_task", &arguments, Some(&permit)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["verification"]["confirmed"], json!(true));
    assert_eq!(created["task"]["title"], json!("Bridge created this"));
    let task_id = created["task"]["id"].as_str().expect("task id").to_string();

    // Independent reread through the habitual GUI route.
    let (status, fetched) = call(&app, "GET", &format!("/api/task/{task_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["title"], json!("Bridge created this"));
    assert_eq!(fetched["status"], json!("To Do"));
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn consent_is_argument_bound_and_single_use() {
    let root = unique_project("consent-scope");
    let app = local_router(state_for(&root));
    let token = issue_session(&app).await;
    let covered = json!({ "title": "Covered arguments" });
    let other = json!({ "title": "Other arguments" });

    let (status, granted) = consent(&app, &token, "create_task", &covered, true).await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    let permit = granted["consentId"]
        .as_str()
        .expect("permit id")
        .to_string();

    // Consent for other arguments does not authorize this call and
    // writes nothing; the permit itself is not spent by the mismatch.
    let (status, refused) = execute(&app, &token, "create_task", &other, Some(&permit)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], json!("webmcp-consent-mismatch"));
    assert!(!corpus_titles(&root).iter().any(|t| t == "Other arguments"));

    // The covered call consumes the permit exactly once.
    let (status, created) = execute(&app, &token, "create_task", &covered, Some(&permit)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let (status, replayed) = execute(&app, &token, "create_task", &covered, Some(&permit)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{replayed}");
    assert_eq!(replayed["code"], json!("webmcp-consent-consumed"));
    let covered_count = corpus_titles(&root)
        .iter()
        .filter(|t| *t == "Covered arguments")
        .count();
    assert_eq!(covered_count, 1, "replay must not create a second record");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn update_status_with_consent_is_confirmed_and_reread() {
    let root = unique_project("update");
    write_task(&root, "TASK-1", "Alpha task");
    let app = local_router(state_for(&root));
    let token = issue_session(&app).await;
    let arguments = json!({ "id": "TASK-1", "status": "Done" });

    // Negative first: no consent, status unchanged.
    let (status, refused) = execute(&app, &token, "update_task_status", &arguments, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], json!("webmcp-consent-required"));
    assert_eq!(corpus_titles(&root), vec!["Alpha task".to_string()]);

    let (status, granted) = consent(&app, &token, "update_task_status", &arguments, true).await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    let permit = granted["consentId"]
        .as_str()
        .expect("permit id")
        .to_string();
    let (status, updated) = execute(
        &app,
        &token,
        "update_task_status",
        &arguments,
        Some(&permit),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["verification"]["confirmed"], json!(true));
    assert_eq!(updated["verification"]["outcome"], json!("confirmed"));
    assert_eq!(updated["task"]["status"], json!("Done"));

    // Independent reread through the habitual GUI route (AC1).
    let (status, fetched) = call(&app, "GET", "/api/task/TASK-1", None).await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["status"], json!("Done"));
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn search_needs_no_consent_and_unknown_token_fails_closed() {
    let root = unique_project("search");
    write_task(&root, "TASK-1", "Alpha task");
    let app = local_router(state_for(&root));
    let token = issue_session(&app).await;

    let (status, found) = execute(
        &app,
        &token,
        "search_tasks",
        &json!({ "query": "Alpha" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    let results = found["results"].as_array().expect("results");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["id"], json!("TASK-1"));

    // A forged or unknown token fails closed and writes nothing.
    let (status, refused) = execute(
        &app,
        "deadbeef",
        "search_tasks",
        &json!({ "query": "Alpha" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], json!("webmcp-session-unknown"));
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn scope_change_invalidates_prior_token_and_permit() {
    let root = unique_project("scope-change");
    write_task(&root, "TASK-1", "Alpha task");
    let app = local_router(state_for(&root));
    let token = issue_session(&app).await;
    let arguments = json!({ "title": "Must not be created" });
    let (status, granted) = consent(&app, &token, "create_task", &arguments, true).await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    let permit = granted["consentId"]
        .as_str()
        .expect("permit id")
        .to_string();

    // AC2: switching the served scope invalidates every prior tool
    // authorization, even one already consented.
    let (status, switched) = call(
        &app,
        "POST",
        "/api/work/scope",
        Some(json!({
            "account": "other-tenant",
            "projectId": "proj-b",
            "sourceId": "src-b",
            "actor": "alice",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{switched}");

    let (status, refused) = execute(&app, &token, "create_task", &arguments, Some(&permit)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], json!("webmcp-session-unknown"));
    assert!(
        !corpus_titles(&root)
            .iter()
            .any(|t| t == "Must not be created"),
        "pre-change authorization must write nothing after the change"
    );

    // A read with the old token also fails closed; a fresh session
    // in the new scope works again.
    let (status, refused) = execute(
        &app,
        &token,
        "search_tasks",
        &json!({ "query": "Alpha" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let fresh = issue_session(&app).await;
    assert_ne!(fresh, token);
    let (status, found) = execute(
        &app,
        &fresh,
        "search_tasks",
        &json!({ "query": "Alpha" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["results"].as_array().expect("results").len(), 1);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn revoke_closes_the_session_and_is_idempotent() {
    let root = unique_project("revoke");
    write_task(&root, "TASK-1", "Alpha task");
    let app = local_router(state_for(&root));
    let token = issue_session(&app).await;

    let (status, revoked) = call(
        &app,
        "POST",
        "/api/webmcp/session/revoke",
        Some(json!({ "sessionToken": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert_eq!(revoked["revoked"], json!(true));

    // AC2 (session close): the revoked token now fails closed.
    let (status, refused) = execute(
        &app,
        &token,
        "search_tasks",
        &json!({ "query": "Alpha" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], json!("webmcp-session-unknown"));

    // Revoking again (unknown token) stays a silent success so a
    // pagehide beacon can never surface an error path.
    let (status, revoked) = call(
        &app,
        "POST",
        "/api/webmcp/session/revoke",
        Some(json!({ "sessionToken": "deadbeef" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn served_shell_loads_feature_detected_shim_and_gui_stays_intact() {
    let root = unique_project("shell");
    write_task(&root, "TASK-1", "Alpha task");
    let app = local_router(state_for(&root));

    // The served shell injects the shim before the bundle module,
    // with no credential material in the page.
    let (status, html) = call_text(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    let tag = "<script src=\"/webmcp-shim.js\"></script>";
    let tag_at = html.find(tag).expect("shim tag served");
    let head_at = html.find("</head>").expect("head close");
    assert!(tag_at < head_at, "shim must load before the bundle runs");
    assert!(!html.to_ascii_lowercase().contains("bearer"));

    // The shim feature-detects support and carries the consent gate;
    // in a browser without WebMCP it is a silent no-op.
    let (status, shim) = call_text(&app, "/webmcp-shim.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(shim.contains("navigator.modelContext"), "feature detection");
    assert!(shim.contains("typeof mc.registerTool"), "capability check");
    assert!(shim.contains("webmcp-consent-confirm"), "consent dialog");
    assert!(shim.contains("/api/webmcp/consent"), "consent route");
    assert!(!shim.contains("Bearer "), "no embedded credential");

    // GUI habitual intact (AC1 no-support side): the usual routes
    // answer exactly as before the bridge existed.
    let (status, tasks) = call(&app, "GET", "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK, "{tasks}");
    let titles: Vec<&str> = tasks
        .as_array()
        .expect("task list")
        .iter()
        .map(|task| task["title"].as_str().expect("title"))
        .collect();
    assert_eq!(titles, vec!["Alpha task"]);
    let (status, version) = call(&app, "GET", "/api/version", None).await;
    assert_eq!(status, StatusCode::OK, "{version}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn consent_requires_explicit_boolean_true() {
    let root = unique_project("consent-strict");
    let app = local_router(state_for(&root));
    let token = issue_session(&app).await;
    let arguments = json!({ "title": "Strict consent task" });

    // Missing field: absence must never default to consent.
    let (status, denied) = call(
        &app,
        "POST",
        "/api/webmcp/consent",
        Some(json!({
            "sessionToken": token,
            "tool": "create_task",
            "arguments": arguments,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["code"], json!("webmcp-consent-denied"));

    // Non-boolean value: a truthy string is not consent either.
    let (status, denied) = call(
        &app,
        "POST",
        "/api/webmcp/consent",
        Some(json!({
            "sessionToken": token,
            "tool": "create_task",
            "arguments": arguments,
            "consented": "true",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["code"], json!("webmcp-consent-denied"));

    // Neither attempt granted anything: execute still refuses and
    // the corpus stays empty.
    let (status, refused) = execute(&app, &token, "create_task", &arguments, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], json!("webmcp-consent-required"));
    assert!(
        corpus_titles(&root).is_empty(),
        "{:?}",
        corpus_titles(&root)
    );

    // Only the explicit boolean true grants, and it works.
    let (status, granted) = consent(&app, &token, "create_task", &arguments, true).await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    let permit = granted["consentId"]
        .as_str()
        .expect("permit id")
        .to_string();
    let (status, created) = execute(&app, &token, "create_task", &arguments, Some(&permit)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["verification"]["confirmed"], json!(true));
    let _ = fs::remove_dir_all(&root);
}

struct BridgeAuthenticator;

#[async_trait]
impl PrincipalAuthenticator for BridgeAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        let name = match token {
            "reader" => "reader",
            "writer" => "writer",
            _ => return Err(AuthenticationError::InvalidCredentials),
        };
        Ok(PrincipalClaims::new(
            PrincipalId::new(format!("hrn:hodei:iam:global:acme:User/{name}")).expect("subject"),
            AccountId::new("acme").expect("account"),
        )
        .with_attributes(BTreeMap::new()))
    }
}

const BRIDGE_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/reader", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/reader", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/writer", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/writer", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/writer", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/writer", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
"#;

fn source_hrn(account: &str, source: &str) -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        account,
        "BacklogSource",
        source,
    )
    .expect("hrn")
}

fn gated_bridge_app(root: &Path) -> axum::Router {
    let project = ProjectContext::open(root).expect("project");
    let scope =
        TrustedScope::new("acme", None, source_hrn("acme", "src-main")).expect("trusted scope");
    let bundle = PolicyBundleDraft::new("webmcp-1", None, BRIDGE_POLICY)
        .publish()
        .expect("valid bundle");
    let gate = Arc::new(HostedGate::new(
        Arc::new(BridgeAuthenticator),
        Arc::new(HostedAuthorizer::new(bundle)),
        scope,
    ));
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    local_router(state)
}

async fn call_bearer(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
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

#[tokio::test]
async fn hosted_bridge_rides_the_same_bearer_and_reader_cannot_mutate() {
    let root = unique_project("hosted");
    write_task(&root, "TASK-1", "Alpha task");
    let app = gated_bridge_app(&root);

    // The served page holds no credential source (the bundle sends
    // no Authorization header either), so in a hosted browser the
    // bridge session call is rejected by the same guard as every
    // GUI call: 401, no second channel. The shim surfaces this as
    // an explicit degraded-unauthenticated state (browser probe).
    let (status, _) = call_bearer(&app, "POST", "/api/webmcp/session", None, Some(json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // With the same per-request Bearer the GUI API requires, the
    // session binds to that principal (no parallel identity).
    let (status, session) = call_bearer(
        &app,
        "POST",
        "/api/webmcp/session",
        Some("reader"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let principal = session["principal"].as_str().expect("principal");
    assert!(principal.ends_with("User/reader"), "{principal}");
    let reader_token = session["sessionToken"].as_str().expect("token").to_string();

    // A reader may consent (no write yet) and search, but executing
    // a mutation additionally requires WriteSource: 403 and no write.
    let arguments = json!({ "title": "Reader must not create" });
    let (status, granted) = call_bearer(
        &app,
        "POST",
        "/api/webmcp/consent",
        Some("reader"),
        Some(json!({
            "sessionToken": reader_token,
            "tool": "create_task",
            "arguments": arguments,
            "consented": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    let permit = granted["consentId"]
        .as_str()
        .expect("permit id")
        .to_string();
    let (status, denied) = call_bearer(
        &app,
        "POST",
        "/api/webmcp/execute",
        Some("reader"),
        Some(json!({
            "sessionToken": reader_token,
            "tool": "create_task",
            "arguments": arguments,
            "consentId": permit,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert!(
        !corpus_titles(&root)
            .iter()
            .any(|t| t == "Reader must not create"),
        "reader mutation must write nothing: {:?}",
        corpus_titles(&root)
    );

    // Search rides the read decision, exactly like the GUI search.
    let (status, found) = call_bearer(
        &app,
        "POST",
        "/api/webmcp/execute",
        Some("reader"),
        Some(json!({
            "sessionToken": reader_token,
            "tool": "search_tasks",
            "arguments": { "query": "Alpha" },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["results"].as_array().expect("results").len(), 1);

    // A write-capable principal on the same Bearer channel can
    // consent and create, with the usual read-back.
    let (status, session) = call_bearer(
        &app,
        "POST",
        "/api/webmcp/session",
        Some("writer"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let writer_token = session["sessionToken"].as_str().expect("token").to_string();
    let arguments = json!({ "title": "Writer bridge task" });
    let (status, granted) = call_bearer(
        &app,
        "POST",
        "/api/webmcp/consent",
        Some("writer"),
        Some(json!({
            "sessionToken": writer_token,
            "tool": "create_task",
            "arguments": arguments,
            "consented": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    let permit = granted["consentId"]
        .as_str()
        .expect("permit id")
        .to_string();
    let (status, created) = call_bearer(
        &app,
        "POST",
        "/api/webmcp/execute",
        Some("writer"),
        Some(json!({
            "sessionToken": writer_token,
            "tool": "create_task",
            "arguments": arguments,
            "consentId": permit,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["verification"]["confirmed"], json!(true));
    assert!(corpus_titles(&root)
        .iter()
        .any(|t| t == "Writer bridge task"));
    let _ = fs::remove_dir_all(&root);
}
