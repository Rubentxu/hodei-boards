//! Execution outbox and reference-executor delivery use cases
//! (HDB-35 / INT-01), shared by the CLI and library consumers.
//!
//! The outbox is not a new store: it composes the durable operation
//! journal (HST-02) exactly as hosted claims compose it. Issuing a
//! request prepares and confirms one journal operation (payload =
//! canonical request bytes, confirmation pinned at the bound task
//! revision) and enqueues the delivery row in the same audit
//! outbox; the canonical request payload itself is kept as an
//! operational receipt so it can be read back durably. Delivery is
//! at-least-once: an attempt row is journaled before the consumer
//! is called, the consumer deduplicates by request identity, and
//! receipts are deduplicated by (request, sequence). A lost
//! response leaves the request `unknown-result` until
//! reconciliation through the consumer's lookup *before* any
//! re-emission. At-least-once delivery plus consumer dedup is not
//! exactly-once external execution, and nothing here claims it.
//!
//! This service holds no task and writes no task file: it cannot
//! move a task to `Done` even by mistake. Receiving a result does
//! not widen permissions and does not accredit a criterion; the
//! projection only associates a faithful, still-current result
//! receipt with its criterion for the evidence rules to judge.
//! Work orders stay Factory-owned references and runs stay
//! runtime-owned references; Boards keeps delivery states,
//! receipts and projections only.

use std::path::PathBuf;
use std::sync::Arc;

use hodei_boards_backlog::claims::task_revision;
use hodei_boards_backlog::evidence::{criterion_at, current_criteria};
use hodei_boards_backlog::extension::parse_extension;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    context_hrn, criterion_identity, derive_delivery_state, evaluate_receipt,
    latest_result_receipt, sha256_hex, CurrentBinding, DeliveryState,
    ExecutionError as ContractError, ExecutionLimits, ExecutionReceipt, ExecutionRequest,
    ExecutionRoute, ReceiptKind, ReceiptRejectionCode, ReceiptVerdict, ReferenceExecutor, RunRef,
    VerifiedPrincipal, WorkOrderRef, MAX_RECEIPT_SEQUENCE, PRINCIPAL_LOCAL,
    PROVIDER_COMPATIBLE_FILE,
};
use hodei_boards_store::{
    canonical_source_key, payload_hash, ActorProvenance, AuditOutboxEvent, ConfirmOperation,
    OpStoreError, OperationalReceiptInput, PrepareOperation, SourceProfile, SqliteOperationStore,
};
use hodei_hrn::Hrn;
use serde::Serialize;
use tokio::sync::Mutex;

use crate::task_context::{default_source_id, LOCAL_ACCOUNT};

/// Audit-outbox action naming the durable delivery row.
pub const EXECUTION_OUTBOX_ACTION: &str = "execution.request";
/// Operational receipt kind holding the canonical request payload.
pub const REQUEST_RECEIPT_KIND: &str = "execution-request";
/// Operational receipt kind holding one delivery receipt payload.
pub const RECEIPT_RECEIPT_KIND: &str = "execution-receipt";
/// Operational receipt kind holding one delivery attempt row.
pub const DELIVERY_ATTEMPT_KIND: &str = "execution-delivery";
/// Receipt sequences probed when enumerating a request's receipts.
/// The journal exposes point lookups only, so enumeration probes
/// contiguous identities with gaps skipped up to this bound; the
/// reference consumer sequences from 1 without gaps. The bound is
/// the core contract's [`MAX_RECEIPT_SEQUENCE`]: validation,
/// ingestion and enumeration all enforce the same limit.
pub const RECEIPT_PROBE_LIMIT: u64 = MAX_RECEIPT_SEQUENCE;

/// Failure of an execution-service call. Messages carry no values
/// from another scope: receipt rejections are value-free codes and
/// a missing request is indistinguishable from a withheld one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionServiceError {
    /// The typed contract refused the input.
    Contract(ContractError),
    /// Same request identity already issued with different content.
    PayloadMismatch {
        /// Request identity the caller presented.
        request_id: String,
    },
    /// No such (visible) execution request.
    NotFound,
    /// A read-only state query found no issued request to read.
    NoRequestToRead,
    /// A receipt did not bind to the stored request or its actor.
    ReceiptRejected {
        /// Value-free rejection code.
        code: ReceiptRejectionCode,
    },
    /// The request deadline has passed; no delivery was attempted.
    DeadlineExceeded,
    /// The authorized delivery budget is exhausted.
    DeliveriesExhausted,
    /// The durable journal failed; fail-closed, never treated as free.
    Storage(OpStoreError),
}

