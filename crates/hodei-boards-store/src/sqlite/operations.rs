//! Operation rows: record mapping, lookups, queue queries, state
//! updates and operational receipts, plus the shared prepared-to-
//! terminal transition. Every helper runs on the caller's
//! connection or transaction; transaction boundaries stay with
//! the coordinating facade in `super`.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::connection::{backend, poisoned};
use super::leases::check_writer;
use super::SqliteOperationStore;
use crate::journal::{
    attach_payload, OpStoreError, OperationRecord, OperationState, OperationalReceipt,
    QueuedOperation, SourceProfile,
};

const RECORD_COLUMNS: &str = "idempotency_key, source_key, ref_name, payload_hash, profile, \
    state, writer_id, generation, expected_old_ref_value, confirmed_commit, \
    confirmed_ref_value, failure_reason, publication_state";

pub(super) fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<OperationRecord> {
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

pub(super) fn get_op_on(
    conn: &Connection,
    key: &str,
) -> Result<Option<OperationRecord>, OpStoreError> {
    conn.query_row(
        &format!("SELECT {RECORD_COLUMNS} FROM operations WHERE idempotency_key = ?1"),
        params![key],
        row_to_record,
    )
    .optional()
    .map_err(backend)
}

pub(super) fn publication_after_confirm(profile: SourceProfile) -> &'static str {
    match profile {
        SourceProfile::ExternalRemote => "not-applicable",
        SourceProfile::ServiceManaged => "pending",
    }
}

pub(super) fn not_found(key: &str) -> OpStoreError {
    OpStoreError::NotFound {
        key: key.to_string(),
    }
}

pub(super) fn transition(key: &str, state: OperationState) -> OpStoreError {
    OpStoreError::InvalidTransition {
        key: key.to_string(),
        state,
    }
}

pub(super) fn update_op_state(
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

pub(super) fn get_operational_on(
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

impl SqliteOperationStore {
    pub(super) async fn transition_to(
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

pub(super) fn unresolved_on(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
) -> Result<Vec<OperationRecord>, OpStoreError> {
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

pub(super) fn queued_on(
    conn: &Connection,
    idempotency_key: &str,
) -> Result<Option<QueuedOperation>, OpStoreError> {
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

pub(super) fn pending_queue_on(
    conn: &Connection,
    source_key: &str,
    ref_name: &str,
) -> Result<Vec<QueuedOperation>, OpStoreError> {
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
