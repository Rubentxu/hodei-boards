//! Connection setup: schema, pragmas and legacy migrations.
//! The busy-timeout and schema retry policy lives here; the
//! facade in `super` keeps the store type and trait coordination.

use rusqlite::{Connection, TransactionBehavior};

use crate::journal::OpStoreError;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS operations (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    idempotency_key TEXT NOT NULL UNIQUE,
    source_key TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    payload BLOB,
    profile TEXT NOT NULL,
    state TEXT NOT NULL,
    writer_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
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
    generation INTEGER NOT NULL,
    lease_expires_at_unix INTEGER NOT NULL DEFAULT 0,
    released_at_unix INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source_key, ref_name)
);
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
    ord INTEGER NOT NULL,
    item_id TEXT NOT NULL,
    content TEXT NOT NULL,
    PRIMARY KEY (source_key, ref_name, ord)
);
CREATE TABLE IF NOT EXISTS sync_cursors (
    account TEXT NOT NULL,
    source_key TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    revision_kind TEXT,
    revision_value TEXT,
    revision_provider TEXT,
    revision_git_ref TEXT,
    content_digest TEXT,
    observed_at_unix INTEGER NOT NULL,
    last_page_complete INTEGER NOT NULL DEFAULT 0,
    needs_rebuild INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account, source_key, ref_name)
);
CREATE TABLE IF NOT EXISTS sync_staged_events (
    account TEXT NOT NULL,
    source_key TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    item_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    content TEXT,
    PRIMARY KEY (account, source_key, ref_name, sequence)
);
CREATE TABLE IF NOT EXISTS alias_assignments (
    source_key TEXT NOT NULL,
    stable_id TEXT NOT NULL,
    provisional_alias TEXT NOT NULL,
    final_alias TEXT NOT NULL,
    parent_stable_id TEXT,
    pre_existing INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source_key, stable_id),
    UNIQUE (source_key, final_alias)
);
CREATE TABLE IF NOT EXISTS audit_outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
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
    delivered INTEGER NOT NULL DEFAULT 0,
    delivery_ref TEXT
);
";

pub(crate) fn backend(error: impl std::fmt::Display) -> OpStoreError {
    OpStoreError::Backend(error.to_string())
}

pub(crate) fn poisoned() -> OpStoreError {
    OpStoreError::Backend("sqlite store lock poisoned".to_string())
}

pub(super) fn init_schema(conn: &mut Connection) -> Result<(), OpStoreError> {
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(backend)?;
    conn.pragma_update(None, "synchronous", "FULL")
        .map_err(backend)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(backend)?;
    // One immediate transaction for the whole schema: a concurrent
    // opener waits once instead of statement by statement.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(backend)?;
    tx.execute_batch(SCHEMA).map_err(backend)?;
    migrate_writer_leases(&tx)?;
    migrate_operations_payload(&tx)?;
    tx.commit().map_err(backend)
}

pub(super) fn is_lock_error(error: &OpStoreError) -> bool {
    error.to_string().contains("database is locked")
        || error.to_string().contains("database table is locked")
}