impl std::fmt::Display for ExecutionServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Contract(error) => write!(f, "{error}"),
            Self::PayloadMismatch { request_id } => write!(
                f,
                "execution request {request_id} already exists with different content"
            ),
            Self::NotFound => f.write_str("execution request not found"),
            Self::NoRequestToRead => f.write_str(
                "no execution request to read: issue one first or pass --request <request-id>",
            ),
            Self::ReceiptRejected { code } => {
                write!(f, "receipt rejected: {}", code.as_str())
            }
            Self::DeadlineExceeded => f.write_str("execution delivery deadline exceeded"),
            Self::DeliveriesExhausted => f.write_str("authorized delivery budget exhausted"),
            Self::Storage(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ExecutionServiceError {}

impl From<ContractError> for ExecutionServiceError {
    fn from(error: ContractError) -> Self {
        Self::Contract(error)
    }
}

impl From<OpStoreError> for ExecutionServiceError {
    fn from(error: OpStoreError) -> Self {
        match error {
            OpStoreError::PayloadMismatch { .. } => Self::Storage(error),
            other => Self::Storage(other),
        }
    }
}

fn op_key(request_id: &str) -> String {
    format!("exec-request:{request_id}")
}

fn outbox_event_id(request_id: &str) -> String {
    format!("exec-outbox:{request_id}")
}

fn exec_ref(request_id: &str) -> String {
    format!("execution-request:{request_id}")
}

fn receipt_key(request_id: &str, sequence: u64) -> String {
    format!("exec-receipt:{request_id}:seq:{sequence}")
}

fn attempt_key(request_id: &str, attempt: u32) -> String {
    format!("exec-delivery:{request_id}:{attempt}")
}

fn provenance_for(principal: &VerifiedPrincipal) -> ActorProvenance {
    let is_canonical_hrn = principal
        .subject
        .parse::<Hrn>()
        .map(|hrn| hrn.canonical() == principal.subject)
        .unwrap_or(false);
    match (&principal.account, is_canonical_hrn) {
        (Some(account), true) => ActorProvenance::Verified {
            actor_hrn: principal.subject.clone(),
            account: account.clone(),
        },
        _ => ActorProvenance::ExternalDeclared {
            declared_author: principal.subject.clone(),
        },
    }
}

fn outbox_event(request: &ExecutionRequest, source_key: &str) -> AuditOutboxEvent {
    AuditOutboxEvent {
        event_id: outbox_event_id(&request.request_id),
        operation_key: Some(op_key(&request.request_id)),
        action: EXECUTION_OUTBOX_ACTION.to_string(),
        provenance: provenance_for(&request.effective_actor),
        source_key: Some(source_key.to_string()),
        outcome: "confirmed".to_string(),
        confirmed_commit: Some(request.task_revision.clone()),
        confirmed_ref_value: Some(request.task_revision.clone()),
    }
}

/// Outcome of issuing one request at the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedRequest {
    /// The durable request as read back from the journal.
    pub request: ExecutionRequest,
    /// Whether this call replayed an already-issued identity.
    pub replayed: bool,
    /// Writer generation the issuance confirmed under.
    pub generation: i64,
}

/// Per-receipt ingest outcome inside a delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptIngestOutcome {
    /// Consumer sequence of the receipt.
    pub sequence: u64,
    /// Receipt identity.
    pub receipt_id: String,
    /// `current`, `historical` or `duplicate`.
    pub verdict: &'static str,
}

/// Report of one delivery attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryReport {
    /// Request identity.
    pub request_id: String,
    /// Delivery attempt number journaled for this call.
    pub attempt: u32,
    /// Whether the consumer response was lost after the consumer
    /// was called (state stays `unknown-result` until reconciled).
    pub response_lost: bool,
    /// Per-receipt ingest outcomes; empty when the response was lost.
    pub verdicts: Vec<ReceiptIngestOutcome>,
}

/// Report of one reconciliation (no re-emission).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileReport {
    /// Request identity.
    pub request_id: String,
    /// Whether the request is now receipt-backed. `false` means the
    /// consumer holds nothing for it; re-emitting stays forbidden
    /// until a lookup answers.
    pub reconciled: bool,
    /// Per-receipt ingest outcomes from the lookup, when ingested.
    pub verdicts: Vec<ReceiptIngestOutcome>,
}

/// One stored receipt with its verdict against the current binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedReceipt {
    /// The receipt as stored.
    pub receipt: ExecutionReceipt,
    /// `current`, `historical`, or `unverifiable` (faithful when
    /// stored, but its delegation no longer verifies at read time;
    /// it then accredits nothing).
    pub verdict: &'static str,
}

/// Boards-side delivery projection: states, receipts and the
/// associated current result only. No task state is implied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryProjection {
    /// Request identity.
    pub request_id: String,
    /// Wire state including the `unknown-result` overlay.
    pub state: String,
    /// Receipt-derived delivery state.
    pub delivery_state: DeliveryState,
    /// Whether a delivery happened but no receipt is observed yet.
    pub unknown_result: bool,
    /// Journaled delivery attempts.
    pub delivery_attempts: u32,
    /// Stored receipts with verdicts, in sequence order.
    pub receipts: Vec<ProjectedReceipt>,
    /// Latest still-current result receipt, when one associates.
    pub current_result: Option<ExecutionReceipt>,
    /// Latest Factory work-order link among current receipts.
    pub work_order_ref: Option<WorkOrderRef>,
    /// Run behind the current result, when present.
    pub run_ref: Option<RunRef>,
}

/// Durable execution outbox over one canonical source. One instance
/// serializes its callers in-process; across processes the journal
/// writer lease and identity checks remain the fencing authority.
pub struct ExecutionService {
    store: Arc<dyn hodei_boards_store::OperationStore>,
    source_key: String,
    lock: Mutex<()>,
}

impl ExecutionService {
    /// Builds the service over a journal store for one canonical
    /// source HRN (validated verbatim).
    pub fn new(
        store: Arc<dyn hodei_boards_store::OperationStore>,
        source_key: impl Into<String>,
    ) -> Result<Self, ExecutionServiceError> {
        let source_key = canonical_source_key(&source_key.into()).map_err(|_| {
            ExecutionServiceError::Contract(ContractError::InvalidField("sourceKey"))
        })?;
        Ok(Self {
            store,
            source_key,
            lock: Mutex::new(()),
        })
    }

