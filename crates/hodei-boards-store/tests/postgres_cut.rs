//! Common-cut + PITR rehearsal suite (HDB-292 / KUBE-21).
//!
//! Requires `HDB292_TEST_DATABASE_URL` pointing at a disposable
//! PostgreSQL database where the URL user is a superuser, and
//! `HDB292_PHASE` selecting the stage:
//!
//! - `before`: reset, provision migrator/runtime roles, install
//!   the schema, seed operations/audit/claim receipt up to the
//!   cut revision, capture the common cut, and prove AC2 on the
//!   origin (a runtime bound to a discordant project revision
//!   opens — PostgreSQL responds and schema readiness is `Ready`
//!   — but its writes refuse with
//!   [`OpStoreError::RevisionDiscordant`] and no partial row; a
//!   schema-discordant binding refuses with `SchemaNotReady`).
//! - `after`: seed the post-cut operation/audit on the origin
//!   (run after the base backup and cut capture, before WAL
//!   segment flush; these are the writes PITR to the cut loses).
//! - `verify-restored`: run against the PITR-restored instance;
//!   cross-checks audit, claim receipt, writer lease and
//!   confirmed revision at the cut (post-cut rows absent), then
//!   proves the positive bound write and the discordant refusal
//!   on the restored journal.
//!
//! Commit/ref values default to repeated test strings and can be
//! overridden with `HDB292_CUT_COMMIT`, `HDB292_CUT_REF_VALUE`,
//! `HDB292_POST_COMMIT` and `HDB292_POST_REF_VALUE` (the evidence
//! runner passes real Git commit ids from its fixture project).
//! The whole suite is one sequential test: phases share state.

#![cfg(feature = "hosted-postgres")]

use hodei_boards_store::{
    ActorProvenance, AuditOutboxEvent, ConfirmOperation, OpStoreError, OperationState,
    OperationStore, OperationalReceiptInput, PgOperationStore, PrepareOperation, Readiness,
    SourceProfile, CURRENT_SCHEMA_VERSION,
};

const REF: &str = "refs/heads/main";
const SRC: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb292-cut";
const MIGRATOR_PW: &str = "hdb292-migrator-test-pw";
const RUNTIME_PW: &str = "hdb292-runtime-test-pw";
const TABLES: [&str; 10] = [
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
];

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn before_commit() -> String {
    "a".repeat(40)
}
fn before_ref() -> String {
    "b".repeat(40)
}
fn cut_commit() -> String {
    env_or("HDB292_CUT_COMMIT", &"c".repeat(40))
}
fn cut_ref() -> String {
    env_or("HDB292_CUT_REF_VALUE", &"d".repeat(40))
}
fn post_commit() -> String {
    env_or("HDB292_POST_COMMIT", &"e".repeat(40))
}
fn post_ref() -> String {
    env_or("HDB292_POST_REF_VALUE", &"f".repeat(40))
}

fn admin_url() -> String {
    std::env::var("HDB292_TEST_DATABASE_URL")
        .expect("HDB292_TEST_DATABASE_URL must point at a disposable PostgreSQL database")
}

fn plain_url(url: &str) -> String {
    if url.contains("sslmode=") {
        url.to_string()
    } else if url.contains('?') {
        format!("{url}&sslmode=disable")
    } else {
        format!("{url}?sslmode=disable")
    }
}

fn role_url(admin: &str, user: &str, password: &str) -> String {
    let (scheme, rest) = admin.split_once("://").expect("admin URL has a scheme");
    let (_, host_and_path) = rest.split_once('@').expect("admin URL carries userinfo");
    let host_and_path = host_and_path.split('?').next().expect("admin URL path");
    format!("{scheme}://{user}:{password}@{host_and_path}?sslmode=disable")
}

fn role_urls(admin: &str) -> (String, String) {
    (
        role_url(admin, "hodei_migrator", MIGRATOR_PW),
        role_url(admin, "hodei_runtime", RUNTIME_PW),
    )
}

async fn pool(url: &str) -> sqlx::PgPool {
    sqlx::PgPool::connect(&plain_url(url))
        .await
        .expect("connect test pool")
}

async fn exec(pool: &sqlx::PgPool, sql: &str) {
    sqlx::query(sql).execute(pool).await.expect("exec test SQL");
}

async fn scalar_i64(pool: &sqlx::PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .expect("scalar")
}

