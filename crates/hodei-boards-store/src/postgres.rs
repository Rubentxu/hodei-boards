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
//! External operation (HDB-286 / KUBE-20): the schema is versioned
//! in `schema_migrations` and applied only by the migrator role
//! under an advisory lock (`migrate`); the runtime role opens with
//! `from_pool_runtime`/`connect_runtime`, which never issue DDL and
//! refuse to serve writes while the schema is behind, corrupt, or
//! mid-migration. External deployments use the `*_tls`
//! constructors, which require `sslmode=verify-full`. The plain
//! `connect`/`from_pool` pair keeps its historical migrator
//! semantics for existing callers and ephemeral test instances.
//!
//! The implementation is split by reason to change into private
//! submodules: `connection` (TLS policy and error mapping),
//! `migrate` (versioned schema), `leases`
//! (locked lease reads, fencing check and CAS takeover),
//! `operations` (operation rows, queue queries and operational
//! receipts), `audit` (outbox rows), `projection` (confirmed
//! heads and projection rebuild/clear/queries) and `events`
//! (the durable hosted journal pages of schema version 3). This module keeps
//! the public facade: the store type plus the `OperationStore`
//! implementation, which coordinates each transaction (begin,
//! ordered helper calls on that transaction, commit) so a journal
//! write, its audit row and any head/projection change commit or
//! roll back together. The inherent
//! [`PgOperationStore::confirm_with_hosted_journal_events`]
//! extends the same coordination to the schema-version-3
//! journal: the confirmation, its audit row and the hosted
//! journal events publish in one transaction, and an idempotent
//! replay publishes nothing twice. Submodule helpers never open their own
//! transaction except the shared prepared-to-terminal transition,
//! whose body is one transaction like the methods that call it.

mod audit;
mod compaction;
mod connection;
pub mod cut;
mod events;
mod leases;
pub mod migrate;
mod operations;
mod projection;

use async_trait::async_trait;
use sqlx::{PgConnection, PgPool};

use audit::{
    enqueue_audit_on, get_audit_on, pending_on as pending_audit_on,
    pending_page_on as pending_audit_page_on,
};
use connection::{backend, parse_options, require_verified_tls};
use events::{append_journal_events_on, validate_batch};

pub use compaction::{
    HostedJournalCheckpoint, HostedJournalCheckpointInfo, HostedJournalCheckpointItem,
    HostedJournalCompactionReport,
};
pub use cut::CommonCut;
pub use events::{
    HostedJournalEventInput, HostedJournalEventKind, HostedJournalPage,
    MAX_HOSTED_JOURNAL_PAGE_SIZE,
};
use leases::{acquire_writer_on, check_writer, lease_on, release_writer_on};
pub use migrate::{Readiness, CURRENT_SCHEMA_VERSION, MIGRATION_ADVISORY_LOCK_KEY};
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
pub struct PgOperationStore {
    pool: PgPool,
    expected_version: i32,
    runtime_mode: bool,
    expected_cut: Option<CommonCut>,
    /// Keyed-signature secret for hosted journal cursors (see
    /// [`Self::with_journal_cursor_secret`]). It is a signing key:
    /// rendered redacted in `Debug` and never exposed by an
    /// accessor.
    journal_cursor_secret: String,
}

impl std::fmt::Debug for PgOperationStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PgOperationStore")
            .field("pool", &self.pool)
            .field("expected_version", &self.expected_version)
            .field("runtime_mode", &self.runtime_mode)
            .field("expected_cut", &self.expected_cut)
            .field("journal_cursor_secret", &"[redacted]")
            .finish()
    }
}

impl PgOperationStore {
    /// Connects to PostgreSQL at `database_url` and applies the schema.
    ///
    /// Historical migrator semantics, kept for existing callers and
    /// ephemeral test instances: any `sslmode` in the URL is honored
    /// as-is and pending migrations run on open. Deployed processes
    /// use [`Self::connect_migrator_tls`] (one-shot migration job)
    /// or [`Self::connect_runtime_tls`] (serving process) instead.
    pub async fn connect(database_url: &str) -> Result<Self, OpStoreError> {
        let pool = PgPool::connect(database_url).await.map_err(backend)?;
        Self::from_pool(pool).await
    }

    /// Builds the store over an existing pool and applies the schema
    /// (historical migrator semantics; see [`Self::connect`]).
    pub async fn from_pool(pool: PgPool) -> Result<Self, OpStoreError> {
        Self::from_pool_migrator(pool).await
    }

    /// Migrator entry point: connects with the plain URL policy and
    /// applies pending versioned migrations under the exclusive
    /// advisory lock. Callers must connect with the migrator role,
    /// never the runtime role.
    pub async fn connect_migrator(database_url: &str) -> Result<Self, OpStoreError> {
        let pool = PgPool::connect(database_url).await.map_err(backend)?;
        Self::from_pool_migrator(pool).await
    }