    /// Canonical source HRN this service writes under.
    #[must_use]
    pub fn source_key(&self) -> &str {
        &self.source_key
    }

    async fn read_request_locked(
        &self,
        request_id: &str,
    ) -> Result<Option<ExecutionRequest>, ExecutionServiceError> {
        let Some(stored) = self.store.operational_receipt(&op_key(request_id)).await? else {
            return Ok(None);
        };
        if stored.kind != REQUEST_RECEIPT_KIND || stored.source_key != self.source_key {
            return Err(ExecutionServiceError::Storage(OpStoreError::Backend(
                "stored execution request is corrupt".to_string(),
            )));
        }
        let parsed: ExecutionRequest = serde_json::from_str(&stored.detail).map_err(|_| {
            ExecutionServiceError::Storage(OpStoreError::Backend(
                "stored execution request is corrupt".to_string(),
            ))
        })?;
        if parsed.canonical_json() != stored.detail.as_bytes()
            || payload_hash(parsed.canonical_json().as_slice()) != stored.payload_hash
        {
            return Err(ExecutionServiceError::Storage(OpStoreError::Backend(
                "stored execution request is corrupt".to_string(),
            )));
        }
        Ok(Some(parsed))
    }

    async fn count_attempts(&self, request_id: &str) -> Result<u32, ExecutionServiceError> {
        let mut count = 0u32;
        loop {
            let next = count + 1;
            if self
                .store
                .operational_receipt(&attempt_key(request_id, next))
                .await?
                .is_some()
            {
                count = next;
            } else {
                return Ok(count);
            }
        }
    }

    async fn collect_receipts(
        &self,
        request_id: &str,
    ) -> Result<Vec<ExecutionReceipt>, ExecutionServiceError> {
        let mut receipts = Vec::new();
        for sequence in 1..=RECEIPT_PROBE_LIMIT {
            let Some(stored) = self
                .store
                .operational_receipt(&receipt_key(request_id, sequence))
                .await?
            else {
                continue;
            };
            let parsed: ExecutionReceipt = serde_json::from_str(&stored.detail).map_err(|_| {
                ExecutionServiceError::Storage(OpStoreError::Backend(
                    "stored execution receipt is corrupt".to_string(),
                ))
            })?;
            receipts.push(parsed);
        }
        receipts.sort_by_key(|receipt| receipt.sequence);
        Ok(receipts)
    }

    /// Issues (or idempotently replays) one request at the durable
    /// outbox. The journal operation is prepared and confirmed in
    /// the HST-02 journal and the delivery row enqueued in its
    /// audit outbox before the request payload receipt is kept, so
    /// a confirmed operational request always precedes delivery.
    pub async fn issue(
        &self,
        request: &ExecutionRequest,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<IssuedRequest, ExecutionServiceError> {
        request.validate(delegator_may, now_unix)?;
        let _guard = self.lock.lock().await;
        let key = op_key(&request.request_id);
        if let Some(existing) = self.store.operational_receipt(&key).await? {
            let same = existing.kind == REQUEST_RECEIPT_KIND
                && existing.source_key == self.source_key
                && existing.detail.as_bytes() == request.canonical_json().as_slice();
            if !same {
                return Err(ExecutionServiceError::PayloadMismatch {
                    request_id: request.request_id.clone(),
                });
            }
            let stored = self
                .read_request_locked(&request.request_id)
                .await?
                .expect("receipt just observed");
            let generation = self
                .store
                .get(&key)
                .await?
                .map_or(0, |record| record.generation);
            return Ok(IssuedRequest {
                request: stored,
                replayed: true,
                generation,
            });
        }
        let writer_id = request.effective_actor.subject.clone();
        let ref_name = exec_ref(&request.request_id);
        // Non-claim journal writers carry no lease expiry (0); the
        // expected snapshot keeps acquisition conditional so a
        // concurrent process minting this ref first wins fail-closed.
        let expected = self
            .store
            .current_writer(&self.source_key, &ref_name)
            .await?;
        let lease = self
            .store
            .acquire_writer(&self.source_key, &ref_name, &writer_id, expected, 0)
            .await?;
        let payload = request.canonical_json();
        self.store
            .prepare_and_enqueue_audit(
                PrepareOperation {
                    idempotency_key: key.clone(),
                    source_key: self.source_key.clone(),
                    ref_name: ref_name.clone(),
                    payload: payload.clone(),
                    profile: SourceProfile::ServiceManaged,
                    expected_old_ref_value: None,
                    writer_id: writer_id.clone(),
                    generation: lease.generation,
                },
                None,
            )
            .await?;
        self.store
            .confirm_and_enqueue_audit(
                ConfirmOperation {
                    idempotency_key: key.clone(),
                    writer_id: writer_id.clone(),
                    generation: lease.generation,
                    confirmed_commit: request.task_revision.clone(),
                    confirmed_ref_value: request.task_revision.clone(),
                    expected_old_ref_value: None,
                },
                Some(outbox_event(request, &self.source_key)),
            )
            .await?;
        self.store
            .record_operational_receipt(OperationalReceiptInput {
                idempotency_key: key,
                source_key: self.source_key.clone(),
                ref_name,
                kind: REQUEST_RECEIPT_KIND.to_string(),
                payload: payload.clone(),
                detail: String::from_utf8(payload).unwrap_or_default(),
            })
            .await?;
        Ok(IssuedRequest {
            request: request.clone(),
            replayed: false,
            generation: lease.generation,
        })
    }

    /// Reads back one issued request by identity.
    pub async fn read_request(
        &self,
        request_id: &str,
    ) -> Result<Option<ExecutionRequest>, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        self.read_request_locked(request_id).await
    }

