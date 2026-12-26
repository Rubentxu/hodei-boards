//! Local Hodei profile: SQLite persistence for operational state.
//!
//! The database file lives in a dedicated operational state directory,
//! never inside the canonical `backlog/` tree: losing it loses only
//! derived/operational state, which reconciliation and projection
//! rebuilds can reconstruct from confirmed Git revisions. SQLite here
//! is a single-host file store: its locking coordinates writers on one
//! machine and is never presented as distributed fencing.

use std::path::{Component, Path};
use std::sync::Mutex;

use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::journal::{
    attach_payload, canonical_source_key, check_prepare_identity, payload_hash, ActorProvenance,
    AuditOutboxEvent, AuditOutboxRecord, ConfirmOperation, ObservedOutcome, OpStoreError,
    OperationRecord, OperationState, OperationStore, OperationalReceipt, OperationalReceiptInput,
    PrepareOperation, ProjectionEntry, ProjectionHead, QueuedOperation, RebuildProjection,
    SourceProfile, WriterLease, MAX_REF_LEN,
};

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

/// Local SQLite operation store.
pub struct SqliteOperationStore {
    pub(crate) conn: Mutex<Connection>,
}

impl std::fmt::Debug for SqliteOperationStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SqliteOperationStore")
    }
}

impl SqliteOperationStore {
    /// Opens (creating when needed) the operational database at `path`.
    ///
    /// `path` must sit outside the canonical tree: any `backlog` path
    /// component is rejected with `InsideCanonicalTree`.
    pub fn open_local(path: &Path) -> Result<Self, OpStoreError> {
        if path
            .components()
            .any(|component| matches!(component, Component::Normal(name) if name == "backlog"))
        {
            return Err(OpStoreError::InsideCanonicalTree(path.to_path_buf()));
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(backend)?;
            }
        }
        let conn = Connection::open(path).map_err(backend)?;
        Self::from_connection(conn)
    }

    /// Creates an empty in-memory store (tests and ephemeral composition).
    pub fn in_memory() -> Result<Self, OpStoreError> {
        let conn = Connection::open_in_memory().map_err(backend)?;
        Self::from_connection(conn)
    }

    fn from_connection(mut conn: Connection) -> Result<Self, OpStoreError> {
        // Cross-process opens and immediate transactions wait for
        // the holder instead of failing with a locked database.
        // The busy timeout covers ordinary write contention; the
        // journal-mode switch on a brand-new file can still answer
        // "locked" immediately, so schema setup retries briefly.
        // Every step is idempotent, which makes the retry safe.
        conn.busy_timeout(std::time::Duration::from_millis(30_000))
            .map_err(backend)?;
        let mut attempt = 0_u32;
        loop {
            attempt += 1;
            match init_schema(&mut conn) {
                Ok(()) => break,
                Err(error) if is_lock_error(&error) && attempt < 100 => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
    fn acquire_writer_once(
        conn: &mut Connection,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        expected: &Option<WriterLease>,
        lease_expires_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError> {
        // BEGIN IMMEDIATE serializes cross-process acquisition: the
        // snapshot compare and the update commit atomically, so a
        // concurrent winner is observed (and refused) inside this
        // transaction instead of being overwritten.
        let tx: Transaction<'_> = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        let current = lease_on(&tx, &source_key, ref_name)?;
        if current != *expected {
            return Err(crate::journal::lease_contended(current.as_ref()));
        }
        if let Some(lease) = current {
            if lease.writer_id == writer_id {
                tx.execute(
                    "UPDATE writer_leases SET lease_expires_at_unix = ?1 \
                     WHERE source_key = ?2 AND ref_name = ?3 AND writer_id = ?4 \
                     AND generation = ?5 AND lease_expires_at_unix = ?6",
                    params![
                        lease_expires_at_unix,
                        source_key,
                        ref_name,
                        lease.writer_id,
                        lease.generation,
                        lease.lease_expires_at_unix
                    ],
                )
                .map_err(backend)?;
                tx.commit().map_err(backend)?;
                return Ok(WriterLease {
                    lease_expires_at_unix,
                    ..lease
                });
            }
            let count: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM operations WHERE source_key = ?1 AND ref_name = ?2 \
                 AND state IN ('prepared', 'indeterminate')",
                    params![source_key, ref_name],
                    |row| row.get(0),
                )
                .map_err(backend)?;
            if count > 0 {
                return Err(OpStoreError::UnresolvedEffects {
                    count: count as usize,
                });
            }
            let generation = lease.generation + 1;
            let updated = tx
                .execute(
                    "UPDATE writer_leases SET writer_id = ?1, generation = ?2, \
                     lease_expires_at_unix = ?3 \
                     WHERE source_key = ?4 AND ref_name = ?5 AND writer_id = ?6 \
                     AND generation = ?7 AND lease_expires_at_unix = ?8",
                    params![
                        writer_id,
                        generation,
                        lease_expires_at_unix,
                        source_key,
                        ref_name,
                        lease.writer_id,
                        lease.generation,
                        lease.lease_expires_at_unix
                    ],
                )
                .map_err(backend)?;
            if updated != 1 {
                return Err(crate::journal::lease_contended(Some(&lease)));
            }
            tx.commit().map_err(backend)?;
            return Ok(WriterLease {
                source_key: source_key.to_string(),
                ref_name: ref_name.to_string(),
                writer_id: writer_id.to_string(),
                generation,
                lease_expires_at_unix,
            });
        }
        tx.execute(
            "INSERT INTO writer_leases (source_key, ref_name, writer_id, generation, lease_expires_at_unix) \
             VALUES (?1, ?2, ?3, 1, ?4)",
            params![source_key, ref_name, writer_id, lease_expires_at_unix],
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
        Ok(WriterLease {
            source_key: source_key.to_string(),
            ref_name: ref_name.to_string(),
            writer_id: writer_id.to_string(),
            generation: 1,
            lease_expires_at_unix,
        })
    }
}

fn init_schema(conn: &mut Connection) -> Result<(), OpStoreError> {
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

fn is_lock_error(error: &OpStoreError) -> bool {
    error.to_string().contains("database is locked")
        || error.to_string().contains("database table is locked")
}

/// Adds the durable lease expiry column to databases created
/// before it existed; pre-existing rows read as unknown expiry (0).
fn migrate_writer_leases(conn: &Connection) -> Result<(), OpStoreError> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(writer_leases)")
        .map_err(backend)?;
    let columns = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(backend)?;
    let has_expiry = columns
        .filter_map(Result::ok)
        .any(|name| name == "lease_expires_at_unix");
    drop(stmt);
    if !has_expiry {
        conn.execute(
            "ALTER TABLE writer_leases ADD COLUMN lease_expires_at_unix \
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

const RECORD_COLUMNS: &str = "idempotency_key, source_key, ref_name, payload_hash, profile, \
    state, writer_id, generation, expected_old_ref_value, confirmed_commit, \
    confirmed_ref_value, failure_reason, publication_state";

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<OperationRecord> {
    Ok(OperationRecord {
        idempotency_key: row.get(0)?,
        source_key: row.get(1)?,
        ref_name: row.get(2)?,
        payload_hash: row.get(3)?,
        profile: SourceProfile::parse(&row.get::<_, String>(4)?).ok_or_else(|| {
            rusqlite::Error::InvalidColumnType(
                4,
                "profile".to_string(),
                rusqlite::types::Type::Text,
            )
        })?,
        state: OperationState::parse(&row.get::<_, String>(5)?).ok_or_else(|| {
            rusqlite::Error::InvalidColumnType(5, "state".to_string(), rusqlite::types::Type::Text)
        })?,
        writer_id: row.get(6)?,
        generation: row.get(7)?,
        expected_old_ref_value: row.get(8)?,
        confirmed_commit: row.get(9)?,
        confirmed_ref_value: row.get(10)?,
        failure_reason: row.get(11)?,
        publication_state: row.get(12)?,
    })
}

fn get_op_on(conn: &Connection, key: &str) -> Result<Option<OperationRecord>, OpStoreError> {
    conn.query_row(
        &format!("SELECT {RECORD_COLUMNS} FROM operations WHERE idempotency_key = ?1"),
        params![key],
        row_to_record,
    )
    .optional()
    .map_err(backend)
}

fn lease_on(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<WriterLease>, OpStoreError> {
    conn.query_row(
        "SELECT source_key, ref_name, writer_id, generation, lease_expires_at_unix \
         FROM writer_leases WHERE source_key = ?1 AND ref_name = ?2",
        params![source_key, ref_name],
        |row| {
            Ok(WriterLease {
                source_key: row.get(0)?,
                ref_name: row.get(1)?,
                writer_id: row.get(2)?,
                generation: row.get(3)?,
                lease_expires_at_unix: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(backend)
}

fn head_on(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<String>, OpStoreError> {
    conn.query_row(
        "SELECT ref_value FROM confirmed_heads WHERE source_key = ?1 AND ref_name = ?2",
        params![source_key, ref_name],
        |row| row.get(0),
    )
    .optional()
    .map_err(backend)
}

/// Fencing check: the presented writer/generation must be the current lease.
fn check_writer(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
    writer_id: &str,
    generation: i64,
) -> Result<(), OpStoreError> {
    match lease_on(conn, source_key, ref_name)? {
        None => Err(OpStoreError::NoWriter {
            source_key: source_key.to_string(),
            ref_name: ref_name.to_string(),
        }),
        Some(lease) if lease.writer_id == writer_id && lease.generation == generation => Ok(()),
        Some(lease) => Err(OpStoreError::StaleGeneration {
            current: lease.generation,
            presented: generation,
        }),
    }
}

fn publication_after_confirm(profile: SourceProfile) -> &'static str {
    match profile {
        SourceProfile::ExternalRemote => "not-applicable",
        SourceProfile::ServiceManaged => "pending",
    }
}

const AUDIT_COLUMNS: &str = "event_id, operation_key, action, actor_kind, actor_identity, \
    actor_account, source_key, outcome, confirmed_commit, confirmed_ref_value, \
    delivered, delivery_ref";

fn row_to_audit(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuditOutboxRecord> {
    let kind: String = row.get(3)?;
    let identity: String = row.get(4)?;
    let account: Option<String> = row.get(5)?;
    let provenance = match kind.as_str() {
        "verified" => ActorProvenance::Verified {
            actor_hrn: identity,
            account: account.unwrap_or_default(),
        },
        _ => ActorProvenance::ExternalDeclared {
            declared_author: identity,
        },
    };
    let delivered_int: i64 = row.get(10)?;
    Ok(AuditOutboxRecord {
        event: AuditOutboxEvent {
            event_id: row.get(0)?,
            operation_key: row.get(1)?,
            action: row.get(2)?,
            provenance,
            source_key: row.get(6)?,
            outcome: row.get(7)?,
            confirmed_commit: row.get(8)?,
            confirmed_ref_value: row.get(9)?,
        },
        delivered: delivered_int != 0,
        delivery_ref: row.get(11)?,
    })
}

fn get_audit_on(
    conn: &Connection,
    event_id: &str,
) -> Result<Option<AuditOutboxRecord>, OpStoreError> {
    conn.query_row(
        &format!("SELECT {AUDIT_COLUMNS} FROM audit_outbox WHERE event_id = ?1"),
        params![event_id],
        row_to_audit,
    )
    .optional()
    .map_err(backend)
}

fn enqueue_audit_on(
    conn: &Connection,
    event: &AuditOutboxEvent,
) -> Result<AuditOutboxRecord, OpStoreError> {
    if let Some(existing) = get_audit_on(conn, &event.event_id)? {
        if existing.event == *event {
            return Ok(existing);
        }
        return Err(OpStoreError::PayloadMismatch {
            key: event.event_id.clone(),
        });
    }
    let account = match &event.provenance {
        ActorProvenance::Verified { account, .. } => Some(account.clone()),
        ActorProvenance::ExternalDeclared { .. } => None,
    };
    conn.execute(
        "INSERT INTO audit_outbox (event_id, operation_key, action, actor_kind, \
         actor_identity, actor_account, source_key, outcome, confirmed_commit, \
         confirmed_ref_value) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            event.event_id,
            event.operation_key,
            event.action,
            event.provenance.kind(),
            event.provenance.identity(),
            account,
            event.source_key,
            event.outcome,
            event.confirmed_commit,
            event.confirmed_ref_value,
        ],
    )
    .map_err(backend)?;
    get_audit_on(conn, &event.event_id)?
        .ok_or_else(|| OpStoreError::Backend("audit row vanished".to_string()))
}

fn not_found(key: &str) -> OpStoreError {
    OpStoreError::NotFound {
        key: key.to_string(),
    }
}

fn transition(key: &str, state: OperationState) -> OpStoreError {
    OpStoreError::InvalidTransition {
        key: key.to_string(),
        state,
    }
}

fn update_op_state(
    conn: &Connection,
    record: &OperationRecord,
    state: OperationState,
    confirmed_commit: Option<&str>,
    confirmed_ref: Option<&str>,
    failure_reason: Option<&str>,
    publication_state: &str,
) -> Result<(), OpStoreError> {
    conn.execute(
        "UPDATE operations SET state = ?1, confirmed_commit = ?2, confirmed_ref_value = ?3, \
         failure_reason = ?4, publication_state = ?5 WHERE idempotency_key = ?6",
        params![
            state.as_str(),
            confirmed_commit,
            confirmed_ref,
            failure_reason,
            publication_state,
            record.idempotency_key,
        ],
    )
    .map_err(backend)?;
    Ok(())
}

#[async_trait]
impl OperationStore for SqliteOperationStore {
    async fn prepare_and_enqueue_audit(
        &self,
        request: PrepareOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError> {
        let source_key = request.validate()?;
        if let Some(event) = &audit {
            event.validate()?;
        }
        let hash = payload_hash(&request.payload);
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        if let Some(existing) = get_op_on(&tx, &request.idempotency_key)? {
            check_prepare_identity(&existing, &request, &source_key, &hash)?;
            if let Some(event) = &audit {
                enqueue_audit_on(&tx, event)?;
            }
            tx.commit().map_err(backend)?;
            return Ok(existing);
        }
        check_writer(
            &tx,
            &source_key,
            &request.ref_name,
            &request.writer_id,
            request.generation,
        )?;
        // The operation row and its conserved payload body commit in
        // this same transaction: a kill mid-save rolls both back, so
        // after a restart either the whole queued operation (body and
        // destination) is recoverable or none of it exists.
        let inserted = tx.execute(
            "INSERT INTO operations (idempotency_key, source_key, ref_name, payload_hash, \
             payload, profile, state, writer_id, generation, expected_old_ref_value, \
             publication_state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'prepared', ?7, ?8, ?9, \
             'not-applicable')",
            params![
                request.idempotency_key,
                source_key,
                request.ref_name,
                hash,
                request.payload,
                request.profile.as_str(),
                request.writer_id,
                request.generation,
                request.expected_old_ref_value,
            ],
        );
        if let Err(insert_err) = inserted {
            // A writer on another connection may have won the identity
            // race between the lookup above and this insert: roll back
            // and replay the stored record instead of leaking the raw
            // constraint failure, exactly like a sequential replay.
            tx.rollback().map_err(backend)?;
            let tx = conn.transaction().map_err(backend)?;
            let Some(existing) = get_op_on(&tx, &request.idempotency_key)? else {
                return Err(backend(insert_err));
            };
            check_prepare_identity(&existing, &request, &source_key, &hash)?;
            if let Some(event) = &audit {
                enqueue_audit_on(&tx, event)?;
            }
            tx.commit().map_err(backend)?;
            return Ok(existing);
        }
        if let Some(event) = &audit {
            enqueue_audit_on(&tx, event)?;
        }
        tx.commit().map_err(backend)?;
        get_op_on(&conn, &request.idempotency_key)?
            .ok_or_else(|| not_found(&request.idempotency_key))
    }

    async fn get(&self, idempotency_key: &str) -> Result<Option<OperationRecord>, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        get_op_on(&conn, idempotency_key)
    }

    async fn receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<crate::journal::Receipt, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        let record =
            get_op_on(&conn, idempotency_key)?.ok_or_else(|| not_found(idempotency_key))?;
        Ok((&record).into())
    }

    async fn confirm_and_enqueue_audit(
        &self,
        confirmation: ConfirmOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError> {
        confirmation.validate()?;
        if let Some(event) = &audit {
            event.validate()?;
        }
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        let record = get_op_on(&tx, &confirmation.idempotency_key)?
            .ok_or_else(|| not_found(&confirmation.idempotency_key))?;
        if record.state == OperationState::Confirmed {
            let same = record.confirmed_commit.as_deref()
                == Some(confirmation.confirmed_commit.as_str())
                && record.confirmed_ref_value.as_deref()
                    == Some(confirmation.confirmed_ref_value.as_str())
                && record.writer_id == confirmation.writer_id
                && record.generation == confirmation.generation;
            if !same {
                return Err(transition(&confirmation.idempotency_key, record.state));
            }
            if let Some(event) = &audit {
                enqueue_audit_on(&tx, event)?;
            }
            tx.commit().map_err(backend)?;
            return Ok(record);
        }
        if record.state != OperationState::Prepared {
            return Err(transition(&confirmation.idempotency_key, record.state));
        }
        check_writer(
            &tx,
            &record.source_key,
            &record.ref_name,
            &confirmation.writer_id,
            confirmation.generation,
        )?;
        // Re-read under the writer check above before writing: the
        // record read at transaction start may already be stale.
        let record = get_op_on(&tx, &confirmation.idempotency_key)?
            .ok_or_else(|| not_found(&confirmation.idempotency_key))?;
        if record.state == OperationState::Confirmed {
            let same = record.confirmed_commit.as_deref()
                == Some(confirmation.confirmed_commit.as_str())
                && record.confirmed_ref_value.as_deref()
                    == Some(confirmation.confirmed_ref_value.as_str())
                && record.writer_id == confirmation.writer_id
                && record.generation == confirmation.generation;
            if !same {
                return Err(transition(&confirmation.idempotency_key, record.state));
            }
            if let Some(event) = &audit {
                enqueue_audit_on(&tx, event)?;
            }
            tx.commit().map_err(backend)?;
            return Ok(record);
        }
        if record.state != OperationState::Prepared {
            return Err(transition(&confirmation.idempotency_key, record.state));
        }
        if record.writer_id != confirmation.writer_id
            || record.generation != confirmation.generation
        {
            return Err(OpStoreError::StaleGeneration {
                current: lease_on(&tx, &record.source_key, &record.ref_name)?
                    .map_or(0, |l| l.generation),
                presented: confirmation.generation,
            });
        }
        if confirmation.expected_old_ref_value != record.expected_old_ref_value {
            return Err(OpStoreError::StaleRef {
                current: head_on(&tx, &record.source_key, &record.ref_name)?,
            });
        }
        let head = head_on(&tx, &record.source_key, &record.ref_name)?;
        if head != record.expected_old_ref_value {
            return Err(OpStoreError::StaleRef { current: head });
        }
        let publication = publication_after_confirm(record.profile);
        update_op_state(
            &tx,
            &record,
            OperationState::Confirmed,
            Some(&confirmation.confirmed_commit),
            Some(&confirmation.confirmed_ref_value),
            None,
            publication,
        )?;
        tx.execute(
            "INSERT INTO confirmed_heads (source_key, ref_name, ref_value, confirmed_commit) \
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(source_key, ref_name) DO UPDATE SET \
             ref_value = excluded.ref_value, confirmed_commit = excluded.confirmed_commit",
            params![
                record.source_key,
                record.ref_name,
                confirmation.confirmed_ref_value,
                confirmation.confirmed_commit
            ],
        )
        .map_err(backend)?;
        if let Some(event) = &audit {
            enqueue_audit_on(&tx, event)?;
        }
        tx.commit().map_err(backend)?;
        get_op_on(&conn, &confirmation.idempotency_key)?
            .ok_or_else(|| not_found(&confirmation.idempotency_key))
    }

    async fn fail(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError> {
        self.transition_to(
            idempotency_key,
            writer_id,
            generation,
            reason,
            OperationState::Failed,
        )
        .await
    }

    async fn mark_indeterminate(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError> {
        self.transition_to(
            idempotency_key,
            writer_id,
            generation,
            reason,
            OperationState::Indeterminate,
        )
        .await
    }

    async fn reconcile(
        &self,
        idempotency_key: &str,
        observed: ObservedOutcome,
    ) -> Result<OperationRecord, OpStoreError> {
        if let ObservedOutcome::Present {
            confirmed_commit,
            confirmed_ref_value,
        } = &observed
        {
            crate::journal::check_ref_value(confirmed_commit, "confirmedCommit")?;
            crate::journal::check_ref_value(confirmed_ref_value, "confirmedRefValue")?;
        }
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        let record = get_op_on(&tx, idempotency_key)?.ok_or_else(|| not_found(idempotency_key))?;
        match (&observed, record.state) {
            (
                ObservedOutcome::Present {
                    confirmed_commit,
                    confirmed_ref_value,
                },
                OperationState::Confirmed,
            ) => {
                if record.confirmed_commit.as_deref() == Some(confirmed_commit.as_str())
                    && record.confirmed_ref_value.as_deref() == Some(confirmed_ref_value.as_str())
                {
                    tx.commit().map_err(backend)?;
                    return Ok(record);
                }
                return Err(transition(idempotency_key, record.state));
            }
            (ObservedOutcome::Absent, OperationState::Failed) => {
                tx.commit().map_err(backend)?;
                return Ok(record);
            }
            (ObservedOutcome::Present { .. }, OperationState::Failed)
            | (ObservedOutcome::Absent, OperationState::Confirmed) => {
                return Err(transition(idempotency_key, record.state));
            }
            _ => {}
        }
        match observed {
            ObservedOutcome::Present {
                confirmed_commit,
                confirmed_ref_value,
            } => {
                let publication = publication_after_confirm(record.profile);
                update_op_state(
                    &tx,
                    &record,
                    OperationState::Confirmed,
                    Some(&confirmed_commit),
                    Some(&confirmed_ref_value),
                    None,
                    publication,
                )?;
                tx.execute(
                    "INSERT INTO confirmed_heads (source_key, ref_name, ref_value, confirmed_commit) \
                     VALUES (?1, ?2, ?3, ?4) ON CONFLICT(source_key, ref_name) DO UPDATE SET \
                     ref_value = excluded.ref_value, confirmed_commit = excluded.confirmed_commit",
                    params![record.source_key, record.ref_name, confirmed_ref_value, confirmed_commit],
                )
                .map_err(backend)?;
            }
            ObservedOutcome::Absent => {
                let reason = record
                    .failure_reason
                    .clone()
                    .unwrap_or_else(|| "absent-on-reconciliation".to_string());
                update_op_state(
                    &tx,
                    &record,
                    OperationState::Failed,
                    None,
                    None,
                    Some(&reason),
                    &record.publication_state,
                )?;
            }
        }
        tx.commit().map_err(backend)?;
        get_op_on(&conn, idempotency_key)?.ok_or_else(|| not_found(idempotency_key))
    }

    async fn acquire_writer(
        &self,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        expected: Option<WriterLease>,
        lease_expires_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        crate::journal::check_ref_value(ref_name, "refName")?;
        crate::journal::check_actor(writer_id, "writerId")?;
        crate::journal::check_expected_lease(&expected, &source_key, ref_name)?;
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        // A winner's commit on a busy single-host disk can outlast
        // one busy-timeout wait; retry the whole CAS a few times on
        // lock errors so the loser observes the committed lease
        // (and loses with LeaseContended) instead of a backend
        // failure. The snapshot compare runs again per attempt.
        let mut attempt = 0_u32;
        loop {
            attempt += 1;
            match Self::acquire_writer_once(
                &mut conn,
                &source_key,
                ref_name,
                writer_id,
                &expected,
                lease_expires_at_unix,
            ) {
                Ok(lease) => return Ok(lease),
                Err(error) if is_lock_error(&error) && attempt < 6 => {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn current_writer(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<WriterLease>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        lease_on(&conn, &source_key, ref_name)
    }

    async fn unresolved(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<OperationRecord>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RECORD_COLUMNS} FROM operations WHERE source_key = ?1 \
                      AND ref_name = ?2 AND state IN ('prepared', 'indeterminate') ORDER BY seq"
            ))
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![source_key, ref_name], row_to_record)
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(backend)?);
        }
        Ok(out)
    }

    async fn queued(&self, idempotency_key: &str) -> Result<Option<QueuedOperation>, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        let row = conn
            .query_row(
                &format!(
                    "SELECT {RECORD_COLUMNS}, payload FROM operations \
                     WHERE idempotency_key = ?1"
                ),
                params![idempotency_key],
                |row| Ok((row_to_record(row)?, row.get::<_, Option<Vec<u8>>>(13)?)),
            )
            .optional()
            .map_err(backend)?;
        match row {
            Some((record, payload)) => Ok(Some(attach_payload(record, payload)?)),
            None => Ok(None),
        }
    }

    async fn pending_queue(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<QueuedOperation>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RECORD_COLUMNS}, payload FROM operations WHERE source_key = ?1 \
                      AND ref_name = ?2 AND state IN ('prepared', 'indeterminate') ORDER BY seq"
            ))
            .map_err(backend)?;
        let rows = stmt
            .query_map(params![source_key, ref_name], |row| {
                Ok((row_to_record(row)?, row.get::<_, Option<Vec<u8>>>(13)?))
            })
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            let (record, payload) = row.map_err(backend)?;
            out.push(attach_payload(record, payload)?);
        }
        Ok(out)
    }

    async fn confirmed_head(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<String>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        head_on(&conn, &source_key, ref_name)
    }

    async fn mark_published(&self, idempotency_key: &str) -> Result<OperationRecord, OpStoreError> {
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        let record = get_op_on(&tx, idempotency_key)?.ok_or_else(|| not_found(idempotency_key))?;
        if record.state != OperationState::Confirmed
            || record.profile != SourceProfile::ServiceManaged
        {
            return Err(transition(idempotency_key, record.state));
        }
        update_op_state(
            &tx,
            &record,
            OperationState::Confirmed,
            record.confirmed_commit.as_deref(),
            record.confirmed_ref_value.as_deref(),
            None,
            "published",
        )?;
        tx.commit().map_err(backend)?;
        get_op_on(&conn, idempotency_key)?.ok_or_else(|| not_found(idempotency_key))
    }

    async fn record_operational_receipt(
        &self,
        input: OperationalReceiptInput,
    ) -> Result<OperationalReceipt, OpStoreError> {
        crate::journal::check_key(&input.idempotency_key, "idempotencyKey")?;
        let source_key = canonical_source_key(&input.source_key)?;
        crate::journal::check_ref_value(&input.ref_name, "refName")?;
        if input.kind.is_empty() || input.kind.len() > 256 {
            return Err(OpStoreError::InvalidInput("receiptKind"));
        }
        let hash = payload_hash(&input.payload);
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        let existing = get_operational_on(&tx, &input.idempotency_key)?;
        if let Some(existing) = existing {
            if existing.payload_hash == hash
                && existing.source_key == source_key
                && existing.ref_name == input.ref_name
                && existing.kind == input.kind
                && existing.detail == input.detail
            {
                tx.commit().map_err(backend)?;
                return Ok(existing);
            }
            return Err(OpStoreError::PayloadMismatch {
                key: input.idempotency_key.clone(),
            });
        }
        tx.execute(
            "INSERT INTO operational_receipts (idempotency_key, source_key, ref_name, kind, payload_hash, detail) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![input.idempotency_key, source_key, input.ref_name, input.kind, hash, input.detail],
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
        get_operational_on(&conn, &input.idempotency_key)?
            .ok_or_else(|| not_found(&input.idempotency_key))
    }

    async fn operational_receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<OperationalReceipt>, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        get_operational_on(&conn, idempotency_key)
    }

    async fn rebuild_projection(
        &self,
        rebuild: RebuildProjection,
    ) -> Result<ProjectionHead, OpStoreError> {
        let source_key = canonical_source_key(&rebuild.source_key)?;
        crate::journal::check_ref_value(&rebuild.ref_name, "refName")?;
        crate::journal::check_ref_value(&rebuild.confirmed_commit, "confirmedCommit")?;
        crate::journal::check_ref_value(&rebuild.confirmed_ref_value, "confirmedRefValue")?;
        for entry in &rebuild.entries {
            if entry.item_id.is_empty() || entry.item_id.len() > 512 {
                return Err(OpStoreError::InvalidInput("projectionItemId"));
            }
        }
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        let confirmed: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE source_key = ?1 AND ref_name = ?2 \
             AND state = 'confirmed' AND confirmed_commit = ?3 AND confirmed_ref_value = ?4",
                params![
                    source_key,
                    rebuild.ref_name,
                    rebuild.confirmed_commit,
                    rebuild.confirmed_ref_value
                ],
                |row| row.get(0),
            )
            .map_err(backend)?;
        if confirmed == 0 {
            return Err(OpStoreError::StaleRef {
                current: head_on(&tx, &source_key, &rebuild.ref_name)?,
            });
        }
        tx.execute(
            "DELETE FROM projection_entries WHERE source_key = ?1 AND ref_name = ?2",
            params![source_key, rebuild.ref_name],
        )
        .map_err(backend)?;
        tx.execute(
            "INSERT INTO projection_heads (source_key, ref_name, confirmed_commit, confirmed_ref_value) \
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(source_key, ref_name) DO UPDATE SET \
             confirmed_commit = excluded.confirmed_commit, confirmed_ref_value = excluded.confirmed_ref_value",
            params![source_key, rebuild.ref_name, rebuild.confirmed_commit, rebuild.confirmed_ref_value],
        )
        .map_err(backend)?;
        for (ord, entry) in rebuild.entries.iter().enumerate() {
            tx.execute(
                "INSERT INTO projection_entries (source_key, ref_name, ord, item_id, content) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![source_key, rebuild.ref_name, ord as i64, entry.item_id, entry.content],
            )
            .map_err(backend)?;
        }
        tx.commit().map_err(backend)?;
        Ok(ProjectionHead {
            source_key,
            ref_name: rebuild.ref_name,
            confirmed_commit: rebuild.confirmed_commit,
            confirmed_ref_value: rebuild.confirmed_ref_value,
            entries: rebuild.entries,
        })
    }

    async fn projection(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<ProjectionHead>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        projection_on(&conn, &source_key, ref_name)
    }

    async fn clear_projection(&self, source_key: &str, ref_name: &str) -> Result<(), OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        tx.execute(
            "DELETE FROM projection_entries WHERE source_key = ?1 AND ref_name = ?2",
            params![source_key, ref_name],
        )
        .map_err(backend)?;
        tx.execute(
            "DELETE FROM projection_heads WHERE source_key = ?1 AND ref_name = ?2",
            params![source_key, ref_name],
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
        Ok(())
    }

    async fn enqueue_audit(
        &self,
        event: AuditOutboxEvent,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        event.validate()?;
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        let record = enqueue_audit_on(&tx, &event)?;
        tx.commit().map_err(backend)?;
        Ok(record)
    }

    async fn pending_audit(&self) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {AUDIT_COLUMNS} FROM audit_outbox WHERE delivered = 0 ORDER BY seq"
            ))
            .map_err(backend)?;
        let rows = stmt.query_map([], row_to_audit).map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(backend)?);
        }
        Ok(out)
    }

    async fn audit_event(&self, event_id: &str) -> Result<Option<AuditOutboxRecord>, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        get_audit_on(&conn, event_id)
    }

    async fn mark_audit_delivered(
        &self,
        event_id: &str,
        delivery_ref: &str,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        if delivery_ref.is_empty() || delivery_ref.len() > MAX_REF_LEN {
            return Err(OpStoreError::InvalidInput("deliveryRef"));
        }
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        let existing = get_audit_on(&tx, event_id)?.ok_or_else(|| not_found(event_id))?;
        if existing.delivered {
            tx.commit().map_err(backend)?;
            return Ok(existing);
        }
        tx.execute(
            "UPDATE audit_outbox SET delivered = 1, delivery_ref = ?1 WHERE event_id = ?2",
            params![delivery_ref, event_id],
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
        get_audit_on(&conn, event_id)?.ok_or_else(|| not_found(event_id))
    }
}

