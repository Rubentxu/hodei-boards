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
//! Split by reason to change into private submodules:
//! `dispatch` (outbox issuance and request reads), `delivery`
//! (receipt ingest, delivery, reconciliation and projection),
//! `local_profile` (local store opening, task identity, current
//! binding and local request building) and `demo` (the
//! deterministic in-process demonstration, kept separate from
//! production dispatch). This facade keeps the error type, the
//! journal keys, the report types, the service state and the
//! shared journal readers at the original `task_execution::`
//! paths; every public entry point keeps its original surface,
//! order, errors and effects, and the submodules reach shared
//! state only through this facade, with no cycles between them.

use std::sync::Arc;

use hodei_boards_core::{
    DeliveryState, ExecutionError as ContractError, ExecutionReceipt, ExecutionRequest,
    ReceiptRejectionCode, RunRef, WorkOrderRef, MAX_RECEIPT_SEQUENCE,
};
use hodei_boards_store::{canonical_source_key, payload_hash, OpStoreError};
use serde::Serialize;
use tokio::sync::Mutex;

mod delivery;
mod demo;
mod dispatch;
mod local_profile;

pub use demo::run_demo;
pub use local_profile::{
    build_local_request, current_binding, deterministic_request_id, local_store_path, open_local,
    probe_local_store, resolve_task_identity,
};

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
}