    /// Request identities whose delivery row is still pending in
    /// the journal outbox, in enqueue order.
    pub async fn pending_requests(&self) -> Result<Vec<String>, ExecutionServiceError> {
        let pending = self.store.pending_audit().await?;
        Ok(pending
            .into_iter()
            .filter(|record| record.event.action == EXECUTION_OUTBOX_ACTION)
            .filter_map(|record| {
                record
                    .event
                    .event_id
                    .strip_prefix("exec-outbox:")
                    .map(str::to_string)
            })
            .collect())
    }

    async fn ingest_locked(
        &self,
        request: &ExecutionRequest,
        receipt: &ExecutionReceipt,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<ReceiptIngestOutcome, ExecutionServiceError> {
        let verdict = evaluate_receipt(request, receipt, current, delegator_may, now_unix)
            .map_err(|code| ExecutionServiceError::ReceiptRejected { code })?;
        if receipt.sequence > RECEIPT_PROBE_LIMIT {
            return Err(ExecutionServiceError::Contract(
                ContractError::InvalidField("sequence"),
            ));
        }
        let key = receipt_key(&request.request_id, receipt.sequence);
        let payload = receipt.canonical_json();
        if let Some(existing) = self.store.operational_receipt(&key).await? {
            let same = existing.kind == RECEIPT_RECEIPT_KIND
                && existing.source_key == self.source_key
                && existing.payload_hash == payload_hash(&payload)
                && existing.detail.as_bytes() == payload.as_slice();
            if same {
                return Ok(ReceiptIngestOutcome {
                    sequence: receipt.sequence,
                    receipt_id: receipt.receipt_id.clone(),
                    verdict: "duplicate",
                });
            }
            return Err(ExecutionServiceError::PayloadMismatch {
                request_id: receipt.receipt_id.clone(),
            });
        }
        self.store
            .record_operational_receipt(OperationalReceiptInput {
                idempotency_key: key,
                source_key: self.source_key.clone(),
                ref_name: exec_ref(&request.request_id),
                kind: RECEIPT_RECEIPT_KIND.to_string(),
                payload: payload.clone(),
                detail: String::from_utf8(payload).unwrap_or_default(),
            })
            .await?;
        Ok(ReceiptIngestOutcome {
            sequence: receipt.sequence,
            receipt_id: receipt.receipt_id.clone(),
            verdict: match verdict {
                ReceiptVerdict::Current => "current",
                ReceiptVerdict::Historical => "historical",
            },
        })
    }

    /// Ingests one externally presented receipt (authenticated by
    /// binding: only the effective actor's faithful echo is
    /// accepted; rejections are value-free). Faithful-but-stale
    /// receipts are stored as history. Duplicates replay.
    pub async fn ingest_receipt(
        &self,
        request_id: &str,
        receipt: &ExecutionReceipt,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<ReceiptIngestOutcome, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        let Some(request) = self.read_request_locked(request_id).await? else {
            return Err(ExecutionServiceError::NotFound);
        };
        if receipt.request_id != request_id {
            return Err(ExecutionServiceError::ReceiptRejected {
                code: ReceiptRejectionCode::BindingMismatch,
            });
        }
        self.ingest_locked(&request, receipt, current, delegator_may, now_unix)
            .await
    }

    async fn mark_delivered(
        &self,
        request_id: &str,
        delivery_ref: &str,
    ) -> Result<(), ExecutionServiceError> {
        let reference = if delivery_ref.is_empty() {
            request_id
        } else {
            delivery_ref
        };
        self.store
            .mark_audit_delivered(&outbox_event_id(request_id), reference)
            .await?;
        Ok(())
    }

    /// Delivers one request to the reference consumer (at least
    /// once), journals the attempt before calling it, ingests the
    /// minted receipts idempotently and only then confirms the
    /// outbox row delivered. With `lose_response`, the consumer is
    /// called but its response is discarded: the attempt stays
    /// journaled, no receipt is ingested, and the projection reads
    /// `unknown-result` until [`Self::reconcile`].
    ///
    /// Two replay guards run before any new emission, so a retry
    /// never burns budget or collides with stored receipts:
    ///
    /// - stored receipts with a consumer that holds nothing (a
    ///   fresh process) replay the stored receipts as duplicates,
    ///   with no new attempt journaled and no consumer call;
    /// - a pending attempt without receipts (`unknown-result`)
    ///   reconciles through the consumer lookup first and only
    ///   re-emits when that lookup confirms the consumer holds
    ///   nothing for the request. A second effect is never
    ///   emitted blindly.
    #[allow(clippy::too_many_arguments)]
    pub async fn deliver(
        &self,
        request_id: &str,
        harness: &mut ReferenceExecutor,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
        lose_response: bool,
    ) -> Result<DeliveryReport, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        let Some(request) = self.read_request_locked(request_id).await? else {
            return Err(ExecutionServiceError::NotFound);
        };
        if now_unix > request.limits.deadline_unix {
            return Err(ExecutionServiceError::DeadlineExceeded);
        }
        let attempts = self.count_attempts(request_id).await?;
        let stored = self.collect_receipts(request_id).await?;
        let looked_up: Option<Vec<ExecutionReceipt>> =
            harness.lookup(request_id).map(<[ExecutionReceipt]>::to_vec);
        if !stored.is_empty() && looked_up.is_none() {
            // Cross-process replay: this consumer never saw the
            // request, so calling it would mint divergent receipts
            // (a new delivery attempt number) colliding with the
            // stored ones. The stored receipts are the durable
            // truth; report them as duplicates without journaling
            // an attempt or calling the consumer.
            let verdicts = stored
                .iter()
                .map(|receipt| ReceiptIngestOutcome {
                    sequence: receipt.sequence,
                    receipt_id: receipt.receipt_id.clone(),
                    verdict: "duplicate",
                })
                .collect();
            return Ok(DeliveryReport {
                request_id: request_id.to_string(),
                attempt: attempts,
                response_lost: false,
                verdicts,
            });
        }
        if attempts > 0 && stored.is_empty() {
            if let Some(minted) = &looked_up {
                // Unknown-result: reconcile through the lookup
                // before any re-emission. No new attempt is
                // journaled and the consumer is not called again.
                let mut verdicts = Vec::new();
                for receipt in minted {
                    verdicts.push(
                        self.ingest_locked(&request, receipt, current, delegator_may, now_unix)
                            .await?,
                    );
                }
                let delivery_ref = minted
                    .last()
                    .map(|receipt| receipt.receipt_id.clone())
                    .unwrap_or_else(|| request_id.to_string());
                self.mark_delivered(request_id, &delivery_ref).await?;
                return Ok(DeliveryReport {
                    request_id: request_id.to_string(),
                    attempt: attempts,
                    response_lost: false,
                    verdicts,
                });
            }
            // The lookup confirms this consumer holds nothing for
            // the request; only now may delivery re-emit below.
        }
        if attempts >= request.limits.max_deliveries {
            return Err(ExecutionServiceError::DeliveriesExhausted);
        }
        let attempt = attempts + 1;
        let attempt_payload = serde_json::json!({
            "requestId": request_id,
            "attempt": attempt,
            "at": now_unix,
        })
        .to_string();
        self.store
            .record_operational_receipt(OperationalReceiptInput {
                idempotency_key: attempt_key(request_id, attempt),
                source_key: self.source_key.clone(),
                ref_name: exec_ref(request_id),
                kind: DELIVERY_ATTEMPT_KIND.to_string(),
                payload: attempt_payload.clone().into_bytes(),
                detail: attempt_payload,
            })
            .await?;
        let minted = harness.consume(&request, delegator_may, attempt, now_unix);
        if lose_response {
            return Ok(DeliveryReport {
                request_id: request_id.to_string(),
                attempt,
                response_lost: true,
                verdicts: Vec::new(),
            });
        }
        let mut verdicts = Vec::new();
        for receipt in &minted {
            verdicts.push(
                self.ingest_locked(&request, receipt, current, delegator_may, now_unix)
                    .await?,
            );
        }
        let delivery_ref = minted
            .last()
            .map(|receipt| receipt.receipt_id.clone())
            .unwrap_or_else(|| request_id.to_string());
        self.mark_delivered(request_id, &delivery_ref).await?;
        Ok(DeliveryReport {
            request_id: request_id.to_string(),
            attempt,
            response_lost: false,
            verdicts,
        })
    }