fn get_operational_on(
    conn: &Connection,
    key: &str,
) -> Result<Option<OperationalReceipt>, OpStoreError> {
    conn.query_row(
        "SELECT idempotency_key, source_key, ref_name, kind, payload_hash, detail \
         FROM operational_receipts WHERE idempotency_key = ?1",
        params![key],
        |row| {
            Ok(OperationalReceipt {
                idempotency_key: row.get(0)?,
                source_key: row.get(1)?,
                ref_name: row.get(2)?,
                kind: row.get(3)?,
                payload_hash: row.get(4)?,
                detail: row.get(5)?,
            })
        },
    )
    .optional()
    .map_err(backend)
}

fn projection_on(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<ProjectionHead>, OpStoreError> {
    let head = conn.query_row(
        "SELECT confirmed_commit, confirmed_ref_value FROM projection_heads WHERE source_key = ?1 AND ref_name = ?2",
        params![source_key, ref_name],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )
    .optional()
    .map_err(backend)?;
    let Some((confirmed_commit, confirmed_ref_value)) = head else {
        return Ok(None);
    };
    let mut stmt = conn.prepare("SELECT item_id, content FROM projection_entries WHERE source_key = ?1 AND ref_name = ?2 ORDER BY ord").map_err(backend)?;
    let rows = stmt
        .query_map(params![source_key, ref_name], |row| {
            Ok(ProjectionEntry {
                item_id: row.get(0)?,
                content: row.get(1)?,
            })
        })
        .map_err(backend)?;
    let mut entries = Vec::new();
    for row in rows {
        entries.push(row.map_err(backend)?);
    }
    Ok(Some(ProjectionHead {
        source_key: source_key.to_string(),
        ref_name: ref_name.to_string(),
        confirmed_commit,
        confirmed_ref_value,
        entries,
    }))
}

impl SqliteOperationStore {
    async fn transition_to(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
        target: OperationState,
    ) -> Result<OperationRecord, OpStoreError> {
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn.transaction().map_err(backend)?;
        let record = get_op_on(&tx, idempotency_key)?.ok_or_else(|| not_found(idempotency_key))?;
        if record.state != OperationState::Prepared {
            return Err(transition(idempotency_key, record.state));
        }
        check_writer(
            &tx,
            &record.source_key,
            &record.ref_name,
            writer_id,
            generation,
        )?;
        update_op_state(
            &tx,
            &record,
            target,
            None,
            None,
            Some(reason),
            &record.publication_state,
        )?;
        tx.commit().map_err(backend)?;
        get_op_on(&conn, idempotency_key)?.ok_or_else(|| not_found(idempotency_key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::SourceProfile;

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