/// Adds the durable lease expiry and release columns to databases
/// created before they existed; pre-existing rows read as unknown
/// expiry (0) and never released (0).
fn migrate_writer_leases(conn: &Connection) -> Result<(), OpStoreError> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(writer_leases)")
        .map_err(backend)?;
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(backend)?
        .filter_map(Result::ok)
        .collect();
    drop(stmt);
    if !columns.iter().any(|name| name == "lease_expires_at_unix") {
        conn.execute(
            "ALTER TABLE writer_leases ADD COLUMN lease_expires_at_unix \
             INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(backend)?;
    }
    if !columns.iter().any(|name| name == "released_at_unix") {
        conn.execute(
            "ALTER TABLE writer_leases ADD COLUMN released_at_unix \
             INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(backend)?;
    }
    Ok(())
}

/// Adds the conserved payload body column to databases created
/// before it existed; pre-existing rows read as missing payload
/// (`MissingPayload`) and can never be silently re-emitted.
fn migrate_operations_payload(conn: &Connection) -> Result<(), OpStoreError> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(operations)")
        .map_err(backend)?;
    let columns = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(backend)?;
    let has_payload = columns.filter_map(Result::ok).any(|name| name == "payload");
    drop(stmt);
    if !has_payload {
        conn.execute("ALTER TABLE operations ADD COLUMN payload BLOB", [])
            .map_err(backend)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::{params, Connection};

    use super::super::SqliteOperationStore;
    use crate::journal::{
        payload_hash, OpStoreError, OperationState, OperationStore, PrepareOperation, SourceProfile,
    };

    /// A database written before payload conservation existed gains
    /// the column at open; its legacy rows keep their hash identity
    /// and receipt, but their missing bodies fail closed with
    /// `MissingPayload` instead of being re-emitted as guesses, while
    /// newly prepared operations conserve their payload normally.
    #[tokio::test]
    async fn legacy_rows_without_payload_fail_closed_after_migration() {
        let dir = std::env::temp_dir().join(format!(
            "hdb74-legacy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db_path = dir.join("ops.db");
        let src = "hrn:hodei:boards:global:acme:BacklogSource/legacy-src";
        {
            let conn = Connection::open(&db_path).expect("raw open");
            conn.execute_batch(
                "CREATE TABLE operations (
                    seq INTEGER PRIMARY KEY AUTOINCREMENT,
                    idempotency_key TEXT NOT NULL UNIQUE,
                    source_key TEXT NOT NULL,
                    ref_name TEXT NOT NULL,
                    payload_hash TEXT NOT NULL,
                    profile TEXT NOT NULL,
                    state TEXT NOT NULL,
                    writer_id TEXT NOT NULL,
                    generation INTEGER NOT NULL,
                    expected_old_ref_value TEXT,
                    confirmed_commit TEXT,
                    confirmed_ref_value TEXT,
                    failure_reason TEXT,
                    publication_state TEXT NOT NULL
                );
                CREATE TABLE writer_leases (
                    source_key TEXT NOT NULL,
                    ref_name TEXT NOT NULL,
                    writer_id TEXT NOT NULL,
                    generation INTEGER NOT NULL,
                    PRIMARY KEY (source_key, ref_name)
                );",
            )
            .expect("legacy schema");
            conn.execute(
                "INSERT INTO operations (idempotency_key, source_key, ref_name, \
                 payload_hash, profile, state, writer_id, generation, publication_state) \
                 VALUES ('legacy-1', ?1, 'refs/heads/main', ?2, 'external-remote', \
                 'prepared', 'writer-a', 1, 'not-applicable')",
                params![src, payload_hash(b"legacy-body")],
            )
            .expect("legacy row");
            conn.execute(
                "INSERT INTO writer_leases (source_key, ref_name, writer_id, generation) \
                 VALUES (?1, 'refs/heads/main', 'writer-a', 1)",
                params![src],
            )
            .expect("legacy lease");
        }

        let store = SqliteOperationStore::open_local(&db_path).expect("open migrates");
        let record = store
            .get("legacy-1")
            .await
            .expect("get legacy")
            .expect("legacy record survives migration");
        assert_eq!(record.payload_hash, payload_hash(b"legacy-body"));
        let err = store
            .queued("legacy-1")
            .await
            .expect_err("legacy body must fail closed");
        assert!(
            matches!(err, OpStoreError::MissingPayload { ref key } if key == "legacy-1"),
            "unexpected: {err:?}"
        );
        let receipt = store.receipt("legacy-1").await.expect("legacy receipt");
        assert_eq!(receipt.state, OperationState::Prepared);

        store
            .prepare_and_enqueue_audit(
                PrepareOperation {
                    idempotency_key: "fresh-1".to_string(),
                    source_key: src.to_string(),
                    ref_name: "refs/heads/main".to_string(),
                    payload: b"fresh-body".to_vec(),
                    profile: SourceProfile::ExternalRemote,
                    expected_old_ref_value: None,
                    writer_id: "writer-a".to_string(),
                    generation: 1,
                },
                None,
            )
            .await
            .expect("prepare after migration");
        let queued = store
            .queued("fresh-1")
            .await
            .expect("queued fresh")
            .expect("fresh queued");
        assert_eq!(queued.payload, b"fresh-body".to_vec());
        std::fs::remove_dir_all(&dir).ok();
    }
}