    /// Reconciles a lost response *before* any re-emission: when
    /// receipts are already stored nothing happens; otherwise the
    /// consumer is asked through its lookup (no new delivery, no
    /// new effect) and whatever it minted is ingested. When the
    /// consumer holds nothing, `reconciled` stays `false` and the
    /// caller must not re-emit blindly.
    pub async fn reconcile(
        &self,
        request_id: &str,
        harness: &ReferenceExecutor,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<ReconcileReport, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        let Some(request) = self.read_request_locked(request_id).await? else {
            return Err(ExecutionServiceError::NotFound);
        };
        if !self.collect_receipts(request_id).await?.is_empty() {
            return Ok(ReconcileReport {
                request_id: request_id.to_string(),
                reconciled: true,
                verdicts: Vec::new(),
            });
        }
        let Some(minted) = harness.lookup(request_id) else {
            return Ok(ReconcileReport {
                request_id: request_id.to_string(),
                reconciled: false,
                verdicts: Vec::new(),
            });
        };
        let minted: Vec<ExecutionReceipt> = minted.to_vec();
        let mut verdicts = Vec::new();
        for receipt in &minted {
            verdicts.push(
                self.ingest_locked(&request, receipt, current, delegator_may, now_unix)
                    .await?,
            );
        }
        let delivery_ref = minted
            .last()
            .map(|receipt| receipt.receipt_id.clone())
            .unwrap_or_else(|| request_id.to_string());
        self.mark_delivered(request_id, &delivery_ref).await?;
        Ok(ReconcileReport {
            request_id: request_id.to_string(),
            reconciled: true,
            verdicts,
        })
    }