    /// Migrator entry point with verified TLS: the URL must carry
    /// `sslmode=verify-full` (plus `sslrootcert` as needed), or the
    /// call refuses before connecting.
    pub async fn connect_migrator_tls(database_url: &str) -> Result<Self, OpStoreError> {
        let options = parse_options(database_url)?;
        require_verified_tls(&options)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_with(options)
            .await
            .map_err(backend)?;
        Self::from_pool_migrator(pool).await
    }

    /// Builds a migrator store over an existing pool: applies
    /// pending migrations under the exclusive advisory lock.
    pub async fn from_pool_migrator(pool: PgPool) -> Result<Self, OpStoreError> {
        migrate::migrate(&pool).await?;
        Ok(Self {
            pool,
            expected_version: CURRENT_SCHEMA_VERSION,
            runtime_mode: false,
            expected_cut: None,
            journal_cursor_secret: events::default_journal_cursor_secret(),
        })
    }

    /// Runtime entry point: connects with the plain URL policy and
    /// verifies the schema without issuing any DDL. Fails closed
    /// when the schema is missing, behind, corrupt, mid-migration,
    /// or when the connected role could itself run DDL.
    pub async fn connect_runtime(database_url: &str) -> Result<Self, OpStoreError> {
        let pool = PgPool::connect(database_url).await.map_err(backend)?;
        Self::from_pool_runtime(pool).await
    }

    /// Runtime entry point with verified TLS: the URL must carry
    /// `sslmode=verify-full`, or the call refuses before connecting.
    pub async fn connect_runtime_tls(database_url: &str) -> Result<Self, OpStoreError> {
        let options = parse_options(database_url)?;
        require_verified_tls(&options)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_with(options)
            .await
            .map_err(backend)?;
        Self::from_pool_runtime(pool).await
    }

    /// Builds a runtime store over an existing pool. Never runs
    /// DDL: the schema must already be at the required version
    /// (see [`migrate::migrate`]) and the connected role must lack
    /// DDL privileges, or construction fails closed.
    pub async fn from_pool_runtime(pool: PgPool) -> Result<Self, OpStoreError> {
        migrate::verify_runtime_ready(&pool).await?;
        Ok(Self {
            pool,
            expected_version: CURRENT_SCHEMA_VERSION,
            runtime_mode: true,
            expected_cut: None,
            journal_cursor_secret: events::default_journal_cursor_secret(),
        })
    }

    /// Runtime entry point bound to a common cut (HDB-292):
    /// connects with the plain URL policy, verifies schema
    /// readiness without DDL, and binds `expected` so every later
    /// mutation re-verifies the journal's confirmed revision
    /// (and schema history) against it. A discordant revision
    /// does not fail this open — PostgreSQL and the schema may be
    /// perfectly healthy — it refuses the first write instead,
    /// with [`OpStoreError::RevisionDiscordant`] and no partial
    /// row. Composition that must decide *before* enabling
    /// writers calls [`Self::verify_expected_cut`] explicitly.
    pub async fn connect_runtime_with_expected_cut(
        database_url: &str,
        expected: CommonCut,
    ) -> Result<Self, OpStoreError> {
        let pool = PgPool::connect(database_url).await.map_err(backend)?;
        Self::from_pool_runtime_with_expected_cut(pool, expected).await
    }

    /// Builds a runtime-bound store over an existing pool; see
    /// [`Self::connect_runtime_with_expected_cut`].
    pub async fn from_pool_runtime_with_expected_cut(
        pool: PgPool,
        expected: CommonCut,
    ) -> Result<Self, OpStoreError> {
        migrate::verify_runtime_ready(&pool).await?;
        Ok(Self {
            pool,
            expected_version: CURRENT_SCHEMA_VERSION,
            runtime_mode: true,
            expected_cut: Some(expected),
            journal_cursor_secret: events::default_journal_cursor_secret(),
        })
    }

    /// Binds this store to an explicit hosted journal cursor
    /// secret, replacing the process-wide generated default.
    ///
    /// The secret keys every cursor this store issues and
    /// accepts (`sha256(secret|source|ref|seq)`), so composition
    /// that generates one secret per process and injects the
    /// same value here (for example the hosted pattern's
    /// `generate_cursor_secret` in the boards crate) shares
    /// cursors across its stores, while a store bound to another
    /// secret refuses them. An empty secret would be a known
    /// key, so an empty or over-long/control-bearing value
    /// refuses with `InvalidInput("journalCursorSecret")` and
    /// binds nothing. The secret is never rendered or returned:
    /// there is deliberately no accessor.
    pub fn with_journal_cursor_secret(
        mut self,
        secret: impl Into<String>,
    ) -> Result<Self, OpStoreError> {
        let secret = secret.into();
        check_actor(&secret, "journalCursorSecret")?;
        self.journal_cursor_secret = secret;
        Ok(self)
    }

