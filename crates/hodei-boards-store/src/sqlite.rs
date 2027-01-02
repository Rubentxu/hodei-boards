//! Local Hodei profile: SQLite persistence for operational state.
//!
//! The database file lives in a dedicated operational state directory,
//! never inside the canonical `backlog/` tree: losing it loses only
//! derived/operational state, which reconciliation and projection
//! rebuilds can reconstruct from confirmed Git revisions. SQLite here
//! is a single-host file store: its locking coordinates writers on one
//! machine and is never presented as distributed fencing.
//!
//! The implementation is split by reason to change into private
//! submodules: `connection` (schema, pragmas and legacy migrations),
//! `leases` (writer snapshot, fencing check and acquisition),
//! `operations` (operation rows, queue queries and receipts),
//! `audit` (outbox rows) and `projection` (confirmed heads and
//! projection rebuild/clear/queries). This module keeps the public
//! facade: the store type plus the `OperationStore` implementation,
//! which coordinates each transaction (lock, begin, ordered helper
//! calls on that transaction, commit) so a journal write, its audit
//! row and any head/projection change commit or roll back together.
//! Submodule helpers never open their own transaction except lease
//! acquisition, whose compare-and-swap is one immediate transaction.

mod audit;
mod connection;
mod leases;
mod operations;
mod projection;

pub(crate) use connection::{backend, poisoned};

use std::path::{Component, Path};
use std::sync::Mutex;

use async_trait::async_trait;
use rusqlite::{params, Connection, Transaction};

use audit::{
    enqueue_audit_on, get_audit_on, pending_on as pending_audit_on,
    pending_page_on as pending_audit_page_on,
};
use connection::is_lock_error;
use leases::{acquire_writer_once, check_writer, lease_on, release_writer_once};
use operations::{
    get_op_on, get_operational_on, not_found, pending_queue_on, publication_after_confirm,
    queued_on, transition, unresolved_on, update_op_state,
};
use projection::{
    clear_on as clear_projection_on, head_on, projection_on, rebuild_on, upsert_confirmed_head_on,
};

use crate::journal::{
    canonical_source_key, check_prepare_identity, payload_hash, AuditOutboxEvent,
    AuditOutboxRecord, ConfirmOperation, ObservedOutcome, OpStoreError, OperationRecord,
    OperationState, OperationStore, OperationalReceipt, OperationalReceiptInput, PrepareOperation,
    ProjectionHead, QueuedOperation, RebuildProjection, SourceProfile, WriterLease, MAX_REF_LEN,
};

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
            match connection::init_schema(&mut conn) {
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
        upsert_confirmed_head_on(
            &tx,
            &record.source_key,
            &record.ref_name,
            &confirmation.confirmed_commit,
            &confirmation.confirmed_ref_value,
        )?;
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
                upsert_confirmed_head_on(
                    &tx,
                    &record.source_key,
                    &record.ref_name,
                    &confirmed_commit,
                    &confirmed_ref_value,
                )?;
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
            match acquire_writer_once(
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

    async fn release_writer(
        &self,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        generation: i64,
        released_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        crate::journal::check_ref_value(ref_name, "refName")?;
        crate::journal::check_actor(writer_id, "writerId")?;
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        // Same lock-retry shape as acquisition: a winner's commit
        // can outlast one busy-timeout wait; the conditional
        // compare re-runs per attempt so a superseded release
        // loses with its typed error instead of a backend failure.
        let mut attempt = 0_u32;
        loop {
            attempt += 1;
            match release_writer_once(
                &mut conn,
                &source_key,
                ref_name,
                writer_id,
                generation,
                released_at_unix,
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
        unresolved_on(&conn, &source_key, ref_name)
    }

    async fn queued(&self, idempotency_key: &str) -> Result<Option<QueuedOperation>, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        queued_on(&conn, idempotency_key)
    }

    async fn pending_queue(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<QueuedOperation>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        pending_queue_on(&conn, &source_key, ref_name)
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
        let head = rebuild_on(&tx, &source_key, rebuild)?;
        tx.commit().map_err(backend)?;
        Ok(head)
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
        clear_projection_on(&tx, &source_key, ref_name)?;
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
        pending_audit_on(&conn)
    }

    async fn pending_audit_page(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        pending_audit_page_on(
            &conn,
            i64::try_from(limit).unwrap_or(i64::MAX),
            i64::try_from(offset).unwrap_or(i64::MAX),
        )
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