    /// Builds the delivery projection for one request against the
    /// binding observed now. Historical receipts stay listed as
    /// history; only a still-current result associates.
    pub async fn projection(
        &self,
        request_id: &str,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<DeliveryProjection, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        let Some(request) = self.read_request_locked(request_id).await? else {
            return Err(ExecutionServiceError::NotFound);
        };
        let stored = self.collect_receipts(request_id).await?;
        let attempts = self.count_attempts(request_id).await?;
        let mut projected = Vec::new();
        let mut current_receipts: Vec<ExecutionReceipt> = Vec::new();
        for receipt in &stored {
            let (verdict, is_current) =
                match evaluate_receipt(&request, receipt, current, delegator_may, now_unix) {
                    Ok(ReceiptVerdict::Current) => ("current", true),
                    Ok(ReceiptVerdict::Historical) => ("historical", false),
                    Err(_) => ("unverifiable", false),
                };
            if is_current {
                current_receipts.push(receipt.clone());
            }
            projected.push(ProjectedReceipt {
                receipt: receipt.clone(),
                verdict,
            });
        }
        // Delivery state describes what was observed, historical
        // or not; only association (current_result and the linked
        // references) is restricted to still-current receipts.
        let delivery_state = derive_delivery_state(&stored);
        let unknown_result = attempts > 0 && stored.is_empty();
        let current_result = latest_result_receipt(&current_receipts).cloned();
        let work_order_ref = current_receipts
            .iter()
            .filter_map(|receipt| receipt.work_order_ref.clone())
            .last();
        let run_ref = current_result
            .as_ref()
            .and_then(|receipt| receipt.run_ref.clone())
            .or_else(|| {
                current_receipts
                    .iter()
                    .filter_map(|receipt| receipt.run_ref.clone())
                    .last()
            });
        Ok(DeliveryProjection {
            request_id: request_id.to_string(),
            state: delivery_state.wire_name(unknown_result).to_string(),
            delivery_state,
            unknown_result,
            delivery_attempts: attempts,
            receipts: projected,
            current_result,
            work_order_ref,
            run_ref,
        })
    }
}

/// Operational-state database of the local profile: beside the
/// project root, never inside the canonical `backlog/` tree.
#[must_use]
pub fn local_store_path(project: &ProjectContext) -> PathBuf {
    project
        .root
        .join(".hodei-boards")
        .join("operational-state")
        .join("execution.db")
}

/// Opens the local-profile service over the project's SQLite
/// journal (same `OperationStore` contract as the hosted profile).
pub fn open_local(project: &ProjectContext) -> Result<ExecutionService, ExecutionServiceError> {
    let store = SqliteOperationStore::open_local(&local_store_path(project))?;
    let source = context_hrn(LOCAL_ACCOUNT, "BacklogSource", &default_source_id(project))
        .ok_or_else(|| ExecutionServiceError::Contract(ContractError::InvalidField("sourceKey")))?;
    ExecutionService::new(Arc::new(store), source)
}

/// Probes the local operational store for readiness: opens the SQLite
/// journal and applies its schema, so a corrupt or unreadable database
/// reports an error instead of a false ready. Opening creates the
/// operational-state directory and file when absent.
pub fn probe_local_store(project: &ProjectContext) -> Result<(), ExecutionServiceError> {
    let _store = SqliteOperationStore::open_local(&local_store_path(project))?;
    Ok(())
}

fn stored_identity(task: &Task) -> Option<TaskIdentity> {
    let content = task.raw_content.clone();
    let parsed = parse_extension(&content);
    let identity = parsed.document?.identity?;
    identity.validate().ok()?;
    if task::task_ids_equal(&identity.task_id, &task.id, "task") {
        Some(identity)
    } else {
        None
    }
}

/// Resolves the local-profile task identity the same way context
/// capsules do: persisted extension identity when present, else
/// the declared local defaults (incarnation unknown, stated).
#[must_use]
pub fn resolve_task_identity(project: &ProjectContext, task: &Task) -> TaskIdentity {
    match stored_identity(task) {
        Some(identity) if identity.account == LOCAL_ACCOUNT => identity,
        _ => TaskIdentity {
            account: LOCAL_ACCOUNT.to_string(),
            source_id: default_source_id(project),
            task_id: task.id.clone(),
            incarnation: stored_identity(task).and_then(|identity| identity.incarnation),
        },
    }
}

/// Current binding of a loaded task: file revision, incarnation and
/// criterion identities as observed now.
pub fn current_binding(
    project: &ProjectContext,
    task: &Task,
) -> Result<CurrentBinding, ExecutionServiceError> {
    let revision = task_revision(task).ok_or_else(|| {
        ExecutionServiceError::Contract(ContractError::InvalidField("taskRevision"))
    })?;
    let identity = resolve_task_identity(project, task);
    let hashes = current_criteria(task)
        .iter()
        .map(|criterion| criterion_identity(&criterion.text))
        .collect();
    Ok(CurrentBinding::new(revision, identity.incarnation, hashes))
}

fn local_actor(name: &str) -> Result<VerifiedPrincipal, ExecutionServiceError> {
    let principal = VerifiedPrincipal {
        subject: name.to_string(),
        kind: PRINCIPAL_LOCAL.to_string(),
        account: None,
    };
    principal
        .validate(PROVIDER_COMPATIBLE_FILE)
        .map_err(|_| ExecutionServiceError::Contract(ContractError::InvalidField("actor")))?;
    Ok(principal)
}

/// Deterministic default request identity for one binding: the same
/// task revision and criterion re-issue as the same request. The
/// seed is account/source/task/revision/criterion only: it
/// deliberately excludes the actor, the route, the destination,
/// the limits and the issuance instant, so the same binding asked
/// by another actor or over another route mints the same identity
/// and then fails closed at issue with a payload mismatch, never
/// as a silent second request.
#[must_use]
pub fn deterministic_request_id(
    identity: &TaskIdentity,
    task_revision: &str,
    criterion_hash: &str,
) -> String {
    let seed = format!(
        "{}/{}/{}/{task_revision}/{criterion_hash}",
        identity.account, identity.source_id, identity.task_id
    );
    format!("exec-{}", &sha256_hex(seed.as_bytes())[..24])
}

