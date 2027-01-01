//! HDB-295 remote MCP over Streamable HTTP tests.
//!
//! Two synthetic external clients (alice and eve, distinct delegated
//! credentials in the served account) complete discovery, a tool
//! call and a cancellation against the composed team router, with
//! correlated receipts in the endpoint log and the shared audit
//! sink. Mandatory negatives, each leaving the good clients
//! unaffected: foreign session, token issued for another audience,
//! hot-revoked token, unadmitted Origin, project out of scope,
//! missing/unknown session. All tokens are synthetic.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::mcp_remote::McpClock;
use hodei_boards::team_server::{compose, TeamComposition, TeamConfig};
use hodei_boards_backlog::locks::sha256_hex;
use serde_json::{json, Value};
use tower::ServiceExt;

const ALICE_TOKEN: &str = "alice-mcp-remote-synthetic";
const EVE_TOKEN: &str = "eve-mcp-remote-synthetic";
const MALLORY_TOKEN: &str = "mallory-other-audience-synthetic";
const DAVE_TOKEN: &str = "dave-other-project-synthetic";
const ADMIN_TOKEN: &str = "admin-mcp-remote-synthetic";
const AUDIENCE: &str = "hrn:hodei:boards:global:acme:Project/proj-main";
const OTHER_AUDIENCE: &str = "hrn:hodei:boards:global:acme:Project/other-proj";
const MCP_PATH: &str = "/mcp/acme/proj-main";

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/eve", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/eve", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/eve", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
"#;

fn unique_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hdb295-mcp-remote-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

fn copy_fixture(label: &str) -> PathBuf {
    let source =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb16-populated");
    let dest = unique_dir(label);
    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).expect("mkdir");
        for entry in std::fs::read_dir(from).expect("read_dir") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).expect("copy file");
            }
        }
    }
    copy_dir(&source, &dest);
    dest
}

fn write_identities(path: &Path) {
    let row = |subject: &str, token: &str, audience: &str, projects: &str| {
        format!(
            "{subject}\tacme\tuser\t{}\t{audience}\t{projects}\n",
            sha256_hex(token.as_bytes())
        )
    };
    let text = format!(
        "{}{}{}{}{}",
        row(
            "hrn:hodei:iam:global:acme:User/alice",
            ALICE_TOKEN,
            AUDIENCE,
            "proj-main"
        ),
        row(
            "hrn:hodei:iam:global:acme:User/eve",
            EVE_TOKEN,
            AUDIENCE,
            "proj-main"
        ),
        row(
            "hrn:hodei:iam:global:acme:User/mallory",
            MALLORY_TOKEN,
            OTHER_AUDIENCE,
            "proj-main"
        ),
        row(
            "hrn:hodei:iam:global:acme:User/dave",
            DAVE_TOKEN,
            AUDIENCE,
            "other-proj"
        ),
        format!(
            "hrn:hodei:iam:global:acme:ServiceAccount/admin\tacme\tadmin\t{}\n",
            sha256_hex(ADMIN_TOKEN.as_bytes())
        ),
    );
    std::fs::write(path, text).expect("write identities");
}

fn self_signed_pems(dir: &Path) -> (PathBuf, PathBuf) {
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let output = std::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-keyout",
            &key_path.to_string_lossy(),
            "-out",
            &cert_path.to_string_lossy(),
            "-days",
            "3650",
            "-nodes",
            "-subj",
            "/CN=127.0.0.1",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "keyUsage=critical,digitalSignature,keyEncipherment",
            "-addext",
            "extendedKeyUsage=serverAuth",
        ])
        .output()
        .expect("openssl available for the loopback TLS test");
    assert!(
        output.status.success(),
        "openssl cert generation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (cert_path, key_path)
}

struct Setup {
    composition: TeamComposition,
    audit: Arc<InMemoryAuditSink>,
    _root: PathBuf,
}

async fn setup(label: &str) -> Setup {
    let root = unique_dir(label);
    std::fs::create_dir_all(&root).expect("root");
    let project = copy_fixture(&format!("{label}-project"));
    let policy_path = root.join("policy.cedar");
    std::fs::write(&policy_path, POLICY).expect("write policy");
    let identities_path = root.join("identities.tsv");
    write_identities(&identities_path);
    let (cert_path, key_path) = self_signed_pems(&root);
    let config = TeamConfig {
        host: IpAddr::from([127, 0, 0, 1]),
        port: 6420,
        public_host: "127.0.0.1".to_string(),
        admin_host: IpAddr::from([127, 0, 0, 1]),
        admin_port: 6421,
        project,
        account: "acme".to_string(),
        source: "src-main".to_string(),
        project_id: "proj-main".to_string(),
        policy: policy_path,
        policy_revision: "test-rev1".to_string(),
        identities: identities_path,
        tls_cert: cert_path,
        tls_key: key_path,
        audit_file: None,
        code_mode: false,
        mcp_audience: String::new(),
        mcp_allowed_origins: Vec::new(),
        initial_identity: None,
    };
    let audit = Arc::new(InMemoryAuditSink::new());
    let composition = compose(&config, audit.clone()).await.expect("compose");
    Setup {
        composition,
        audit,
        _root: root,
    }
}