    /// The common cut this store is bound to, when runtime-bound.
    #[must_use]
    pub fn expected_cut(&self) -> Option<&CommonCut> {
        self.expected_cut.as_ref()
    }

    /// Captures the common cut for `source_key`/`ref_name` from
    /// this store's journal (HDB-292). Read-only; the operator
    /// pauses writers around capture plus base backup.
    pub async fn capture_common_cut(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<CommonCut, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        check_ref_value(ref_name, "refName")?;
        cut::capture(&self.pool, &source_key, ref_name).await
    }

    /// Readiness probe for the bound common cut: `Ok` only when
    /// the schema history matches the cut and the journal's
    /// confirmed revision equals the bound project revision.
    /// An unbound store has no cut to discord with and returns
    /// `Ok`. This is the check composition runs before enabling
    /// writers on a restored journal (HDB-292).
    pub async fn verify_expected_cut(&self) -> Result<(), OpStoreError> {
        match &self.expected_cut {
            Some(expected) => cut::verify(&self.pool, expected).await,
            None => Ok(()),
        }
    }

    /// Returns the underlying pool (tests and composition).
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Schema version this store was verified against at open.
    #[must_use]
    pub fn schema_version(&self) -> i32 {
        self.expected_version
    }

    /// Whether this store opened in runtime (non-DDL) mode.
    #[must_use]
    pub fn is_runtime(&self) -> bool {
        self.runtime_mode
    }

    /// Probes current readiness for health composition: `Ready`
    /// only when the schema is current and no migration runs.
    pub async fn check_ready(&self) -> Readiness {
        migrate::readiness(&self.pool).await
    }

    /// Runtime write gate: a runtime store re-checks the recorded
    /// schema version before every mutation, so a downgraded or
    /// half-migrated schema blocks writes even after a healthy open.
    /// Migrator stores skip the re-check because they own the schema.
    async fn ensure_writable(&self) -> Result<(), OpStoreError> {
        if !self.runtime_mode {
            return Ok(());
        }
        let found_version = migrate::recorded_version(&self.pool).await?;
        if found_version != self.expected_version {
            return Err(OpStoreError::SchemaNotReady {
                found_version,
                expected_version: self.expected_version,
            });
        }
        // HDB-292: a runtime store bound to a common cut refuses
        // writes while the journal's confirmed revision (or its
        // schema history) discordates with the bound project
        // revision, even when this schema probe above passes and
        // PostgreSQL responds. Runs before any transaction opens,
        // so a refusal never leaves a partial row.
        if self.expected_cut.is_some() {
            self.verify_expected_cut().await?;
        }
        Ok(())
    }

    /// Confirms one prepared operation and publishes its hosted
    /// journal events in a single transaction, returning the
    /// stored record and the assigned per-scope journal
    /// sequences in input order.
    ///
    /// The confirmation (state change, confirmed head and the
    /// optional audit row, exactly as
    /// [`OperationStore::confirm_and_enqueue_audit`] writes them)
    /// and the journal append commit together or roll back
    /// together: a failure anywhere leaves no confirmed state
    /// and no published event, so nothing is visible to page
    /// readers and no success is reported. The events are
    /// scoped by the stored operation's own source and ref, so
    /// they cannot land in another operation's scope. When this
    /// returns, the commit has landed, and another connection
    /// pages the new events immediately, with no pull in
    /// between.
    ///
    /// The idempotency contract is the confirmation's: retrying
    /// the same key with the same body after a crash past the
    /// commit returns the original record and publishes nothing
    /// twice (the returned sequences are then empty); the same
    /// key with a different confirmed commit, ref value, writer
    /// or generation fails exactly as a plain confirmation
    /// would, and publishes nothing. The batch is validated
    /// before the transaction opens, under the same bounds as
    /// [`Self::append_hosted_journal_events`].
    pub async fn confirm_with_hosted_journal_events(
        &self,
        confirmation: ConfirmOperation,
        audit: Option<AuditOutboxEvent>,
        events: &[HostedJournalEventInput],
    ) -> Result<(OperationRecord, Vec<u64>), OpStoreError> {
        self.ensure_writable().await?;
        confirmation.validate()?;
        if let Some(event) = &audit {
            event.validate()?;
        }
        validate_batch(events)?;
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let (record, freshly_confirmed) =
            confirm_on(&mut tx, &confirmation, audit.as_ref()).await?;
        let sequences = if freshly_confirmed {
            append_journal_events_on(&mut tx, &record.source_key, &record.ref_name, events).await?
        } else {
            Vec::new()
        };
        tx.commit().await.map_err(backend)?;
        if !freshly_confirmed {
            return Ok((record, sequences));
        }
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        let stored = get_op_on(&mut conn, &confirmation.idempotency_key)
            .await?
            .ok_or_else(|| not_found(&confirmation.idempotency_key))?;
        Ok((stored, sequences))
    }
}

