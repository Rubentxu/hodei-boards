//! Versioned schema migrations for the hosted PostgreSQL profile
//! (HDB-286 / KUBE-20).
//!
//! Only the migrator role runs this module. Migrations apply under a
//! session-level advisory lock, so exactly one process performs DDL
//! at a time; each migration commits its DDL together with its
//! `schema_migrations` row, so an interrupted migration leaves no
//! version row behind and the runtime keeps refusing writes
//! (fail-closed) until the migrator finishes. Applied checksums are
//! verified on every run: a database migrated by different code is
//! refused instead of being silently extended.
//!
//! Version 1 is the baseline table set the unversioned profile
//! created with `CREATE TABLE IF NOT EXISTS` statements (including
//! the two `ADD COLUMN IF NOT EXISTS` repairs), so a database created
//! before versioning adopts version 1 without touching its rows and
//! then upgrades normally. Version 2 only adds indexes over columns
//! that already exist; it never rewrites journal rows. Version 3
//! adds the hosted journal event tables read by
//! [`super::PgOperationStore::hosted_journal_page`]; it creates new
//! empty tables and never rewrites existing rows. Version 4 adds
//! the durable writer-lease release stamp
//! (`writer_leases.released_at_unix`, default 0 = never released)
//! so a holder release survives the releasing process; existing
//! rows read as not released and are never rewritten by the
//! migration itself.

use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, PgPool, Row};

use super::connection::backend;
pub use super::connection::{connect_operational, OperationalRole};
use crate::journal::OpStoreError;

/// Session advisory-lock key serializing migrators (`HDB286`).
pub const MIGRATION_ADVISORY_LOCK_KEY: i64 = 0x4844_4232_3836;

/// Highest schema version this build understands and requires.
pub const CURRENT_SCHEMA_VERSION: i32 = 5;

const SCHEMA_MIGRATIONS_DDL: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    checksum TEXT NOT NULL,
    applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
)";

/// Application role created by `deploy/postgres/roles.sql`. Default
/// privileges grant it DML on tables the migrator creates, including
/// `schema_migrations`; the migration step revokes that DML so only
/// the migrator writes schema history (runtime keeps SELECT).
const APPLICATION_ROLE: &str = "hodei_runtime";

/// One ordered, immutable schema migration.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// Schema version recorded in `schema_migrations`.
    pub version: i32,
    /// Short stable name recorded next to the version.
    pub name: &'static str,
    /// Statements applied in one transaction, in order.
    pub statements: &'static [&'static str],
}

impl Migration {
    /// Lowercase hex SHA-256 over the normalized statement list.
    /// Changing any statement after release changes this value and
    /// every database that already applied the migration refuses to
    /// migrate or serve writes until the divergence is explained.
    #[must_use]
    pub fn checksum(&self) -> String {
        let mut hasher = Sha256::new();
        for statement in self.statements {
            hasher.update(statement.trim().as_bytes());
            hasher.update(b";\n");
        }
        format!("{:x}", hasher.finalize())
    }
}

/// Ordered migration plan. Versions are contiguous from 1 and only
/// ever appended to; released statements are never edited.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "baseline-journal-tables",
        statements: &[
            "CREATE TABLE IF NOT EXISTS operations (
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
            )",
            "CREATE TABLE IF NOT EXISTS writer_leases (
                source_key TEXT NOT NULL,
                ref_name TEXT NOT NULL,
                writer_id TEXT NOT NULL,
                generation BIGINT NOT NULL,
                lease_expires_at_unix BIGINT NOT NULL DEFAULT 0,
                PRIMARY KEY (source_key, ref_name)
            )",
            "ALTER TABLE writer_leases ADD COLUMN IF NOT EXISTS lease_expires_at_unix BIGINT NOT NULL DEFAULT 0",
            "ALTER TABLE operations ADD COLUMN IF NOT EXISTS payload BYTEA",
            "CREATE TABLE IF NOT EXISTS confirmed_heads (
                source_key TEXT NOT NULL,
                ref_name TEXT NOT NULL,
                ref_value TEXT NOT NULL,
                confirmed_commit TEXT NOT NULL,
                PRIMARY KEY (source_key, ref_name)
            )",
            "CREATE TABLE IF NOT EXISTS operational_receipts (
                idempotency_key TEXT NOT NULL PRIMARY KEY,
                source_key TEXT NOT NULL,
                ref_name TEXT NOT NULL,
                kind TEXT NOT NULL,
                payload_hash TEXT NOT NULL,
                detail TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS projection_heads (
                source_key TEXT NOT NULL,
                ref_name TEXT NOT NULL,
                confirmed_commit TEXT NOT NULL,
                confirmed_ref_value TEXT NOT NULL,
                PRIMARY KEY (source_key, ref_name)
            )",
            "CREATE TABLE IF NOT EXISTS projection_entries (
                source_key TEXT NOT NULL,
                ref_name TEXT NOT NULL,
                ord BIGINT NOT NULL,
                item_id TEXT NOT NULL,
                content TEXT NOT NULL,
                PRIMARY KEY (source_key, ref_name, ord)
            )",
            "CREATE TABLE IF NOT EXISTS audit_outbox (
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
            )",
        ],
    },
    Migration {
        version: 2,
        name: "journal-lookup-indexes",
        statements: &[
            "CREATE INDEX IF NOT EXISTS idx_operations_source_ref_state ON operations (source_key, ref_name, state)",
            "CREATE INDEX IF NOT EXISTS idx_audit_outbox_pending ON audit_outbox (delivered, seq)",
        ],
    },
    Migration {
        version: 3,
        name: "hosted-journal-events",
        statements: &[
            "CREATE TABLE IF NOT EXISTS hosted_journal_counters (
                source_key TEXT NOT NULL,
                ref_name TEXT NOT NULL,
                last_sequence BIGINT NOT NULL DEFAULT 0,
                PRIMARY KEY (source_key, ref_name)
            )",
            "CREATE TABLE IF NOT EXISTS hosted_journal_events (
                source_key TEXT NOT NULL,
                ref_name TEXT NOT NULL,
                sequence BIGINT NOT NULL,
                item_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                content TEXT,
                PRIMARY KEY (source_key, ref_name, sequence)
            )",
        ],
    },
    Migration {
        version: 4,
        name: "writer-lease-release-stamp",
        statements: &[
            "ALTER TABLE writer_leases ADD COLUMN IF NOT EXISTS released_at_unix BIGINT NOT NULL DEFAULT 0",
        ],
    },
    Migration {
        version: 5,
        name: "hosted-journal-checkpoints",
        statements: &[
            "CREATE TABLE IF NOT EXISTS hosted_journal_checkpoints (
                source_key TEXT NOT NULL,
                ref_name TEXT NOT NULL,
                sequence BIGINT NOT NULL,
                state_hash TEXT NOT NULL,
                published BOOLEAN NOT NULL DEFAULT FALSE,
                PRIMARY KEY (source_key, ref_name, sequence)
            )",
            "CREATE TABLE IF NOT EXISTS hosted_journal_checkpoint_items (
                source_key TEXT NOT NULL,
                ref_name TEXT NOT NULL,
                checkpoint_sequence BIGINT NOT NULL,
                item_id TEXT NOT NULL,
                content TEXT NOT NULL,
                PRIMARY KEY (source_key, ref_name, checkpoint_sequence, item_id)
            )",
        ],
    },
];

/// One recorded row of `schema_migrations`, as published by an
/// emitted plan and by a migration report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedMigration {
    /// Schema version recorded in `schema_migrations`.
    pub version: i32,
    /// Short stable migration name recorded next to the version.
    pub name: String,
    /// SHA-256 checksum recorded when the version was applied.
    pub checksum: String,
}

/// One pending migration of an emitted plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMigration {
    /// Schema version that would be recorded.
    pub version: i32,
    /// Short stable migration name.
    pub name: &'static str,
    /// SHA-256 checksum this build would record.
    pub checksum: String,
}