struct Reply {
    status: StatusCode,
    session_id: Option<String>,
    body: Value,
}

async fn post(
    app: Router,
    token: Option<&str>,
    session_id: Option<&str>,
    origin: Option<&str>,
    path: &str,
    body: Value,
) -> Reply {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "127.0.0.1:6420")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(session_id) = session_id {
        builder = builder.header("mcp-session-id", session_id);
    }
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    let response = app
        .oneshot(builder.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let session_id = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body bytes");
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    Reply {
        status,
        session_id,
        body,
    }
}

fn rpc(id: Value, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

async fn initialize(app: Router, token: &str, protocol_version: &str) -> (String, Value) {
    let reply = post(
        app,
        Some(token),
        None,
        None,
        MCP_PATH,
        rpc(
            json!(1),
            "initialize",
            json!({
                "protocolVersion": protocol_version,
                "capabilities": {},
                "clientInfo": {"name": "hdb295-synthetic-client", "version": "0.1.0"},
            }),
        ),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "initialize failed: {}",
        reply.body
    );
    let session_id = reply.session_id.expect("Mcp-Session-Id header");
    assert!(!session_id.is_empty());
    (session_id, reply.body)
}

/// AC1: two external clients complete discovery, call and
/// cancellation with correlated receipts; the good client keeps
/// working after every negative exercised inside this journey's
/// siblings below.
#[tokio::test]
async fn two_clients_discover_call_and_cancel_with_correlated_receipts() {
    let setup = setup("two-clients").await;
    let app = setup.composition.public_router.clone();

    // Alice negotiates the older supported version.
    let (alice_session, init) = initialize(app.clone(), ALICE_TOKEN, "2025-03-26").await;
    assert_eq!(
        init["result"]["protocolVersion"], "2025-03-26",
        "negotiated version must echo the supported client version: {init}"
    );
    // Eve negotiates the newest.
    let (eve_session, init) = initialize(app.clone(), EVE_TOKEN, "2025-06-18").await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_ne!(alice_session, eve_session);

    for (token, session) in [(ALICE_TOKEN, &alice_session), (EVE_TOKEN, &eve_session)] {
        let reply = post(
            app.clone(),
            Some(token),
            Some(session),
            None,
            MCP_PATH,
            notification("notifications/initialized", json!({})),
        )
        .await;
        assert_eq!(reply.status, StatusCode::ACCEPTED);
    }

    // Discovery for both clients.
    for (token, session) in [(ALICE_TOKEN, &alice_session), (EVE_TOKEN, &eve_session)] {
        let reply = post(
            app.clone(),
            Some(token),
            Some(session),
            None,
            MCP_PATH,
            rpc(json!(2), "tools/list", json!({})),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "tools/list: {}", reply.body);
        let names: Vec<&str> = reply.body["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"get_task"), "tools: {names:?}");
        assert!(names.contains(&"counts"), "tools: {names:?}");
    }

    // Alice calls get_task through the hosted core.
    let call = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some(&alice_session),
        None,
        MCP_PATH,
        rpc(
            json!(3),
            "tools/call",
            json!({"name": "get_task", "arguments": {"taskId": "TASK-1"}}),
        ),
    )
    .await;
    assert_eq!(call.status, StatusCode::OK, "tools/call: {}", call.body);
    assert_eq!(call.body["result"]["isError"], false, "call: {}", call.body);
    assert_eq!(
        call.body["result"]["structuredContent"]["id"], "TASK-1",
        "call: {}",
        call.body
    );

    // Eve calls counts.
    let call = post(
        app.clone(),
        Some(EVE_TOKEN),
        Some(&eve_session),
        None,
        MCP_PATH,
        rpc(
            json!(3),
            "tools/call",
            json!({"name": "counts", "arguments": {}}),
        ),
    )
    .await;
    assert_eq!(call.status, StatusCode::OK, "counts: {}", call.body);
    assert_eq!(
        call.body["result"]["isError"], false,
        "counts: {}",
        call.body
    );

    // Alice cancels request 99; the receipt must correlate it with
    // her session and subject.
    let cancelled = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some(&alice_session),
        None,
        MCP_PATH,
        notification(
            "notifications/cancelled",
            json!({"requestId": 99, "reason": "synthetic test"}),
        ),
    )
    .await;
    assert_eq!(cancelled.status, StatusCode::ACCEPTED);

    let receipts = setup.composition.mcp_state.receipts();
    let has_cancel = receipts.iter().any(|entry| {
        entry["outcome"] == "cancelled"
            && entry["sessionId"] == alice_session.as_str()
            && entry["requestId"] == json!(99)
            && entry["subject"] == json!("hrn:hodei:iam:global:acme:User/alice")
    });
    assert!(has_cancel, "cancel receipt missing: {receipts:?}");
    let has_call = receipts.iter().any(|entry| {
        entry["method"] == "tools/call"
            && entry["sessionId"] == alice_session.as_str()
            && entry["requestId"] == json!(3)
            && entry["outcome"] == "allowed"
    });
    assert!(has_call, "call receipt missing: {receipts:?}");

    // The shared audit sink carries the same correlation.
    let records = setup.audit.records();
    let has_audit = records.iter().any(|record| {
        record.action == "mcp_remote"
            && record
                .operation_key
                .as_deref()
                .is_some_and(|key| key.contains(&alice_session) && key.contains(":99"))
    });
    assert!(has_audit, "audit correlation missing: {records:?}");

    // Session termination settles the session.
    let builder = Request::builder()
        .method("DELETE")
        .uri(MCP_PATH)
        .header("host", "127.0.0.1:6420")
        .header("authorization", format!("Bearer {ALICE_TOKEN}"))
        .header("mcp-session-id", &alice_session);
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("delete response");
    assert_eq!(response.status(), StatusCode::OK);
    let after = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some(&alice_session),
        None,
        MCP_PATH,
        rpc(json!(4), "ping", json!({})),
    )
    .await;
    assert_eq!(
        after.status,
        StatusCode::NOT_FOUND,
        "terminated session must be gone"
    );
}

