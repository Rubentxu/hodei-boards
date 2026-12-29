//! Audit outbox rows: mapping, idempotent enqueue and pending scan.
//! Enqueue runs on the caller's transaction (`*_on` helpers), so an
//! audit row commits or rolls back with the journal write it belongs to.

use rusqlite::{params, Connection, OptionalExtension};

use super::connection::backend;
use crate::journal::{ActorProvenance, AuditOutboxEvent, AuditOutboxRecord, OpStoreError};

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

pub(super) fn get_audit_on(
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

pub(super) fn enqueue_audit_on(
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

pub(super) fn pending_on(conn: &Connection) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
    // Whole-set read (diagnostics/tests): LIMIT -1 is SQLite's
    // "no limit". Drains use pending_page_on instead (HDB-307).
    pending_page_on(conn, -1, 0)
}

/// One bounded pending page (HDB-307): `LIMIT`/`OFFSET` pushed
/// into SQL so only the page is materialized. Negative limit
/// means no bound (whole-set compatibility path above).
pub(super) fn pending_page_on(
    conn: &Connection,
    limit: i64,
    offset: i64,
) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {AUDIT_COLUMNS} FROM audit_outbox WHERE delivered = 0 ORDER BY seq LIMIT ?1 OFFSET ?2"
        ))
        .map_err(backend)?;
    let rows = stmt
        .query_map(params![limit, offset], row_to_audit)
        .map_err(backend)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(backend)?);
    }
    Ok(out)
}
