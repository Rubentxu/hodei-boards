//! HDB-425: `serve-team` composed over the PostgreSQL journal
//! store.
//!
//! Requires `HDB22_TEST_DATABASE_URL` pointing at a real empty
//! PostgreSQL database (the same ephemeral `initdb` provisioning
//! as the other hosted suites) and the `hosted-postgres` feature.
//! Without the variable the test fails loudly instead of passing
//! vacuously. One sequential test drives every phase so the
//! shared database is never raced by a sibling case.
//!
//! Phase map: AC1 — a reservation through remote MCP wins the
//! scope, a competing HTTP claim through the gated browser API
//! loses, and a fresh PostgreSQL connection reads the same lease
//! generation back. AC3 — an operation persisted but never
//! confirmed survives a full composition restart, is adopted by
//! key without duplication, confirms to a receipt, and replays
//! that confirmation unchanged. AC2 — closing the store pool
//! degrades admin readiness and turns reservation writes into
//! typed 503 refusals (never a local fallback). Startup TLS and
//! reachability refusals are covered by the opener test below.

#![cfg(feature = "hosted-postgres")]

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::hosted::TrustedScope;
use hodei_boards::hosted_claims::{now_unix, ClaimOperationOutcome};
use hodei_boards::team_server::{
    compose_with_sql_store, open_sql_store, SqlStoreComposition, TeamConfig, SQL_CLAIMS_PROVIDER,
};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_store::{OperationState, OperationStore, PgOperationStore};
use hodei_hrn::Hrn;
use serde_json::{json, Value};
use tower::ServiceExt;

const ALICE_TOKEN: &str = "alice-team425-synthetic";
const BOB_TOKEN: &str = "bob-team425-synthetic";
const ADMIN_TOKEN: &str = "admin-team425-synthetic";
const MCP_PATH: &str = "/mcp/acme/proj-main";
const TASK_ID: &str = "TASK-1";
const ALICE_SUBJECT: &str = "hrn:hodei:iam:global:acme:User/alice";

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
"#;

fn unique_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hdb425-team-sql-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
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
    let line = |subject: &str, account: &str, kind: &str, token: &str| {
        format!(
            "{subject}\t{account}\t{kind}\t{}\n",
            sha256_hex(token.as_bytes())
        )
    };
    let text = format!(
        "{}{}{}",
        line(ALICE_SUBJECT, "acme", "user", ALICE_TOKEN),
        line(
            "hrn:hodei:iam:global:acme:User/bob",
            "acme",
            "user",
            BOB_TOKEN
        ),
        line(
            "hrn:hodei:iam:global:acme:ServiceAccount/admin",
            "acme",
            "admin",
            ADMIN_TOKEN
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
    config: TeamConfig,
    audit: Arc<InMemoryAuditSink>,
    _root: PathBuf,
}

fn setup(label: &str) -> Setup {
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
        policy_revision: "test-rev425".to_string(),
        identities: identities_path,
        tls_cert: cert_path,
        tls_key: key_path,
        audit_file: None,
        code_mode: false,
        mcp_audience: String::new(),
        mcp_allowed_origins: Vec::new(),
        initial_identity: None,
    };
    Setup {
        config,
        audit: Arc::new(InMemoryAuditSink::new()),
        _root: root,
    }
}

fn source_hrn() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-main",
    )
    .expect("source hrn")
}

fn project_hrn() -> Hrn {
    Hrn::new("hodei", "boards", "global", "acme", "Project", "proj-main").expect("project hrn")
}

fn scope() -> TrustedScope {
    TrustedScope::new("acme", Some(project_hrn()), source_hrn()).expect("trusted scope")
}

fn claim_ref(task_id: &str) -> String {
    format!("claim:{}", sha256_hex(task_id.as_bytes()))
}

/// Drops every journal table a previous run against the same
/// disposable database may have left, so the suite is rerunnable
/// (the sibling PostgreSQL suites wipe the same way). Dropping
/// `schema_migrations` too lets the migrator open reapply the
/// versioned schema from scratch.
async fn wipe_journal_tables(url: &str) {
    let pool = sqlx::PgPool::connect(url).await.expect("wipe pool");
    for table in [
        "hosted_journal_events",
        "hosted_journal_counters",
        "schema_migrations",
        "audit_outbox",
        "projection_entries",
        "projection_heads",
        "operational_receipts",
        "confirmed_heads",
        "operations",
        "writer_leases",
    ] {
        sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
            .execute(&pool)
            .await
            .expect("drop leftover table");
    }
}