/// AC2 negatives: foreign session, foreign audience, out-of-scope
/// project, unadmitted origin, revoked token — none of them may
/// disturb the legitimate client's session.
#[tokio::test]
async fn negatives_are_rejected_without_disturbing_good_client() {
    let setup = setup("negatives").await;
    let app = setup.composition.public_router.clone();
    let (alice_session, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    let (eve_session, _) = initialize(app.clone(), EVE_TOKEN, "2025-06-18").await;

    let assert_alice_works = |app: Router, session: String| async move {
        let reply = post(
            app,
            Some(ALICE_TOKEN),
            Some(&session),
            None,
            MCP_PATH,
            rpc(json!(7), "tools/list", json!({})),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::OK,
            "good client disturbed: {}",
            reply.body
        );
    };

    // Foreign session: eve presents alice's session id.
    let foreign = post(
        app.clone(),
        Some(EVE_TOKEN),
        Some(&alice_session),
        None,
        MCP_PATH,
        rpc(json!(8), "tools/list", json!({})),
    )
    .await;
    assert_eq!(
        foreign.status,
        StatusCode::FORBIDDEN,
        "foreign: {}",
        foreign.body
    );
    assert_alice_works(app.clone(), alice_session.clone()).await;

    // Unknown session id.
    let unknown = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some("deadbeefdeadbeefdeadbeefdeadbeef"),
        None,
        MCP_PATH,
        rpc(json!(9), "tools/list", json!({})),
    )
    .await;
    assert_eq!(
        unknown.status,
        StatusCode::NOT_FOUND,
        "unknown: {}",
        unknown.body
    );
    assert_alice_works(app.clone(), alice_session.clone()).await;

    // Missing session header.
    let missing = post(
        app.clone(),
        Some(ALICE_TOKEN),
        None,
        None,
        MCP_PATH,
        rpc(json!(10), "tools/list", json!({})),
    )
    .await;
    assert_eq!(
        missing.status,
        StatusCode::NOT_FOUND,
        "missing: {}",
        missing.body
    );

    // Token issued for another audience/resource.
    let audience = post(
        app.clone(),
        Some(MALLORY_TOKEN),
        None,
        None,
        MCP_PATH,
        rpc(
            json!(1),
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x", "version": "1"}}),
        ),
    )
    .await;
    assert_eq!(
        audience.status,
        StatusCode::FORBIDDEN,
        "audience: {}",
        audience.body
    );
    assert_alice_works(app.clone(), alice_session.clone()).await;

    // Credential scoped to another project.
    let scoped = post(
        app.clone(),
        Some(DAVE_TOKEN),
        None,
        None,
        MCP_PATH,
        rpc(
            json!(1),
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x", "version": "1"}}),
        ),
    )
    .await;
    assert_eq!(
        scoped.status,
        StatusCode::FORBIDDEN,
        "scope: {}",
        scoped.body
    );
    assert_alice_works(app.clone(), alice_session.clone()).await;

    // Unknown project path for a good credential.
    let wrong_path = post(
        app.clone(),
        Some(ALICE_TOKEN),
        None,
        None,
        "/mcp/acme/other-proj",
        rpc(
            json!(1),
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x", "version": "1"}}),
        ),
    )
    .await;
    assert_eq!(
        wrong_path.status,
        StatusCode::NOT_FOUND,
        "path: {}",
        wrong_path.body
    );

    // Unadmitted Origin.
    let origin = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some(&alice_session),
        Some("https://evil.example"),
        MCP_PATH,
        rpc(json!(11), "tools/list", json!({})),
    )
    .await;
    assert_eq!(
        origin.status,
        StatusCode::FORBIDDEN,
        "origin: {}",
        origin.body
    );
    assert_alice_works(app.clone(), alice_session.clone()).await;

    // Loopback Origin stays admitted.
    let loopback = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some(&alice_session),
        Some("http://localhost:3000"),
        MCP_PATH,
        rpc(json!(12), "ping", json!({})),
    )
    .await;
    assert_eq!(
        loopback.status,
        StatusCode::OK,
        "loopback: {}",
        loopback.body
    );

    // Missing and invalid credentials.
    let anonymous = post(
        app.clone(),
        None,
        Some(&alice_session),
        None,
        MCP_PATH,
        rpc(json!(13), "tools/list", json!({})),
    )
    .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    let invalid = post(
        app.clone(),
        Some("not-a-real-token"),
        Some(&alice_session),
        None,
        MCP_PATH,
        rpc(json!(14), "tools/list", json!({})),
    )
    .await;
    assert_eq!(invalid.status, StatusCode::UNAUTHORIZED);
    assert_alice_works(app.clone(), alice_session.clone()).await;

    // Eve's own session was never disturbed either.
    let eve_reply = post(
        app.clone(),
        Some(EVE_TOKEN),
        Some(&eve_session),
        None,
        MCP_PATH,
        rpc(json!(15), "ping", json!({})),
    )
    .await;
    assert_eq!(eve_reply.status, StatusCode::OK);
}

