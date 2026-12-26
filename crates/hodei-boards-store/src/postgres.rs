//! Hosted PostgreSQL profile for the operation store.
//!
//! Implements the same [`crate::journal::OperationStore`] contract as
//! the local SQLite profile, persisting journal, coordination,
//! operational requests/receipts and the audit outbox in PostgreSQL
//! transactions. Enabled by the `hosted-postgres` feature.
//!
//! Writer fencing here is cross-process: lease rows are locked with
//! `SELECT ... FOR UPDATE` inside each mutating transaction, so a
//! successor generation cannot be granted while a predecessor holds
//! unresolved effects, and a stale generation cannot confirm. That
//! guarantee belongs to this profile only; it is never attributed to
//! the local SQLite file.

use async_trait::async_trait;
use sqlx::{PgConnection, PgPool, Row};

use crate::journal::{
    attach_payload, canonical_source_key, check_actor, check_key, check_prepare_identity,
    check_ref_value, payload_hash, ActorProvenance, AuditOutboxEvent, AuditOutboxRecord,
    ConfirmOperation, ObservedOutcome, OpStoreError, OperationRecord, OperationState,
    OperationStore, OperationalReceipt, OperationalReceiptInput, PrepareOperation, ProjectionEntry,
    ProjectionHead, QueuedOperation, RebuildProjection, SourceProfile, WriterLease, MAX_REF_LEN,
};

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