/// Builds a local-profile request from a loaded task. Direct
/// emission only: requester = effective actor = the declared local
/// actor, no delegation (the compatible-file provider verifies
/// none; hosted delegation lives in the hosted composition).
#[allow(clippy::too_many_arguments)]
pub fn build_local_request(
    project: &ProjectContext,
    task: &Task,
    criterion_index: u32,
    actor: &str,
    route: ExecutionRoute,
    destination: Option<String>,
    request_id: Option<String>,
    max_deliveries: u32,
    now_unix: i64,
) -> Result<ExecutionRequest, ExecutionServiceError> {
    let revision = task_revision(task).ok_or_else(|| {
        ExecutionServiceError::Contract(ContractError::InvalidField("taskRevision"))
    })?;
    let (hash, text) = criterion_at(task, criterion_index).ok_or_else(|| {
        ExecutionServiceError::Contract(ContractError::InvalidField("criterionIndex"))
    })?;
    let identity = resolve_task_identity(project, task);
    let principal = local_actor(actor)?;
    let request_id =
        request_id.unwrap_or_else(|| deterministic_request_id(&identity, &revision, &hash));
    Ok(ExecutionRequest {
        schema_version: hodei_boards_core::EXECUTION_SCHEMA_VERSION.to_string(),
        request_id,
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        identity,
        task_revision: revision,
        criterion: hodei_boards_core::CriterionBinding {
            criterion_hash: hash,
            criterion_text: text,
            criterion_index: Some(criterion_index),
        },
        requester: principal.clone(),
        effective_actor: principal,
        delegation: None,
        route,
        destination: destination.unwrap_or_else(|| route.as_str().to_string()),
        limits: ExecutionLimits {
            max_deliveries,
            deadline_unix: now_unix + 86_400,
        },
        work_order_ref: None,
        context_capsule_id: None,
        issued_at_unix: now_unix,
    })
}

fn projection_summary(projection: &DeliveryProjection) -> serde_json::Value {
    serde_json::json!({
        "state": projection.state,
        "deliveryAttempts": projection.delivery_attempts,
        "receipts": projection.receipts.len(),
        "currentResult": projection.current_result.as_ref().map(|receipt| serde_json::json!({
            "receiptId": receipt.receipt_id,
            "sequence": receipt.sequence,
            "result": receipt.result.map(|result| result.as_str()),
            "runRef": receipt.run_ref.as_ref().map(|run| run.run_id.clone()),
        })),
        "verdicts": projection.receipts.iter().map(|r| r.verdict).collect::<Vec<_>>(),
    })
}

