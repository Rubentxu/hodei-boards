//! Audit outbox rows: mapping, idempotent enqueue and pending
//! scan. Enqueue runs on the caller's transaction (`*_on`
//! helpers), so an audit row commits or rolls back with the
//! journal write it belongs to.

use sqlx::{PgConnection, Row};

use super::connection::backend;
use crate::journal::{ActorProvenance, AuditOutboxEvent, AuditOutboxRecord, OpStoreError};

const AUDIT_COLUMNS: &str = "event_id, operation_key, action, actor_kind, actor_identity, \
    actor_account, source_key, outcome, confirmed_commit, confirmed_ref_value, \
    delivered, delivery_ref";

fn row_to_audit(row: &sqlx::postgres::PgRow) -> AuditOutboxRecord {
    let kind: String = row.get("actor_kind");
    let identity: String = row.get("actor_identity");
    let account: Option<String> = row.get("actor_account");
    let provenance = match kind.as_str() {
        "verified" => ActorProvenance::Verified {
            actor_hrn: identity,
            account: account.unwrap_or_default(),
        },
        _ => ActorProvenance::ExternalDeclared {
            declared_author: identity,
        },
    };
    AuditOutboxRecord {
        event: AuditOutboxEvent {
            event_id: row.get("event_id"),
            operation_key: row.get("operation_key"),
            action: row.get("action"),
            provenance,
            source_key: row.get("source_key"),
            outcome: row.get("outcome"),
            confirmed_commit: row.get("confirmed_commit"),
            confirmed_ref_value: row.get("confirmed_ref_value"),
        },
        delivered: row.get("delivered"),
        delivery_ref: row.get("delivery_ref"),
    }
}

pub(super) async fn get_audit_on(
    conn: &mut PgConnection,
    event_id: &str,
) -> Result<Option<AuditOutboxRecord>, OpStoreError> {
    let row = sqlx::query(&format!(
        "SELECT {AUDIT_COLUMNS} FROM audit_outbox WHERE event_id = $1"
    ))
    .bind(event_id)
    .fetch_optional(conn)
    .await
    .map_err(backend)?;
    Ok(row.as_ref().map(row_to_audit))
}

pub(super) async fn enqueue_audit_on(
    conn: &mut PgConnection,
    event: &AuditOutboxEvent,
) -> Result<AuditOutboxRecord, OpStoreError> {
    if let Some(existing) = get_audit_on(conn, &event.event_id).await? {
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
    sqlx::query("INSERT INTO audit_outbox (event_id, operation_key, action, actor_kind, actor_identity, actor_account, source_key, outcome, confirmed_commit, confirmed_ref_value) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)")
        .bind(&event.event_id).bind(&event.operation_key).bind(&event.action).bind(event.provenance.kind())
        .bind(event.provenance.identity()).bind(account).bind(&event.source_key).bind(&event.outcome)
        .bind(&event.confirmed_commit).bind(&event.confirmed_ref_value)
        .execute(&mut *conn).await.map_err(backend)?;
    get_audit_on(conn, &event.event_id)
        .await?
        .ok_or_else(|| OpStoreError::Backend("audit row vanished".to_string()))
}

pub(super) async fn pending_on(
    conn: &mut PgConnection,
) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
    // Whole-set read (diagnostics/tests). Drains use
    // pending_page_on instead (HDB-307). PostgreSQL rejects a
    // negative LIMIT, so the unbounded read keeps its own query.
    let rows = sqlx::query(&format!(
        "SELECT {AUDIT_COLUMNS} FROM audit_outbox WHERE delivered = FALSE ORDER BY seq"
    ))
    .fetch_all(conn)
    .await
    .map_err(backend)?;
    Ok(rows.iter().map(row_to_audit).collect())
}

/// One bounded pending page (HDB-307): `LIMIT`/`OFFSET` pushed
/// into SQL so only the page is materialized. Callers pass a
/// non-negative limit (the trait slice bounds it).
pub(super) async fn pending_page_on(
    conn: &mut PgConnection,
    limit: i64,
    offset: i64,
) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
    let rows = sqlx::query(&format!(
        "SELECT {AUDIT_COLUMNS} FROM audit_outbox WHERE delivered = FALSE ORDER BY seq LIMIT $1 OFFSET $2"
    ))
    .bind(limit)
    .bind(offset)
    .fetch_all(conn)
    .await
    .map_err(backend)?;
    Ok(rows.iter().map(row_to_audit).collect())
}