async fn reset(admin: &sqlx::PgPool) {
    for table in TABLES {
        exec(admin, &format!("DROP TABLE IF EXISTS {table} CASCADE")).await;
    }
    for role in ["hodei_runtime", "hodei_migrator"] {
        let exists: i64 = scalar_i64(
            admin,
            &format!("SELECT COUNT(*) FROM pg_roles WHERE rolname = '{role}'"),
        )
        .await;
        if exists > 0 {
            exec(admin, &format!("DROP OWNED BY {role} CASCADE")).await;
            exec(admin, &format!("DROP ROLE {role}")).await;
        }
    }
}

async fn provision_roles(admin: &sqlx::PgPool) {
    exec(
        admin,
        &format!(
            "CREATE ROLE hodei_migrator LOGIN PASSWORD '{MIGRATOR_PW}' NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION"
        ),
    )
    .await;
    exec(
        admin,
        &format!(
            "CREATE ROLE hodei_runtime LOGIN PASSWORD '{RUNTIME_PW}' NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION"
        ),
    )
    .await;
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(admin)
        .await
        .expect("current database");
    exec(
        admin,
        &format!("GRANT CONNECT ON DATABASE \"{database}\" TO hodei_migrator, hodei_runtime"),
    )
    .await;
    exec(
        admin,
        "GRANT USAGE, CREATE ON SCHEMA public TO hodei_migrator",
    )
    .await;
    exec(admin, "GRANT USAGE ON SCHEMA public TO hodei_runtime").await;
    exec(admin, "REVOKE CREATE ON SCHEMA public FROM PUBLIC").await;
}

async fn grant_runtime_dml(admin: &sqlx::PgPool) {
    exec(
        admin,
        "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO hodei_runtime",
    )
    .await;
    exec(
        admin,
        "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO hodei_runtime",
    )
    .await;
    exec(
        admin,
        "ALTER DEFAULT PRIVILEGES FOR ROLE hodei_migrator IN SCHEMA public GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO hodei_runtime",
    )
    .await;
    exec(
        admin,
        "ALTER DEFAULT PRIVILEGES FOR ROLE hodei_migrator IN SCHEMA public GRANT USAGE, SELECT ON SEQUENCES TO hodei_runtime",
    )
    .await;
}

fn prepare(key: &str, payload: &[u8], expected_old: Option<String>) -> PrepareOperation {
    PrepareOperation {
        idempotency_key: key.to_string(),
        source_key: SRC.to_string(),
        ref_name: REF.to_string(),
        payload: payload.to_vec(),
        profile: SourceProfile::ExternalRemote,
        expected_old_ref_value: expected_old,
        writer_id: "writer-a".to_string(),
        generation: 1,
    }
}

fn audit(event_id: &str, op_key: &str, commit: &str, ref_value: &str) -> AuditOutboxEvent {
    AuditOutboxEvent {
        event_id: event_id.to_string(),
        operation_key: Some(op_key.to_string()),
        action: "hdb292.cut".to_string(),
        provenance: ActorProvenance::ExternalDeclared {
            declared_author: "hdb292-rehearsal".to_string(),
        },
        source_key: Some(SRC.to_string()),
        outcome: "confirmed".to_string(),
        confirmed_commit: Some(commit.to_string()),
        confirmed_ref_value: Some(ref_value.to_string()),
    }
}

async fn seed_confirmed(
    store: &PgOperationStore,
    key: &str,
    payload: &[u8],
    expected_old: Option<String>,
    commit: &str,
    ref_value: &str,
    event_id: &str,
) {
    store
        .prepare_and_enqueue_audit(
            prepare(key, payload, expected_old.clone()),
            Some(audit(event_id, key, commit, ref_value)),
        )
        .await
        .expect("prepare seed");
    let confirmed = store
        .confirm_and_enqueue_audit(
            ConfirmOperation {
                idempotency_key: key.to_string(),
                writer_id: "writer-a".to_string(),
                generation: 1,
                confirmed_commit: commit.to_string(),
                confirmed_ref_value: ref_value.to_string(),
                expected_old_ref_value: expected_old,
            },
            None,
        )
        .await
        .expect("confirm seed");
    assert_eq!(confirmed.state, OperationState::Confirmed);
}