/// Hot revocation through the admin listener kills the token on
/// the next request, mid-session, while another client keeps
/// working; the hosted surfaces reject the same token too.
#[tokio::test]
async fn revoked_token_is_rejected_hot_without_restart() {
    let setup = setup("revocation").await;
    let app = setup.composition.public_router.clone();
    let (alice_session, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    let (eve_session, _) = initialize(app.clone(), EVE_TOKEN, "2025-06-18").await;

    // Revoke alice via the admin listener (admin credential only).
    let revoke_body = json!({"subject": "hrn:hodei:iam:global:acme:User/alice"}).to_string();
    let response = setup
        .composition
        .admin_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/revoke")
                .header("host", "127.0.0.1:6421")
                .header("authorization", format!("Bearer {ADMIN_TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(revoke_body))
                .expect("request"),
        )
        .await
        .expect("revoke response");
    assert_eq!(response.status(), StatusCode::OK);

    // Alice's very next requests fail closed, initialize included.
    let after = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some(&alice_session),
        None,
        MCP_PATH,
        rpc(json!(2), "tools/list", json!({})),
    )
    .await;
    assert_eq!(
        after.status,
        StatusCode::UNAUTHORIZED,
        "revoked: {}",
        after.body
    );
    let reinit = post(
        app.clone(),
        Some(ALICE_TOKEN),
        None,
        None,
        MCP_PATH,
        rpc(
            json!(1),
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x", "version": "1"}}),
        ),
    )
    .await;
    assert_eq!(
        reinit.status,
        StatusCode::UNAUTHORIZED,
        "reinit: {}",
        reinit.body
    );

    // The receipt log records the revocation outcome.
    let receipts = setup.composition.mcp_state.receipts();
    assert!(
        receipts.iter().any(|entry| entry["outcome"] == "revoked"),
        "revoked receipt missing: {receipts:?}"
    );

    // Eve remains fully functional.
    let eve_reply = post(
        app.clone(),
        Some(EVE_TOKEN),
        Some(&eve_session),
        None,
        MCP_PATH,
        rpc(json!(3), "tools/list", json!({})),
    )
    .await;
    assert_eq!(eve_reply.status, StatusCode::OK, "eve: {}", eve_reply.body);

    // Revoking an unknown subject is a clean 404, and a user token
    // cannot drive the admin listener.
    let unknown = setup
        .composition
        .admin_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/revoke")
                .header("host", "127.0.0.1:6421")
                .header("authorization", format!("Bearer {ADMIN_TOKEN}"))
                .body(Body::from(
                    json!({"subject": "hrn:hodei:iam:global:acme:User/ghost"}).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    let forged = setup
        .composition
        .admin_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/revoke")
                .header("host", "127.0.0.1:6421")
                .header("authorization", format!("Bearer {EVE_TOKEN}"))
                .body(Body::from(
                    json!({"subject": "hrn:hodei:iam:global:acme:User/eve"}).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(forged.status(), StatusCode::UNAUTHORIZED);
}

/// Hand-advanced clock for TTL tests: no real waits.
struct FakeMcpClock {
    now: Arc<AtomicU64>,
}

impl McpClock for FakeMcpClock {
    fn now_millis(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

fn fake_clock(start: u64) -> (Arc<dyn McpClock>, Arc<AtomicU64>) {
    let now = Arc::new(AtomicU64::new(start));
    (
        Arc::new(FakeMcpClock {
            now: Arc::clone(&now),
        }),
        now,
    )
}

fn advance(now: &Arc<AtomicU64>, millis: u64) {
    now.fetch_add(millis, Ordering::SeqCst);
}

async fn ping(app: Router, token: &str, session: &str, id: u64) -> StatusCode {
    post(
        app,
        Some(token),
        Some(session),
        None,
        MCP_PATH,
        rpc(json!(id), "ping", json!({})),
    )
    .await
    .status
}

async fn cancel_request(app: Router, token: &str, session: &str, request_id: u64) {
    let reply = post(
        app,
        Some(token),
        Some(session),
        None,
        MCP_PATH,
        notification("notifications/cancelled", json!({"requestId": request_id})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "cancel: {}", reply.body);
}

async fn call_get_task(app: Router, token: &str, session: &str, id: u64) {
    let reply = post(
        app,
        Some(token),
        Some(session),
        None,
        MCP_PATH,
        rpc(
            json!(id),
            "tools/call",
            json!({"name": "get_task", "arguments": {"taskId": "TASK-1"}}),
        ),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "get_task: {}", reply.body);
    assert_eq!(
        reply.body["result"]["isError"], false,
        "get_task: {}",
        reply.body
    );
}

async fn cancel_request_value(app: Router, token: &str, session: &str, request_id: Value) {
    let reply = post(
        app,
        Some(token),
        Some(session),
        None,
        MCP_PATH,
        notification("notifications/cancelled", json!({"requestId": request_id})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "cancel: {}", reply.body);
}

async fn call_get_task_value(app: Router, token: &str, session: &str, id: Value) {
    let reply = post(
        app,
        Some(token),
        Some(session),
        None,
        MCP_PATH,
        rpc(
            id,
            "tools/call",
            json!({"name": "get_task", "arguments": {"taskId": "TASK-1"}}),
        ),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "get_task: {}", reply.body);
    assert_eq!(
        reply.body["result"]["isError"], false,
        "get_task: {}",
        reply.body
    );
}

async fn call_get_task_with_protocol_version(
    app: Router,
    token: &str,
    session: &str,
    id: u64,
    version: &str,
) -> Reply {
    let body = rpc(
        json!(id),
        "tools/call",
        json!({"name": "get_task", "arguments": {"taskId": "TASK-1"}}),
    );
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(MCP_PATH)
                .header("host", "127.0.0.1:6420")
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .header("mcp-session-id", session)
                .header("mcp-protocol-version", version)
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body bytes");
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    Reply {
        status,
        session_id: None,
        body,
    }
}

/// Outcomes of `tools/call` receipts for one (session, request
/// id) pair, in emission order.
fn call_outcomes(receipts: &[Value], session: &str, request_id: u64) -> Vec<String> {
    receipts
        .iter()
        .filter(|entry| {
            entry["method"] == "tools/call"
                && entry["sessionId"] == json!(session)
                && entry["requestId"] == json!(request_id)
        })
        .filter_map(|entry| entry["outcome"].as_str().map(str::to_string))
        .collect()
}

/// Idle TTL expiry and refresh on a fake clock: a session
/// resumed inside the window (disconnect without DELETE) keeps
/// working and each successful request restarts its idle
/// window; one idle past the TTL is unknown afterwards.
#[tokio::test]
async fn session_expires_after_idle_ttl_and_refresh_extends_it() {
    let setup = setup("ttl-fake-clock").await;
    let app = setup.composition.public_router.clone();
    let state = setup.composition.mcp_state.clone();
    let (clock, now) = fake_clock(100_000);
    state.set_clock(clock);
    let mut limits = state.limits();
    limits.session_ttl = Duration::from_millis(1_000);
    state.set_limits(limits);

    let (alice_session, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    let (eve_session, _) = initialize(app.clone(), EVE_TOKEN, "2025-06-18").await;

    // Resume just inside the window: still live, and the
    // successful request refreshes alice's idle deadline.
    advance(&now, 999);
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &alice_session, 21).await,
        StatusCode::OK
    );
    // Another 999 ms: alice is 999 ms past her refresh (live),
    // eve has been idle 1,998 ms in total (expired).
    advance(&now, 999);
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &alice_session, 22).await,
        StatusCode::OK,
        "refresh must restart the idle window"
    );
    assert_eq!(
        ping(app.clone(), EVE_TOKEN, &eve_session, 23).await,
        StatusCode::NOT_FOUND,
        "eve idle past the TTL must expire"
    );
    // A full idle TTL after alice's last successful request:
    // expired, purged, and reported unknown.
    advance(&now, 1_000);
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &alice_session, 24).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(state.active_sessions(), 0, "expired sessions are purged");
}

/// Session caps evict the oldest-idle session: per credential
/// first, then globally. Eviction follows last-successful-use,
/// so a refreshed session survives a newer idle one.
#[tokio::test]
async fn session_caps_evict_oldest_idle_per_credential_then_globally() {
    let setup = setup("session-caps").await;
    let app = setup.composition.public_router.clone();
    let state = setup.composition.mcp_state.clone();
    let (clock, now) = fake_clock(0);
    state.set_clock(clock);
    let mut limits = state.limits();
    limits.session_ttl = Duration::from_secs(3_600);
    limits.max_sessions_per_credential = 2;
    limits.max_sessions = 100;
    state.set_limits(limits);

    // a1@0, a2@10, a3@20: the third alice session evicts a1.
    let (a1, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    advance(&now, 10);
    let (a2, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    advance(&now, 10);
    let (a3, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &a1, 31).await,
        StatusCode::NOT_FOUND
    );

    // Refresh a2@30, then a4@40 evicts a3@20 (now oldest idle).
    advance(&now, 10);
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &a2, 32).await,
        StatusCode::OK
    );
    advance(&now, 10);
    let (a4, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &a3, 33).await,
        StatusCode::NOT_FOUND
    );

    advance(&now, 10);
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &a2, 34).await,
        StatusCode::OK
    );
    advance(&now, 10);
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &a4, 35).await,
        StatusCode::OK
    );

    // Global cap of 3 with a full house {a2@50, a4@60, e1@70};
    // refreshing e1@80 makes a2 the globally oldest idle, and
    // alice's next initialize evicts it.
    let mut limits = state.limits();
    limits.max_sessions_per_credential = 10;
    limits.max_sessions = 3;
    state.set_limits(limits);
    advance(&now, 10);
    let (e1, _) = initialize(app.clone(), EVE_TOKEN, "2025-06-18").await;
    advance(&now, 10);
    assert_eq!(ping(app.clone(), EVE_TOKEN, &e1, 36).await, StatusCode::OK);
    advance(&now, 10);
    let (a5, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;

    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &a2, 37).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &a4, 38).await,
        StatusCode::OK
    );
    assert_eq!(ping(app.clone(), EVE_TOKEN, &e1, 39).await, StatusCode::OK);
    assert_eq!(
        ping(app.clone(), ALICE_TOKEN, &a5, 40).await,
        StatusCode::OK
    );
    assert_eq!(state.active_sessions(), 3);
}