fn test_database_url() -> String {
    std::env::var("HDB22_TEST_DATABASE_URL")
        .expect("HDB22_TEST_DATABASE_URL must point at a real empty PostgreSQL database")
}

struct TestAuthenticator;

fn claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

#[async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        match token {
            "alice" => Ok(claims_for("acme", "User", "alice")),
            "bob" => Ok(claims_for("acme", "User", "bob")),
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

async fn context_for(token: &str) -> VerifiedContext {
    let principal = verify_principal(&TestAuthenticator, &Credentials::bearer(token))
        .await
        .expect("verified principal");
    VerifiedContext::from_principal(principal)
}

async fn call_json(
    app: Router,
    method: &str,
    token: Option<&str>,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body bytes");
    let value: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()));
    (status, value)
}

struct McpReply {
    status: StatusCode,
    session_id: Option<String>,
    body: Value,
}

async fn mcp_post(app: Router, token: &str, session_id: Option<&str>, body: Value) -> McpReply {
    let mut builder = Request::builder()
        .method("POST")
        .uri(MCP_PATH)
        .header("host", "127.0.0.1:6420")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"));
    if let Some(session_id) = session_id {
        builder = builder.header("mcp-session-id", session_id);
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
    McpReply {
        status,
        session_id,
        body,
    }
}

fn rpc(id: Value, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

async fn mcp_initialize(app: Router, token: &str) -> String {
    let reply = mcp_post(
        app.clone(),
        token,
        None,
        rpc(
            json!(1),
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb425-synthetic-client", "version": "0.1.0"},
            }),
        ),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "initialize: {}", reply.body);
    let session_id = reply.session_id.expect("Mcp-Session-Id header");
    let notified = mcp_post(
        app,
        token,
        Some(&session_id),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}),
    )
    .await;
    assert_eq!(
        notified.status,
        StatusCode::ACCEPTED,
        "initialized: {}",
        notified.body
    );
    session_id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_team_sql_provider_fences_claims_across_surfaces_and_restarts() {
    let url = test_database_url();
    wipe_journal_tables(&url).await;
    let source_key = source_hrn().canonical();
    let setup = setup("main");

    // First composition over a real PostgreSQL store.
    let store1 = Arc::new(PgOperationStore::connect(&url).await.expect("pg store 1"));
    let composition1 = compose_with_sql_store(
        &setup.config,
        setup.audit.clone(),
        Some(SqlStoreComposition::from_pg_store(store1.clone())),
    )
    .await
    .expect("compose with sql store");
    assert!(
        composition1.sql_claims.is_some(),
        "sql claims service must be composed"
    );
    let app1 = composition1.public_router.clone();
    let admin1 = composition1.admin_router.clone();

    // The discovery manifest reflects the real provider.
    let (status, document) = call_json(
        app1.clone(),
        "GET",
        Some(ALICE_TOKEN),
        "/.well-known/hodei-boards",
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "discovery: {document}");
    assert_eq!(document["claims"]["provider"], SQL_CLAIMS_PROVIDER);
    assert_eq!(document["claims"]["singleWriter"], true);

    // Admin readiness is Ready and diagnostics name the provider.
    let (status, ready) =
        call_json(admin1.clone(), "GET", None, "/admin/readyz", json!(null)).await;
    assert_eq!(status, StatusCode::OK, "admin readyz: {ready}");
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["sqlReadiness"], "Ready");
    let (status, diagnostics) = call_json(
        admin1.clone(),
        "GET",
        Some(ADMIN_TOKEN),
        "/admin/diagnostics",
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "diagnostics: {diagnostics}");
    assert_eq!(diagnostics["sqlClaims"]["provider"], SQL_CLAIMS_PROVIDER);
    assert_eq!(diagnostics["sqlClaims"]["readiness"], "Ready");

    // AC1: Alice reserves TASK-1 through remote MCP.
    let session = mcp_initialize(app1.clone(), ALICE_TOKEN).await;
    let call = mcp_post(
        app1.clone(),
        ALICE_TOKEN,
        Some(&session),
        rpc(
            json!(2),
            "tools/call",
            json!({"name": "task_claim", "arguments": {"taskId": TASK_ID}}),
        ),
    )
    .await;
    assert_eq!(call.status, StatusCode::OK, "task_claim: {}", call.body);
    assert_eq!(
        call.body["result"]["isError"], false,
        "task_claim: {}",
        call.body
    );
    let record = &call.body["result"]["structuredContent"];
    assert_eq!(record["provider"], SQL_CLAIMS_PROVIDER, "record: {record}");
    assert_eq!(record["holderSubject"], ALICE_SUBJECT, "record: {record}");
    assert_eq!(record["status"], "active", "record: {record}");
    let generation = record["generation"].as_u64().expect("generation");
    assert!(generation >= 1, "generation: {record}");

    // AC1: Bob's competing HTTP claim loses; Alice stays holder.
    let (status, denied) = call_json(
        app1.clone(),
        "POST",
        Some(BOB_TOKEN),
        &format!("/api/tasks/{TASK_ID}/claim"),
        json!({}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "competing http claim must lose with 409: {denied}"
    );

    // AC1: a fresh PostgreSQL connection reads the lease back.
    let probe = PgOperationStore::connect(&url).await.expect("probe store");
    let lease = probe
        .current_writer(&source_key, &claim_ref(TASK_ID))
        .await
        .expect("current writer")
        .expect("lease row in PostgreSQL");
    assert_eq!(lease.writer_id, ALICE_SUBJECT);
    assert_eq!(lease.generation, generation as i64);
    assert_eq!(lease.released_at_unix, 0, "lease: {lease:?}");

    // AC3: persist a claim operation's content, then cut before
    // any receipt exists (the composition is dropped unconfirmed).
    let alice_ctx = context_for("alice").await;
    let op_key = format!(
        "team425-ac3-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let claims1 = composition1.sql_claims.clone().expect("claims 1");
    let prepared = claims1
        .claim_operation(
            &alice_ctx,
            &scope(),
            TASK_ID,
            &op_key,
            b"content-v1",
            0,
            3_600,
            3_600,
            now_unix(),
            None,
            None,
        )
        .await
        .expect("claim operation prepares");
    assert!(
        matches!(prepared, ClaimOperationOutcome::Claimed { .. }),
        "expected a fresh claim operation, got {prepared:?}"
    );
    let persisted = probe
        .get(&op_key)
        .await
        .expect("get operation")
        .expect("operation row");
    assert_eq!(persisted.state, OperationState::Prepared);
    let queued = probe
        .queued(&op_key)
        .await
        .expect("queued operation")
        .expect("queued row");
    assert_eq!(queued.payload, b"content-v1".to_vec());

    // Restart: a brand-new store connection and composition (the
    // first composition, its in-memory claim registry and its MCP
    // sessions are gone). Bob still loses to Alice's journal lease.
    drop(composition1);
    drop(claims1);
    let store2 = Arc::new(PgOperationStore::connect(&url).await.expect("pg store 2"));
    let composition2 = compose_with_sql_store(
        &setup.config,
        setup.audit.clone(),
        Some(SqlStoreComposition::from_pg_store(store2.clone())),
    )
    .await
    .expect("compose after restart");
    let app2 = composition2.public_router.clone();
    let admin2 = composition2.admin_router.clone();
    let (status, denied) = call_json(
        app2.clone(),
        "POST",
        Some(BOB_TOKEN),
        &format!("/api/tasks/{TASK_ID}/claim"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "bob after restart: {denied}");

    // AC3 recovery: the same key and draft adopt the persisted
    // operation (no second operation, no re-emission), then one
    // confirmation mints the receipt and a replay changes nothing.
    let claims2 = composition2.sql_claims.clone().expect("claims 2");
    let adopted = claims2
        .claim_operation(
            &alice_ctx,
            &scope(),
            TASK_ID,
            &op_key,
            b"content-v1",
            0,
            3_600,
            3_600,
            now_unix(),
            None,
            None,
        )
        .await
        .expect("adopt operation");
    match &adopted {
        ClaimOperationOutcome::AdoptedExisting {
            operation, draft, ..
        } => {
            assert_eq!(operation.idempotency_key, op_key);
            assert_eq!(draft.as_slice(), b"content-v1");
        }
        other => panic!("expected adoption of the persisted operation, got {other:?}"),
    }
    let confirmed = claims2
        .confirm_claim_operation(
            &alice_ctx,
            &scope(),
            TASK_ID,
            &op_key,
            "commit-425",
            "ref-425",
            now_unix(),
        )
        .await
        .expect("confirm claim operation");
    assert_eq!(confirmed.state, OperationState::Confirmed);
    let receipt = store2.receipt(&op_key).await.expect("receipt");
    assert_eq!(receipt.state, OperationState::Confirmed);
    assert_eq!(receipt.confirmed_commit.as_deref(), Some("commit-425"));
    let replayed = claims2
        .confirm_claim_operation(
            &alice_ctx,
            &scope(),
            TASK_ID,
            &op_key,
            "commit-425",
            "ref-425",
            now_unix(),
        )
        .await
        .expect("confirm replay");
    assert_eq!(replayed.state, OperationState::Confirmed);
    assert_eq!(replayed.generation, confirmed.generation);
    assert!(
        probe
            .pending_queue(&source_key, &claim_ref(TASK_ID))
            .await
            .expect("pending queue")
            .is_empty(),
        "confirmed operation must leave nothing awaiting its receipt"
    );

    // AC2: with the store pool closed (database gone), readiness
    // degrades and reservation writes refuse typed — through the
    // gated HTTP route and through MCP alike, with no local
    // fallback producing a claim record.
    store2.pool().close().await;
    let (status, ready) =
        call_json(admin2.clone(), "GET", None, "/admin/readyz", json!(null)).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "readyz after outage: {ready}"
    );
    assert_eq!(ready["ready"], false);
    assert_ne!(ready["sqlReadiness"], "Ready");
    let (status, refused) = call_json(
        app2.clone(),
        "POST",
        Some(ALICE_TOKEN),
        &format!("/api/tasks/{TASK_ID}/claim"),
        json!({}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "http claim during outage must refuse 503, not fall back: {refused}"
    );

    // MCP reservation writes refuse the same way (tool error, no
    // claim record).
    let outage_session = mcp_initialize(app2.clone(), ALICE_TOKEN).await;
    let call = mcp_post(
        app2.clone(),
        ALICE_TOKEN,
        Some(&outage_session),
        rpc(
            json!(9),
            "tools/call",
            json!({"name": "task_claim", "arguments": {"taskId": TASK_ID}}),
        ),
    )
    .await;
    assert_eq!(
        call.status,
        StatusCode::OK,
        "task_claim during outage: {}",
        call.body
    );
    assert_eq!(
        call.body["result"]["isError"], true,
        "mcp claim during outage must be a tool error, not a fallback claim: {}",
        call.body
    );

    // Liveness stays up while readiness is degraded.
    let (status, _health) = call_json(admin2, "GET", None, "/admin/healthz", json!(null)).await;
    assert_eq!(status, StatusCode::OK);
}

/// AC2 at startup: a weak-TLS external URL and an unreachable
/// database both refuse through the production opener, name the
/// cause without echoing the credential, and produce no store a
/// caller could fall back with.
#[tokio::test]
async fn sql_opener_refuses_tls_downgrade_and_unreachable_database() {
    let weak_tls =
        open_sql_store("postgres://boards:secretpw@db.internal:5432/boards?sslmode=disable")
            .await
            .expect_err("external plaintext must be refused before connecting");
    assert!(
        weak_tls.contains("sslmode=verify-full"),
        "refusal: {weak_tls}"
    );
    assert!(
        weak_tls.contains("no local fallback was used"),
        "refusal: {weak_tls}"
    );
    assert!(
        !weak_tls.contains("secretpw"),
        "refusal must not echo secrets: {weak_tls}"
    );

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
    let closed_port = listener.local_addr().expect("local addr").port();
    drop(listener);
    let unreachable = open_sql_store(&format!(
        "postgres://boards:secretpw@127.0.0.1:{closed_port}/boards?sslmode=disable"
    ))
    .await
    .expect_err("unreachable database must refuse at open");
    assert!(
        unreachable.contains("no local fallback was used"),
        "refusal: {unreachable}"
    );
    assert!(
        !unreachable.contains("secretpw"),
        "refusal must not echo secrets: {unreachable}"
    );
}