async fn phase_before(admin_raw: &str) {
    let admin = pool(admin_raw).await;
    reset(&admin).await;
    provision_roles(&admin).await;
    let (migrator_url, runtime_url) = role_urls(admin_raw);
    PgOperationStore::connect_migrator(&migrator_url)
        .await
        .expect("migrator installs schema");
    grant_runtime_dml(&admin).await;

    let runtime = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect("runtime opens");
    let lease = runtime
        .acquire_writer(SRC, REF, "writer-a", None, 0)
        .await
        .expect("acquire writer-a");
    assert_eq!(lease.generation, 1);

    seed_confirmed(
        &runtime,
        "op-before-cut",
        b"payload-before",
        None,
        &before_commit(),
        &before_ref(),
        "audit-before-cut",
    )
    .await;
    seed_confirmed(
        &runtime,
        "op-cut",
        b"payload-cut",
        Some(before_ref()),
        &cut_commit(),
        &cut_ref(),
        "audit-cut",
    )
    .await;
    runtime
        .record_operational_receipt(OperationalReceiptInput {
            idempotency_key: "claim-cut".to_string(),
            source_key: SRC.to_string(),
            ref_name: REF.to_string(),
            kind: "writer-claim".to_string(),
            payload: b"claim-cut-payload".to_vec(),
            detail: "writer-a generation 1 at cut".to_string(),
        })
        .await
        .expect("claim receipt at cut");

    let captured = runtime
        .capture_common_cut(SRC, REF)
        .await
        .expect("capture common cut");
    assert_eq!(
        captured.project_commit.as_deref(),
        Some(cut_commit().as_str())
    );
    assert_eq!(
        captured.project_ref_value.as_deref(),
        Some(cut_ref().as_str())
    );
    assert_eq!(captured.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(
        captured.schema_checksums.len(),
        CURRENT_SCHEMA_VERSION as usize
    );
    let lsn = captured.wal_lsn.clone().expect("capture names a WAL point");
    assert!(lsn.contains('/'), "WAL LSN shape: {lsn}");
    println!(
        "hdb292 cut commit={} ref={} lsn={} schema={} checksums={}",
        cut_commit(),
        cut_ref(),
        lsn,
        captured.schema_version,
        captured.schema_checksums.len()
    );

    // AC2 negative (origin, at the cut): project revision bound
    // to the post-cut revision while the journal still confirms
    // the cut revision. PostgreSQL responds and schema readiness
    // is Ready, yet the write refuses typed, with no partial row.
    let mut discordant = captured.clone();
    discordant.project_commit = Some(post_commit());
    discordant.project_ref_value = Some(post_ref());
    let refused_store =
        PgOperationStore::connect_runtime_with_expected_cut(&runtime_url, discordant)
            .await
            .expect("runtime opens: schema is healthy");
    assert_eq!(refused_store.check_ready().await, Readiness::Ready);
    let probe = refused_store.verify_expected_cut().await;
    assert!(
        matches!(probe, Err(OpStoreError::RevisionDiscordant { .. })),
        "probe must be RevisionDiscordant: {probe:?}"
    );
    let write = refused_store
        .prepare_and_enqueue_audit(
            prepare("op-discordant-pre", b"payload-discordant", Some(cut_ref())),
            Some(audit(
                "audit-discordant-pre",
                "op-discordant-pre",
                &post_commit(),
                &post_ref(),
            )),
        )
        .await;
    assert!(
        matches!(write, Err(OpStoreError::RevisionDiscordant { .. })),
        "write must refuse RevisionDiscordant: {write:?}"
    );
    assert_eq!(
        scalar_i64(
            &admin,
            "SELECT COUNT(*) FROM operations WHERE idempotency_key = 'op-discordant-pre'"
        )
        .await,
        0,
        "discordant refusal leaves no partial row"
    );
    println!("hdb292 ac2-pre revision-discordant write refused, no partial row");

    // Schema-discordant binding: bound schema version behind the
    // journal also refuses before any row is written.
    let mut schema_discordant = captured.clone();
    schema_discordant.schema_version = 1;
    schema_discordant.schema_checksums.truncate(1);
    let schema_refused =
        PgOperationStore::connect_runtime_with_expected_cut(&runtime_url, schema_discordant)
            .await
            .expect("runtime opens: schema is healthy");
    let schema_write = schema_refused
        .prepare_and_enqueue_audit(
            prepare("op-schema-discordant", b"payload-schema", Some(cut_ref())),
            None,
        )
        .await;
    assert!(
        matches!(
            schema_write,
            Err(OpStoreError::SchemaNotReady {
                found_version: CURRENT_SCHEMA_VERSION,
                expected_version: 1
            })
        ),
        "schema-discordant write must refuse SchemaNotReady: {schema_write:?}"
    );
    assert_eq!(
        scalar_i64(
            &admin,
            "SELECT COUNT(*) FROM operations WHERE idempotency_key = 'op-schema-discordant'"
        )
        .await,
        0
    );
    println!("hdb292 ac2-pre schema-discordant write refused, no partial row");

    // Positive bound write at the cut revision: head stays at the
    // cut commit, so this row belongs to the cut point itself.
    let bound = PgOperationStore::connect_runtime_with_expected_cut(&runtime_url, captured)
        .await
        .expect("bound runtime opens");
    bound
        .verify_expected_cut()
        .await
        .expect("bound cut verifies");
    seed_confirmed(
        &bound,
        "op-bound-ok",
        b"payload-bound",
        Some(cut_ref()),
        &cut_commit(),
        &cut_ref(),
        "audit-bound-ok",
    )
    .await;
    println!("hdb292 before done");
}

async fn phase_after(admin_raw: &str) {
    let (_, runtime_url) = role_urls(admin_raw);
    let runtime = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect("runtime opens after cut");
    seed_confirmed(
        &runtime,
        "op-after-cut",
        b"payload-after",
        Some(cut_ref()),
        &post_commit(),
        &post_ref(),
        "audit-after-cut",
    )
    .await;
    println!("hdb292 after done head={}", post_commit());
}

async fn phase_verify_restored(admin_raw: &str) {
    let (_, runtime_url) = role_urls(admin_raw);
    let runtime = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect("runtime opens on restored journal");
    assert_eq!(runtime.check_ready().await, Readiness::Ready);

    let captured = runtime
        .capture_common_cut(SRC, REF)
        .await
        .expect("capture on restored journal");
    assert_eq!(
        captured.project_commit.as_deref(),
        Some(cut_commit().as_str())
    );
    assert_eq!(
        captured.project_ref_value.as_deref(),
        Some(cut_ref().as_str())
    );
    assert_eq!(captured.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(
        captured.schema_checksums.len(),
        CURRENT_SCHEMA_VERSION as usize
    );

    // Cross-check at the cut: before/cut/bound rows present and
    // confirmed, post-cut operation and audit absent (measured
    // loss), claim receipt and writer lease as at the cut.
    for key in ["op-before-cut", "op-cut", "op-bound-ok"] {
        let record = runtime
            .get(key)
            .await
            .expect("read restored operation")
            .unwrap_or_else(|| panic!("{key} must survive PITR to the cut"));
        assert_eq!(record.state, OperationState::Confirmed, "{key}");
    }
    assert!(runtime.get("op-after-cut").await.expect("read").is_none());
    for event in ["audit-before-cut", "audit-cut", "audit-bound-ok"] {
        assert!(
            runtime
                .audit_event(event)
                .await
                .expect("read audit")
                .is_some(),
            "{event}"
        );
    }
    assert!(runtime
        .audit_event("audit-after-cut")
        .await
        .expect("read audit")
        .is_none());
    let claim = runtime
        .operational_receipt("claim-cut")
        .await
        .expect("read claim receipt")
        .expect("claim receipt must survive PITR to the cut");
    assert_eq!(claim.kind, "writer-claim");
    assert_eq!(claim.detail, "writer-a generation 1 at cut");
    let lease = runtime
        .current_writer(SRC, REF)
        .await
        .expect("read lease")
        .expect("writer lease must survive PITR to the cut");
    assert_eq!(lease.writer_id, "writer-a");
    assert_eq!(lease.generation, 1);
    println!("hdb292 verify-restored cross-check ok");

    // Positive bound write on the restored journal.
    let bound = PgOperationStore::connect_runtime_with_expected_cut(&runtime_url, captured.clone())
        .await
        .expect("bound runtime opens on restored journal");
    seed_confirmed(
        &bound,
        "op-restored-write",
        b"payload-restored",
        Some(cut_ref()),
        &cut_commit(),
        &cut_ref(),
        "audit-restored-write",
    )
    .await;

    // AC2 on the restored journal: binding the post-cut project
    // revision against the cut-restored journal refuses writes.
    let mut discordant = captured.clone();
    discordant.project_commit = Some(post_commit());
    discordant.project_ref_value = Some(post_ref());
    let refused = PgOperationStore::connect_runtime_with_expected_cut(&runtime_url, discordant)
        .await
        .expect("runtime opens on restored journal");
    let write = refused
        .prepare_and_enqueue_audit(
            prepare(
                "op-discordant-restored",
                b"payload-discordant",
                Some(cut_ref()),
            ),
            None,
        )
        .await;
    assert!(
        matches!(write, Err(OpStoreError::RevisionDiscordant { .. })),
        "restored discordant write must refuse: {write:?}"
    );
    assert!(runtime
        .get("op-discordant-restored")
        .await
        .expect("read")
        .is_none());
    println!("hdb292 verify-restored done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_common_cut_phases() {
    let admin_raw = admin_url();
    match env_or("HDB292_PHASE", "before").as_str() {
        "before" => phase_before(&admin_raw).await,
        "after" => phase_after(&admin_raw).await,
        "verify-restored" => phase_verify_restored(&admin_raw).await,
        other => panic!("unknown HDB292_PHASE: {other}"),
    }
}
