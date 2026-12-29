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
//! that already exist; it never rewrites journal rows.

use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, PgPool, Row};

use super::connection::backend;
use crate::journal::OpStoreError;

/// Session advisory-lock key serializing migrators (`HDB286`).
pub const MIGRATION_ADVISORY_LOCK_KEY: i64 = 0x4844_4232_3836;

/// Highest schema version this build understands and requires.
pub const CURRENT_SCHEMA_VERSION: i32 = 2;

const SCHEMA_MIGRATIONS_DDL: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    checksum TEXT NOT NULL,
    applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
)";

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
];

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

enum Probe {
    Ready,
    Migrating,
    Behind(i32),
    Corrupt(String),
    Unreachable(String),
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
    if target < 1 || target > CURRENT_SCHEMA_VERSION {
        return Err(backend(format!(
            "migration target {target} is outside the supported range 1..={CURRENT_SCHEMA_VERSION}"
        )));
    }
    let mut conn = pool.acquire().await.map_err(backend)?;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *conn)
        .await
        .map_err(backend)?;
    let result = migrate_locked(&mut conn, target).await;
    // Best effort: a broken connection releases the session lock on
    // its own; the migration result already carries the real error.
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATION_ADVISORY_LOCK_KEY)
        .execute(&mut *conn)
        .await;
    result
}

async fn migrate_locked(conn: &mut PgConnection, target: i32) -> Result<i32, OpStoreError> {
    sqlx::query(SCHEMA_MIGRATIONS_DDL)
        .execute(&mut *conn)
        .await
        .map_err(backend)?;
    let applied = applied_rows(conn).await?;
    verify_applied(&applied)?;
    let current = applied.last().map_or(0, |(version, _)| *version);
    if current > target {
        return Err(OpStoreError::SchemaNotReady {
            found_version: current,
            expected_version: target,
        });
    }
    for migration in MIGRATIONS {
        if migration.version <= current || migration.version > target {
            continue;
        }
        let mut tx = conn.begin().await.map_err(backend)?;
        for statement in migration.statements {
            sqlx::query(statement)
                .execute(&mut *tx)
                .await
                .map_err(backend)?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, name, checksum) VALUES ($1, $2, $3)")
            .bind(migration.version)
            .bind(migration.name)
            .bind(migration.checksum())
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        tx.commit().await.map_err(backend)?;
    }
    Ok(current.max(target).min(CURRENT_SCHEMA_VERSION))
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
            "runtime database role can create objects (DDL privilege); separate the migrator and runtime roles (deploy/postgres/roles.sql)",
        ));
    }
    sqlx::query("SELECT 1 FROM operations LIMIT 0")
        .execute(&mut *conn)
        .await
        .map_err(backend)?;
    Ok(())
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
}
