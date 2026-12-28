//! Operation rows: record mapping, lookups, queue queries, state
//! updates and operational receipts, plus the shared prepared-to-
//! terminal transition. Every helper runs on the caller's
//! connection or transaction; transaction boundaries stay with
//! the coordinating facade in `super`.

use sqlx::{PgConnection, Row};

use super::connection::backend;
use super::leases::check_writer;
use super::PgOperationStore;
use crate::journal::{
    attach_payload, OpStoreError, OperationRecord, OperationState, OperationalReceipt,
    QueuedOperation, SourceProfile,
};

const RECORD_COLUMNS: &str = "idempotency_key, source_key, ref_name, payload_hash, profile, \
    state, writer_id, generation, expected_old_ref_value, confirmed_commit, \
    confirmed_ref_value, failure_reason, publication_state";

fn row_to_record(row: &sqlx::postgres::PgRow) -> OperationRecord {
    OperationRecord {
        idempotency_key: row.get("idempotency_key"),
        source_key: row.get("source_key"),
        ref_name: row.get("ref_name"),
        payload_hash: row.get("payload_hash"),
        profile: SourceProfile::parse(&row.get::<String, _>("profile"))
            .unwrap_or(SourceProfile::ExternalRemote),
        state: OperationState::parse(&row.get::<String, _>("state"))
            .unwrap_or(OperationState::Prepared),
        writer_id: row.get("writer_id"),
        generation: row.get("generation"),
        expected_old_ref_value: row.get("expected_old_ref_value"),
        confirmed_commit: row.get("confirmed_commit"),
        confirmed_ref_value: row.get("confirmed_ref_value"),
        failure_reason: row.get("failure_reason"),
        publication_state: row.get("publication_state"),
    }
}

pub(super) async fn get_op_on(
    conn: &mut PgConnection,
    key: &str,
) -> Result<Option<OperationRecord>, OpStoreError> {
    let row = sqlx::query(&format!(
        "SELECT {RECORD_COLUMNS} FROM operations WHERE idempotency_key = $1"
    ))
    .bind(key)
    .fetch_optional(conn)
    .await
    .map_err(backend)?;
    Ok(row.as_ref().map(row_to_record))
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

pub(super) fn publication_after_confirm(profile: SourceProfile) -> &'static str {
    match profile {
        SourceProfile::ExternalRemote => "not-applicable",
        SourceProfile::ServiceManaged => "pending",
    }
}

pub(super) async fn update_op_state(
    conn: &mut PgConnection,
    record: &OperationRecord,
    state: OperationState,
    confirmed_commit: Option<&str>,
    confirmed_ref: Option<&str>,
    failure_reason: Option<&str>,
    publication_state: &str,
) -> Result<(), OpStoreError> {
    sqlx::query("UPDATE operations SET state = $1, confirmed_commit = $2, confirmed_ref_value = $3, failure_reason = $4, publication_state = $5 WHERE idempotency_key = $6")
        .bind(state.as_str()).bind(confirmed_commit).bind(confirmed_ref).bind(failure_reason).bind(publication_state).bind(&record.idempotency_key)
        .execute(conn).await.map_err(backend)?;
    Ok(())
}

pub(super) async fn get_operational_on(
    conn: &mut PgConnection,
    key: &str,
) -> Result<Option<OperationalReceipt>, OpStoreError> {
    let row = sqlx::query("SELECT idempotency_key, source_key, ref_name, kind, payload_hash, detail FROM operational_receipts WHERE idempotency_key = $1")
        .bind(key).fetch_optional(conn).await.map_err(backend)?;
    Ok(row.map(|r| OperationalReceipt {
        idempotency_key: r.get("idempotency_key"),
        source_key: r.get("source_key"),
        ref_name: r.get("ref_name"),
        kind: r.get("kind"),
        payload_hash: r.get("payload_hash"),
        detail: r.get("detail"),
    }))
}

pub(super) async fn unresolved_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
) -> Result<Vec<OperationRecord>, OpStoreError> {
    let rows = sqlx::query(&format!("SELECT {RECORD_COLUMNS} FROM operations WHERE source_key = $1 AND ref_name = $2 AND state IN ('prepared', 'indeterminate') ORDER BY seq"))
        .bind(source_key).bind(ref_name).fetch_all(conn).await.map_err(backend)?;
    Ok(rows.iter().map(row_to_record).collect())
}

pub(super) async fn queued_on(
    conn: &mut PgConnection,
    idempotency_key: &str,
) -> Result<Option<QueuedOperation>, OpStoreError> {
    let row = sqlx::query(&format!(
        "SELECT {RECORD_COLUMNS}, payload FROM operations WHERE idempotency_key = $1"
    ))
    .bind(idempotency_key)
    .fetch_optional(conn)
    .await
    .map_err(backend)?;
    match row {
        Some(row) => {
            let payload: Option<Vec<u8>> = row.get("payload");
            Ok(Some(attach_payload(row_to_record(&row), payload)?))
        }
        None => Ok(None),
    }
}

pub(super) async fn pending_queue_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
) -> Result<Vec<QueuedOperation>, OpStoreError> {
    let rows = sqlx::query(&format!("SELECT {RECORD_COLUMNS}, payload FROM operations WHERE source_key = $1 AND ref_name = $2 AND state IN ('prepared', 'indeterminate') ORDER BY seq"))
        .bind(source_key).bind(ref_name).fetch_all(conn).await.map_err(backend)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let payload: Option<Vec<u8>> = row.get("payload");
        out.push(attach_payload(row_to_record(row), payload)?);
    }
    Ok(out)
}

impl PgOperationStore {
    pub(super) async fn transition_to(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
        target: OperationState,
    ) -> Result<OperationRecord, OpStoreError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let record = get_op_on(&mut tx, idempotency_key)
            .await?
            .ok_or_else(|| not_found(idempotency_key))?;
        if record.state != OperationState::Prepared {
            return Err(transition(idempotency_key, record.state));
        }
        check_writer(
            &mut tx,
            &record.source_key,
            &record.ref_name,
            writer_id,
            generation,
        )
        .await?;
        update_op_state(
            &mut tx,
            &record,
            target,
            None,
            None,
            Some(reason),
            &record.publication_state,
        )
        .await?;
        tx.commit().await.map_err(backend)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_op_on(&mut conn, idempotency_key)
            .await?
            .ok_or_else(|| not_found(idempotency_key))
    }
}