/// Versioned plan emitted before any migration executes. The plan is
/// read-only: computing it never creates or alters `schema_migrations`
/// or any journal object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationPlan {
    /// Schema version currently recorded (0 when no version exists).
    pub current_version: i32,
    /// Highest version this build targets.
    pub target_version: i32,
    /// Versions already recorded with their checksums.
    pub applied: Vec<RecordedMigration>,
    /// Versions this build would apply, in order.
    pub pending: Vec<PendingMigration>,
}

impl MigrationPlan {
    /// Whether the database is already at the target version.
    #[must_use]
    pub fn is_up_to_date(&self) -> bool {
        self.pending.is_empty()
    }

    /// Whether the database has no recorded version yet.
    #[must_use]
    pub fn is_fresh(&self) -> bool {
        self.current_version == 0
    }
}

/// Outcome of one migration-cycle run: the plan that was emitted
/// before executing plus the schema history recorded afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// Plan emitted under the migrator lock before applying DDL.
    pub plan: MigrationPlan,
    /// Schema version recorded when the run finished.
    pub final_version: i32,
    /// Recorded versions and checksums after the run.
    pub recorded: Vec<RecordedMigration>,
}

/// Readiness of the hosted schema for runtime writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    /// Schema is at the required version, checksums match and no
    /// migration is running: runtime writes may proceed.
    Ready,
    /// A migrator holds the advisory lock: wait, do not write.
    Migrating,
    /// The recorded version differs from the required one (0 when
    /// no version row exists yet).
    SchemaBehind {
        /// Recorded schema version (0 when absent).
        found_version: i32,
        /// Version this build requires.
        expected_version: i32,
    },
    /// Recorded history diverges from this build's plan.
    SchemaCorrupt {
        /// What diverged.
        detail: String,
    },
    /// The database could not be probed at all.
    Unreachable {
        /// Probe failure, trimmed for display.
        detail: String,
    },
}

impl Readiness {
    /// Stable state label for operational output (never localized).
    #[must_use]
    pub fn state(&self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Migrating => "Migrating",
            Self::SchemaBehind { .. } => "SchemaBehind",
            Self::SchemaCorrupt { .. } => "SchemaCorrupt",
            Self::Unreachable { .. } => "Unreachable",
        }
    }

    /// Whether readiness allows writers to proceed.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    /// Recoverable next step for an operator; never contains secrets.
    #[must_use]
    pub fn recovery(&self) -> &'static str {
        match self {
            Self::Ready => "none: the schema is current and its checksums match",
            Self::Migrating => {
                "wait for the running migrator to finish, then re-run the observation; do not write"
            }
            Self::SchemaBehind { .. } => {
                "run `hodei-boards postgres migrate` with the migrator identity (HODEI_BOARDS_PG_MIGRATOR_URL)"
            }
            Self::SchemaCorrupt { .. } => {
                "restore the matching binary or the previous pg_dump; migration and writes stay blocked until the recorded schema history matches this build"
            }
            Self::Unreachable { .. } => {
                "check the role-specific database URL credentials, grants and server/TLS reachability; no schema change was made"
            }
        }
    }
}

enum Probe {
    Ready,
    Migrating,
    Behind(i32),
    Corrupt(String),
    Unreachable(String),
}

fn validate_target(target: i32) -> Result<(), OpStoreError> {
    if target < 1 || target > CURRENT_SCHEMA_VERSION {
        return Err(backend(format!(
            "migration target {target} is outside the supported range 1..={CURRENT_SCHEMA_VERSION}"
        )));
    }
    Ok(())
}

/// Applies every pending migration up to [`CURRENT_SCHEMA_VERSION`]
/// and returns the recorded version afterwards. Safe to call
/// concurrently: the advisory lock serializes migrators and a call
/// that finds the schema current is a no-op.
pub async fn migrate(pool: &PgPool) -> Result<i32, OpStoreError> {
    migrate_to(pool, CURRENT_SCHEMA_VERSION).await
}

/// Applies pending migrations up to `target` (never above
/// [`CURRENT_SCHEMA_VERSION`], never downgrades) under the exclusive
/// migrator lock and returns the recorded version afterwards.
pub async fn migrate_to(pool: &PgPool, target: i32) -> Result<i32, OpStoreError> {
    migrate_to_with_plan(pool, target, |_| {})
        .await
        .map(|report| report.final_version)
}

/// Common operational migration step: verifies the migrator
/// identity, takes the exclusive migrator lock, computes the plan,
/// hands it to `on_plan` before executing any DDL, applies pending
/// migrations exactly once each (version + checksum in the same
/// transaction as its DDL) and returns the recorded history.
///
/// Concurrent callers serialize on the session advisory lock: the
/// first applies and the others observe an up-to-date plan once
/// they acquire the lock, so each version is recorded exactly once
/// even when two boot processes race.
pub async fn migrate_with_plan<F>(
    pool: &PgPool,
    on_plan: F,
) -> Result<MigrationReport, OpStoreError>
where
    F: FnOnce(&MigrationPlan),
{
    migrate_to_with_plan(pool, CURRENT_SCHEMA_VERSION, on_plan).await
}

async fn migrate_to_with_plan<F>(
    pool: &PgPool,
    target: i32,
    on_plan: F,
) -> Result<MigrationReport, OpStoreError>
where
    F: FnOnce(&MigrationPlan),
{
    validate_target(target)?;
    verify_migrator_role(pool).await?;
    let mut conn = pool.acquire().await.map_err(backend)?;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *conn)
        .await
        .map_err(backend)?;
    let result = migrate_locked_with(&mut conn, target, on_plan).await;
    // Best effort: a broken connection releases the session lock on
    // its own; the migration result already carries the real error.
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *conn)
        .await;
    result
}

async fn migrate_locked_with<F>(
    conn: &mut PgConnection,
    target: i32,
    on_plan: F,
) -> Result<MigrationReport, OpStoreError>
where
    F: FnOnce(&MigrationPlan),
{
    // The plan is computed without any DDL and emitted before the
    // first schema-changing statement, under the migrator lock.
    let plan = plan_on(conn, target).await?;
    on_plan(&plan);
    if !plan.pending.is_empty() {
        let mut metadata_tx = conn.begin().await.map_err(backend)?;
        sqlx::query(SCHEMA_MIGRATIONS_DDL)
            .execute(&mut *metadata_tx)
            .await
            .map_err(backend)?;
        revoke_runtime_history_writes(&mut metadata_tx).await?;
        metadata_tx.commit().await.map_err(backend)?;
        for pending in &plan.pending {
            let migration = MIGRATIONS
                .iter()
                .find(|migration| migration.version == pending.version)
                .ok_or_else(|| {
                    backend(format!("planned migration {} is missing", pending.version))
                })?;
            let mut tx = conn.begin().await.map_err(backend)?;
            for statement in migration.statements {
                sqlx::query(statement)
                    .execute(&mut *tx)
                    .await
                    .map_err(backend)?;
            }
            sqlx::query(
                "INSERT INTO schema_migrations (version, name, checksum) VALUES ($1, $2, $3)",
            )
            .bind(migration.version)
            .bind(migration.name)
            .bind(migration.checksum())
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
            tx.commit().await.map_err(backend)?;
        }
    } else {
        // An up-to-date plan still heals a deployment whose older
        // grants or default privileges left the application role
        // able to write schema history.
        revoke_runtime_history_writes(conn).await?;
    }
    let recorded = if plan.pending.is_empty() {
        plan.applied.clone()
    } else {
        recorded_rows(conn).await?
    };
    let final_version = recorded
        .last()
        .map_or(plan.current_version, |migration| migration.version);
    Ok(MigrationReport {
        plan,
        final_version,
        recorded,
    })
}

