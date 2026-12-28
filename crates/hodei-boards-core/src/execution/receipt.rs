//! Delivery receipts observed for an execution request: their
//! validation, the fail-closed binding judgement against the
//! stored request, and the delivery state derived from them.

use serde::{Deserialize, Serialize};

use crate::claims::{verify_delegation, DelegationGrant, VerifiedPrincipal};
use crate::evidence::{is_sha256_hex, sha256_hex, ExecutionResult};
use crate::extension::TaskIdentity;

use super::request::{ExecutionRequest, ExecutionRoute, WorkOrderRef, EXECUTION_ACTION};
use super::{
    check_principal_hygiene, invalid, is_clean_token, is_optional_clean, ExecutionError,
    MAX_ID_LEN, MAX_REF_LEN,
};

/// Schema identifier of the versioned execution receipt DTO.
pub const EXECUTION_RECEIPT_SCHEMA_VERSION: &str = "hodei-boards/execution-receipt@1";

/// Maximum receipt sequence this contract interprets. This single
/// bound is shared by receipt validation here and by the durable
/// service, which ingests and enumerates consumer sequences
/// `1..=MAX_RECEIPT_SEQUENCE` through journal point lookups; a
/// larger bound would make enumeration probe thousands of absent
/// keys per projection, so sequences above it are malformed
/// everywhere, consistently.
pub const MAX_RECEIPT_SEQUENCE: u64 = 64;

/// Runtime-owned run reference. Boards records it as observed
/// provenance; it owns no run lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRef {
    /// Runtime-minted run identity, opaque to Boards.
    pub run_id: String,
    /// Runtime that owns the run (for example `reference-harness`).
    pub runtime: String,
}

impl RunRef {
    fn validate(&self) -> Result<(), ExecutionError> {
        if !is_clean_token(&self.run_id, MAX_REF_LEN) {
            return Err(invalid("runRef.runId"));
        }
        if !is_clean_token(&self.runtime, 128) {
            return Err(invalid("runRef.runtime"));
        }
        Ok(())
    }
}

/// Role of one delivery receipt. A result receipt is the only kind
/// that carries an execution outcome, and even it accredits nothing
/// by itself (see module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReceiptKind {
    /// The consumer admitted the request (possibly assigning a
    /// work order or a run).
    Admitted,
    /// The consumer refused the request; `reason` says why.
    Rejected,
    /// The consumer reports the execution outcome for the bound
    /// criterion.
    Result,
}

impl ReceiptKind {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::Rejected => "rejected",
            Self::Result => "result",
        }
    }
}

/// One authenticated receipt observed for an [`ExecutionRequest`].
///
/// Every identity facet is echoed so a receipt can be checked
/// against the stored request without trusting the presenter: the
/// issuer must be the request's effective actor, the delegation
/// echo must match, and a Factory work-order reference may only
/// appear consistently with the request. Requester, effective
/// actor, delegator/grant, work order and run stay distinct
/// references on every receipt (AC6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionReceipt {
    /// Schema identifier; only `EXECUTION_RECEIPT_SCHEMA_VERSION`.
    pub schema_version: String,
    /// Receipt identity (idempotent under re-delivery).
    pub receipt_id: String,
    /// Request this receipt answers.
    pub request_id: String,
    /// Consumer sequence for the request, starting at 1 and at
    /// most [`MAX_RECEIPT_SEQUENCE`]. Boards deduplicates and
    /// orders by it, tolerating out-of-order arrival; it never
    /// invents a sequence.
    pub sequence: u64,
    /// Role of this receipt.
    pub kind: ReceiptKind,
    /// Echoed task identity.
    pub identity: TaskIdentity,
    /// Echoed task revision at issuance.
    pub task_revision: String,
    /// Echoed criterion identity.
    pub criterion_hash: String,
    /// Echoed requester who asked for the execution. Kept distinct
    /// from the issuer on every receipt (AC6).
    pub requester: VerifiedPrincipal,
    /// Authenticated issuer; must equal the effective actor.
    pub issuer: VerifiedPrincipal,
    /// Echoed delegation grant, when the request was delegated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation: Option<DelegationGrant>,
    /// Factory work order behind this receipt, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_order_ref: Option<WorkOrderRef>,
    /// Runtime run behind this receipt, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_ref: Option<RunRef>,
    /// Execution outcome; result receipts only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ExecutionResult>,
    /// Refusal reason code; rejected receipts only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Delivery attempt that produced this receipt, as first
    /// observed by the issuer. Delivery count and execution-effect
    /// count are different quantities and are never merged.
    pub delivery_attempt: u32,
    /// Issuance instant, Unix seconds, as declared by the issuer.
    pub issued_at_unix: i64,
}

