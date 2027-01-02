//! Durable operation journal, writer coordination and audit outbox.
//!
//! One operation identity (idempotency key) yields at most one observable
//! result: re-preparing the same key with the same payload hash, profile
//! and expected-old value replays the existing record, and the same key
//! with any of them different is rejected.
//! An operation moves `Prepared -> Confirmed | Failed | Indeterminate`;
//! `Indeterminate` exists for the window where a crash may have happened
//! after the canonical effect but before the journal knew. It is resolved
//! only by reconciliation against an observed outcome, never by guessing.
//!
//! No transition announces atomicity across Git and SQL: confirmation in
//! the journal records that the caller observed (or performed) the
//! conditional ref update; the journal and the Git ref are reconciled on
//! recovery instead of pretending they committed atomically.
//!
//! Offline conservation (HDB-74 / DIST-SYN2): preparation persists the
//! reproducible payload body together with its destination (source,
//! ref, explicit CAS base, writer identity and generation) in the same
//! transaction as the operation row, so a kill during the save leaves
//! both records or neither and a restart hands the original body and
//! destination back. The hash kept by a remote journal never replaces
//! this local queue copy: until the receipt is persisted, the local
//! copy is the one that can be re-emitted. [`push_queued`] is the push
//! parcours over these primitives: it consults the operation by its
//! idempotency key before emitting, revalidates identity, authority,
//! revision and generation, never re-emits an indeterminate operation
//! blindly, and persists the receipt through the ordinary confirm or
//! reconcile transitions.
//!
//! The rehearsal parcours (HDB-97 / DIST-MIG2, in
//! [`crate::rehearsal`]) builds on the same primitives to apply a
//! pinned import plan to a trial destination: one deterministic key
//! per element, prepare before the copy, confirm chaining the
//! rehearsal ref from element fingerprint to element fingerprint,
//! and reconciliation of a prepared element against the bytes
//! actually present when an interrupted run resumes. Reverting
//! journals its own keys and deletes only files that still hash to
//! the plan, so later writes survive and exactly one authority
//! (the untouched source) remains active.
//!
//! Split in HDB-189 by reason to change into private
//! submodules: `identity` (payload hash, input bounds and
//! canonical source keys), `lease` (writer lease and its
//! fencing helpers), `operation` (durable operation
//! identity, records and queue copy), `receipt`
//! (operation and operational receipts, projections) and
//! `outbox` (pending dispatch port and audit outbox).
//! This facade keeps the coordination: the
//! [`OperationStore`] contract every profile implements
//! and [`push_queued`], which orders consultation,
//! dispatch and durable persistence, so surface, order,
//! errors and effects are unchanged. Submodules never
//! depend on this facade.

mod identity;
mod lease;
mod operation;
mod outbox;
mod receipt;

use async_trait::async_trait;

use identity::invalid;

pub use identity::{canonical_source_key, payload_hash, MAX_ACTOR_LEN, MAX_KEY_LEN, MAX_REF_LEN};
pub use lease::WriterLease;
pub use operation::{
    ConfirmOperation, ObservedOutcome, OpStoreError, OperationRecord, OperationState,
    PrepareOperation, QueuedOperation, SourceProfile,
};
pub use outbox::{
    ActorProvenance, AuditOutboxEvent, AuditOutboxRecord, PushAuthority, PushPort, SubmitOutcome,
};
pub use receipt::{
    OperationalReceipt, OperationalReceiptInput, ProjectionEntry, ProjectionHead,
    RebuildProjection, Receipt,
};

pub(crate) use identity::{check_actor, check_key, check_ref_value};
pub(crate) use lease::{check_expected_lease, lease_contended};
pub(crate) use operation::{attach_payload, check_prepare_identity};

/// Page size for pending-audit reads and drains (HDB-307): a
/// backlog drain never materializes more than one page at once.
pub const PENDING_AUDIT_PAGE_SIZE: usize = 100;

