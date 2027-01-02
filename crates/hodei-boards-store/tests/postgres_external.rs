//! External PostgreSQL operation suite (HDB-286 / KUBE-20).
//!
//! Requires `HDB286_TEST_DATABASE_URL` pointing at a disposable
//! PostgreSQL database where the URL user is a superuser (the
//! evidence runner provisions an ephemeral `initdb` instance and
//! sets this variable). Without it the test fails loudly instead of
//! passing vacuously. The test creates and drops its own
//! `hodei_migrator`/`hodei_runtime` roles and journal tables, so it
//! must run against a database nothing else uses.
//!
//! Phases, in order (one sequential test because phases share the
//! database): clean install + role separation + runtime write;
//! incomplete migration blocks the runtime; v1 -> current upgrade keeps
//! data and reconciles a prepared operation; pre-versioning legacy
//! adoption; exclusive migrator under the advisory lock; write gate
//! after a mid-flight downgrade and connection loss; concurrent
//! duplicate prepares collapse to one row; TLS constructors refuse
//! downgrade and fail honestly without a reachable server.

#![cfg(feature = "hosted-postgres")]

use std::sync::Arc;
use std::time::Duration;

use hodei_boards_store::postgres::migrate::{self, MIGRATIONS};
use hodei_boards_store::{
    payload_hash, ConfirmOperation, ObservedOutcome, OpStoreError, OperationState, OperationStore,
    PgOperationStore, PrepareOperation, Readiness, SourceProfile, CURRENT_SCHEMA_VERSION,
    MIGRATION_ADVISORY_LOCK_KEY,
};

