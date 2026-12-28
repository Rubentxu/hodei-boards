//! Connection setup: the hosted schema, applied statement by
//! statement over the pool. The facade in `super` keeps the store
//! type and the trait coordination.

use sqlx::PgPool;

use crate::journal::OpStoreError;

const SCHEMA: &str = "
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

pub(super) fn backend(error: impl std::fmt::Display) -> OpStoreError {
    OpStoreError::Backend(error.to_string())
}

pub(super) async fn init_schema(pool: &PgPool) -> Result<(), OpStoreError> {
    // PostgreSQL's extended protocol rejects multi-statement
    // strings, so the schema is applied statement by statement.
    for statement in SCHEMA.split(';') {
        let statement = statement.trim();
        if !statement.is_empty() {
            sqlx::query(statement)
                .execute(pool)
                .await
                .map_err(backend)?;
        }
    }
    Ok(())
}