/// Revokes DML on `schema_migrations` from the application role
/// when both the role and the table exist. Idempotent and limited to
/// the migrator step: the table stays readable (SELECT) for runtime
/// and observer identity checks.
async fn revoke_runtime_history_writes(conn: &mut PgConnection) -> Result<(), OpStoreError> {
    let should_revoke: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1) \
         AND to_regclass('schema_migrations') IS NOT NULL",
    )
    .bind(APPLICATION_ROLE)
    .fetch_one(&mut *conn)
    .await
    .map_err(backend)?;
    if should_revoke {
        let statement = format!(
            "REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON TABLE schema_migrations FROM {APPLICATION_ROLE}"
        );
        sqlx::query(&statement)
            .execute(&mut *conn)
            .await
            .map_err(backend)?;
    }
    Ok(())
}

/// Computes the read-only migration plan for the current database.
/// Never issues DDL: a fresh database reports version 0 and every
/// migration as pending without creating `schema_migrations`.
pub async fn plan(pool: &PgPool) -> Result<MigrationPlan, OpStoreError> {
    let mut conn = pool.acquire().await.map_err(backend)?;
    plan_on(&mut conn, CURRENT_SCHEMA_VERSION).await
}

async fn plan_on(conn: &mut PgConnection, target: i32) -> Result<MigrationPlan, OpStoreError> {
    let has_table: bool = sqlx::query_scalar("SELECT to_regclass('schema_migrations') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await
        .map_err(backend)?;
    let applied = if has_table {
        recorded_rows(conn).await?
    } else {
        Vec::new()
    };
    build_plan(applied, target)
}

fn build_plan(applied: Vec<RecordedMigration>, target: i32) -> Result<MigrationPlan, OpStoreError> {
    let pairs: Vec<(i32, String)> = applied
        .iter()
        .map(|migration| (migration.version, migration.checksum.clone()))
        .collect();
    verify_applied(&pairs)?;
    let current_version = applied.last().map_or(0, |migration| migration.version);
    if current_version > target {
        return Err(OpStoreError::SchemaNotReady {
            found_version: current_version,
            expected_version: target,
        });
    }
    let pending = MIGRATIONS
        .iter()
        .filter(|migration| migration.version > current_version && migration.version <= target)
        .map(|migration| PendingMigration {
            version: migration.version,
            name: migration.name,
            checksum: migration.checksum(),
        })
        .collect();
    Ok(MigrationPlan {
        current_version,
        target_version: target,
        applied,
        pending,
    })
}

async fn recorded_rows(conn: &mut PgConnection) -> Result<Vec<RecordedMigration>, OpStoreError> {
    let rows =
        sqlx::query("SELECT version, name, checksum FROM schema_migrations ORDER BY version")
            .fetch_all(&mut *conn)
            .await
            .map_err(backend)?;
    Ok(rows
        .iter()
        .map(|row| RecordedMigration {
            version: row.get::<i32, _>("version"),
            name: row.get::<String, _>("name"),
            checksum: row.get::<String, _>("checksum"),
        })
        .collect())
}

pub(crate) async fn applied_rows(
    conn: &mut PgConnection,
) -> Result<Vec<(i32, String)>, OpStoreError> {
    let rows = sqlx::query("SELECT version, checksum FROM schema_migrations ORDER BY version")
        .fetch_all(&mut *conn)
        .await
        .map_err(backend)?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                row.get::<i32, _>("version"),
                row.get::<String, _>("checksum"),
            )
        })
        .collect())
}

pub(crate) fn verify_applied(applied: &[(i32, String)]) -> Result<(), OpStoreError> {
    let mut expected = 1;
    for (version, checksum) in applied {
        if *version != expected {
            return Err(backend(format!(
                "schema_migrations is not contiguous: expected version {expected}, found {version}"
            )));
        }
        let migration = MIGRATIONS
            .iter()
            .find(|migration| migration.version == *version)
            .ok_or_else(|| backend(format!("database schema version {version} is newer than this build supports ({CURRENT_SCHEMA_VERSION}); upgrade the binary before migrating")))?;
        if migration.checksum() != *checksum {
            return Err(OpStoreError::MigrationChecksumMismatch { version: *version });
        }
        expected += 1;
    }
    Ok(())
}

/// Returns the recorded schema version, or 0 when the version table
/// (or any row) is absent. Transport and permission failures are
/// errors, never a guessed 0.
pub async fn recorded_version(pool: &PgPool) -> Result<i32, OpStoreError> {
    let mut conn = pool.acquire().await.map_err(backend)?;
    let has_table: bool = sqlx::query_scalar("SELECT to_regclass('schema_migrations') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await
        .map_err(backend)?;
    if !has_table {
        return Ok(0);
    }
    let version: i32 =
        sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) FROM schema_migrations")
            .fetch_one(&mut *conn)
            .await
            .map_err(backend)?;
    Ok(version)
}

/// Probes whether any migrator currently holds the advisory lock.
pub async fn migration_in_progress(pool: &PgPool) -> Result<bool, OpStoreError> {
    let mut conn = pool.acquire().await.map_err(backend)?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .fetch_one(&mut *conn)
        .await
        .map_err(backend)?;
    if locked {
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(MIGRATION_ADVISORY_LOCK_KEY)
            .execute(&mut *conn)
            .await
            .map_err(backend)?;
        Ok(false)
    } else {
        Ok(true)
    }
}

async fn probe(pool: &PgPool) -> Probe {
    let mut conn = match pool.acquire().await {
        Ok(conn) => conn,
        Err(error) => return Probe::Unreachable(error.to_string()),
    };
    let locked = match sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .fetch_one(&mut *conn)
        .await
    {
        Ok(locked) => locked,
        Err(error) => return Probe::Unreachable(error.to_string()),
    };
    if !locked {
        return Probe::Migrating;
    }
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *conn)
        .await;
    let has_table: bool =
        match sqlx::query_scalar("SELECT to_regclass('schema_migrations') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await
        {
            Ok(has_table) => has_table,
            Err(error) => return Probe::Unreachable(error.to_string()),
        };
    if !has_table {
        return Probe::Behind(0);
    }
    let applied = match applied_rows(&mut conn).await {
        Ok(applied) => applied,
        Err(error) => return Probe::Unreachable(error.to_string()),
    };
    if let Err(error) = verify_applied(&applied) {
        return Probe::Corrupt(error.to_string());
    }
    let current = applied.last().map_or(0, |(version, _)| *version);
    if current != CURRENT_SCHEMA_VERSION {
        return Probe::Behind(current);
    }
    Probe::Ready
}

/// Full readiness probe for composition health endpoints. Never
/// fails: every outcome is reported as a [`Readiness`] value.
pub async fn readiness(pool: &PgPool) -> Readiness {
    match probe(pool).await {
        Probe::Ready => Readiness::Ready,
        Probe::Migrating => Readiness::Migrating,
        Probe::Behind(found_version) => Readiness::SchemaBehind {
            found_version,
            expected_version: CURRENT_SCHEMA_VERSION,
        },
        Probe::Corrupt(detail) => Readiness::SchemaCorrupt { detail },
        Probe::Unreachable(detail) => Readiness::Unreachable { detail },
    }
}

/// Readiness sampled after this process ran the migration step. A
/// migrator that finishes releases the advisory lock while a
/// competing boot process may immediately take it to check an
/// up-to-date plan, so a transient `Migrating` is retried for a
/// bounded window instead of failing a run that already applied or
/// confirmed the schema. Any other state is returned at once, and a
/// lock still held after the window is reported as `Migrating`.
pub async fn readiness_settled(pool: &PgPool) -> Readiness {
    let mut current = readiness(pool).await;
    for _ in 0..20 {
        if !matches!(current, Readiness::Migrating) {
            break;
        }
        // Non-blocking wait on the server; the store crate keeps
        // tokio dev-only, so the pause travels through the pool.
        let _ = sqlx::query("SELECT pg_sleep(0.1)").execute(pool).await;
        current = readiness(pool).await;
    }
    current
}