/// Repeated cancellation and disconnect must not produce
/// cross-session receipts: markers are per-session, consumed
/// by their own tool call, bounded FIFO, and die with their
/// session.
#[tokio::test]
async fn cancellations_never_cross_sessions_and_are_consumed() {
    let setup = setup("cancel-scoping").await;
    let app = setup.composition.public_router.clone();
    let state = setup.composition.mcp_state.clone();
    let mut limits = state.limits();
    limits.max_cancelled_per_session = 4;
    state.set_limits(limits);

    let (alice_a, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    let (eve_b, _) = initialize(app.clone(), EVE_TOKEN, "2025-06-18").await;

    // Same request id cancelled twice in alice's session: the
    // repeat is idempotent, the first call consumes the
    // marker, and the identical second call is plain allowed.
    cancel_request(app.clone(), ALICE_TOKEN, &alice_a, 42).await;
    cancel_request(app.clone(), ALICE_TOKEN, &alice_a, 42).await;
    cancel_request(app.clone(), EVE_TOKEN, &eve_b, 99).await;
    call_get_task(app.clone(), ALICE_TOKEN, &alice_a, 42).await;
    call_get_task(app.clone(), ALICE_TOKEN, &alice_a, 42).await;
    // Eve's own marker for 42 does not exist; alice's consumed
    // marker must not leak into eve's receipt.
    call_get_task(app.clone(), EVE_TOKEN, &eve_b, 42).await;
    call_get_task(app.clone(), EVE_TOKEN, &eve_b, 99).await;
    call_get_task(app.clone(), ALICE_TOKEN, &alice_a, 99).await;

    // Disconnect: alice cancels 77 in session A, terminates A
    // with DELETE, and a fresh alice session reusing id 77 is
    // not cancelled by the dead session's marker.
    let (alice_c, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    cancel_request(app.clone(), ALICE_TOKEN, &alice_a, 77).await;
    let delete_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(MCP_PATH)
                .header("host", "127.0.0.1:6420")
                .header("authorization", format!("Bearer {ALICE_TOKEN}"))
                .header("mcp-session-id", &alice_a)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("delete response");
    assert_eq!(delete_response.status(), StatusCode::OK);
    call_get_task(app.clone(), ALICE_TOKEN, &alice_c, 77).await;

    // Bounded FIFO per session: ten markers into a cap of four
    // retain only the last four; the evicted id is allowed,
    // the retained newest id is cancelled.
    for request_id in 1_000..1_010u64 {
        cancel_request(app.clone(), ALICE_TOKEN, &alice_c, request_id).await;
    }
    call_get_task(app.clone(), ALICE_TOKEN, &alice_c, 1_000).await;
    call_get_task(app.clone(), ALICE_TOKEN, &alice_c, 1_009).await;

    let receipts = state.receipts();
    assert_eq!(
        call_outcomes(&receipts, &alice_a, 42),
        vec!["cancelled", "allowed"]
    );
    assert_eq!(call_outcomes(&receipts, &eve_b, 42), vec!["allowed"]);
    assert_eq!(call_outcomes(&receipts, &eve_b, 99), vec!["cancelled"]);
    assert_eq!(call_outcomes(&receipts, &alice_a, 99), vec!["allowed"]);
    assert_eq!(call_outcomes(&receipts, &alice_c, 77), vec!["allowed"]);
    assert_eq!(call_outcomes(&receipts, &alice_c, 1_000), vec!["allowed"]);
    assert_eq!(call_outcomes(&receipts, &alice_c, 1_009), vec!["cancelled"]);
    // The dead session's own cancel receipt stays attributed
    // to the dead session only.
    assert!(receipts.iter().any(|entry| {
        entry["outcome"] == "cancelled"
            && entry["method"] == "notifications/cancelled"
            && entry["sessionId"] == json!(alice_a.as_str())
            && entry["requestId"] == json!(77)
    }));
}

/// The receipt window is bounded and paginated outside the
/// lock with verified entry/byte caps; an evicted receipt's
/// audit record was already delivered to the sink.
#[tokio::test]
async fn receipts_window_is_bounded_paginated_and_audited_before_eviction() {
    let setup = setup("receipts-window").await;
    let app = setup.composition.public_router.clone();
    let state = setup.composition.mcp_state.clone();
    let mut limits = state.limits();
    limits.max_receipts = 5;
    limits.receipts_page_max_entries = 2;
    limits.receipts_page_max_bytes = 512;
    state.set_limits(limits);

    let (session, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;
    for i in 0..12u64 {
        assert_eq!(
            ping(app.clone(), ALICE_TOKEN, &session, 5_000 + i).await,
            StatusCode::OK
        );
    }
    // 13 receipts appended (1 initialize + 12 pings), 5 retained.
    let page = state.receipts_page(0, 100);
    assert_eq!(page.appended, 13);
    assert_eq!(page.retained, 5);
    assert_eq!(page.dropped, 8);
    assert!(page.truncated, "cursor 0 points at evicted receipts");
    assert_eq!(page.entries.len(), 2, "limit clamped to the page entry cap");
    assert!(page.serialized_bytes <= 512, "page byte cap verified");
    assert_eq!(page.first_seq, Some(8));

    // Walking the cursor yields exactly the retained window,
    // contiguous and without duplicates.
    let mut seen: Vec<Value> = Vec::new();
    let mut cursor = 0u64;
    loop {
        let page = state.receipts_page(cursor, 100);
        if page.entries.is_empty() {
            assert_eq!(page.next_seq, 13);
            break;
        }
        seen.extend(page.entries);
        cursor = page.next_seq;
    }
    let seen_ids: Vec<Value> = seen.iter().map(|e| e["requestId"].clone()).collect();
    assert_eq!(
        seen_ids,
        vec![
            json!(5007),
            json!(5008),
            json!(5009),
            json!(5010),
            json!(5011)
        ]
    );

    // The evicted ping 5000 is gone from the window but its
    // audit record reached the sink before eviction.
    let records = setup.audit.records();
    assert!(
        records.iter().any(|record| record
            .operation_key
            .as_deref()
            .is_some_and(|key| key.ends_with(":5000"))),
        "evicted receipt must already be audited: {records:?}"
    );
    assert!(state
        .receipts()
        .iter()
        .all(|e| e["requestId"] != json!(5000)));

    // Byte cap binds independently of the entry cap.
    let mut limits = state.limits();
    limits.receipts_page_max_bytes = 200;
    state.set_limits(limits);
    let page = state.receipts_page(0, 100);
    assert_eq!(
        page.entries.len(),
        1,
        "a second ~175-byte entry exceeds 200 bytes"
    );
    assert!(page.serialized_bytes <= 200);
    assert!(!page.oversized_entry);

    // Zero limit: empty page, cursor advances only to the
    // oldest retained sequence.
    let page = state.receipts_page(0, 0);
    assert!(page.entries.is_empty());
    assert_eq!(page.next_seq, 8);
}

/// An oversized request id cancels and is consumed end to end:
/// the marker is digest-normalized on both sides, so the huge
/// id's call reports `cancelled` once, its repeat reports
/// `allowed`, and a different huge id (same length, last char
/// changed) is not cancelled by the first one's marker.
#[tokio::test]
async fn oversized_request_id_cancellation_is_consumed() {
    let setup = setup("cancel-oversized").await;
    let app = setup.composition.public_router.clone();
    let state = setup.composition.mcp_state.clone();
    let (alice, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;

    let huge = "x".repeat(8_192);
    let other_huge = format!("{}y", "x".repeat(8_191));
    cancel_request_value(app.clone(), ALICE_TOKEN, &alice, json!(huge)).await;
    call_get_task_value(app.clone(), ALICE_TOKEN, &alice, json!(huge)).await;
    call_get_task_value(app.clone(), ALICE_TOKEN, &alice, json!(huge)).await;
    call_get_task_value(app.clone(), ALICE_TOKEN, &alice, json!(other_huge)).await;

    let receipts = state.receipts();
    let outcomes: Vec<String> = receipts
        .iter()
        .filter(|entry| {
            entry["method"] == "tools/call" && entry["sessionId"] == json!(alice.as_str())
        })
        .filter_map(|entry| entry["outcome"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        outcomes,
        vec!["cancelled", "allowed", "allowed"],
        "oversized id cancels once and is consumed; distinct huge id allowed"
    );
}

/// A call rejected for an unsupported `mcp-protocol-version`
/// completes as an error without dispatch; its cancellation
/// marker is consumed there, so reusing the request id in a
/// well-formed call afterwards is plain `allowed`, not
/// cancelled by the stale marker.
#[tokio::test]
async fn protocol_version_rejection_consumes_cancellation_marker() {
    let setup = setup("protocol-version-consumes-cancel").await;
    let app = setup.composition.public_router.clone();
    let state = setup.composition.mcp_state.clone();
    let (alice, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;

    cancel_request(app.clone(), ALICE_TOKEN, &alice, 31_415).await;
    let rejected =
        call_get_task_with_protocol_version(app.clone(), ALICE_TOKEN, &alice, 31_415, "1999-01-01")
            .await;
    assert_eq!(rejected.status, StatusCode::BAD_REQUEST);
    assert_eq!(rejected.body["error"]["code"], json!(-32602));

    call_get_task(app.clone(), ALICE_TOKEN, &alice, 31_415).await;
    let receipts = state.receipts();
    assert_eq!(
        call_outcomes(&receipts, &alice, 31_415),
        vec!["protocol_version_rejected", "allowed"],
        "the rejected call must consume the marker"
    );
}

/// Query taxonomy (HDB-362 correction): a core 400 reaches the
/// remote client as the historical `-32602` invalid-arguments
/// kind but carrying its validation message (blank `statusId`
/// included), while a valid page still returns normally.
#[tokio::test]
async fn board_cards_validation_keeps_message_over_remote_mcp() {
    let setup = setup("query-taxonomy").await;
    let app = setup.composition.public_router.clone();
    let (alice, _) = initialize(app.clone(), ALICE_TOKEN, "2025-06-18").await;

    let blank = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some(&alice),
        None,
        MCP_PATH,
        rpc(
            json!(10),
            "tools/call",
            json!({"name": "board_cards", "arguments": {"statusId": "  ", "limit": 3}}),
        ),
    )
    .await;
    assert_eq!(blank.status, StatusCode::OK, "blank: {}", blank.body);
    assert_eq!(blank.body["error"]["code"], json!(-32602), "blank: {}", blank.body);
    assert_eq!(
        blank.body["error"]["message"], "invalid statusId",
        "blank: {}",
        blank.body
    );

    let bad_limit = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some(&alice),
        None,
        MCP_PATH,
        rpc(
            json!(11),
            "tools/call",
            json!({"name": "board_cards", "arguments": {"limit": 0}}),
        ),
    )
    .await;
    assert_eq!(bad_limit.body["error"]["code"], json!(-32602), "limit: {}", bad_limit.body);
    let message = bad_limit.body["error"]["message"]
        .as_str()
        .expect("limit message");
    assert!(
        message.contains("invalid limit"),
        "core 400 message must survive to the client: {message}"
    );

    let valid = post(
        app.clone(),
        Some(ALICE_TOKEN),
        Some(&alice),
        None,
        MCP_PATH,
        rpc(
            json!(12),
            "tools/call",
            json!({"name": "board_cards", "arguments": {"limit": 5}}),
        ),
    )
    .await;
    assert_eq!(valid.status, StatusCode::OK, "valid: {}", valid.body);
    assert_eq!(valid.body["result"]["isError"], false, "valid: {}", valid.body);
    assert_eq!(
        valid.body["result"]["structuredContent"]["items"][0]["taskRef"]["id"],
        "TASK-1",
        "valid: {}",
        valid.body
    );
}