fn backend(error: impl std::fmt::Display) -> OpStoreError {
    OpStoreError::Backend(error.to_string())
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

/// Hosted PostgreSQL operation store.
#[derive(Debug)]
pub struct PgOperationStore {
    pool: PgPool,
}

impl PgOperationStore {
    /// Connects to PostgreSQL at `database_url` and applies the schema.
    pub async fn connect(database_url: &str) -> Result<Self, OpStoreError> {
        let pool = PgPool::connect(database_url).await.map_err(backend)?;
        Self::from_pool(pool).await
    }

    /// Builds the store over an existing pool and applies the schema.
    pub async fn from_pool(pool: PgPool) -> Result<Self, OpStoreError> {
        // PostgreSQL's extended protocol rejects multi-statement
        // strings, so the schema is applied statement by statement.
        for statement in SCHEMA.split(';') {
            let statement = statement.trim();
            if !statement.is_empty() {
                sqlx::query(statement)
                    .execute(&pool)
                    .await
                    .map_err(backend)?;
            }
        }
        Ok(Self { pool })
    }

    /// Returns the underlying pool (tests and composition).
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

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

const RECORD_COLUMNS: &str = "idempotency_key, source_key, ref_name, payload_hash, profile, \
    state, writer_id, generation, expected_old_ref_value, confirmed_commit, \
    confirmed_ref_value, failure_reason, publication_state";

async fn get_op_on(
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

async fn lease_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
    for_update: bool,
) -> Result<Option<WriterLease>, OpStoreError> {
    let sql = if for_update {
        format!("SELECT source_key, ref_name, writer_id, generation, lease_expires_at_unix FROM writer_leases WHERE source_key = $1 AND ref_name = $2 FOR UPDATE")
    } else {
        "SELECT source_key, ref_name, writer_id, generation, lease_expires_at_unix FROM writer_leases WHERE source_key = $1 AND ref_name = $2".to_string()
    };
    let row = sqlx::query(&sql)
        .bind(source_key)
        .bind(ref_name)
        .fetch_optional(conn)
        .await
        .map_err(backend)?;
    Ok(row.map(|r| WriterLease {
        source_key: r.get("source_key"),
        ref_name: r.get("ref_name"),
        writer_id: r.get("writer_id"),
        generation: r.get("generation"),
        lease_expires_at_unix: r.get("lease_expires_at_unix"),
    }))
}

async fn head_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<String>, OpStoreError> {
    let row = sqlx::query(
        "SELECT ref_value FROM confirmed_heads WHERE source_key = $1 AND ref_name = $2",
    )
    .bind(source_key)
    .bind(ref_name)
    .fetch_optional(conn)
    .await
    .map_err(backend)?;
    Ok(row.map(|r| r.get("ref_value")))
}

async fn check_writer(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
    writer_id: &str,
    generation: i64,
) -> Result<(), OpStoreError> {
    match lease_on(conn, source_key, ref_name, true).await? {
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

async fn update_op_state(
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

async fn upsert_head(
    conn: &mut PgConnection,
    record: &OperationRecord,
    commit: &str,
    ref_value: &str,
) -> Result<(), OpStoreError> {
    sqlx::query("INSERT INTO confirmed_heads (source_key, ref_name, ref_value, confirmed_commit) VALUES ($1, $2, $3, $4) ON CONFLICT (source_key, ref_name) DO UPDATE SET ref_value = EXCLUDED.ref_value, confirmed_commit = EXCLUDED.confirmed_commit")
        .bind(&record.source_key).bind(&record.ref_name).bind(ref_value).bind(commit)
        .execute(conn).await.map_err(backend)?;
    Ok(())
}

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

async fn get_audit_on(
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

async fn enqueue_audit_on(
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

async fn get_operational_on(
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

async fn projection_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<ProjectionHead>, OpStoreError> {
    let head = sqlx::query("SELECT confirmed_commit, confirmed_ref_value FROM projection_heads WHERE source_key = $1 AND ref_name = $2")
        .bind(source_key).bind(ref_name).fetch_optional(&mut *conn).await.map_err(backend)?;
    let Some(head) = head else {
        return Ok(None);
    };
    let confirmed_commit: String = head.get("confirmed_commit");
    let confirmed_ref_value: String = head.get("confirmed_ref_value");
    let rows = sqlx::query("SELECT item_id, content FROM projection_entries WHERE source_key = $1 AND ref_name = $2 ORDER BY ord")
        .bind(source_key).bind(ref_name).fetch_all(conn).await.map_err(backend)?;
    let entries = rows
        .iter()
        .map(|r| ProjectionEntry {
            item_id: r.get("item_id"),
            content: r.get("content"),
        })
        .collect();
    Ok(Some(ProjectionHead {
        source_key: source_key.to_string(),
        ref_name: ref_name.to_string(),
        confirmed_commit,
        confirmed_ref_value,
        entries,
    }))
}

#[async_trait]
impl OperationStore for PgOperationStore {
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
        let mut tx = self.pool.begin().await.map_err(backend)?;
        if let Some(existing) = get_op_on(&mut tx, &request.idempotency_key).await? {
            check_prepare_identity(&existing, &request, &source_key, &hash)?;
            if let Some(event) = &audit {
                enqueue_audit_on(&mut tx, event).await?;
            }
            tx.commit().await.map_err(backend)?;
            return Ok(existing);
        }
        check_writer(
            &mut tx,
            &source_key,
            &request.ref_name,
            &request.writer_id,
            request.generation,
        )
        .await?;
        let inserted = sqlx::query("INSERT INTO operations (idempotency_key, source_key, ref_name, payload_hash, payload, profile, state, writer_id, generation, expected_old_ref_value, publication_state) VALUES ($1, $2, $3, $4, $5, $6, 'prepared', $7, $8, $9, 'not-applicable')")
            .bind(&request.idempotency_key).bind(&source_key).bind(&request.ref_name).bind(&hash)
            .bind(&request.payload)
            .bind(request.profile.as_str()).bind(&request.writer_id).bind(request.generation)
            .bind(&request.expected_old_ref_value)
            .execute(&mut *tx).await;
        if let Err(insert_err) = inserted {
            // SQLSTATE 23505: a concurrent prepare on another connection
            // won the identity race after our lookup. Roll the aborted
            // transaction back, re-read the stored record and replay it
            // exactly like a sequential repeat, instead of leaking the
            // raw uniqueness violation as a backend failure.
            let is_unique_violation = matches!(
                &insert_err,
                sqlx::Error::Database(db) if db.code().as_deref() == Some("23505")
            );
            if !is_unique_violation {
                return Err(backend(insert_err));
            }
            tx.rollback().await.map_err(backend)?;
            let mut tx = self.pool.begin().await.map_err(backend)?;
            let Some(existing) = get_op_on(&mut tx, &request.idempotency_key).await? else {
                return Err(backend(insert_err));
            };
            check_prepare_identity(&existing, &request, &source_key, &hash)?;
            if let Some(event) = &audit {
                enqueue_audit_on(&mut tx, event).await?;
            }
            tx.commit().await.map_err(backend)?;
            return Ok(existing);
        }
        if let Some(event) = &audit {
            enqueue_audit_on(&mut tx, event).await?;
        }
        tx.commit().await.map_err(backend)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_op_on(&mut conn, &request.idempotency_key)
            .await?
            .ok_or_else(|| not_found(&request.idempotency_key))
    }

    async fn get(&self, idempotency_key: &str) -> Result<Option<OperationRecord>, OpStoreError> {
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_op_on(&mut conn, idempotency_key).await
    }

    async fn receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<crate::journal::Receipt, OpStoreError> {
        let record = self
            .get(idempotency_key)
            .await?
            .ok_or_else(|| not_found(idempotency_key))?;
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
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let record = get_op_on(&mut tx, &confirmation.idempotency_key)
            .await?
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
                enqueue_audit_on(&mut tx, event).await?;
            }
            tx.commit().await.map_err(backend)?;
            return Ok(record);
        }
        if record.state != OperationState::Prepared {
            return Err(transition(&confirmation.idempotency_key, record.state));
        }
        check_writer(
            &mut tx,
            &record.source_key,
            &record.ref_name,
            &confirmation.writer_id,
            confirmation.generation,
        )
        .await?;
        // Re-read the operation now that the lease row lock is held:
        // the record read before blocking on `FOR UPDATE` may have been
        // confirmed or otherwise moved by the previous lease holder
        // while this confirmation waited, and writing from that stale
        // snapshot would overwrite the outcome already recorded.
        let record = get_op_on(&mut tx, &confirmation.idempotency_key)
            .await?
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
                enqueue_audit_on(&mut tx, event).await?;
            }
            tx.commit().await.map_err(backend)?;
            return Ok(record);
        }
        if record.state != OperationState::Prepared {
            return Err(transition(&confirmation.idempotency_key, record.state));
        }
        if record.writer_id != confirmation.writer_id
            || record.generation != confirmation.generation
        {
            return Err(OpStoreError::StaleGeneration {
                current: lease_on(&mut tx, &record.source_key, &record.ref_name, true)
                    .await?
                    .map_or(0, |l| l.generation),
                presented: confirmation.generation,
            });
        }
        if confirmation.expected_old_ref_value != record.expected_old_ref_value {
            return Err(OpStoreError::StaleRef {
                current: head_on(&mut tx, &record.source_key, &record.ref_name).await?,
            });
        }
        let head = head_on(&mut tx, &record.source_key, &record.ref_name).await?;
        if head != record.expected_old_ref_value {
            return Err(OpStoreError::StaleRef { current: head });
        }
        let publication = publication_after_confirm(record.profile);
        update_op_state(
            &mut tx,
            &record,
            OperationState::Confirmed,
            Some(&confirmation.confirmed_commit),
            Some(&confirmation.confirmed_ref_value),
            None,
            publication,
        )
        .await?;
        upsert_head(
            &mut tx,
            &record,
            &confirmation.confirmed_commit,
            &confirmation.confirmed_ref_value,
        )
        .await?;
        if let Some(event) = &audit {
            enqueue_audit_on(&mut tx, event).await?;
        }
        tx.commit().await.map_err(backend)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_op_on(&mut conn, &confirmation.idempotency_key)
            .await?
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
            check_ref_value(confirmed_commit, "confirmedCommit")?;
            check_ref_value(confirmed_ref_value, "confirmedRefValue")?;
        }
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let record = get_op_on(&mut tx, idempotency_key)
            .await?
            .ok_or_else(|| not_found(idempotency_key))?;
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
                    tx.commit().await.map_err(backend)?;
                    return Ok(record);
                }
                return Err(transition(idempotency_key, record.state));
            }
            (ObservedOutcome::Absent, OperationState::Failed) => {
                tx.commit().await.map_err(backend)?;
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
                    &mut tx,
                    &record,
                    OperationState::Confirmed,
                    Some(&confirmed_commit),
                    Some(&confirmed_ref_value),
                    None,
                    publication,
                )
                .await?;
                upsert_head(&mut tx, &record, &confirmed_commit, &confirmed_ref_value).await?;
            }
            ObservedOutcome::Absent => {
                let reason = record
                    .failure_reason
                    .clone()
                    .unwrap_or_else(|| "absent-on-reconciliation".to_string());
                update_op_state(
                    &mut tx,
                    &record,
                    OperationState::Failed,
                    None,
                    None,
                    Some(&reason),
                    &record.publication_state,
                )
                .await?;
            }
        }
        tx.commit().await.map_err(backend)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_op_on(&mut conn, idempotency_key)
            .await?
            .ok_or_else(|| not_found(idempotency_key))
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
        check_ref_value(ref_name, "refName")?;
        check_actor(writer_id, "writerId")?;
        crate::journal::check_expected_lease(&expected, &source_key, ref_name)?;
        let mut tx = self.pool.begin().await.map_err(backend)?;
        // The lease row lock (FOR UPDATE) plus the snapshot compare
        // below make acquisition a CAS across processes: a loser
        // observes the winner's committed row and mints nothing.
        if expected.is_none() {
            let inserted = sqlx::query("INSERT INTO writer_leases (source_key, ref_name, writer_id, generation, lease_expires_at_unix) VALUES ($1, $2, $3, 1, $4) ON CONFLICT (source_key, ref_name) DO NOTHING")
                .bind(&source_key).bind(ref_name).bind(writer_id).bind(lease_expires_at_unix)
                .execute(&mut *tx).await.map_err(backend)?;
            if inserted.rows_affected() == 1 {
                tx.commit().await.map_err(backend)?;
                return Ok(WriterLease {
                    source_key,
                    ref_name: ref_name.to_string(),
                    writer_id: writer_id.to_string(),
                    generation: 1,
                    lease_expires_at_unix,
                });
            }
            let current = lease_on(&mut tx, &source_key, ref_name, true).await?;
            return Err(crate::journal::lease_contended(current.as_ref()));
        }
        let lease = lease_on(&mut tx, &source_key, ref_name, true).await?;
        if lease != expected {
            return Err(crate::journal::lease_contended(lease.as_ref()));
        }
        let lease = lease.expect("snapshot matched a current lease");
        if lease.writer_id == writer_id {
            sqlx::query("UPDATE writer_leases SET lease_expires_at_unix = $1 WHERE source_key = $2 AND ref_name = $3 AND writer_id = $4 AND generation = $5 AND lease_expires_at_unix = $6")
                .bind(lease_expires_at_unix).bind(&source_key).bind(ref_name)
                .bind(&lease.writer_id).bind(lease.generation).bind(lease.lease_expires_at_unix)
                .execute(&mut *tx).await.map_err(backend)?;
            tx.commit().await.map_err(backend)?;
            return Ok(WriterLease {
                lease_expires_at_unix,
                ..lease
            });
        }
        let row = sqlx::query("SELECT COUNT(*) AS n FROM operations WHERE source_key = $1 AND ref_name = $2 AND state IN ('prepared', 'indeterminate')")
            .bind(&source_key).bind(ref_name).fetch_one(&mut *tx).await.map_err(backend)?;
        let count: i64 = row.get("n");
        if count > 0 {
            return Err(OpStoreError::UnresolvedEffects {
                count: count as usize,
            });
        }
        let generation = lease.generation + 1;
        let updated = sqlx::query("UPDATE writer_leases SET writer_id = $1, generation = $2, lease_expires_at_unix = $3 WHERE source_key = $4 AND ref_name = $5 AND writer_id = $6 AND generation = $7 AND lease_expires_at_unix = $8")
            .bind(writer_id).bind(generation).bind(lease_expires_at_unix)
            .bind(&source_key).bind(ref_name)
            .bind(&lease.writer_id).bind(lease.generation).bind(lease.lease_expires_at_unix)
            .execute(&mut *tx).await.map_err(backend)?;
        if updated.rows_affected() != 1 {
            return Err(crate::journal::lease_contended(Some(&lease)));
        }
        tx.commit().await.map_err(backend)?;
        Ok(WriterLease {
            source_key,
            ref_name: ref_name.to_string(),
            writer_id: writer_id.to_string(),
            generation,
            lease_expires_at_unix,
        })
    }

    async fn current_writer(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<WriterLease>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        lease_on(&mut conn, &source_key, ref_name, false).await
    }

    async fn unresolved(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<OperationRecord>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        let rows = sqlx::query(&format!("SELECT {RECORD_COLUMNS} FROM operations WHERE source_key = $1 AND ref_name = $2 AND state IN ('prepared', 'indeterminate') ORDER BY seq"))
            .bind(&source_key).bind(ref_name).fetch_all(&mut *conn).await.map_err(backend)?;
        Ok(rows.iter().map(row_to_record).collect())
    }

    async fn queued(&self, idempotency_key: &str) -> Result<Option<QueuedOperation>, OpStoreError> {
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        let row = sqlx::query(&format!(
            "SELECT {RECORD_COLUMNS}, payload FROM operations WHERE idempotency_key = $1"
        ))
        .bind(idempotency_key)
        .fetch_optional(&mut *conn)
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

    async fn pending_queue(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<QueuedOperation>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        let rows = sqlx::query(&format!("SELECT {RECORD_COLUMNS}, payload FROM operations WHERE source_key = $1 AND ref_name = $2 AND state IN ('prepared', 'indeterminate') ORDER BY seq"))
            .bind(&source_key).bind(ref_name).fetch_all(&mut *conn).await.map_err(backend)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let payload: Option<Vec<u8>> = row.get("payload");
            out.push(attach_payload(row_to_record(row), payload)?);
        }
        Ok(out)
    }

    async fn confirmed_head(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<String>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        head_on(&mut conn, &source_key, ref_name).await
    }

    async fn mark_published(&self, idempotency_key: &str) -> Result<OperationRecord, OpStoreError> {
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let record = get_op_on(&mut tx, idempotency_key)
            .await?
            .ok_or_else(|| not_found(idempotency_key))?;
        if record.state != OperationState::Confirmed
            || record.profile != SourceProfile::ServiceManaged
        {
            return Err(transition(idempotency_key, record.state));
        }
        update_op_state(
            &mut tx,
            &record,
            OperationState::Confirmed,
            record.confirmed_commit.as_deref(),
            record.confirmed_ref_value.as_deref(),
            None,
            "published",
        )
        .await?;
        tx.commit().await.map_err(backend)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_op_on(&mut conn, idempotency_key)
            .await?
            .ok_or_else(|| not_found(idempotency_key))
    }

    async fn record_operational_receipt(
        &self,
        input: OperationalReceiptInput,
    ) -> Result<OperationalReceipt, OpStoreError> {
        check_key(&input.idempotency_key, "idempotencyKey")?;
        let source_key = canonical_source_key(&input.source_key)?;
        check_ref_value(&input.ref_name, "refName")?;
        if input.kind.is_empty() || input.kind.len() > 256 {
            return Err(OpStoreError::InvalidInput("receiptKind"));
        }
        let hash = payload_hash(&input.payload);
        let mut tx = self.pool.begin().await.map_err(backend)?;
        if let Some(existing) = get_operational_on(&mut tx, &input.idempotency_key).await? {
            if existing.payload_hash == hash
                && existing.source_key == source_key
                && existing.ref_name == input.ref_name
                && existing.kind == input.kind
                && existing.detail == input.detail
            {
                tx.commit().await.map_err(backend)?;
                return Ok(existing);
            }
            return Err(OpStoreError::PayloadMismatch {
                key: input.idempotency_key.clone(),
            });
        }
        sqlx::query("INSERT INTO operational_receipts (idempotency_key, source_key, ref_name, kind, payload_hash, detail) VALUES ($1, $2, $3, $4, $5, $6)")
            .bind(&input.idempotency_key).bind(&source_key).bind(&input.ref_name).bind(&input.kind).bind(&hash).bind(&input.detail)
            .execute(&mut *tx).await.map_err(backend)?;
        tx.commit().await.map_err(backend)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_operational_on(&mut conn, &input.idempotency_key)
            .await?
            .ok_or_else(|| not_found(&input.idempotency_key))
    }

    async fn operational_receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<OperationalReceipt>, OpStoreError> {
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_operational_on(&mut conn, idempotency_key).await
    }

    async fn rebuild_projection(
        &self,
        rebuild: RebuildProjection,
    ) -> Result<ProjectionHead, OpStoreError> {
        let source_key = canonical_source_key(&rebuild.source_key)?;
        check_ref_value(&rebuild.ref_name, "refName")?;
        check_ref_value(&rebuild.confirmed_commit, "confirmedCommit")?;
        check_ref_value(&rebuild.confirmed_ref_value, "confirmedRefValue")?;
        for entry in &rebuild.entries {
            if entry.item_id.is_empty() || entry.item_id.len() > 512 {
                return Err(OpStoreError::InvalidInput("projectionItemId"));
            }
        }
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let row = sqlx::query("SELECT COUNT(*) AS n FROM operations WHERE source_key = $1 AND ref_name = $2 AND state = 'confirmed' AND confirmed_commit = $3 AND confirmed_ref_value = $4")
            .bind(&source_key).bind(&rebuild.ref_name).bind(&rebuild.confirmed_commit).bind(&rebuild.confirmed_ref_value)
            .fetch_one(&mut *tx).await.map_err(backend)?;
        let confirmed: i64 = row.get("n");
        if confirmed == 0 {
            return Err(OpStoreError::StaleRef {
                current: head_on(&mut tx, &source_key, &rebuild.ref_name).await?,
            });
        }
        sqlx::query("DELETE FROM projection_entries WHERE source_key = $1 AND ref_name = $2")
            .bind(&source_key)
            .bind(&rebuild.ref_name)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        sqlx::query("INSERT INTO projection_heads (source_key, ref_name, confirmed_commit, confirmed_ref_value) VALUES ($1, $2, $3, $4) ON CONFLICT (source_key, ref_name) DO UPDATE SET confirmed_commit = EXCLUDED.confirmed_commit, confirmed_ref_value = EXCLUDED.confirmed_ref_value")
            .bind(&source_key).bind(&rebuild.ref_name).bind(&rebuild.confirmed_commit).bind(&rebuild.confirmed_ref_value)
            .execute(&mut *tx).await.map_err(backend)?;
        for (ord, entry) in rebuild.entries.iter().enumerate() {
            sqlx::query("INSERT INTO projection_entries (source_key, ref_name, ord, item_id, content) VALUES ($1, $2, $3, $4, $5)")
                .bind(&source_key).bind(&rebuild.ref_name).bind(ord as i64).bind(&entry.item_id).bind(&entry.content)
                .execute(&mut *tx).await.map_err(backend)?;
        }
        tx.commit().await.map_err(backend)?;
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
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        projection_on(&mut conn, &source_key, ref_name).await
    }

    async fn clear_projection(&self, source_key: &str, ref_name: &str) -> Result<(), OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let mut tx = self.pool.begin().await.map_err(backend)?;
        sqlx::query("DELETE FROM projection_entries WHERE source_key = $1 AND ref_name = $2")
            .bind(&source_key)
            .bind(ref_name)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        sqlx::query("DELETE FROM projection_heads WHERE source_key = $1 AND ref_name = $2")
            .bind(&source_key)
            .bind(ref_name)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        tx.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn enqueue_audit(
        &self,
        event: AuditOutboxEvent,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        event.validate()?;
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let record = enqueue_audit_on(&mut tx, &event).await?;
        tx.commit().await.map_err(backend)?;
        Ok(record)
    }

    async fn pending_audit(&self) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        let rows = sqlx::query(&format!(
            "SELECT {AUDIT_COLUMNS} FROM audit_outbox WHERE delivered = FALSE ORDER BY seq"
        ))
        .fetch_all(&mut *conn)
        .await
        .map_err(backend)?;
        Ok(rows.iter().map(row_to_audit).collect())
    }

    async fn audit_event(&self, event_id: &str) -> Result<Option<AuditOutboxRecord>, OpStoreError> {
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_audit_on(&mut conn, event_id).await
    }

    async fn mark_audit_delivered(
        &self,
        event_id: &str,
        delivery_ref: &str,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        if delivery_ref.is_empty() || delivery_ref.len() > MAX_REF_LEN {
            return Err(OpStoreError::InvalidInput("deliveryRef"));
        }
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let existing = get_audit_on(&mut tx, event_id)
            .await?
            .ok_or_else(|| not_found(event_id))?;
        if existing.delivered {
            tx.commit().await.map_err(backend)?;
            return Ok(existing);
        }
        sqlx::query(
            "UPDATE audit_outbox SET delivered = TRUE, delivery_ref = $1 WHERE event_id = $2",
        )
        .bind(delivery_ref)
        .bind(event_id)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        tx.commit().await.map_err(backend)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        get_audit_on(&mut conn, event_id)
            .await?
            .ok_or_else(|| not_found(event_id))
    }
}

impl PgOperationStore {
    async fn transition_to(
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