/// Verifies, without issuing any DDL, that `pool` may serve runtime
/// writes: schema current and intact, no migration running, journal
/// tables readable, and the connected role unable to create objects
/// (a role that can run DDL is the migrator, never the runtime).
pub async fn verify_runtime_ready(pool: &PgPool) -> Result<(), OpStoreError> {
    match probe(pool).await {
        Probe::Ready => {}
        Probe::Migrating => {
            return Err(backend(
                "PostgreSQL migration in progress; runtime refuses to open until the migrator finishes",
            ));
        }
        Probe::Behind(found_version) => {
            return Err(OpStoreError::SchemaNotReady {
                found_version,
                expected_version: CURRENT_SCHEMA_VERSION,
            });
        }
        Probe::Corrupt(detail) => return Err(backend(detail)),
        Probe::Unreachable(detail) => return Err(backend(detail)),
    }
    let mut conn = pool.acquire().await.map_err(backend)?;
    let can_create: bool =
        sqlx::query_scalar("SELECT has_schema_privilege(current_user, current_schema(), 'CREATE')")
            .fetch_one(&mut *conn)
            .await
            .map_err(backend)?;
    if can_create {
        return Err(backend(
            "runtime database role can create objects (DDL privilege); application identity refused (use deploy/postgres/roles.sql and HODEI_BOARDS_PG_APP_URL)",
        ));
    }
    sqlx::query("SELECT 1 FROM operations LIMIT 0")
        .execute(&mut *conn)
        .await
        .map_err(backend)?;
    let can_write: bool =
        sqlx::query_scalar("SELECT has_table_privilege(current_user, 'operations', 'INSERT')")
            .fetch_one(&mut *conn)
            .await
            .map_err(backend)?;
    if !can_write {
        return Err(backend(
            "runtime database role lacks DML write privilege on journal tables; application identity refused (grant DML to the application role; HODEI_BOARDS_PG_APP_URL)",
        ));
    }
    Ok(())
}

/// Verifies that the connected role is a migration identity: it must
/// be able to create objects in the current schema. A read-only or
/// application-only identity is refused before any DDL is attempted.
pub async fn verify_migrator_role(pool: &PgPool) -> Result<(), OpStoreError> {
    let mut conn = pool.acquire().await.map_err(backend)?;
    if role_can_create(&mut conn).await? {
        Ok(())
    } else {
        Err(backend(
            "migration requires the migrator identity: connected role lacks CREATE on the schema (use deploy/postgres/roles.sql and HODEI_BOARDS_PG_MIGRATOR_URL); no DDL was applied",
        ))
    }
}

