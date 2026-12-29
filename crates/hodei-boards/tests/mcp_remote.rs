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
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use hodei_boards::audit::InMemoryAuditSink;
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