/// Runs the deterministic in-process demo (AC2-AC6): duplicate
/// delivery, out-of-order receipts, lost response reconciled
/// before re-emission, cross-scope and cross-actor rejection,
/// stale-revision history, and the explicit Factory absence.
/// Returns a JSON report; every step boolean was really exercised.
/// Nothing here writes the task file.
pub async fn run_demo(
    service: &ExecutionService,
    project: &ProjectContext,
    task: &Task,
    criterion_index: u32,
    actor: &str,
    now_unix: i64,
) -> Result<serde_json::Value, ExecutionServiceError> {
    let current = current_binding(project, task)?;
    let mut harness = ReferenceExecutor::new();
    let base = build_local_request(
        project,
        task,
        criterion_index,
        actor,
        ExecutionRoute::ReferenceHarness,
        None,
        None,
        5,
        now_unix,
    )?;
    let steps: Vec<(&str, bool)> = Vec::new();
    let mut steps = steps;

    let main_id = format!("{}-main", base.request_id);
    let mut main_request = base.clone();
    main_request.request_id = main_id.clone();
    let issued = service.issue(&main_request, false, now_unix).await?;
    let first = service
        .deliver(&main_id, &mut harness, &current, false, now_unix, false)
        .await?;
    let second = service
        .deliver(&main_id, &mut harness, &current, false, now_unix, false)
        .await?;
    let main_projection = service
        .projection(&main_id, &current, false, now_unix)
        .await?;
    steps.push((
        "duplicate_delivery_deduplicated",
        !issued.replayed
            && first.attempt == 1
            && second.attempt == 2
            && second.verdicts.iter().all(|v| v.verdict == "duplicate")
            && main_projection.receipts.len() == 2
            && main_projection.delivery_attempts == 2
            && harness.delivery_count(&main_id) == 2
            && harness.effect_count(&main_id) == 1
            && main_projection.state == "admitted"
            && main_projection.current_result.is_some(),
    ));

    // Lost response, then identical out-of-order late arrival.
    let ooo_id = format!("{}-ooo", base.request_id);
    let mut ooo_request = base.clone();
    ooo_request.request_id = ooo_id.clone();
    service.issue(&ooo_request, false, now_unix).await?;
    let lost = service
        .deliver(&ooo_id, &mut harness, &current, false, now_unix, true)
        .await?;
    let lost_projection = service
        .projection(&ooo_id, &current, false, now_unix)
        .await?;
    let minted = harness.lookup(&ooo_id).expect("harness consumed").to_vec();
    let mut reversed = minted.clone();
    reversed.reverse();
    let mut ooo_ok = lost.response_lost && lost_projection.state == "unknown-result";
    for receipt in &reversed {
        let outcome = service
            .ingest_receipt(&ooo_id, receipt, &current, false, now_unix)
            .await?;
        ooo_ok = ooo_ok && outcome.verdict == "current";
    }
    let ooo_projection = service
        .projection(&ooo_id, &current, false, now_unix)
        .await?;
    ooo_ok = ooo_ok
        && ooo_projection.state == "admitted"
        && ooo_projection.current_result.is_some()
        && ooo_projection.receipts.len() == 2;
    steps.push(("out_of_order_receipts_associated", ooo_ok));

    // Lost response reconciled through lookup, never re-emitted.
    let lost_id = format!("{}-lost", base.request_id);
    let mut lost_request = base.clone();
    lost_request.request_id = lost_id.clone();
    service.issue(&lost_request, false, now_unix).await?;
    service
        .deliver(&lost_id, &mut harness, &current, false, now_unix, true)
        .await?;
    let before = service
        .projection(&lost_id, &current, false, now_unix)
        .await?;
    let reconciled = service
        .reconcile(&lost_id, &harness, &current, false, now_unix)
        .await?;
    let after = service
        .projection(&lost_id, &current, false, now_unix)
        .await?;
    steps.push((
        "lost_response_reconciled_before_reemit",
        before.state == "unknown-result"
            && reconciled.reconciled
            && after.state == "admitted"
            && after.delivery_attempts == 1
            && harness.delivery_count(&lost_id) == 1
            && harness.effect_count(&lost_id) == 1
            && after.current_result.is_some(),
    ));

    // Cross-tenant and cross-actor receipts: value-free codes.
    let forged_tenant = {
        let mut forged = minted[1].clone();
        forged.identity.account = "other-tenant".to_string();
        forged.receipt_id = format!("{}-forged-tenant", forged.receipt_id);
        forged
    };
    let tenant_code = match service
        .ingest_receipt(&ooo_id, &forged_tenant, &current, false, now_unix)
        .await
    {
        Err(ExecutionServiceError::ReceiptRejected { code }) => Some(code.as_str()),
        _ => None,
    };
    let forged_actor = {
        let mut forged = minted[1].clone();
        forged.issuer = VerifiedPrincipal {
            subject: "mallory".to_string(),
            kind: PRINCIPAL_LOCAL.to_string(),
            account: None,
        };
        forged.receipt_id = format!("{}-forged-actor", forged.receipt_id);
        forged
    };
    let actor_code = match service
        .ingest_receipt(&ooo_id, &forged_actor, &current, false, now_unix)
        .await
    {
        Err(ExecutionServiceError::ReceiptRejected { code }) => Some(code.as_str()),
        _ => None,
    };
    steps.push((
        "cross_scope_and_actor_receipts_rejected",
        tenant_code == Some("binding-mismatch") && actor_code == Some("actor-mismatch"),
    ));

    // Stale revision: faithful history, accredits nothing current.
    let moved = CurrentBinding::new(
        sha256_hex(b"moved-revision"),
        current.incarnation.clone(),
        current.criterion_hashes.clone(),
    );
    let stale = service
        .projection(&main_id, &moved, false, now_unix)
        .await?;
    steps.push((
        "stale_revision_is_history_only",
        stale.current_result.is_none()
            && !stale.receipts.is_empty()
            && stale.receipts.iter().all(|r| r.verdict == "historical"),
    ));

    // Factory route without Factory: explicit rejection, no effect.
    let factory_id = format!("{}-factory", base.request_id);
    let mut factory_request = build_local_request(
        project,
        task,
        criterion_index,
        actor,
        ExecutionRoute::Factory,
        Some("factory".to_string()),
        Some(factory_id.clone()),
        3,
        now_unix,
    )?;
    factory_request.work_order_ref = Some(WorkOrderRef::factory("wo-linked-by-boards"));
    service.issue(&factory_request, false, now_unix).await?;
    service
        .deliver(&factory_id, &mut harness, &current, false, now_unix, false)
        .await?;
    let factory_projection = service
        .projection(&factory_id, &current, false, now_unix)
        .await?;
    steps.push((
        "factory_absent_reference_rejects_explicitly",
        factory_projection.state == "rejected"
            && harness.effect_count(&factory_id) == 0
            && factory_projection
                .receipts
                .first()
                .and_then(|r| r.receipt.reason.as_deref())
                == Some("route-not-served-by-reference-harness"),
    ));

    let all_ok = steps.iter().all(|(_, ok)| *ok);
    Ok(serde_json::json!({
        "demo": "hdb35-reference-execution",
        "ok": all_ok,
        "factoryPresent": false,
        "llmUsed": false,
        "schedulerUsed": false,
        "taskStatusTouched": false,
        "steps": steps.iter().map(|(name, ok)| serde_json::json!({"name": name, "ok": ok})).collect::<Vec<_>>(),
        "requests": {
            "main": main_id,
            "outOfOrder": ooo_id,
            "lostResponse": lost_id,
            "factoryRoute": factory_id,
        },
        "harness": {
            "mainDeliveries": harness.delivery_count(&main_id),
            "mainEffects": harness.effect_count(&main_id),
            "outOfOrderDeliveries": harness.delivery_count(&ooo_id),
            "outOfOrderEffects": harness.effect_count(&ooo_id),
            "lostDeliveries": harness.delivery_count(&lost_id),
            "lostEffects": harness.effect_count(&lost_id),
            "factoryEffects": harness.effect_count(&factory_id),
        },
        "projections": {
            "main": projection_summary(&main_projection),
            "outOfOrder": projection_summary(&ooo_projection),
            "lostAfterReconcile": projection_summary(&after),
        },
        "crossTenantCode": tenant_code,
        "crossActorCode": actor_code,
        "staleCurrentResult": stale.current_result,
        "receiptKinds": {
            "admitted": ReceiptKind::Admitted.as_str(),
            "result": ReceiptKind::Result.as_str(),
        },
    }))
}