impl ExecutionReceipt {
    /// Validates hygiene and kind-specific requirements.
    pub fn validate(&self) -> Result<(), ExecutionError> {
        if self.schema_version != EXECUTION_RECEIPT_SCHEMA_VERSION {
            return Err(ExecutionError::UnsupportedVersion(
                self.schema_version.clone(),
            ));
        }
        if !is_clean_token(&self.receipt_id, MAX_ID_LEN) {
            return Err(invalid("receiptId"));
        }
        if !is_clean_token(&self.request_id, MAX_ID_LEN) {
            return Err(invalid("requestId"));
        }
        if self.sequence == 0 || self.sequence > MAX_RECEIPT_SEQUENCE {
            return Err(invalid("sequence"));
        }
        self.identity.validate().map_err(|_| invalid("identity"))?;
        if !is_sha256_hex(&self.task_revision) {
            return Err(invalid("taskRevision"));
        }
        if !is_sha256_hex(&self.criterion_hash) {
            return Err(invalid("criterionHash"));
        }
        check_principal_hygiene(&self.requester, "requester")?;
        check_principal_hygiene(&self.issuer, "issuer")?;
        if let Some(work_order) = &self.work_order_ref {
            work_order.validate()?;
        }
        if let Some(run) = &self.run_ref {
            run.validate()?;
        }
        if !is_optional_clean(&self.reason, 256) {
            return Err(invalid("reason"));
        }
        if self.delivery_attempt == 0 {
            return Err(invalid("deliveryAttempt"));
        }
        match self.kind {
            ReceiptKind::Admitted => {
                if self.result.is_some() {
                    return Err(invalid("result"));
                }
                if self.work_order_ref.is_none() && self.run_ref.is_none() {
                    return Err(invalid("workOrderRef"));
                }
            }
            ReceiptKind::Rejected => {
                if self.result.is_some() {
                    return Err(invalid("result"));
                }
                if self.reason.is_none() {
                    return Err(invalid("reason"));
                }
            }
            ReceiptKind::Result => {
                if self.result.is_none() {
                    return Err(invalid("result"));
                }
                if self.run_ref.is_none() {
                    return Err(invalid("runRef"));
                }
            }
        }
        Ok(())
    }

    /// Canonical compact JSON bytes; the payload identity the
    /// durable receipt store hashes.
    #[must_use]
    pub fn canonical_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// SHA-256 hex of [`Self::canonical_json`].
    #[must_use]
    pub fn digest(&self) -> String {
        sha256_hex(&self.canonical_json())
    }
}

/// Value-free rejection codes for receipt binding failures. A code
/// never carries the expected foreign value, so answers cannot be
/// used as a cross-scope existence oracle (same discipline as
/// HDB-27/HDB-33).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReceiptRejectionCode {
    /// The receipt itself is malformed or out of sequence range.
    Malformed,
    /// Tenant, source, task, incarnation, revision, criterion or
    /// work-order echo does not match the stored request.
    BindingMismatch,
    /// The issuer is not the request's effective actor (or the
    /// delegation echo does not verify).
    ActorMismatch,
}

impl ReceiptRejectionCode {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::BindingMismatch => "binding-mismatch",
            Self::ActorMismatch => "actor-mismatch",
        }
    }
}

/// Where a faithful receipt lands relative to the current task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptVerdict {
    /// Everything the request bound is still current: the result
    /// associates with the current criterion.
    Current,
    /// The receipt echoes the request faithfully, but the task
    /// revision, incarnation or criterion text has since moved on.
    /// Kept as history; accredits nothing current.
    Historical,
}

/// Current binding a receipt is judged against, assembled by the
/// caller from the task as observed now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentBinding {
    /// Bare SHA-256 hex of the current task file bytes.
    pub task_revision: String,
    /// Current persisted incarnation, when known.
    pub incarnation: Option<String>,
    /// Identities of the criteria in the current text.
    pub criterion_hashes: Vec<String>,
}

impl CurrentBinding {
    /// Builds a current binding from observed values.
    #[must_use]
    pub fn new(
        task_revision: impl Into<String>,
        incarnation: Option<String>,
        criterion_hashes: Vec<String>,
    ) -> Self {
        Self {
            task_revision: task_revision.into(),
            incarnation,
            criterion_hashes,
        }
    }
}

