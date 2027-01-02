//! HDB-366: distributed claim coordination against the composed
//! `serve-team` SQL provider (HDB-425 composition, PostgreSQL
//! journal store).
//!
//! Requires `HDB22_TEST_DATABASE_URL` pointing at a real empty
//! PostgreSQL database (the same ephemeral `initdb` provisioning
//! as the other hosted suites) and the `hosted-postgres` feature.
//! Without the variable the test fails loudly instead of passing
//! vacuously. One sequential test drives every phase so the
//! shared database is never raced by a sibling case.
//!
//! Phase map:
//! - AC1/AC4 (race bench): twenty workers race a fresh task per
//!   round for ten rounds — HTTP claim in rounds 0-4, remote MCP
//!   `task_claim` in rounds 5-9, with a full composition restart
//!   in between. Every round must confirm exactly one winner and
//!   refuse the other nineteen with a typed conflict, and the
//!   PostgreSQL lease must name that sole winner. Winner and
//!   conflict counts, per-round latency and the exercised
//!   interfaces are published as one JSON summary line
//!   (`HDB366_BENCH_JSON ...`, also written to the path in
//!   `HDB366_BENCH_SUMMARY` when set).
//! - AC2/AC3 (fencing, atomicity, idempotence): renewal repeats
//!   under the same generation, an expired renewal and a
//!   duplicate release refuse typed without moving the lease or
//!   the task file, a prepared operation blocks a competing
//!   claim while its holder recovers and confirms it exactly
//!   once, and a duplicate release never touches the successor.
//! - AC5 (relay): in three service instances over the same
//!   store, an expired prepared claim still does not free the
//!   scope, the holder reconciles and releases, a successor
//!   takes the next generation, and the substituted older
//!   session can neither confirm nor renew — its conserved
//!   proposal, the task file and the successor lease all stay
//!   untouched.
//!
//! NOT_RUN (declared, not simulated): two `serve-team`
//! processes racing concurrently (the composition runs
//! in-process over the PostgreSQL CAS store, as in HDB-425; the
//! cross-process CAS itself is covered by the store suites), a
//! remote CLI claim surface (none exists — the CLI claim is the
//! local file provider, whose scope this task preserves), the
//! real TLS endpoint, and the SDK/WebMCP claim surfaces.

#![cfg(feature = "hosted-postgres")]

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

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
use hodei_boards::hosted_claims::{
    claim_principal, now_unix, ClaimOperationOutcome, HostedClaimError, NextClaimOperationOutcome,
};
use hodei_boards::team_server::{
    compose_with_sql_store, SqlStoreComposition, TeamComposition, TeamConfig, SQL_CLAIMS_PROVIDER,
};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_core::{ClaimError, ClaimToken, PROVIDER_HOSTED_SQL};
use hodei_boards_store::{OperationState, OperationStore, PgOperationStore, WriterLease};
use hodei_hrn::Hrn;
use serde_json::{json, Value};
use tokio::sync::Barrier;
use tower::ServiceExt;

const ALICE_TOKEN: &str = "alice-team366-synthetic";
const BOB_TOKEN: &str = "bob-team366-synthetic";
const MCP_PATH: &str = "/mcp/acme/proj-main";
const ALICE_SUBJECT: &str = "hrn:hodei:iam:global:acme:User/alice";
const BOB_SUBJECT: &str = "hrn:hodei:iam:global:acme:User/bob";
const WORKERS: usize = 20;
const ROUNDS: usize = 10;

fn race_task(round: usize) -> String {
    format!("TASK-R{round}")
}

fn worker_token(index: usize) -> String {
    format!("worker{index:02}-366synthetic")
}

fn worker_subject(index: usize) -> String {
    format!("hrn:hodei:iam:global:acme:User/w{index:02}")
}

fn unique_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hdb366-claim-race-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

fn add_task_file(project: &Path, file_name: &str, id: &str, title: &str, ordinal: u64) {
    let body = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\ndependencies: []\npriority: Medium\ntype: feature\nordinal: {ordinal}\nmilestone: m-0\n---\n\n## Description\n\nSynthetic HDB-366 claim race task.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Reserved exactly once under contention\n<!-- AC:END -->\n\n## Definition of Done\n<!-- DOD:BEGIN -->\n- [ ] #1 Evidence recorded\n<!-- DOD:END -->\n"
    );
    let path = project.join("backlog/tasks").join(file_name);
    std::fs::write(&path, body).expect("write synthetic task");
}

