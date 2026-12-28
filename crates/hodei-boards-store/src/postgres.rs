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
//!
//! The implementation is split by reason to change into private
//! submodules: `connection` (schema application), `leases`
//! (locked lease reads, fencing check and CAS takeover),
//! `operations` (operation rows, queue queries and operational
//! receipts), `audit` (outbox rows) and `projection` (confirmed
//! heads and projection rebuild/clear/queries). This module keeps
//! the public facade: the store type plus the `OperationStore`
//! implementation, which coordinates each transaction (begin,
//! ordered helper calls on that transaction, commit) so a journal
//! write, its audit row and any head/projection change commit or
//! roll back together. Submodule helpers never open their own
//! transaction except the shared prepared-to-terminal transition,
//! whose body is one transaction like the methods that call it.

mod audit;
mod connection;
mod leases;
mod operations;
mod projection;

use async_trait::async_trait;
use sqlx::PgPool;

use audit::{enqueue_audit_on, get_audit_on, pending_on as pending_audit_on};
use connection::backend;
use leases::{acquire_writer_on, check_writer, lease_on};
use operations::{
    get_op_on, get_operational_on, not_found, pending_queue_on, publication_after_confirm,
    queued_on, transition, unresolved_on, update_op_state,
};
use projection::{
    clear_on as clear_projection_on, head_on, projection_on, rebuild_on, upsert_head,
};

use crate::journal::{
    canonical_source_key, check_actor, check_key, check_prepare_identity, check_ref_value,
    payload_hash, AuditOutboxEvent, AuditOutboxRecord, ConfirmOperation, ObservedOutcome,
    OpStoreError, OperationRecord, OperationState, OperationStore, OperationalReceipt,
    OperationalReceiptInput, PrepareOperation, ProjectionHead, QueuedOperation, RebuildProjection,
    SourceProfile, WriterLease, MAX_REF_LEN,
};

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
        connection::init_schema(&pool).await?;
        Ok(Self { pool })
    }

    /// Returns the underlying pool (tests and composition).
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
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
        let tx = self.pool.begin().await.map_err(backend)?;
        acquire_writer_on(
            tx,
            source_key,
            ref_name,
            writer_id,
            expected,
            lease_expires_at_unix,
        )
        .await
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
        unresolved_on(&mut conn, &source_key, ref_name).await
    }

    async fn queued(&self, idempotency_key: &str) -> Result<Option<QueuedOperation>, OpStoreError> {
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        queued_on(&mut conn, idempotency_key).await
    }

    async fn pending_queue(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<QueuedOperation>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        pending_queue_on(&mut conn, &source_key, ref_name).await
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
        let head = rebuild_on(&mut tx, &source_key, rebuild).await?;
        tx.commit().await.map_err(backend)?;
        Ok(head)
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
        clear_projection_on(&mut tx, &source_key, ref_name).await?;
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
        pending_audit_on(&mut conn).await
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