/// Confirms one operation inside the caller's transaction and
/// reports whether this call performed the confirmation.
///
/// The caller owns validation, begin and commit. A fresh
/// confirmation writes the state change, the confirmed head and
/// the optional audit row on `conn` and returns the pre-update
/// snapshot with `true`; callers that need the stored row
/// re-read it after committing. A replay (already confirmed
/// with the same commit, ref value, writer and generation)
/// enqueues the optional audit event exactly like a first
/// confirmation and returns the stored record with `false`;
/// any difference refuses with the transition error and writes
/// nothing. Shared by the plain confirmation and by
/// [`PgOperationStore::confirm_with_hosted_journal_events`] so
/// both publish under identical fencing and replay rules.
async fn confirm_on(
    conn: &mut PgConnection,
    confirmation: &ConfirmOperation,
    audit: Option<&AuditOutboxEvent>,
) -> Result<(OperationRecord, bool), OpStoreError> {
    let record = get_op_on(conn, &confirmation.idempotency_key)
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
        if let Some(event) = audit {
            enqueue_audit_on(conn, event).await?;
        }
        return Ok((record, false));
    }
    if record.state != OperationState::Prepared {
        return Err(transition(&confirmation.idempotency_key, record.state));
    }
    check_writer(
        conn,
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
    let record = get_op_on(conn, &confirmation.idempotency_key)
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
        if let Some(event) = audit {
            enqueue_audit_on(conn, event).await?;
        }
        return Ok((record, false));
    }
    if record.state != OperationState::Prepared {
        return Err(transition(&confirmation.idempotency_key, record.state));
    }
    if record.writer_id != confirmation.writer_id || record.generation != confirmation.generation {
        return Err(OpStoreError::StaleGeneration {
            current: lease_on(conn, &record.source_key, &record.ref_name, true)
                .await?
                .map_or(0, |l| l.generation),
            presented: confirmation.generation,
        });
    }
    if confirmation.expected_old_ref_value != record.expected_old_ref_value {
        return Err(OpStoreError::StaleRef {
            current: head_on(conn, &record.source_key, &record.ref_name).await?,
        });
    }
    let head = head_on(conn, &record.source_key, &record.ref_name).await?;
    if head != record.expected_old_ref_value {
        return Err(OpStoreError::StaleRef { current: head });
    }
    let publication = publication_after_confirm(record.profile);
    update_op_state(
        conn,
        &record,
        OperationState::Confirmed,
        Some(&confirmation.confirmed_commit),
        Some(&confirmation.confirmed_ref_value),
        None,
        publication,
    )
    .await?;
    upsert_head(
        conn,
        &record,
        &confirmation.confirmed_commit,
        &confirmation.confirmed_ref_value,
    )
    .await?;
    if let Some(event) = audit {
        enqueue_audit_on(conn, event).await?;
    }
    Ok((record, true))
}

#[async_trait]
impl OperationStore for PgOperationStore {
    async fn prepare_and_enqueue_audit(
        &self,
        request: PrepareOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError> {
        self.ensure_writable().await?;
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
        self.ensure_writable().await?;
        confirmation.validate()?;
        if let Some(event) = &audit {
            event.validate()?;
        }
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let (record, freshly_confirmed) =
            confirm_on(&mut tx, &confirmation, audit.as_ref()).await?;
        tx.commit().await.map_err(backend)?;
        if !freshly_confirmed {
            return Ok(record);
        }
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
        self.ensure_writable().await?;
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
        self.ensure_writable().await?;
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
        self.ensure_writable().await?;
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
        self.ensure_writable().await?;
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

    async fn release_writer(
        &self,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        generation: i64,
        released_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError> {
        self.ensure_writable().await?;
        let source_key = canonical_source_key(source_key)?;
        check_ref_value(ref_name, "refName")?;
        check_actor(writer_id, "writerId")?;
        let tx = self.pool.begin().await.map_err(backend)?;
        release_writer_on(
            tx,
            source_key,
            ref_name,
            writer_id,
            generation,
            released_at_unix,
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
        self.ensure_writable().await?;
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
        self.ensure_writable().await?;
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
        self.ensure_writable().await?;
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
        self.ensure_writable().await?;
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
        self.ensure_writable().await?;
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

    async fn pending_audit_page(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
        let mut conn = self.pool.acquire().await.map_err(backend)?;
        pending_audit_page_on(
            &mut conn,
            i64::try_from(limit).unwrap_or(i64::MAX),
            i64::try_from(offset).unwrap_or(i64::MAX),
        )
        .await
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
        self.ensure_writable().await?;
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