const REF: &str = "refs/heads/main";
const SRC: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb286-external";
// Test-only role passwords for the disposable instance. Deployed
// instances receive real secrets from the operator (roles.sql).
const MIGRATOR_PW: &str = "hdb286-migrator-test-pw";
const RUNTIME_PW: &str = "hdb286-runtime-test-pw";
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
/// Legacy unversioned schema exactly as the pre-HDB-286 profile
/// applied it (statement-split on `;` like the old `init_schema`).
const LEGACY_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS operations (
    seq BIGSERIAL PRIMARY KEY,
    idempotency_key TEXT NOT NULL UNIQUE,
    source_key TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    payload BYTEA,
    profile TEXT NOT NULL,
    state TEXT NOT NULL,
    writer_id TEXT NOT NULL,
    generation BIGINT NOT NULL,
    expected_old_ref_value TEXT,
    confirmed_commit TEXT,
    confirmed_ref_value TEXT,
    failure_reason TEXT,
    publication_state TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS writer_leases (
    source_key TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    writer_id TEXT NOT NULL,
    generation BIGINT NOT NULL,
    lease_expires_at_unix BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (source_key, ref_name)
);
ALTER TABLE writer_leases ADD COLUMN IF NOT EXISTS lease_expires_at_unix BIGINT NOT NULL DEFAULT 0;
ALTER TABLE operations ADD COLUMN IF NOT EXISTS payload BYTEA;
CREATE TABLE IF NOT EXISTS confirmed_heads (
    source_key TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    ref_value TEXT NOT NULL,
    confirmed_commit TEXT NOT NULL,
    PRIMARY KEY (source_key, ref_name)
);
CREATE TABLE IF NOT EXISTS operational_receipts (
    idempotency_key TEXT NOT NULL PRIMARY KEY,
    source_key TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS projection_heads (
    source_key TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    confirmed_commit TEXT NOT NULL,
    confirmed_ref_value TEXT NOT NULL,
    PRIMARY KEY (source_key, ref_name)
);
CREATE TABLE IF NOT EXISTS projection_entries (
    source_key TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    ord BIGINT NOT NULL,
    item_id TEXT NOT NULL,
    content TEXT NOT NULL,
    PRIMARY KEY (source_key, ref_name, ord)
);
CREATE TABLE IF NOT EXISTS audit_outbox (
    seq BIGSERIAL PRIMARY KEY,
    event_id TEXT NOT NULL UNIQUE,
    operation_key TEXT,
    action TEXT NOT NULL,
    actor_kind TEXT NOT NULL,
    actor_identity TEXT NOT NULL,
    actor_account TEXT,
    source_key TEXT,
    outcome TEXT NOT NULL,
    confirmed_commit TEXT,
    confirmed_ref_value TEXT,
    delivered BOOLEAN NOT NULL DEFAULT FALSE,
    delivery_ref TEXT
);
";

fn admin_url() -> String {
    std::env::var("HDB286_TEST_DATABASE_URL")
        .expect("HDB286_TEST_DATABASE_URL must point at a disposable PostgreSQL database")
}

/// Appends `sslmode=disable` when the URL carries no scheme mode:
/// the ephemeral instance is plaintext loopback, and making the
/// mode explicit keeps the rustls `prefer` default from probing TLS.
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
        .expect("scalar query")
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

/// Grants the runtime role DML on existing journal tables and
/// default privileges for tables the migrator creates later
/// (mirrors deploy/postgres/roles.sql).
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

fn urls(admin: &str) -> (String, String) {
    (
        role_url(admin, "hodei_migrator", MIGRATOR_PW),
        role_url(admin, "hodei_runtime", RUNTIME_PW),
    )
}

fn prepare(key: &str, payload: &[u8]) -> PrepareOperation {
    PrepareOperation {
        idempotency_key: key.to_string(),
        source_key: SRC.to_string(),
        ref_name: REF.to_string(),
        payload: payload.to_vec(),
        profile: SourceProfile::ExternalRemote,
        expected_old_ref_value: None,
        writer_id: "writer-a".to_string(),
        generation: 1,
    }
}

async fn insert_legacy_rows(admin: &sqlx::PgPool, key: &str, payload: &[u8]) {
    sqlx::query(
        "INSERT INTO writer_leases (source_key, ref_name, writer_id, generation, lease_expires_at_unix) VALUES ($1, $2, 'writer-a', 1, 0)",
    )
    .bind(SRC)
    .bind(REF)
    .execute(admin)
    .await
    .expect("insert legacy lease");
    sqlx::query(
        "INSERT INTO operations (idempotency_key, source_key, ref_name, payload_hash, payload, profile, state, writer_id, generation, expected_old_ref_value, publication_state) VALUES ($1, $2, $3, $4, $5, 'external-remote', 'prepared', 'writer-a', 1, NULL, 'not-applicable')",
    )
    .bind(key)
    .bind(SRC)
    .bind(REF)
    .bind(payload_hash(payload))
    .bind(payload)
    .execute(admin)
    .await
    .expect("insert legacy operation");
}

async fn recorded_rows(admin: &sqlx::PgPool) -> Vec<(i32, String)> {
    sqlx::query_as::<_, (i32, String)>(
        "SELECT version, checksum FROM schema_migrations ORDER BY version",
    )
    .fetch_all(admin)
    .await
    .expect("read schema_migrations")
}

/// Phase A: clean install, role separation, runtime write path.
async fn phase_clean_install(admin: &sqlx::PgPool, admin_raw: &str) {
    reset(admin).await;
    provision_roles(admin).await;
    let (migrator_url, runtime_url) = urls(admin_raw);

    let migrator_pool = pool(&migrator_url).await;

    // Clean install: pending migrations apply from nothing.
    let migrator = PgOperationStore::connect_migrator(&migrator_url)
        .await
        .expect("migrator clean install");
    assert_eq!(migrator.schema_version(), CURRENT_SCHEMA_VERSION);
    assert!(!migrator.is_runtime());
    let rows = recorded_rows(admin).await;
    assert_eq!(
        rows.len(),
        MIGRATIONS.len(),
        "every planned version recorded: {rows:?}"
    );
    for (version, checksum) in &rows {
        let planned = MIGRATIONS
            .iter()
            .find(|migration| migration.version == *version)
            .expect("recorded version is planned");
        assert_eq!(&planned.checksum(), checksum);
    }
    // The migrator role itself refuses runtime mode: it holds the
    // CREATE privilege a runtime role must never have, so the
    // runtime open fails closed even at the current schema.
    let refused = PgOperationStore::from_pool_runtime(migrator_pool.clone())
        .await
        .expect_err("migrator role must not open as runtime");
    assert!(
        refused.to_string().contains("create objects"),
        "unexpected refusal: {refused}"
    );
    // Re-running the migrator is an idempotent no-op.
    assert_eq!(
        migrate::migrate(&migrator_pool).await.expect("remigrate"),
        CURRENT_SCHEMA_VERSION
    );
    assert_eq!(recorded_rows(admin).await.len(), MIGRATIONS.len());

    grant_runtime_dml(admin).await;

    // Runtime role: DDL refused by the server, DML allowed.
    let runtime_conn_pool = pool(&runtime_url).await;
    // SQLSTATE 42501 (insufficient_privilege), independent of the
    // server locale's message language.
    let ddl_error = sqlx::query("CREATE TABLE hdb286_probe (id INTEGER)")
        .execute(&runtime_conn_pool)
        .await
        .expect_err("runtime CREATE must be denied");
    assert!(
        matches!(&ddl_error, sqlx::Error::Database(db) if db.code().as_deref() == Some("42501")),
        "unexpected DDL error: {ddl_error}"
    );
    let alter_error = sqlx::query("ALTER TABLE operations ADD COLUMN probe TEXT")
        .execute(&runtime_conn_pool)
        .await
        .expect_err("runtime ALTER must be denied");
    assert!(
        matches!(&alter_error, sqlx::Error::Database(db) if db.code().as_deref() == Some("42501")),
        "unexpected ALTER error: {alter_error}"
    );
    sqlx::query("CREATE TABLE hdb286_probe (id INTEGER)")
        .execute(&migrator_pool)
        .await
        .expect("migrator CREATE allowed");
    exec(&migrator_pool, "DROP TABLE hdb286_probe").await;

    // Runtime store opens without DDL and serves the write path.
    let runtime = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect("runtime opens at current schema");
    assert!(runtime.is_runtime());
    assert_eq!(runtime.check_ready().await, Readiness::Ready);
    let lease = runtime
        .acquire_writer(SRC, REF, "writer-a", None, 0)
        .await
        .expect("runtime acquires writer");
    assert_eq!(lease.generation, 1);
    let prepared = runtime
        .prepare_and_enqueue_audit(prepare("op-a1", b"payload-a1"), None)
        .await
        .expect("runtime prepares");
    assert_eq!(prepared.state, OperationState::Prepared);
    let confirmed = runtime
        .confirm_and_enqueue_audit(
            ConfirmOperation {
                idempotency_key: "op-a1".to_string(),
                writer_id: "writer-a".to_string(),
                generation: 1,
                confirmed_commit: "c".repeat(40),
                confirmed_ref_value: "d".repeat(40),
                expected_old_ref_value: None,
            },
            None,
        )
        .await
        .expect("runtime confirms");
    assert_eq!(confirmed.state, OperationState::Confirmed);
}

/// Phase B: an incomplete migration (schema behind) blocks the
/// runtime without the runtime attempting any DDL.
async fn phase_incomplete_blocks_runtime(admin: &sqlx::PgPool, admin_raw: &str) {
    reset(admin).await;
    provision_roles(admin).await;
    let (migrator_url, runtime_url) = urls(admin_raw);
    let migrator_pool = pool(&migrator_url).await;
    assert_eq!(
        migrate::migrate_to(&migrator_pool, 1)
            .await
            .expect("migrate to v1 only"),
        1
    );
    grant_runtime_dml(admin).await;

    let error = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect_err("runtime must refuse a behind schema");
    assert!(
        matches!(
            error,
            OpStoreError::SchemaNotReady {
                found_version: 1,
                expected_version: CURRENT_SCHEMA_VERSION
            }
        ),
        "unexpected error: {error:?}"
    );
    // Nothing was applied on the runtime's behalf.
    assert_eq!(
        migrate::recorded_version(&migrator_pool)
            .await
            .expect("recorded version"),
        1
    );
    assert_eq!(
        scalar_i64(
            admin,
            "SELECT COUNT(*) FROM pg_indexes WHERE indexname = 'idx_operations_source_ref_state'"
        )
        .await,
        0,
        "v2 index must not appear from a runtime open"
    );
    assert_eq!(
        migrate::readiness(&migrator_pool).await,
        Readiness::SchemaBehind {
            found_version: 1,
            expected_version: CURRENT_SCHEMA_VERSION
        }
    );

    // A completely empty database reports version 0 the same way.
    for table in TABLES {
        exec(admin, &format!("DROP TABLE IF EXISTS {table} CASCADE")).await;
    }
    let error = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect_err("runtime must refuse an empty database");
    assert!(matches!(
        error,
        OpStoreError::SchemaNotReady {
            found_version: 0,
            expected_version: CURRENT_SCHEMA_VERSION
        }
    ));
}

/// Phase C: v1 -> current upgrade preserves rows and reconciles.
async fn phase_upgrade_preserves_and_reconciles(admin: &sqlx::PgPool, admin_raw: &str) {
    reset(admin).await;
    provision_roles(admin).await;
    let (migrator_url, runtime_url) = urls(admin_raw);
    let migrator_pool = pool(&migrator_url).await;
    migrate::migrate_to(&migrator_pool, 1)
        .await
        .expect("migrate to v1");
    grant_runtime_dml(admin).await;
    insert_legacy_rows(admin, "legacy-op", b"legacy-payload").await;

    assert_eq!(
        migrate::migrate(&migrator_pool)
            .await
            .expect("upgrade to current"),
        CURRENT_SCHEMA_VERSION
    );
    assert_eq!(recorded_rows(admin).await.len(), MIGRATIONS.len());
    assert_eq!(
        scalar_i64(
            admin,
            "SELECT COUNT(*) FROM operations WHERE idempotency_key = 'legacy-op'"
        )
        .await,
        1,
        "prepared row survives the upgrade"
    );
    assert_eq!(
        scalar_i64(
            admin,
            "SELECT COUNT(*) FROM pg_indexes WHERE indexname IN ('idx_operations_source_ref_state', 'idx_audit_outbox_pending')"
        )
        .await,
        2
    );

    // Reconciliation after upgrade: the prepared operation resolves
    // from the observed outcome exactly once.
    let runtime = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect("runtime opens after upgrade");
    let queued = runtime
        .queued("legacy-op")
        .await
        .expect("queued lookup")
        .expect("legacy operation still queued");
    assert_eq!(queued.payload, b"legacy-payload");
    let reconciled = runtime
        .reconcile(
            "legacy-op",
            ObservedOutcome::Present {
                confirmed_commit: "e".repeat(40),
                confirmed_ref_value: "f".repeat(40),
            },
        )
        .await
        .expect("reconcile after upgrade");
    assert_eq!(reconciled.state, OperationState::Confirmed);
    let replayed = runtime
        .reconcile(
            "legacy-op",
            ObservedOutcome::Present {
                confirmed_commit: "e".repeat(40),
                confirmed_ref_value: "f".repeat(40),
            },
        )
        .await
        .expect("idempotent reconcile replay");
    assert_eq!(replayed.state, OperationState::Confirmed);
    assert_eq!(
        runtime.confirmed_head(SRC, REF).await.expect("head"),
        Some("f".repeat(40))
    );
}

/// Phase D: a pre-versioning database (legacy tables, no
/// `schema_migrations`) adopts v1 and upgrades with rows intact.
async fn phase_legacy_adoption(admin: &sqlx::PgPool, admin_raw: &str) {
    reset(admin).await;
    provision_roles(admin).await;
    let (migrator_url, runtime_url) = urls(admin_raw);
    // Legacy tables are created as the migrator role, exactly as
    // the pre-versioning profile created them, so adoption runs
    // against migrator-owned objects.
    let migrator_pool = pool(&migrator_url).await;
    for statement in LEGACY_SCHEMA.split(';') {
        let statement = statement.trim();
        if !statement.is_empty() {
            sqlx::query(statement)
                .execute(&migrator_pool)
                .await
                .expect("legacy DDL statement");
        }
    }
    insert_legacy_rows(admin, "adopted-op", b"adopted-payload").await;
    assert_eq!(
        migrate::migrate(&migrator_pool)
            .await
            .expect("adopt legacy"),
        CURRENT_SCHEMA_VERSION
    );
    let rows = recorded_rows(admin).await;
    assert_eq!(
        rows.len(),
        MIGRATIONS.len(),
        "adoption records every planned version: {rows:?}"
    );
    assert_eq!(
        scalar_i64(
            admin,
            "SELECT COUNT(*) FROM operations WHERE idempotency_key = 'adopted-op'"
        )
        .await,
        1
    );
    grant_runtime_dml(admin).await;
    let runtime = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect("runtime opens after adoption");
    let queued = runtime
        .queued("adopted-op")
        .await
        .expect("queued lookup")
        .expect("adopted operation present");
    assert_eq!(queued.payload, b"adopted-payload");
}

/// Fresh current-schema setup used by phases E-H.
async fn setup_current(
    admin: &sqlx::PgPool,
    admin_raw: &str,
) -> (String, String, PgOperationStore) {
    reset(admin).await;
    provision_roles(admin).await;
    let (migrator_url, runtime_url) = urls(admin_raw);
    PgOperationStore::connect_migrator(&migrator_url)
        .await
        .expect("setup migrator");
    grant_runtime_dml(admin).await;
    let runtime = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect("setup runtime");
    (migrator_url, runtime_url, runtime)
}

/// Phase E: only one migrator runs DDL at a time; readiness reports
/// `Migrating` while the advisory lock is held.
async fn phase_exclusive_migrator(admin: &sqlx::PgPool, admin_raw: &str) {
    let (migrator_url, _runtime_url, runtime) = setup_current(admin, admin_raw).await;
    let migrator_pool = pool(&migrator_url).await;

    let mut lock_conn = migrator_pool.acquire().await.expect("lock connection");
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *lock_conn)
        .await
        .expect("hold advisory lock");

    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
    let racing_pool = migrator_pool.clone();
    tokio::spawn(async move {
        let result = migrate::migrate(&racing_pool).await;
        let _ = done_tx.send(result);
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        matches!(
            done_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ),
        "second migrator must wait for the advisory lock"
    );
    assert_eq!(runtime.check_ready().await, Readiness::Migrating);

    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *lock_conn)
        .await
        .expect("release advisory lock");
    let result = done_rx.await.expect("migrator task reports");
    assert_eq!(
        result.expect("queued migrator completes"),
        CURRENT_SCHEMA_VERSION
    );

    // Two migrators racing without an external holder both succeed
    // and the version history stays single-rowed.
    let pool_a = migrator_pool.clone();
    let pool_b = migrator_pool.clone();
    let (version_a, version_b) =
        tokio::join!(migrate::migrate(&pool_a), migrate::migrate(&pool_b),);
    assert_eq!(version_a.expect("racer A"), CURRENT_SCHEMA_VERSION);
    assert_eq!(version_b.expect("racer B"), CURRENT_SCHEMA_VERSION);
    assert_eq!(recorded_rows(admin).await.len(), MIGRATIONS.len());
}

/// Phase F: a schema downgraded after open blocks runtime writes,
/// and a lost connection fails writes without partial effects.
async fn phase_write_gate_and_connection_loss(admin: &sqlx::PgPool, admin_raw: &str) {
    let (_migrator_url, runtime_url, runtime) = setup_current(admin, admin_raw).await;
    runtime
        .acquire_writer(SRC, REF, "writer-a", None, 0)
        .await
        .expect("acquire writer");

    // Simulate a half-finished deployment state after healthy open:
    // the latest migration row disappears, so the next write must refuse.
    exec(
        admin,
        &format!("DELETE FROM schema_migrations WHERE version = {CURRENT_SCHEMA_VERSION}"),
    )
    .await;
    let gated = runtime
        .prepare_and_enqueue_audit(prepare("op-gated", b"payload"), None)
        .await
        .expect_err("write must refuse a behind schema");
    assert!(matches!(
        gated,
        OpStoreError::SchemaNotReady {
            found_version,
            expected_version: CURRENT_SCHEMA_VERSION,
        } if found_version == CURRENT_SCHEMA_VERSION - 1
    ));
    assert_eq!(
        scalar_i64(
            admin,
            "SELECT COUNT(*) FROM operations WHERE idempotency_key = 'op-gated'"
        )
        .await,
        0,
        "gated write leaves no row"
    );
    // Restore the recorded history with the planned checksum.
    sqlx::query("INSERT INTO schema_migrations (version, name, checksum) VALUES ($1, $2, $3)")
        .bind(MIGRATIONS[MIGRATIONS.len() - 1].version)
        .bind(MIGRATIONS[MIGRATIONS.len() - 1].name)
        .bind(MIGRATIONS[MIGRATIONS.len() - 1].checksum())
        .execute(admin)
        .await
        .expect("restore latest migration row");

    // Connection loss: a closed pool fails the write immediately,
    // with no silent success and no partial row.
    let before = scalar_i64(admin, "SELECT COUNT(*) FROM operations").await;
    runtime.pool().close().await;
    let lost = runtime
        .prepare_and_enqueue_audit(prepare("op-lost", b"payload"), None)
        .await
        .expect_err("write must fail on a closed pool");
    assert!(
        matches!(lost, OpStoreError::Backend(_)),
        "unexpected loss error: {lost:?}"
    );
    assert_eq!(
        scalar_i64(admin, "SELECT COUNT(*) FROM operations").await,
        before,
        "failed write leaves no partial row"
    );

    // A fresh runtime over a new pool writes normally again.
    let reopened = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect("runtime reopens");
    let after = reopened
        .prepare_and_enqueue_audit(prepare("op-after-reopen", b"payload"), None)
        .await
        .expect("write after reopen");
    assert_eq!(after.state, OperationState::Prepared);
}

/// Phase G: concurrent identical prepares through two runtime
/// stores collapse to exactly one journal row (AC2).
async fn phase_concurrent_no_duplicates(admin: &sqlx::PgPool, admin_raw: &str) {
    let (_migrator_url, runtime_url, runtime_a) = setup_current(admin, admin_raw).await;
    let runtime_b = PgOperationStore::connect_runtime(&runtime_url)
        .await
        .expect("second runtime store");
    runtime_a
        .acquire_writer(SRC, REF, "writer-a", None, 0)
        .await
        .expect("acquire writer");
    let store_a = Arc::new(runtime_a);
    let store_b = Arc::new(runtime_b);

    let mut handles = Vec::new();
    for index in 0..16 {
        let store = if index % 2 == 0 {
            Arc::clone(&store_a)
        } else {
            Arc::clone(&store_b)
        };
        handles.push(tokio::spawn(async move {
            store
                .prepare_and_enqueue_audit(prepare("conc-op", b"conc-payload"), None)
                .await
        }));
    }
    let mut identities = Vec::new();
    for handle in handles {
        let record = handle
            .await
            .expect("prepare task")
            .expect("concurrent prepare");
        identities.push((record.idempotency_key, record.payload_hash, record.state));
    }
    assert!(identities.iter().all(|identity| identity == &identities[0]));
    assert_eq!(
        scalar_i64(
            admin,
            "SELECT COUNT(*) FROM operations WHERE idempotency_key = 'conc-op'"
        )
        .await,
        1,
        "concurrent failure/race must not duplicate the operation row"
    );

    // Identical confirm replayed is also a single observable result.
    let confirmation = ConfirmOperation {
        idempotency_key: "conc-op".to_string(),
        writer_id: "writer-a".to_string(),
        generation: 1,
        confirmed_commit: "1".repeat(40),
        confirmed_ref_value: "2".repeat(40),
        expected_old_ref_value: None,
    };
    let first = store_a
        .confirm_and_enqueue_audit(confirmation.clone(), None)
        .await
        .expect("first confirm");
    let second = store_b
        .confirm_and_enqueue_audit(confirmation, None)
        .await
        .expect("replayed confirm");
    assert_eq!(first, second);
    assert_eq!(first.state, OperationState::Confirmed);
}

/// Phase H: TLS constructors refuse downgrades before connecting
/// and fail honestly when verified TLS cannot be established.
async fn phase_tls_policy_live(admin_raw: &str) {
    let (_migrator_url, runtime_url) = urls(admin_raw);
    let downgraded = runtime_url.replacen("sslmode=disable", "sslmode=disable", 1);
    let error = PgOperationStore::connect_runtime_tls(&downgraded)
        .await
        .expect_err("plaintext runtime TLS open must refuse");
    assert!(
        error.to_string().contains("sslmode=verify-full"),
        "unexpected refusal: {error}"
    );

    // verify-full against the plaintext ephemeral instance (and a
    // nonexistent CA file) cannot connect: honest Backend failure,
    // never a silent plaintext fallback.
    let verify_url = format!(
        "{}?sslmode=verify-full&sslrootcert=/nonexistent/hdb286-ca.pem",
        runtime_url.split('?').next().expect("runtime URL")
    );
    let error = PgOperationStore::connect_runtime_tls(&verify_url)
        .await
        .expect_err("unreachable verified TLS must fail");
    assert!(
        matches!(error, OpStoreError::Backend(_)),
        "unexpected TLS error: {error:?}"
    );
}

/// Live verified-TLS round trip (HDB-286). Requires
/// `HDB286_TEST_MIGRATOR_TLS_URL` and `HDB286_TEST_RUNTIME_TLS_URL`
/// with `sslmode=verify-full` against a PostgreSQL instance serving
/// a certificate the client can verify (the evidence runner
/// provisions one with a local test CA). Fails loudly without them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_external_tls_live() {
    let migrator_tls = std::env::var("HDB286_TEST_MIGRATOR_TLS_URL")
        .expect("HDB286_TEST_MIGRATOR_TLS_URL must carry a verify-full migrator URL");
    let runtime_tls = std::env::var("HDB286_TEST_RUNTIME_TLS_URL")
        .expect("HDB286_TEST_RUNTIME_TLS_URL must carry a verify-full runtime URL");
    let admin_raw = admin_url();
    let admin = pool(&admin_raw).await;
    reset(&admin).await;
    provision_roles(&admin).await;

    let migrator = PgOperationStore::connect_migrator_tls(&migrator_tls)
        .await
        .expect("migrator connects over verified TLS");
    assert_eq!(migrator.schema_version(), CURRENT_SCHEMA_VERSION);
    drop(migrator);
    grant_runtime_dml(&admin).await;

    let runtime = PgOperationStore::connect_runtime_tls(&runtime_tls)
        .await
        .expect("runtime connects over verified TLS");
    assert_eq!(runtime.check_ready().await, Readiness::Ready);
    runtime
        .acquire_writer(SRC, REF, "writer-a", None, 0)
        .await
        .expect("tls runtime acquires writer");
    let prepared = runtime
        .prepare_and_enqueue_audit(prepare("op-tls", b"tls-payload"), None)
        .await
        .expect("tls runtime prepares");
    assert_eq!(prepared.state, OperationState::Prepared);
    eprintln!("hdb286 phase I tls-live ok");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_external_operations() {
    let admin_raw = admin_url();
    let admin = pool(&admin_raw).await;
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&admin)
        .await
        .expect("server version");
    assert!(!version.is_empty(), "real PostgreSQL expected");
    eprintln!("hdb286 server_version={version}");

    phase_clean_install(&admin, &admin_raw).await;
    eprintln!("hdb286 phase A clean-install+roles ok");
    phase_incomplete_blocks_runtime(&admin, &admin_raw).await;
    eprintln!("hdb286 phase B incomplete-blocks ok");
    phase_upgrade_preserves_and_reconciles(&admin, &admin_raw).await;
    eprintln!("hdb286 phase C upgrade+reconcile ok");
    phase_legacy_adoption(&admin, &admin_raw).await;
    eprintln!("hdb286 phase D legacy-adoption ok");
    phase_exclusive_migrator(&admin, &admin_raw).await;
    eprintln!("hdb286 phase E exclusive-migrator ok");
    phase_write_gate_and_connection_loss(&admin, &admin_raw).await;
    eprintln!("hdb286 phase F write-gate+loss ok");
    phase_concurrent_no_duplicates(&admin, &admin_raw).await;
    eprintln!("hdb286 phase G concurrent-idempotent ok");
    phase_tls_policy_live(&admin_raw).await;
    eprintln!("hdb286 phase H tls-policy ok");
}