fn error_text(value: &Value) -> String {
    value["error"].as_str().unwrap_or_default().to_string()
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
    let mut text = format!(
        "{}{}{}",
        line(ALICE_SUBJECT, "acme", "user", ALICE_TOKEN),
        line(BOB_SUBJECT, "acme", "user", BOB_TOKEN),
        line(
            "hrn:hodei:iam:global:acme:ServiceAccount/admin",
            "acme",
            "admin",
            "admin-team366-synthetic",
        )
    );
    for index in 0..WORKERS {
        text.push_str(&line(
            &worker_subject(index),
            "acme",
            "user",
            &worker_token(index),
        ));
    }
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
        .expect("openssl available for the loopback TLS material");
    assert!(
        output.status.success(),
        "openssl cert generation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (cert_path, key_path)
}

fn policy_text() -> String {
    let mut tasks: Vec<String> = (0..ROUNDS).map(race_task).collect();
    tasks.push("TASK-F1".to_string());
    tasks.push("TASK-F2".to_string());
    let mut principals: Vec<String> = vec![ALICE_SUBJECT.to_string(), BOB_SUBJECT.to_string()];
    principals.extend((0..WORKERS).map(worker_subject));
    let mut text = String::new();
    for principal in &principals {
        text.push_str(&format!("permit(principal == Iam::User::\"{principal}\", action == Boards::Action::\"ReadSource\", resource == Boards::BacklogSource::\"hrn:hodei:boards:global:acme:BacklogSource/src-main\");\n"));
        text.push_str(&format!("permit(principal == Iam::User::\"{principal}\", action == Boards::Action::\"WriteSource\", resource == Boards::BacklogSource::\"hrn:hodei:boards:global:acme:BacklogSource/src-main\");\n"));
        text.push_str(&format!("permit(principal == Iam::User::\"{principal}\", action == Boards::Action::\"ReadProject\", resource == Boards::Project::\"hrn:hodei:boards:global:acme:Project/proj-main\");\n"));
        for task in &tasks {
            text.push_str(&format!("permit(principal == Iam::User::\"{principal}\", action == Boards::Action::\"ReadWorkItem\", resource == Boards::WorkItem::\"hrn:hodei:boards:global:acme:WorkItem/{task}\");\n"));
            text.push_str(&format!("permit(principal == Iam::User::\"{principal}\", action == Boards::Action::\"WriteWorkItem\", resource == Boards::WorkItem::\"hrn:hodei:boards:global:acme:WorkItem/{task}\");\n"));
        }
    }
    text
}

struct Setup {
    config: TeamConfig,
    audit: Arc<InMemoryAuditSink>,
    project: PathBuf,
    _root: PathBuf,
}

fn setup(label: &str) -> Setup {
    let root = unique_dir(label);
    std::fs::create_dir_all(&root).expect("root");
    let project = copy_fixture(&format!("{label}-project"));
    for round in 0..ROUNDS {
        add_task_file(
            &project,
            &format!("task-r{round} - Race {round}.md"),
            &race_task(round),
            &format!("Race {round}"),
            3660 + round as u64,
        );
    }
    add_task_file(
        &project,
        "task-f1 - Fencing one.md",
        "TASK-F1",
        "Fencing one",
        3671,
    );
    add_task_file(
        &project,
        "task-f2 - Fencing two.md",
        "TASK-F2",
        "Fencing two",
        3672,
    );
    let policy_path = root.join("policy.cedar");
    std::fs::write(&policy_path, policy_text()).expect("write policy");
    let identities_path = root.join("identities.tsv");
    write_identities(&identities_path);
    let (cert_path, key_path) = self_signed_pems(&root);
    let config = TeamConfig {
        host: IpAddr::from([127, 0, 0, 1]),
        port: 6420,
        public_host: "127.0.0.1".to_string(),
        admin_host: IpAddr::from([127, 0, 0, 1]),
        admin_port: 6421,
        project: project.clone(),
        account: "acme".to_string(),
        source: "src-main".to_string(),
        project_id: "proj-main".to_string(),
        policy: policy_path,
        policy_revision: "test-rev366".to_string(),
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
        project,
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
/// (the sibling PostgreSQL suites wipe the same way).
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
                "clientInfo": {"name": "hdb366-race-client", "version": "0.1.0"},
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

async fn compose(url: &str, setup: &Setup) -> (TeamComposition, Arc<PgOperationStore>) {
    let store = Arc::new(PgOperationStore::connect(url).await.expect("pg store"));
    let composition = compose_with_sql_store(
        &setup.config,
        setup.audit.clone(),
        Some(SqlStoreComposition::from_pg_store(store.clone())),
    )
    .await
    .expect("compose with sql store");
    assert!(
        composition.sql_claims.is_some(),
        "sql claims service must be composed"
    );
    (composition, store)
}

fn lease_tuple(lease: &WriterLease) -> (String, i64, i64, i64) {
    (
        lease.writer_id.clone(),
        lease.generation,
        lease.lease_expires_at_unix,
        lease.released_at_unix,
    )
}

async fn probe_lease(
    probe: &Arc<PgOperationStore>,
    source_key: &str,
    task_id: &str,
) -> WriterLease {
    probe
        .current_writer(source_key, &claim_ref(task_id))
        .await
        .expect("current writer")
        .expect("lease row in PostgreSQL")
}

fn task_file_hash(setup: &Setup, file_name: &str) -> String {
    let path = setup.project.join("backlog/tasks").join(file_name);
    sha256_hex(&std::fs::read(&path).expect("read task file"))
}

/// One sequential run over one disposable database: HTTP race
/// rounds, a composition restart, MCP race rounds, then the
/// AC2/AC3 fencing phases and the AC5 three-instance relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn distributed_claim_race_and_fencing_against_sql_serve_team() {
    let url = test_database_url();
    wipe_journal_tables(&url).await;
    let source_key = source_hrn().canonical();
    let setup = setup("main");
    let probe = Arc::new(PgOperationStore::connect(&url).await.expect("probe store"));
    let mut bench_rounds: Vec<Value> = Vec::new();

    // --- AC1/AC4: HTTP rounds 0-4 against the first composition.
    let (comp_a, _store_a) = compose(&url, &setup).await;
    let app_a = comp_a.public_router.clone();
    for round in 0..5 {
        let task = race_task(round);
        let barrier = Arc::new(Barrier::new(WORKERS));
        let mut handles = Vec::new();
        for index in 0..WORKERS {
            let app = app_a.clone();
            let barrier = Arc::clone(&barrier);
            let task = task.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let started = Instant::now();
                let (status, body) = call_json(
                    app,
                    "POST",
                    Some(&worker_token(index)),
                    &format!("/api/tasks/{task}/claim"),
                    json!({}),
                )
                .await;
                (index, status, body, started.elapsed().as_millis() as u64)
            }));
        }
        let mut winners: Vec<(usize, Value, u64)> = Vec::new();
        let mut conflicts = 0u64;
        let mut max_elapsed_ms = 0u64;
        for handle in handles {
            let (index, status, body, elapsed_ms) = handle.await.expect("race worker");
            max_elapsed_ms = max_elapsed_ms.max(elapsed_ms);
            if status == StatusCode::OK {
                winners.push((index, body, elapsed_ms));
            } else {
                assert_eq!(
                    status,
                    StatusCode::CONFLICT,
                    "http race loser must refuse typed 409: {body}"
                );
                assert!(
                    !error_text(&body).is_empty(),
                    "http race loser must carry a typed error: {body}"
                );
                conflicts += 1;
            }
        }
        assert_eq!(winners.len(), 1, "round {round}: exactly one winner");
        assert_eq!(conflicts, (WORKERS - 1) as u64, "round {round} conflicts");
        let (winner, record, winner_ms) = winners.into_iter().next().expect("winner");
        assert_eq!(record["provider"], SQL_CLAIMS_PROVIDER, "record: {record}");
        assert_eq!(
            record["holderSubject"],
            worker_subject(winner),
            "record: {record}"
        );
        assert_eq!(record["status"], "active", "record: {record}");
        let generation = record["generation"].as_u64().expect("generation");
        let lease = probe_lease(&probe, &source_key, &task).await;
        assert_eq!(lease.writer_id, worker_subject(winner), "lease: {lease:?}");
        assert_eq!(lease.generation, generation as i64, "lease: {lease:?}");
        assert_eq!(lease.released_at_unix, 0, "lease: {lease:?}");
        bench_rounds.push(json!({
            "round": round,
            "interface": "http",
            "task": task,
            "winner": winner,
            "generation": generation,
            "winners": 1,
            "conflicts": conflicts,
            "winnerElapsedMs": winner_ms,
            "roundMaxElapsedMs": max_elapsed_ms,
        }));

        if round == 0 {
            // AC2 spot check over HTTP: a loser's renewal under
            // the winner generation refuses and writes nothing;
            // the winner's own renewal repeats on the same
            // generation.
            let loser = (winner + 1) % WORKERS;
            let before = lease_tuple(&lease);
            let (status, refused) = call_json(
                app_a.clone(),
                "POST",
                Some(&worker_token(loser)),
                &format!("/api/tasks/{task}/renew"),
                json!({"generation": generation}),
            )
            .await;
            // WrongHolder maps to a typed 400 on the hosted
            // claim routes (Contended/StaleGeneration map to
            // 409); the refusal must still write nothing.
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "loser renew must refuse typed: {refused}"
            );
            assert!(
                error_text(&refused).contains("claim holder"),
                "loser renew typed error: {refused}"
            );
            let after = probe_lease(&probe, &source_key, &task).await;
            assert_eq!(lease_tuple(&after), before, "loser renew wrote the lease");
            let (status, renewed) = call_json(
                app_a.clone(),
                "POST",
                Some(&worker_token(winner)),
                &format!("/api/tasks/{task}/renew"),
                json!({"generation": generation}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "winner renew: {renewed}");
            assert_eq!(renewed["generation"], generation, "renewed: {renewed}");
        }
    }
    drop(comp_a);
    drop(_store_a);

    // --- AC1/AC4: MCP rounds 5-9 against a fresh composition
    // (restart: new store connection, registry and sessions; the
    // journal generations above persist in PostgreSQL).
    let (comp_b, _store_b) = compose(&url, &setup).await;
    let app_b = comp_b.public_router.clone();
    for round in 5..ROUNDS {
        let task = race_task(round);
        let barrier = Arc::new(Barrier::new(WORKERS));
        let mut handles = Vec::new();
        for index in 0..WORKERS {
            let app = app_b.clone();
            let barrier = Arc::clone(&barrier);
            let task = task.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let started = Instant::now();
                let token = worker_token(index);
                let session = mcp_initialize(app.clone(), &token).await;
                let reply = mcp_post(
                    app,
                    &token,
                    Some(&session),
                    rpc(
                        json!(2),
                        "tools/call",
                        json!({"name": "task_claim", "arguments": {"taskId": task}}),
                    ),
                )
                .await;
                (index, reply, started.elapsed().as_millis() as u64)
            }));
        }
        let mut winners: Vec<(usize, Value, u64)> = Vec::new();
        let mut conflicts = 0u64;
        let mut max_elapsed_ms = 0u64;
        for handle in handles {
            let (index, reply, elapsed_ms) = handle.await.expect("race worker");
            max_elapsed_ms = max_elapsed_ms.max(elapsed_ms);
            assert_eq!(
                reply.status,
                StatusCode::OK,
                "mcp race round {round} worker {index}: {}",
                reply.body
            );
            if reply.body["result"]["isError"] == false {
                winners.push((
                    index,
                    reply.body["result"]["structuredContent"].clone(),
                    elapsed_ms,
                ));
            } else {
                conflicts += 1;
            }
        }
        assert_eq!(winners.len(), 1, "round {round}: exactly one winner");
        assert_eq!(conflicts, (WORKERS - 1) as u64, "round {round} conflicts");
        let (winner, record, winner_ms) = winners.into_iter().next().expect("winner");
        assert_eq!(record["provider"], SQL_CLAIMS_PROVIDER, "record: {record}");
        assert_eq!(
            record["holderSubject"],
            worker_subject(winner),
            "record: {record}"
        );
        let generation = record["generation"].as_u64().expect("generation");
        let lease = probe_lease(&probe, &source_key, &task).await;
        assert_eq!(lease.writer_id, worker_subject(winner), "lease: {lease:?}");
        assert_eq!(lease.generation, generation as i64, "lease: {lease:?}");
        assert_eq!(lease.released_at_unix, 0, "lease: {lease:?}");
        bench_rounds.push(json!({
            "round": round,
            "interface": "mcp",
            "task": task,
            "winner": winner,
            "generation": generation,
            "winners": 1,
            "conflicts": conflicts,
            "winnerElapsedMs": winner_ms,
            "roundMaxElapsedMs": max_elapsed_ms,
        }));
    }

    // --- AC2/AC3 on TASK-F1 through the composed SQL claim
    // service of the second instance. Injected instants make
    // expiry deterministic; every refusal must leave the lease
    // row and the task file byte-identical.
    let svc_b = comp_b.sql_claims.clone().expect("claims b");
    let alice_ctx = context_for("alice").await;
    let bob_ctx = context_for("bob").await;
    let t0 = now_unix();
    let record = svc_b
        .claim(&alice_ctx, &scope(), "TASK-F1", 3_600, t0, None, None)
        .await
        .expect("alice claim");
    assert_eq!(record.provider, PROVIDER_HOSTED_SQL);
    assert_eq!(record.holder_subject.as_deref(), Some(ALICE_SUBJECT));
    let generation = record.generation;
    assert!(generation >= 1, "record: {record:?}");
    let alice_principal = claim_principal(&alice_ctx).expect("alice principal");
    let token = ClaimToken::new("TASK-F1", PROVIDER_HOSTED_SQL, &alice_principal, generation);

    // Renewal is repeatable under the same generation.
    let renewed = svc_b
        .renew(&alice_ctx, &scope(), "TASK-F1", &token, 3_600, t0 + 10)
        .await
        .expect("first renew");
    assert_eq!(renewed.generation, generation);
    let renewed = svc_b
        .renew(&alice_ctx, &scope(), "TASK-F1", &token, 3_600, t0 + 20)
        .await
        .expect("repeated renew");
    assert_eq!(renewed.generation, generation);
    assert_eq!(renewed.lease_expires_at_unix, t0 + 20 + 3_600);

    // AC2: other-actor, wrong-generation and expired renewals
    // fail closed and write nothing (lease and task file).
    let lease_before = probe_lease(&probe, &source_key, "TASK-F1").await;
    let hash_before = task_file_hash(&setup, "task-f1 - Fencing one.md");
    match svc_b
        .renew(&bob_ctx, &scope(), "TASK-F1", &token, 3_600, t0 + 30)
        .await
    {
        Err(HostedClaimError::Claim(ClaimError::WrongHolder)) => {}
        other => panic!("bob renew must refuse WrongHolder, got {other:?}"),
    }
    let future_token = ClaimToken::new(
        "TASK-F1",
        PROVIDER_HOSTED_SQL,
        &alice_principal,
        generation + 9,
    );
    match svc_b
        .renew(
            &alice_ctx,
            &scope(),
            "TASK-F1",
            &future_token,
            3_600,
            t0 + 30,
        )
        .await
    {
        Err(HostedClaimError::Claim(ClaimError::StaleGeneration { current, presented })) => {
            assert_eq!(current, generation);
            assert_eq!(presented, generation + 9);
        }
        other => panic!("future-generation renew must refuse StaleGeneration, got {other:?}"),
    }
    match svc_b
        .renew(
            &alice_ctx,
            &scope(),
            "TASK-F1",
            &token,
            3_600,
            renewed.lease_expires_at_unix,
        )
        .await
    {
        Err(HostedClaimError::Claim(ClaimError::Expired { generation: g })) => {
            assert_eq!(g, generation);
        }
        other => panic!("expired renew must refuse Expired, got {other:?}"),
    }
    let lease_after = probe_lease(&probe, &source_key, "TASK-F1").await;
    assert_eq!(
        lease_tuple(&lease_after),
        lease_tuple(&lease_before),
        "refused renewals moved the remote lease"
    );
    assert_eq!(
        task_file_hash(&setup, "task-f1 - Fencing one.md"),
        hash_before,
        "refused renewals moved the task file"
    );

    // AC3: a prepared operation survives a lost confirmation
    // round trip: a competing claim stays refused while the
    // holder is silent, recovery adopts the same operation and
    // draft twice without re-emitting, and confirmation
    // replays to the same receipt generation.
    let op_key = "hdb366-ac3-recover";
    let prepared = svc_b
        .claim_operation(
            &alice_ctx,
            &scope(),
            "TASK-F1",
            op_key,
            b"recover-draft-v1",
            0,
            3_600,
            3_600,
            t0 + 40,
            None,
            None,
        )
        .await
        .expect("claim operation prepares");
    match &prepared {
        ClaimOperationOutcome::Claimed { record, .. } => {
            assert_eq!(record.generation, generation);
        }
        other => panic!("expected a fresh claim operation, got {other:?}"),
    }
    let persisted = probe
        .get(op_key)
        .await
        .expect("get operation")
        .expect("operation row");
    assert_eq!(persisted.state, OperationState::Prepared);
    match svc_b
        .claim_operation(
            &bob_ctx,
            &scope(),
            "TASK-F1",
            "hdb366-ac3-bob-blocked",
            b"bob-draft",
            0,
            3_600,
            3_600,
            t0 + 50,
            None,
            None,
        )
        .await
    {
        Err(HostedClaimError::Claim(ClaimError::Contended { .. })) => {}
        other => panic!("prepared operation must keep the scope contended, got {other:?}"),
    }
    let lease_now = probe_lease(&probe, &source_key, "TASK-F1").await;
    assert_eq!(lease_now.writer_id, ALICE_SUBJECT, "lease: {lease_now:?}");
    assert_eq!(lease_now.generation, generation as i64);
    assert_eq!(lease_now.released_at_unix, 0, "lease: {lease_now:?}");

    for recover_at in [t0 + 60, t0 + 70] {
        match svc_b
            .recover_claim_operation(
                &alice_ctx,
                &scope(),
                "TASK-F1",
                op_key,
                b"recover-draft-v1",
                3_600,
                3_600,
                recover_at,
            )
            .await
            .expect("recover claim operation")
        {
            NextClaimOperationOutcome::Claimed {
                operation,
                draft,
                recovered_existing,
                ..
            } => {
                assert!(recovered_existing, "recovery must adopt, not re-emit");
                assert_eq!(operation.idempotency_key, op_key);
                assert_eq!(draft.as_slice(), b"recover-draft-v1".as_slice());
            }
            other => panic!("expected adopted recovery, got {other:?}"),
        }
    }
    let confirmed = svc_b
        .confirm_claim_operation(
            &alice_ctx,
            &scope(),
            "TASK-F1",
            op_key,
            "commit-366",
            "ref-366",
            t0 + 80,
        )
        .await
        .expect("confirm claim operation");
    assert_eq!(confirmed.state, OperationState::Confirmed);
    assert_eq!(confirmed.generation, generation as i64);
    let replayed = svc_b
        .confirm_claim_operation(
            &alice_ctx,
            &scope(),
            "TASK-F1",
            op_key,
            "commit-366",
            "ref-366",
            t0 + 90,
        )
        .await
        .expect("confirm replay");
    assert_eq!(replayed.generation, generation as i64);
    let receipt = probe.receipt(op_key).await.expect("receipt");
    assert_eq!(receipt.state, OperationState::Confirmed);
    assert_eq!(receipt.confirmed_commit.as_deref(), Some("commit-366"));
    assert!(
        probe
            .pending_queue(&source_key, &claim_ref("TASK-F1"))
            .await
            .expect("pending queue")
            .is_empty(),
        "confirmed operation must leave nothing awaiting its receipt"
    );

    // AC3: release stamps the tombstone once; repeating it
    // refuses typed, the successor still takes the next
    // generation, and a late duplicate release from the old
    // holder never touches the successor.
    let released = svc_b
        .release(&alice_ctx, &scope(), "TASK-F1", &token)
        .await
        .expect("release claim");
    assert_eq!(released.status, "released");
    assert_eq!(released.generation, generation);
    let tombstone = probe_lease(&probe, &source_key, "TASK-F1").await;
    assert_ne!(tombstone.released_at_unix, 0, "lease: {tombstone:?}");
    match svc_b.release(&alice_ctx, &scope(), "TASK-F1", &token).await {
        Err(HostedClaimError::Claim(ClaimError::NotHeld)) => {}
        other => panic!("duplicate release must refuse NotHeld, got {other:?}"),
    }
    let successor = svc_b
        .claim(&bob_ctx, &scope(), "TASK-F1", 3_600, t0 + 100, None, None)
        .await
        .expect("bob successor claim");
    assert_eq!(successor.generation, generation + 1);
    match svc_b.release(&alice_ctx, &scope(), "TASK-F1", &token).await {
        Err(HostedClaimError::Claim(_)) => {}
        other => panic!("stale duplicate release must refuse typed, got {other:?}"),
    }
    let bob_principal = claim_principal(&bob_ctx).expect("bob principal");
    let bob_token = ClaimToken::new(
        "TASK-F1",
        PROVIDER_HOSTED_SQL,
        &bob_principal,
        generation + 1,
    );
    let bob_renewed = svc_b
        .renew(&bob_ctx, &scope(), "TASK-F1", &bob_token, 3_600, t0 + 110)
        .await
        .expect("bob renew after stale duplicate release");
    assert_eq!(bob_renewed.generation, generation + 1);

    // --- AC5 on TASK-F2 across three more instances: the
    // prepared alice proposal conserves its draft, expiry alone
    // never substitutes while it is unresolved, alice
    // reconciles by confirming and releasing, bob succeeds to
    // the next generation in a fresh instance, and the old
    // alice session -- in a third fresh instance -- can neither
    // confirm nor renew, with proposal, task file, operation
    // receipt and successor lease all untouched.
    let op_alice = "hdb366-ac5-alice";
    let alice_claimed = svc_b
        .claim_operation(
            &alice_ctx,
            &scope(),
            "TASK-F2",
            op_alice,
            b"alice-proposal-v1",
            0,
            3_600,
            3_600,
            t0,
            None,
            None,
        )
        .await
        .expect("alice claim operation");
    let (alice_gen, _alice_record) = match &alice_claimed {
        ClaimOperationOutcome::Claimed { record, .. } => (record.generation, record.clone()),
        other => panic!("expected alice claim operation, got {other:?}"),
    };
    match svc_b
        .claim_operation(
            &alice_ctx,
            &scope(),
            "TASK-F2",
            op_alice,
            b"alice-proposal-v1",
            0,
            3_600,
            3_600,
            t0 + 5,
            None,
            None,
        )
        .await
        .expect("adopt alice proposal")
    {
        ClaimOperationOutcome::AdoptedExisting { draft, .. } => {
            assert_eq!(draft.as_slice(), b"alice-proposal-v1".as_slice());
        }
        other => panic!("expected adoption of the conserved proposal, got {other:?}"),
    }
    match svc_b
        .claim_operation(
            &bob_ctx,
            &scope(),
            "TASK-F2",
            "hdb366-ac5-bob-early",
            b"bob-early-draft",
            0,
            3_600,
            3_600,
            t0 + 3_601,
            None,
            None,
        )
        .await
    {
        Err(HostedClaimError::Claim(ClaimError::Contended { .. })) => {}
        other => panic!("expiry alone must not substitute an unresolved claim, got {other:?}"),
    }
    let still_alice = probe_lease(&probe, &source_key, "TASK-F2").await;
    assert_eq!(still_alice.writer_id, ALICE_SUBJECT);
    assert_eq!(still_alice.generation, alice_gen as i64);
    assert_eq!(still_alice.released_at_unix, 0);
    let alice_prepared = probe
        .get(op_alice)
        .await
        .expect("get alice operation")
        .expect("alice operation row");
    assert_eq!(alice_prepared.state, OperationState::Prepared);

    let alice_confirmed = svc_b
        .confirm_claim_operation(
            &alice_ctx,
            &scope(),
            "TASK-F2",
            op_alice,
            "commit-366-alice",
            "ref-366-alice",
            t0 + 20,
        )
        .await
        .expect("alice confirms her proposal");
    assert_eq!(alice_confirmed.state, OperationState::Confirmed);
    let alice_token_f2 =
        ClaimToken::new("TASK-F2", PROVIDER_HOSTED_SQL, &alice_principal, alice_gen);
    svc_b
        .release(&alice_ctx, &scope(), "TASK-F2", &alice_token_f2)
        .await
        .expect("alice releases for the relay");

    let (comp_c, _store_c) = compose(&url, &setup).await;
    let svc_c = comp_c.sql_claims.clone().expect("claims c");
    let bob_claimed = svc_c
        .claim_operation(
            &bob_ctx,
            &scope(),
            "TASK-F2",
            "hdb366-ac5-bob",
            b"bob-proposal-v2",
            0,
            3_600,
            3_600,
            t0 + 40,
            None,
            None,
        )
        .await
        .expect("bob successor claim operation");
    let bob_gen = match &bob_claimed {
        ClaimOperationOutcome::Claimed { record, .. } => record.generation,
        other => panic!("expected bob successor claim, got {other:?}"),
    };
    assert_eq!(bob_gen, alice_gen + 1);
    let bob_confirmed = svc_c
        .confirm_claim_operation(
            &bob_ctx,
            &scope(),
            "TASK-F2",
            "hdb366-ac5-bob",
            "commit-366-bob",
            "ref-366-bob",
            t0 + 50,
        )
        .await
        .expect("bob confirms");
    assert_eq!(bob_confirmed.state, OperationState::Confirmed);
    drop(svc_c);
    drop(comp_c);
    drop(_store_c);

    let (comp_d, _store_d) = compose(&url, &setup).await;
    let svc_d = comp_d.sql_claims.clone().expect("claims d");
    let hash_before_stale = task_file_hash(&setup, "task-f2 - Fencing two.md");
    let lease_before_stale = probe_lease(&probe, &source_key, "TASK-F2").await;
    match svc_d
        .confirm_claim_operation(
            &alice_ctx,
            &scope(),
            "TASK-F2",
            op_alice,
            "commit-366-alice",
            "ref-366-alice",
            t0 + 60,
        )
        .await
    {
        Err(HostedClaimError::Claim(ClaimError::StaleGeneration { current, presented })) => {
            assert_eq!(current, bob_gen);
            assert_eq!(presented, alice_gen);
        }
        other => panic!("substituted session confirm must refuse StaleGeneration, got {other:?}"),
    }
    match svc_d
        .renew(
            &alice_ctx,
            &scope(),
            "TASK-F2",
            &alice_token_f2,
            3_600,
            t0 + 60,
        )
        .await
    {
        Err(HostedClaimError::Claim(ClaimError::StaleGeneration { .. })) => {}
        other => panic!("substituted session renew must refuse StaleGeneration, got {other:?}"),
    }
    match svc_d
        .confirm_claim_operation(
            &bob_ctx,
            &scope(),
            "TASK-F2",
            op_alice,
            "commit-366-alice",
            "ref-366-alice",
            t0 + 60,
        )
        .await
    {
        Err(HostedClaimError::Claim(ClaimError::InvalidInput(_))) => {}
        other => panic!("foreign holder confirm must refuse InvalidInput, got {other:?}"),
    }
    assert_eq!(
        lease_tuple(&probe_lease(&probe, &source_key, "TASK-F2").await),
        lease_tuple(&lease_before_stale),
        "stale session attempts moved the successor lease"
    );
    assert_eq!(
        task_file_hash(&setup, "task-f2 - Fencing two.md"),
        hash_before_stale,
        "stale session attempts moved the task file"
    );
    let alice_receipt = probe.receipt(op_alice).await.expect("alice receipt");
    assert_eq!(alice_receipt.state, OperationState::Confirmed);
    assert_eq!(
        alice_receipt.confirmed_commit.as_deref(),
        Some("commit-366-alice")
    );
    let queued = probe
        .queued(op_alice)
        .await
        .expect("queued alice operation")
        .expect("queued row");
    assert_eq!(queued.payload, b"alice-proposal-v1".to_vec());
    let bob_token_f2 = ClaimToken::new("TASK-F2", PROVIDER_HOSTED_SQL, &bob_principal, bob_gen);
    let bob_renewed_f2 = svc_d
        .renew(&bob_ctx, &scope(), "TASK-F2", &bob_token_f2, 3_600, t0 + 70)
        .await
        .expect("bob renews after stale attempts");
    assert_eq!(bob_renewed_f2.generation, bob_gen);

    // --- AC4: publish the bench summary (counts, latencies,
    // interfaces, exact posture) for the evidence log.
    let summary = json!({
        "task": "HDB-366",
        "workers": WORKERS,
        "rounds": bench_rounds,
        "interfacesExercised": [
            "http POST /api/tasks/{id}/claim",
            "http POST /api/tasks/{id}/renew",
            "mcp tools/call task_claim",
            "HostedClaimService claim/renew/release/claim_operation/recover_claim_operation/confirm_claim_operation over PostgreSQL journal",
        ],
        "fencing": {
            "expiredRenew": "typed Expired, lease and task file unchanged",
            "wrongHolderRenew": "typed WrongHolder",
            "staleGenerationRenewConfirm": "typed StaleGeneration",
            "duplicateRelease": "typed NotHeld, successor untouched",
            "foreignHolderConfirm": "typed InvalidInput operation identity",
        },
        "notRun": [
            "two serve-team processes racing concurrently (in-process composition over the PostgreSQL CAS store)",
            "remote CLI claim surface (none exists; CLI claim stays the local file provider)",
            "real TLS serve-team endpoint (loopback TLS material generated, routers driven in-process)",
            "SDK and WebMCP claim surfaces",
        ],
    });
    eprintln!("HDB366_BENCH_JSON {summary}");
    if let Ok(path) = std::env::var("HDB366_BENCH_SUMMARY") {
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&summary).expect("summary json"),
        )
        .expect("write bench summary");
    }
    drop(svc_d);
    drop(comp_d);
    drop(svc_b);
    drop(comp_b);
}