/// Persistence port for the operation journal and coordination state.
///
/// Implementations must make each method's writes atomic in their own
/// backend (one SQL transaction) and must enforce the state machine and
/// fencing rules identically. Cross-system atomicity with Git is never
/// claimed: `Indeterminate` plus reconciliation is the recovery path.
#[async_trait]
pub trait OperationStore: Send + Sync {
    /// Journals an operation, or replays the existing record when the
    /// identity, payload hash, profile and expected-old value already
    /// match; any difference is rejected with `PayloadMismatch` and no
    /// state change. When `audit` is given, the outbox row is written in
    /// the same transaction as the journal row (the SQL-profile
    /// pattern), including on a replay: a new event is enqueued exactly
    /// as on a first prepare, and an already-stored identical event
    /// stays stored once.
    async fn prepare_and_enqueue_audit(
        &self,
        request: PrepareOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Looks up one operation by idempotency key.
    async fn get(&self, idempotency_key: &str) -> Result<Option<OperationRecord>, OpStoreError>;

    /// Returns the recoverable receipt of one operation.
    async fn receipt(&self, idempotency_key: &str) -> Result<Receipt, OpStoreError>;

    /// Confirms a prepared operation at its declared profile point.
    ///
    /// Fails with `StaleGeneration` for a fenced writer, `StaleRef` when
    /// the confirmed head moved past the CAS base, and
    /// `InvalidTransition` unless the operation is `Prepared`.
    /// Re-confirming with identical values replays the same record.
    /// When `audit` is given it is enqueued in the same transaction.
    async fn confirm_and_enqueue_audit(
        &self,
        confirmation: ConfirmOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Marks a prepared operation conclusively failed (never applied).
    async fn fail(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Marks a prepared operation indeterminate after an uncertain crash
    /// window (the effect may or may not have landed).
    async fn mark_indeterminate(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Resolves a prepared/indeterminate operation from an observed
    /// outcome in the canonical source. `Present` confirms it at the
    /// observed commit/ref; `Absent` fails it. Terminal records replay
    /// only when the observation matches their recorded outcome.
    async fn reconcile(
        &self,
        idempotency_key: &str,
        observed: ObservedOutcome,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Acquires or takes over the writer lease for a source and ref,
    /// conditionally on the caller's expected snapshot (CAS).
    ///
    /// `expected` is the lease the caller observed when it decided
    /// to acquire (`None` when it observed no lease). Inside one
    /// transaction the current row must still match it exactly
    /// (holder, generation and durable expiry); otherwise the call
    /// loses with `LeaseContended` and mints nothing, so two
    /// processes that both read an empty or expired scope cannot
    /// both hold live generations. The current holder re-acquiring
    /// a lease that was never released keeps its generation and
    /// updates the durable expiry to `lease_expires_at_unix`.
    /// Acquiring a durably released lease is a succession for every
    /// writer, the releasing holder included: it is refused with
    /// `UnresolvedEffects` while any operation for the source and
    /// ref is prepared or indeterminate, and otherwise receives
    /// the next generation with the release stamp cleared, fencing
    /// the released generation. A different writer is refused with
    /// `UnresolvedEffects` under the same unresolved condition;
    /// otherwise it receives the next generation, fencing the
    /// previous writer. Whether a live or expired lease may be
    /// succeeded is the caller's decision, encoded in the snapshot
    /// it presents; this method guarantees that decision was taken
    /// against the lease that is still current at commit time.
    async fn acquire_writer(
        &self,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        expected: Option<WriterLease>,
        lease_expires_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError>;

    /// Durably releases the caller's writer lease generation.
    ///
    /// The release is conditional on the lease still naming
    /// `writer_id` at `generation`: the current writer/generation
    /// is retained with `released_at_unix` stamped, so any process
    /// can later reconcile the released tombstone and every older
    /// token stays fenced. Releasing again the same writer and
    /// generation while that generation is still current replays
    /// the stored lease unchanged; a generation a successor
    /// already superseded fails with `StaleGeneration` and touches
    /// nothing, so a duplicate release can never disturb the
    /// successor's lease. No lease row fails with `NoWriter`.
    /// Release never
    /// resolves prepared or indeterminate operations: succession
    /// stays blocked until explicit reconciliation, exactly as
    /// after an expiry.
    async fn release_writer(
        &self,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        generation: i64,
        released_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError>;

    /// Returns the current writer lease, when one exists.
    async fn current_writer(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<WriterLease>, OpStoreError>;

    /// Lists prepared/indeterminate operations for a source and ref.
    async fn unresolved(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<OperationRecord>, OpStoreError>;

    /// Returns one operation with its conserved payload body (the
    /// local reproducible copy), when the operation exists. Rows
    /// written before payload conservation fail with
    /// [`OpStoreError::MissingPayload`]; a body that no longer hashes
    /// to the recorded identity fails closed as a backend error.
    async fn queued(&self, idempotency_key: &str) -> Result<Option<QueuedOperation>, OpStoreError>;

    /// Lists the local queue for a source and ref: every unresolved
    /// operation in preparation order, payload bodies attached. This
    /// is the copy that survives until each receipt is persisted; an
    /// empty result means nothing local awaits emission.
    async fn pending_queue(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<QueuedOperation>, OpStoreError>;

    /// Returns the last confirmed ref value (CAS head), when confirmed.
    async fn confirmed_head(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<String>, OpStoreError>;

    /// Marks a confirmed service-managed operation as externally published.
    async fn mark_published(&self, idempotency_key: &str) -> Result<OperationRecord, OpStoreError>;

    /// Keeps an operational receipt under its own authority. Replaying
    /// the same identity and payload returns the stored receipt; a
    /// different payload under the same identity is rejected.
    async fn record_operational_receipt(
        &self,
        input: OperationalReceiptInput,
    ) -> Result<OperationalReceipt, OpStoreError>;

    /// Looks up one operational receipt.
    async fn operational_receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<OperationalReceipt>, OpStoreError>;

    /// Rebuilds a projection from a journal-confirmed revision.
    ///
    /// Refused unless the journal holds a confirmed operation for the
    /// source and ref at exactly this commit and ref value.
    async fn rebuild_projection(
        &self,
        rebuild: RebuildProjection,
    ) -> Result<ProjectionHead, OpStoreError>;

    /// Returns the current projection, when one was rebuilt.
    async fn projection(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<ProjectionHead>, OpStoreError>;

    /// Drops a projection (simulates losing derived state).
    async fn clear_projection(&self, source_key: &str, ref_name: &str) -> Result<(), OpStoreError>;

    /// Enqueues one audit event in the outbox (deduplicated by identity).
    async fn enqueue_audit(
        &self,
        event: AuditOutboxEvent,
    ) -> Result<AuditOutboxRecord, OpStoreError>;

    /// Lists pending (queued, not yet sink-confirmed) audit events in
    /// enqueue order.
    ///
    /// Drain loops must prefer [`OperationStore::pending_audit_page`]
    /// (HDB-307) so a large backlog is never materialized at once;
    /// this remains the whole-set read for diagnostics and tests.
    async fn pending_audit(&self) -> Result<Vec<AuditOutboxRecord>, OpStoreError>;

    /// Lists one page of pending audit events in enqueue order
    /// (HDB-307): at most `limit` rows starting at `offset`.
    ///
    /// Real backends push the bound into SQL (`LIMIT`/`OFFSET`);
    /// the default implementation serves test doubles by paging
    /// the whole-set read. Drain loops fetch successive pages at
    /// offset 0, marking each delivered row before the next fetch,
    /// so only one page lives in memory at a time.
    async fn pending_audit_page(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
        let page: Vec<AuditOutboxRecord> = self
            .pending_audit()
            .await?
            .into_iter()
            .skip(offset)
            .take(limit)
            .collect();
        Ok(page)
    }

    /// Looks up one outbox event by identity.
    async fn audit_event(&self, event_id: &str) -> Result<Option<AuditOutboxRecord>, OpStoreError>;

    /// Confirms delivery of one outbox event by the owner sink.
    async fn mark_audit_delivered(
        &self,
        event_id: &str,
        delivery_ref: &str,
    ) -> Result<AuditOutboxRecord, OpStoreError>;
}

/// Pushes one queued operation to `port` and persists its receipt.
///
/// The operation is consulted by its idempotency key before anything
/// is emitted, and the consultation revalidates, in order: the
/// conserved body against its recorded hash (identity), the queued
/// destination against the port's authority, and the presenting
/// writer/generation against the operation's own. Then:
///
/// - `Confirmed`: the stored receipt is returned and the port is
///   never called, so repeating a push whose first response was lost
///   yields the same receipt with no duplicate change.
/// - `Failed`: the stored receipt is returned; a terminal operation
///   is never re-emitted. A semantic change needs a new operation
///   identity, not a reuse of this key (and reusing the key with a
///   different payload already fails at prepare time).
/// - `Indeterminate`: the port is asked what it actually holds
///   (`observe`) and the operation is reconciled from that answer
///   before any re-emission is even considered; a blind resubmit
///   under the same key never happens.
/// - `Prepared`: the CAS base is revalidated against the confirmed
///   head and the lease against the presenting generation before
///   the single emission. `Applied` persists the receipt through
///   the ordinary conditional confirm; `NotApplied` fails the
///   operation; `Unknown` marks it indeterminate and returns that
///   receipt, leaving consultation as the next step.
///
/// Errors are returned, never swallowed: if the port applied the
/// payload but persisting the receipt fails, the error surfaces and
/// the operation stays consultable by key instead of being silently
/// re-emitted. No cross-system atomicity is claimed; the persisted
/// receipt, not the caller's memory of a response, is the truth.
pub async fn push_queued<S>(
    store: &S,
    port: &dyn PushPort,
    idempotency_key: &str,
    writer_id: &str,
    generation: i64,
) -> Result<Receipt, OpStoreError>
where
    S: OperationStore + ?Sized,
{
    check_key(idempotency_key, "idempotencyKey")?;
    check_actor(writer_id, "writerId")?;
    if generation < 1 {
        return Err(invalid("generation must be >= 1"));
    }
    // Consult first: the local queue copy is authoritative until the
    // receipt is persisted, and a missing key is an error, never an
    // invitation to invent a body.
    let queued = store
        .queued(idempotency_key)
        .await?
        .ok_or_else(|| OpStoreError::NotFound {
            key: idempotency_key.to_string(),
        })?;
    queued.verify_payload_hash()?;
    let record = queued.record.clone();
    let authority = port.authority();
    if !authority.matches(&record) {
        return Err(OpStoreError::AuthorityMismatch {
            key: idempotency_key.to_string(),
            expected: authority.render(),
            actual: PushAuthority::render_record(&record),
        });
    }
    if record.writer_id != writer_id || record.generation != generation {
        let current = store
            .current_writer(&record.source_key, &record.ref_name)
            .await?
            .map_or(record.generation, |lease| lease.generation);
        return Err(OpStoreError::StaleGeneration {
            current,
            presented: generation,
        });
    }
    match record.state {
        OperationState::Confirmed | OperationState::Failed => {
            Ok(store.receipt(idempotency_key).await?)
        }
        OperationState::Indeterminate => {
            let observed = port.observe(&queued).await?;
            let resolved = store.reconcile(idempotency_key, observed).await?;
            Ok(Receipt::from(&resolved))
        }
        OperationState::Prepared => {
            // Revalidate revision and generation before emitting:
            // the explicit base must still be the confirmed head and
            // the presenting writer must still hold the lease.
            let head = store
                .confirmed_head(&record.source_key, &record.ref_name)
                .await?;
            if head != record.expected_old_ref_value {
                return Err(OpStoreError::StaleRef { current: head });
            }
            match store
                .current_writer(&record.source_key, &record.ref_name)
                .await?
            {
                None => {
                    return Err(OpStoreError::NoWriter {
                        source_key: record.source_key.clone(),
                        ref_name: record.ref_name.clone(),
                    });
                }
                Some(lease) if lease.writer_id != writer_id || lease.generation != generation => {
                    return Err(OpStoreError::StaleGeneration {
                        current: lease.generation,
                        presented: generation,
                    });
                }
                Some(_) => {}
            }
            match port.submit(&queued).await? {
                SubmitOutcome::Applied {
                    confirmed_commit,
                    confirmed_ref_value,
                } => {
                    let confirmed = store
                        .confirm_and_enqueue_audit(
                            ConfirmOperation {
                                idempotency_key: idempotency_key.to_string(),
                                writer_id: writer_id.to_string(),
                                generation,
                                confirmed_commit,
                                confirmed_ref_value,
                                expected_old_ref_value: record.expected_old_ref_value.clone(),
                            },
                            None,
                        )
                        .await?;
                    Ok(Receipt::from(&confirmed))
                }
                SubmitOutcome::NotApplied => {
                    let failed = store
                        .fail(
                            idempotency_key,
                            writer_id,
                            generation,
                            "not-applied-on-push",
                        )
                        .await?;
                    Ok(Receipt::from(&failed))
                }
                SubmitOutcome::Unknown { reason } => {
                    let indeterminate = store
                        .mark_indeterminate(idempotency_key, writer_id, generation, &reason)
                        .await?;
                    Ok(Receipt::from(&indeterminate))
                }
            }
        }
    }
}