/// Verifies that the connected role is a read-only observation
/// identity: it must not create objects and must not write journal
/// tables (when they exist). This keeps observation separate from
/// both migration and application identities.
pub async fn verify_observer_role(pool: &PgPool) -> Result<(), OpStoreError> {
    let mut conn = pool.acquire().await.map_err(backend)?;
    if role_can_create(&mut conn).await? {
        return Err(backend(
            "observation requires the read-only observer identity: connected role can create schema objects (use HODEI_BOARDS_PG_OBSERVER_URL); no schema change was made",
        ));
    }
    let can_write: bool = sqlx::query_scalar(
        "SELECT CASE WHEN to_regclass('operations') IS NULL THEN FALSE ELSE \
         has_table_privilege(current_user, 'operations', 'INSERT') \
         OR has_table_privilege(current_user, 'operations', 'UPDATE') \
         OR has_table_privilege(current_user, 'operations', 'DELETE') END",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(backend)?;
    if can_write {
        return Err(backend(
            "observation requires the read-only observer identity: connected role can write journal tables (use HODEI_BOARDS_PG_OBSERVER_URL); no schema change was made",
        ));
    }
    Ok(())
}

async fn role_can_create(conn: &mut PgConnection) -> Result<bool, OpStoreError> {
    sqlx::query_scalar("SELECT has_schema_privilege(current_user, current_schema(), 'CREATE')")
        .fetch_one(&mut *conn)
        .await
        .map_err(backend)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_is_contiguous_and_ends_at_current() {
        assert_eq!(MIGRATIONS.first().map(|m| m.version), Some(1));
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            assert_eq!(migration.version, index as i32 + 1);
            assert!(!migration.name.is_empty());
            assert!(!migration.statements.is_empty());
        }
        assert_eq!(
            MIGRATIONS.last().map(|m| m.version),
            Some(CURRENT_SCHEMA_VERSION)
        );
    }

    #[test]
    fn checksums_are_pinned() {
        // Known-answer guard: editing a released migration changes
        // its checksum and fails here instead of silently diverging
        // from databases that already applied it.
        let actual: Vec<(i32, String)> = MIGRATIONS
            .iter()
            .map(|migration| (migration.version, migration.checksum()))
            .collect();
        assert_eq!(
            actual,
            PINNED_CHECKSUMS
                .iter()
                .map(|(version, checksum)| (*version, (*checksum).to_string()))
                .collect::<Vec<_>>()
        );
    }

    const PINNED_CHECKSUMS: &[(i32, &str)] = &[
        (
            1,
            "a2cfab7118763af8f80d3cc1cb4bf5c92a5d902e2ea364390b519f76bdecf21e",
        ),
        (
            2,
            "225bbcc5f4a69c539899547883bcdf85c69c8365ec1169a8a754743cb63dd82a",
        ),
        (
            3,
            "7c9e7775e87c98c062bab96082cc3d4331f061c054b5d3715df146d9915f4713",
        ),
        (
            4,
            "c7345f598371a9079aeb0d5d7b406f6c5ecf9e5bfca7a08716bcf44a8e988ac5",
        ),
        (
            5,
            "9480cfdab515a410673dc7ab4ffbe336d3a0f11668e5e9a4d106fc11d68fc796",
        ),
    ];

    #[test]
    fn verify_applied_accepts_prefixes_and_rejects_tampering() {
        let v1 = MIGRATIONS[0].checksum();
        assert!(verify_applied(&[]).is_ok());
        assert!(verify_applied(&[(1, v1.clone())]).is_ok());
        assert!(matches!(
            verify_applied(&[(1, "00".to_string())]),
            Err(OpStoreError::MigrationChecksumMismatch { version: 1 })
        ));
        // Gap: version 2 recorded without version 1.
        assert!(verify_applied(&[(2, MIGRATIONS[1].checksum())]).is_err());
    }

    fn recorded_prefix(count: usize) -> Vec<RecordedMigration> {
        MIGRATIONS
            .iter()
            .take(count)
            .map(|migration| RecordedMigration {
                version: migration.version,
                name: migration.name.to_string(),
                checksum: migration.checksum(),
            })
            .collect()
    }

    #[test]
    fn plan_reports_fresh_upgrade_and_current_with_checksums() {
        let fresh = build_plan(Vec::new(), CURRENT_SCHEMA_VERSION).expect("fresh plan");
        assert!(fresh.is_fresh());
        assert!(!fresh.is_up_to_date());
        assert_eq!(fresh.current_version, 0);
        assert_eq!(fresh.target_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(fresh.pending.len(), MIGRATIONS.len());
        for (pending, migration) in fresh.pending.iter().zip(MIGRATIONS.iter()) {
            assert_eq!(pending.version, migration.version);
            assert_eq!(pending.name, migration.name);
            assert_eq!(pending.checksum, migration.checksum());
        }

        let upgraded =
            build_plan(recorded_prefix(1), CURRENT_SCHEMA_VERSION).expect("upgrade plan");
        assert!(!upgraded.is_fresh());
        assert!(!upgraded.is_up_to_date());
        assert_eq!(upgraded.current_version, 1);
        assert_eq!(upgraded.applied.len(), 1);
        assert_eq!(upgraded.pending.len(), MIGRATIONS.len() - 1);
        assert_eq!(upgraded.pending[0].version, 2);

        let current = build_plan(recorded_prefix(MIGRATIONS.len()), CURRENT_SCHEMA_VERSION)
            .expect("current plan");
        assert!(current.is_up_to_date());
        assert!(current.pending.is_empty());
        assert_eq!(current.applied.len(), MIGRATIONS.len());
    }

    #[test]
    fn plan_refuses_diverged_history_and_downgrades() {
        let mut tampered = recorded_prefix(1);
        tampered[0].checksum = "00".to_string();
        assert!(matches!(
            build_plan(tampered, CURRENT_SCHEMA_VERSION),
            Err(OpStoreError::MigrationChecksumMismatch { version: 1 })
        ));
        assert!(matches!(
            build_plan(recorded_prefix(MIGRATIONS.len()), 1),
            Err(OpStoreError::SchemaNotReady {
                found_version: CURRENT_SCHEMA_VERSION,
                expected_version: 1
            })
        ));
    }

    #[test]
    fn readiness_states_carry_stable_labels_and_recovery() {
        for readiness in [
            Readiness::Ready,
            Readiness::Migrating,
            Readiness::SchemaBehind {
                found_version: 1,
                expected_version: CURRENT_SCHEMA_VERSION,
            },
            Readiness::SchemaCorrupt {
                detail: "drift".to_string(),
            },
            Readiness::Unreachable {
                detail: "down".to_string(),
            },
        ] {
            assert!(!readiness.state().is_empty());
            assert!(!readiness.recovery().is_empty());
            assert_eq!(readiness.is_ready(), readiness == Readiness::Ready);
        }
    }
}

#[cfg(test)]
mod cycle_db_tests {
    use super::*;
    use super::{connect_operational, OperationalRole};
    use sqlx::PgPool;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const MIGRATOR_PW: &str = "hdb426-migrator-test-pw";
    const RUNTIME_PW: &str = "hdb426-runtime-test-pw";
    const OBSERVER_PW: &str = "hdb426-observer-test-pw";
    const TABLES: [&str; 8] = [
        "schema_migrations",
        "audit_outbox",
        "projection_entries",
        "projection_heads",
        "operational_receipts",
        "confirmed_heads",
        "operations",
        "writer_leases",
    ];

    fn test_database_url() -> Option<String> {
        std::env::var("HDB426_TEST_DATABASE_URL")
            .or_else(|_| std::env::var("HDB286_TEST_DATABASE_URL"))
            .ok()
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

    fn role_urls(admin: &str) -> (String, String, String) {
        (
            role_url(admin, "hodei_migrator", MIGRATOR_PW),
            role_url(admin, "hodei_runtime", RUNTIME_PW),
            role_url(admin, "hodei_observer", OBSERVER_PW),
        )
    }

    async fn admin_pool(url: &str) -> PgPool {
        sqlx::PgPool::connect(&plain_url(url))
            .await
            .expect("connect admin test pool")
    }

    async fn exec(pool: &PgPool, sql: &str) {
        sqlx::query(sql).execute(pool).await.expect("exec test SQL");
    }

    async fn scalar_i64(pool: &PgPool, sql: &str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(pool)
            .await
            .expect("scalar query")
    }

    async fn recorded(admin: &PgPool) -> Vec<(i32, String, String)> {
        sqlx::query_as::<_, (i32, String, String)>(
            "SELECT version, name, checksum FROM schema_migrations ORDER BY version",
        )
        .fetch_all(admin)
        .await
        .expect("read schema_migrations")
    }

    async fn reset(admin: &PgPool) {
        for table in TABLES {
            exec(admin, &format!("DROP TABLE IF EXISTS {table} CASCADE")).await;
        }
        for role in ["hodei_observer", "hodei_runtime", "hodei_migrator"] {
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

    async fn provision_roles(admin: &PgPool) {
        for (role, password) in [
            ("hodei_migrator", MIGRATOR_PW),
            ("hodei_runtime", RUNTIME_PW),
            ("hodei_observer", OBSERVER_PW),
        ] {
            exec(
                admin,
                &format!(
                    "CREATE ROLE {role} LOGIN PASSWORD '{password}' NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION"
                ),
            )
            .await;
        }
        let database: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(admin)
            .await
            .expect("current database");
        exec(
            admin,
            &format!(
                "GRANT CONNECT ON DATABASE \"{database}\" TO hodei_migrator, hodei_runtime, hodei_observer"
            ),
        )
        .await;
        exec(
            admin,
            "GRANT USAGE, CREATE ON SCHEMA public TO hodei_migrator",
        )
        .await;
        exec(
            admin,
            "GRANT USAGE ON SCHEMA public TO hodei_runtime, hodei_observer",
        )
        .await;
        exec(admin, "REVOKE CREATE ON SCHEMA public FROM PUBLIC").await;
    }

    /// Mirrors deploy/postgres/roles.sql: application DML, observer
    /// SELECT-only, default privileges for objects the migrator
    /// creates later, and no CREATE for either runtime or observer.
    async fn grant_runtime_and_observer(admin: &PgPool) {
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
            "GRANT SELECT ON ALL TABLES IN SCHEMA public TO hodei_observer",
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
        exec(
            admin,
            "ALTER DEFAULT PRIVILEGES FOR ROLE hodei_migrator IN SCHEMA public GRANT SELECT ON TABLES TO hodei_observer",
        )
        .await;
        // Mirrors the explicit revocation in roles.sql once the
        // history table exists.
        exec(
            admin,
            "DO $$ BEGIN IF to_regclass('public.schema_migrations') IS NOT NULL THEN REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON TABLE public.schema_migrations FROM hodei_runtime; END IF; END $$",
        )
        .await;
    }

    async fn runtime_history_privileges(admin: &PgPool) -> (bool, bool, bool, bool) {
        sqlx::query_as::<_, (bool, bool, bool, bool)>(
            "SELECT has_table_privilege('hodei_runtime', 'schema_migrations', 'INSERT'), has_table_privilege('hodei_runtime', 'schema_migrations', 'UPDATE'), has_table_privilege('hodei_runtime', 'schema_migrations', 'DELETE'), has_table_privilege('hodei_runtime', 'schema_migrations', 'SELECT')",
        )
        .fetch_one(admin)
        .await
        .expect("runtime schema_migrations privilege probe")
    }

    async fn observer_history_privileges(admin: &PgPool) -> (bool, bool) {
        sqlx::query_as::<_, (bool, bool)>(
            "SELECT has_table_privilege('hodei_observer', 'schema_migrations', 'SELECT'), has_table_privilege('hodei_observer', 'schema_migrations', 'INSERT')",
        )
        .fetch_one(admin)
        .await
        .expect("observer schema_migrations privilege probe")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn postgres_migration_cycle_phases() {
        let Some(admin_raw) = test_database_url() else {
            eprintln!("NOT_RUN hdb426 postgres_migration_cycle_phases: HDB426_TEST_DATABASE_URL and HDB286_TEST_DATABASE_URL are unset");
            return;
        };
        let admin = admin_pool(&admin_raw).await;
        let version: String = sqlx::query_scalar("SHOW server_version")
            .fetch_one(&admin)
            .await
            .expect("server version");
        assert!(!version.is_empty(), "real PostgreSQL expected");
        eprintln!("hdb426 server_version={version}");

        // AC1 fresh database: read-only plan, roles, plan emitted before
        // applying, version and checksums recorded exactly once.
        reset(&admin).await;
        provision_roles(&admin).await;
        grant_runtime_and_observer(&admin).await;
        let (migrator_url, runtime_url, observer_url) = role_urls(&admin_raw);
        let observer_pool = connect_operational(&observer_url, OperationalRole::Observation)
            .await
            .expect("observer connects");
        let runtime_pool = connect_operational(&runtime_url, OperationalRole::Application)
            .await
            .expect("runtime connects");
        let migrator_pool = connect_operational(&migrator_url, OperationalRole::Migration)
            .await
            .expect("migrator connects");

        let fresh_plan = plan(&observer_pool).await.expect("fresh plan");
        assert!(fresh_plan.is_fresh());
        assert_eq!(fresh_plan.current_version, 0);
        assert_eq!(fresh_plan.target_version, CURRENT_SCHEMA_VERSION);
        assert!(fresh_plan.applied.is_empty());
        assert_eq!(fresh_plan.pending.len(), MIGRATIONS.len());
        for (pending, migration) in fresh_plan.pending.iter().zip(MIGRATIONS.iter()) {
            assert_eq!(pending.version, migration.version);
            assert_eq!(pending.name, migration.name);
            assert_eq!(pending.checksum, migration.checksum());
        }
        assert_eq!(
            scalar_i64(
                &admin,
                "SELECT COUNT(*) FROM pg_class WHERE relname = 'schema_migrations'"
            )
            .await,
            0,
            "read-only plan must not create schema_migrations"
        );

        verify_observer_role(&observer_pool)
            .await
            .expect("observer identity accepted");
        let refused = migrate_with_plan(&runtime_pool, |_| {})
            .await
            .expect_err("application identity must not migrate");
        assert!(
            refused.to_string().contains("migrator identity"),
            "unexpected refusal: {refused}"
        );
        assert_eq!(
            scalar_i64(
                &admin,
                "SELECT COUNT(*) FROM pg_class WHERE relname = 'schema_migrations'"
            )
            .await,
            0,
            "refused migration applies no DDL"
        );
        assert!(verify_observer_role(&migrator_pool).await.is_err());
        assert!(verify_runtime_ready(&migrator_pool).await.is_err());

        let emitted: Arc<Mutex<Option<MigrationPlan>>> = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&emitted);
        let report = migrate_with_plan(&migrator_pool, move |plan| {
            *sink.lock().expect("plan lock") = Some(plan.clone());
        })
        .await
        .expect("migrate fresh database");
        let emitted = emitted
            .lock()
            .expect("plan lock")
            .clone()
            .expect("plan emitted before applying");
        assert_eq!(emitted.current_version, 0);
        assert_eq!(emitted.pending.len(), MIGRATIONS.len());
        assert_eq!(report.final_version, CURRENT_SCHEMA_VERSION);
        let rows = recorded(&admin).await;
        assert_eq!(rows.len(), MIGRATIONS.len());
        for ((recorded_version, name, checksum), migration) in rows.iter().zip(MIGRATIONS.iter()) {
            assert_eq!(*recorded_version, migration.version);
            assert_eq!(name, migration.name);
            assert_eq!(checksum, &migration.checksum());
        }

        let second = migrate_with_plan(&migrator_pool, |_| {})
            .await
            .expect("second run is a no-op");
        assert!(second.plan.is_up_to_date());
        assert_eq!(second.final_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(recorded(&admin).await.len(), MIGRATIONS.len());

        // Runtime has no DML on schema_migrations; it keeps SELECT and
        // the observer stays SELECT-only.
        let (runtime_insert, runtime_update, runtime_delete, runtime_select) =
            runtime_history_privileges(&admin).await;
        assert!(
            !runtime_insert && !runtime_update && !runtime_delete,
            "application identity must not write schema_migrations: insert={runtime_insert} update={runtime_update} delete={runtime_delete}"
        );
        assert!(
            runtime_select,
            "application identity keeps SELECT on schema history"
        );
        let (observer_history_select, observer_history_insert) =
            observer_history_privileges(&admin).await;
        assert!(
            observer_history_select,
            "observer keeps SELECT on schema history"
        );
        assert!(
            !observer_history_insert,
            "observer must not write schema history"
        );
        for (label, statement) in [
            (
                "insert",
                "INSERT INTO schema_migrations (version, name, checksum) VALUES (99, 'probe', 'checksum')",
            ),
            (
                "update",
                "UPDATE schema_migrations SET checksum = checksum WHERE version = 1",
            ),
            ("delete", "DELETE FROM schema_migrations WHERE version = 1"),
        ] {
            let denied = sqlx::query(statement)
                .execute(&runtime_pool)
                .await
                .expect_err("application identity must not write schema_migrations");
            assert!(
                matches!(&denied, sqlx::Error::Database(db) if db.code().as_deref() == Some("42501")),
                "runtime {label} on schema_migrations must be denied by privilege: {denied}"
            );
        }
        assert_eq!(
            recorded(&admin).await.len(),
            MIGRATIONS.len(),
            "denied runtime writes leave schema history untouched"
        );
        let observer_history: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schema_migrations")
            .fetch_one(&observer_pool)
            .await
            .expect("observer reads schema history");
        assert_eq!(observer_history, MIGRATIONS.len() as i64);

        // A legacy grant that left runtime DML on schema history is
        // healed by the next (up-to-date) migration step.
        exec(
            &admin,
            "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE schema_migrations TO hodei_runtime",
        )
        .await;
        let (legacy_insert, legacy_update, legacy_delete, _) =
            runtime_history_privileges(&admin).await;
        assert!(
            legacy_insert && legacy_update && legacy_delete,
            "legacy grant fixture must restore runtime DML"
        );
        let healed = migrate_with_plan(&migrator_pool, |_| {})
            .await
            .expect("up-to-date migration revokes legacy runtime DML");
        assert!(healed.plan.is_up_to_date());
        let (healed_insert, healed_update, healed_delete, healed_select) =
            runtime_history_privileges(&admin).await;
        assert!(
            !healed_insert && !healed_update && !healed_delete && healed_select,
            "up-to-date migration must leave runtime SELECT-only on schema history"
        );

        verify_runtime_ready(&runtime_pool)
            .await
            .expect("application identity ready");
        assert_eq!(readiness(&runtime_pool).await, Readiness::Ready);
        let observer_as_app = verify_runtime_ready(&observer_pool)
            .await
            .expect_err("observer cannot serve application writes");
        assert!(
            observer_as_app.to_string().contains("DML"),
            "unexpected refusal: {observer_as_app}"
        );
        let runtime_as_observer = verify_observer_role(&runtime_pool)
            .await
            .expect_err("application identity cannot observe");
        assert!(
            runtime_as_observer
                .to_string()
                .contains("observer identity"),
            "unexpected refusal: {runtime_as_observer}"
        );
        let ddl_error = sqlx::query("CREATE TABLE hdb426_probe (id INTEGER)")
            .execute(&runtime_pool)
            .await
            .expect_err("application identity DDL denied");
        assert!(
            matches!(&ddl_error, sqlx::Error::Database(db) if db.code().as_deref() == Some("42501")),
            "unexpected DDL error: {ddl_error}"
        );
        let observer_ddl = sqlx::query("CREATE TABLE hdb426_probe2 (id INTEGER)")
            .execute(&observer_pool)
            .await
            .expect_err("observer DDL denied");
        assert!(
            matches!(&observer_ddl, sqlx::Error::Database(db) if db.code().as_deref() == Some("42501")),
            "unexpected DDL error: {observer_ddl}"
        );
        let observer_dml = sqlx::query(
            "INSERT INTO operations (idempotency_key, source_key, ref_name, payload_hash, profile, state, writer_id, generation, publication_state) VALUES ('obs-op','s','r','h','external-remote','prepared','w',1,'not-applicable')",
        )
        .execute(&observer_pool)
        .await
        .expect_err("observer DML denied");
        assert!(
            matches!(&observer_dml, sqlx::Error::Database(db) if db.code().as_deref() == Some("42501")),
            "unexpected DML error: {observer_dml}"
        );
        eprintln!("hdb426 phase fresh-plan-roles ok");

        // AC1 previous version (v1): upgrade applies only the pending
        // version once, preserves journal rows and records checksums.
        reset(&admin).await;
        provision_roles(&admin).await;
        let (migrator_url, runtime_url, observer_url) = role_urls(&admin_raw);
        let migrator_pool = connect_operational(&migrator_url, OperationalRole::Migration)
            .await
            .expect("migrator connects");
        let observer_pool = connect_operational(&observer_url, OperationalRole::Observation)
            .await
            .expect("observer connects");
        assert_eq!(
            migrate_to(&migrator_pool, 1)
                .await
                .expect("migrate to previous version"),
            1
        );
        grant_runtime_and_observer(&admin).await;
        let runtime_pool = connect_operational(&runtime_url, OperationalRole::Application)
            .await
            .expect("runtime connects");
        sqlx::query(
            "INSERT INTO operations (idempotency_key, source_key, ref_name, payload_hash, profile, state, writer_id, generation, publication_state) VALUES ('upgrade-op','s','r','h','external-remote','prepared','w',1,'not-applicable')",
        )
        .execute(&runtime_pool)
        .await
        .expect("seed journal row before upgrade");
        let upgrade_plan = plan(&observer_pool).await.expect("upgrade plan");
        assert_eq!(upgrade_plan.current_version, 1);
        assert_eq!(upgrade_plan.applied.len(), 1);
        assert_eq!(upgrade_plan.pending.len(), MIGRATIONS.len() - 1);
        assert_eq!(upgrade_plan.pending[0].version, 2);
        let report = migrate_with_plan(&migrator_pool, |_| {})
            .await
            .expect("upgrade from previous version");
        assert_eq!(report.final_version, CURRENT_SCHEMA_VERSION);
        let rows = recorded(&admin).await;
        assert_eq!(rows.len(), MIGRATIONS.len());
        for ((recorded_version, name, checksum), migration) in rows.iter().zip(MIGRATIONS.iter()) {
            assert_eq!(*recorded_version, migration.version);
            assert_eq!(name, migration.name);
            assert_eq!(checksum, &migration.checksum());
        }
        assert_eq!(
            scalar_i64(
                &admin,
                "SELECT COUNT(*) FROM operations WHERE idempotency_key = 'upgrade-op'"
            )
            .await,
            1,
            "journal row survives the upgrade"
        );
        let again = migrate_with_plan(&migrator_pool, |_| {})
            .await
            .expect("idempotent repeat after upgrade");
        assert!(again.plan.is_up_to_date());
        assert_eq!(recorded(&admin).await.len(), MIGRATIONS.len());
        eprintln!("hdb426 phase upgrade-from-v1 ok");

        // AC1 two concurrent boot sessions: exactly one applies, rows
        // and checksums stay single per version.
        reset(&admin).await;
        provision_roles(&admin).await;
        grant_runtime_and_observer(&admin).await;
        let (migrator_url, _, _) = role_urls(&admin_raw);
        let pool_a = connect_operational(&migrator_url, OperationalRole::Migration)
            .await
            .expect("boot session A");
        let pool_b = connect_operational(&migrator_url, OperationalRole::Migration)
            .await
            .expect("boot session B");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let plans: Arc<Mutex<Vec<MigrationPlan>>> = Arc::new(Mutex::new(Vec::new()));
        let (barrier_a, plans_a) = (Arc::clone(&barrier), Arc::clone(&plans));
        let task_a = tokio::spawn(async move {
            barrier_a.wait().await;
            migrate_with_plan(&pool_a, move |plan| {
                plans_a.lock().expect("plans lock").push(plan.clone());
            })
            .await
        });
        let (barrier_b, plans_b) = (Arc::clone(&barrier), Arc::clone(&plans));
        let task_b = tokio::spawn(async move {
            barrier_b.wait().await;
            migrate_with_plan(&pool_b, move |plan| {
                plans_b.lock().expect("plans lock").push(plan.clone());
            })
            .await
        });
        let (result_a, result_b) = tokio::join!(task_a, task_b);
        let report_a = result_a.expect("task A").expect("session A migrate");
        let report_b = result_b.expect("task B").expect("session B migrate");
        assert_eq!(report_a.final_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(report_b.final_version, CURRENT_SCHEMA_VERSION);
        let emitted_plans = plans.lock().expect("plans lock").clone();
        assert_eq!(emitted_plans.len(), 2);
        assert_eq!(
            emitted_plans
                .iter()
                .filter(|plan| !plan.pending.is_empty())
                .count(),
            1,
            "exactly one racing session applies pending migrations: {emitted_plans:?}"
        );
        let rows = recorded(&admin).await;
        assert_eq!(rows.len(), MIGRATIONS.len());
        for version in 1..=CURRENT_SCHEMA_VERSION {
            assert_eq!(
                scalar_i64(
                    &admin,
                    &format!("SELECT COUNT(*) FROM schema_migrations WHERE version = {version}")
                )
                .await,
                1,
                "version {version} recorded exactly once"
            );
        }
        for ((recorded_version, name, checksum), migration) in rows.iter().zip(MIGRATIONS.iter()) {
            assert_eq!(*recorded_version, migration.version);
            assert_eq!(name, migration.name);
            assert_eq!(checksum, &migration.checksum());
        }
        eprintln!("hdb426 phase concurrent-sessions ok");

        // AC2 schema drift blocks readiness and migration, recoverable.
        reset(&admin).await;
        provision_roles(&admin).await;
        grant_runtime_and_observer(&admin).await;
        let (migrator_url, runtime_url, observer_url) = role_urls(&admin_raw);
        let migrator_pool = connect_operational(&migrator_url, OperationalRole::Migration)
            .await
            .expect("migrator connects");
        migrate_with_plan(&migrator_pool, |_| {})
            .await
            .expect("install current schema");
        let runtime_pool = connect_operational(&runtime_url, OperationalRole::Application)
            .await
            .expect("runtime connects");
        let observer_pool = connect_operational(&observer_url, OperationalRole::Observation)
            .await
            .expect("observer connects");
        sqlx::query("UPDATE schema_migrations SET checksum = '0000000000000000000000000000000000000000000000000000000000000000' WHERE version = 1")
            .execute(&admin)
            .await
            .expect("tamper recorded checksum");
        let drift = readiness(&observer_pool).await;
        assert!(
            matches!(drift, Readiness::SchemaCorrupt { .. }),
            "expected corrupt, got {drift:?}"
        );
        assert!(!drift.is_ready());
        assert!(drift.recovery().contains("restore"));
        assert!(plan(&observer_pool).await.is_err());
        let migrate_error = migrate_with_plan(&migrator_pool, |_| {})
            .await
            .expect_err("drift refuses migration");
        assert!(
            matches!(
                migrate_error,
                OpStoreError::MigrationChecksumMismatch { version: 1 }
            ),
            "unexpected refusal: {migrate_error:?}"
        );
        assert!(verify_runtime_ready(&runtime_pool).await.is_err());
        assert_ne!(readiness(&runtime_pool).await.state(), "Ready");
        sqlx::query("UPDATE schema_migrations SET checksum = $1 WHERE version = 1")
            .bind(MIGRATIONS[0].checksum())
            .execute(&admin)
            .await
            .expect("restore recorded checksum");
        assert_eq!(readiness(&observer_pool).await, Readiness::Ready);
        verify_runtime_ready(&runtime_pool)
            .await
            .expect("readiness recovers after restoring history");

        // Non-contiguous schema history is corruption, coherent with
        // readiness/probe, and recoverable by restoring the missing row.
        sqlx::query("DELETE FROM schema_migrations WHERE version = 1")
            .execute(&admin)
            .await
            .expect("remove version 1 to create a history gap");
        let gap = readiness(&observer_pool).await;
        assert!(
            matches!(gap, Readiness::SchemaCorrupt { .. }),
            "expected corrupt for non-contiguous history, got {gap:?}"
        );
        let gap_plan = plan(&observer_pool)
            .await
            .expect_err("non-contiguous history refuses plan");
        assert!(
            gap_plan.to_string().contains("not contiguous"),
            "unexpected plan refusal: {gap_plan}"
        );
        let gap_migrate = migrate_with_plan(&migrator_pool, |_| {})
            .await
            .expect_err("non-contiguous history refuses migration");
        assert!(
            gap_migrate.to_string().contains("not contiguous"),
            "unexpected migration refusal: {gap_migrate}"
        );
        let gap_runtime = verify_runtime_ready(&runtime_pool)
            .await
            .expect_err("non-contiguous history blocks runtime");
        assert!(
            gap_runtime.to_string().contains("not contiguous"),
            "unexpected runtime refusal: {gap_runtime}"
        );
        sqlx::query("INSERT INTO schema_migrations (version, name, checksum) VALUES ($1, $2, $3)")
            .bind(MIGRATIONS[0].version)
            .bind(MIGRATIONS[0].name)
            .bind(MIGRATIONS[0].checksum())
            .execute(&admin)
            .await
            .expect("restore missing version 1 row");
        assert_eq!(readiness(&observer_pool).await, Readiness::Ready);
        verify_runtime_ready(&runtime_pool)
            .await
            .expect("runtime recovers after restoring contiguous history");
        eprintln!("hdb426 phase noncontiguous-history ok");
        eprintln!("hdb426 phase drift-blocks-recovery ok");

        // AC2 wrong credentials and wrong roles fail closed and recoverably.
        reset(&admin).await;
        provision_roles(&admin).await;
        grant_runtime_and_observer(&admin).await;
        let (_migrator_url, runtime_url, observer_url) = role_urls(&admin_raw);
        // Nonexistent credential always fails regardless of the
        // server's authentication plugin, and the error names the role
        // without echoing the password.
        let bad_migrator = role_url(&admin_raw, "hodei_missing_role", "wrong-password");
        let bad_error = connect_operational(&bad_migrator, OperationalRole::Migration)
            .await
            .expect_err("wrong credentials must fail");
        let bad_message = bad_error.to_string();
        assert!(
            bad_message.contains("migration identity"),
            "unexpected error: {bad_message}"
        );
        assert!(
            !bad_message.contains("wrong-password"),
            "password must never appear in the error: {bad_message}"
        );
        // With password authentication enforced, a wrong password for
        // the existing migrator fails the same recoverable way; a
        // trust-auth disposable instance accepts any password, which
        // is reported as NOT_RUN instead of a simulated PASS.
        let wrong_password = role_url(&admin_raw, "hodei_migrator", "definitely-wrong-password");
        match connect_operational(&wrong_password, OperationalRole::Migration).await {
            Err(error) => {
                let message = error.to_string();
                assert!(
                    message.contains("migration identity"),
                    "unexpected: {message}"
                );
                assert!(
                    !message.contains("definitely-wrong-password"),
                    "password must never appear in the error: {message}"
                );
            }
            Ok(pool) => {
                eprintln!("hdb426 phase wrong-password NOT_RUN: disposable server accepts any password (trust auth)");
                pool.close().await;
            }
        }
        assert_eq!(
            scalar_i64(
                &admin,
                "SELECT COUNT(*) FROM pg_class WHERE relname = 'schema_migrations'"
            )
            .await,
            0
        );
        let external_error = connect_operational(
            "postgres://hodei_migrator:secret@db.interno:5432/hodei_boards?sslmode=disable",
            OperationalRole::Migration,
        )
        .await
        .expect_err("external plaintext refused");
        assert!(external_error.to_string().contains("sslmode=verify-full"));
        assert!(!external_error.to_string().contains("secret"));
        let runtime_pool = connect_operational(&runtime_url, OperationalRole::Application)
            .await
            .expect("runtime connects");
        let role_error = migrate_with_plan(&runtime_pool, |_| {})
            .await
            .expect_err("application identity cannot migrate");
        assert!(
            role_error.to_string().contains("migrator identity"),
            "unexpected refusal: {role_error}"
        );
        let observer_pool = connect_operational(&observer_url, OperationalRole::Observation)
            .await
            .expect("observer connects");
        assert!(migrate_with_plan(&observer_pool, |_| {}).await.is_err());
        assert_eq!(
            scalar_i64(
                &admin,
                "SELECT COUNT(*) FROM pg_class WHERE relname = 'schema_migrations'"
            )
            .await,
            0,
            "refused migrations apply no DDL"
        );
        eprintln!("hdb426 phase wrong-credentials-roles ok");

        // AC2 interruption: rolled-back partial DDL and an in-flight
        // lock block readiness; retrying recovers exactly once.
        reset(&admin).await;
        provision_roles(&admin).await;
        grant_runtime_and_observer(&admin).await;
        let (migrator_url, runtime_url, observer_url) = role_urls(&admin_raw);
        let migrator_pool = connect_operational(&migrator_url, OperationalRole::Migration)
            .await
            .expect("migrator connects");
        let runtime_pool = connect_operational(&runtime_url, OperationalRole::Application)
            .await
            .expect("runtime connects");
        let observer_pool = connect_operational(&observer_url, OperationalRole::Observation)
            .await
            .expect("observer connects");
        {
            let mut conn = admin.acquire().await.expect("admin connection");
            let mut tx = conn.begin().await.expect("interrupted transaction");
            sqlx::query(MIGRATIONS[0].statements[0])
                .execute(&mut *tx)
                .await
                .expect("partial v1 DDL");
            tx.rollback()
                .await
                .expect("rollback interrupted transaction");
        }
        let behind = readiness(&observer_pool).await;
        assert_eq!(
            behind,
            Readiness::SchemaBehind {
                found_version: 0,
                expected_version: CURRENT_SCHEMA_VERSION
            }
        );
        assert!(!behind.is_ready());
        assert!(verify_runtime_ready(&runtime_pool).await.is_err());
        let recovered = migrate_with_plan(&migrator_pool, |_| {})
            .await
            .expect("recover after interrupted transaction");
        assert_eq!(recovered.final_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(readiness(&observer_pool).await, Readiness::Ready);

        reset(&admin).await;
        provision_roles(&admin).await;
        grant_runtime_and_observer(&admin).await;
        let (migrator_url, runtime_url, observer_url) = role_urls(&admin_raw);
        let runtime_pool = connect_operational(&runtime_url, OperationalRole::Application)
            .await
            .expect("runtime connects");
        let observer_pool = connect_operational(&observer_url, OperationalRole::Observation)
            .await
            .expect("observer connects");
        let lock_pool = sqlx::PgPool::connect(&plain_url(&migrator_url))
            .await
            .expect("lock pool");
        let mut lock_conn = lock_pool.acquire().await.expect("lock connection");
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(MIGRATION_ADVISORY_LOCK_KEY)
            .execute(&mut *lock_conn)
            .await
            .expect("hold advisory lock");
        assert_eq!(readiness(&observer_pool).await, Readiness::Migrating);
        let blocked = verify_runtime_ready(&runtime_pool)
            .await
            .expect_err("in-flight migration blocks readiness");
        assert!(
            blocked.to_string().contains("migration in progress"),
            "unexpected refusal: {blocked}"
        );
        let racing_pool = connect_operational(&migrator_url, OperationalRole::Migration)
            .await
            .expect("racing migrator");
        let racer = tokio::spawn(async move { migrate_with_plan(&racing_pool, |_| {}).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !racer.is_finished(),
            "racing migrator waits for the advisory lock"
        );
        // Closing the holder simulates a killed migrator process: the
        // server releases the session lock and the racer recovers.
        drop(lock_conn);
        lock_pool.close().await;
        let recovered = racer
            .await
            .expect("racer task")
            .expect("racer recovers after lock release");
        assert_eq!(recovered.final_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(readiness(&observer_pool).await, Readiness::Ready);
        assert_eq!(recorded(&admin).await.len(), MIGRATIONS.len());
        eprintln!("hdb426 phase interruption-recovery ok");

        reset(&admin).await;
    }
}