/// Judges one receipt against the stored request and the current
/// binding. Pure and fail-closed:
///
/// - malformed receipt -> `Malformed`;
/// - any identity/revision/criterion/work-order echo mismatch
///   against the *request* -> `BindingMismatch`;
/// - issuer other than the effective actor, or a delegation echo
///   that differs from the request or does not verify ->
///   `ActorMismatch`;
/// - faithful echo, but current revision/incarnation/criterion has
///   moved -> `Historical`;
/// - otherwise -> `Current`.
pub fn evaluate_receipt(
    request: &ExecutionRequest,
    receipt: &ExecutionReceipt,
    current: &CurrentBinding,
    delegator_may: bool,
    now_unix: i64,
) -> Result<ReceiptVerdict, ReceiptRejectionCode> {
    receipt
        .validate()
        .map_err(|_| ReceiptRejectionCode::Malformed)?;
    let binding_ok = receipt.request_id == request.request_id
        && receipt.identity == request.identity
        && receipt.task_revision == request.task_revision
        && receipt.criterion_hash == request.criterion.criterion_hash
        && receipt.requester == request.requester
        && match (&request.work_order_ref, &receipt.work_order_ref) {
            (Some(expected), Some(observed)) => expected == observed,
            (Some(_), None) => false,
            // Only the Factory route may assign a work order after
            // issuance, so only there may a receipt carry one the
            // request did not yet name. On every other route an
            // invented WorkOrderRef never binds.
            (None, Some(_)) => request.route == ExecutionRoute::Factory,
            (None, None) => true,
        };
    if !binding_ok {
        return Err(ReceiptRejectionCode::BindingMismatch);
    }
    let actor_ok =
        receipt.issuer == request.effective_actor && receipt.delegation == request.delegation;
    if !actor_ok {
        return Err(ReceiptRejectionCode::ActorMismatch);
    }
    if let Some(grant) = &receipt.delegation {
        verify_delegation(
            grant,
            &request.effective_actor,
            delegator_may,
            EXECUTION_ACTION,
            &request.delegation_scope(),
            now_unix,
        )
        .map_err(|_| ReceiptRejectionCode::ActorMismatch)?;
    }
    let still_current = current.task_revision == request.task_revision
        && current.incarnation == request.identity.incarnation
        && current
            .criterion_hashes
            .contains(&request.criterion.criterion_hash);
    Ok(if still_current {
        ReceiptVerdict::Current
    } else {
        ReceiptVerdict::Historical
    })
}

/// Boards delivery state derived from observed receipts only.
/// `UnknownResult` is deliberately absent here: it is the
/// service-side overlay for a delivered request whose response was
/// lost, before reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeliveryState {
    /// No receipt observed yet.
    Pending,
    /// The consumer admitted the request.
    Admitted,
    /// The consumer rejected the request (highest sequence wins).
    Rejected,
}

impl DeliveryState {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Admitted => "admitted",
            Self::Rejected => "rejected",
        }
    }

    /// Parses a wire name; unknown names are rejected.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "admitted" => Some(Self::Admitted),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }

    /// Wire name including the service-side unknown-result overlay.
    #[must_use]
    pub const fn wire_name(self, unknown_result: bool) -> &'static str {
        if unknown_result {
            "unknown-result"
        } else {
            self.as_str()
        }
    }
}

/// Derives delivery state from observed receipts, tolerating
/// out-of-order arrival: the highest-sequence receipt decides,
/// and a result receipt never downgrades to an earlier admission.
#[must_use]
pub fn derive_delivery_state(receipts: &[ExecutionReceipt]) -> DeliveryState {
    let Some(latest) = receipts.iter().max_by_key(|receipt| receipt.sequence) else {
        return DeliveryState::Pending;
    };
    match latest.kind {
        ReceiptKind::Rejected => DeliveryState::Rejected,
        ReceiptKind::Admitted | ReceiptKind::Result => DeliveryState::Admitted,
    }
}

/// The latest result receipt, by consumer sequence, when one exists.
#[must_use]
pub fn latest_result_receipt(receipts: &[ExecutionReceipt]) -> Option<&ExecutionReceipt> {
    receipts
        .iter()
        .filter(|receipt| receipt.kind == ReceiptKind::Result)
        .max_by_key(|receipt| receipt.sequence)
}
