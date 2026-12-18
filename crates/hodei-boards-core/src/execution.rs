//! Typed execution requests, delivery receipts and the deterministic
//! reference executor (HDB-35 / INT-01).
//!
//! Boards owns exactly three things here: the `ExecutionRequest`
//! contract it emits, the delivery states and receipts it observes,
//! and projections over them. It never coordinates a run. The typed
//! separation is deliberate and total:
//!
//! - `WorkItem` identity is [`TaskIdentity`] (account, source, visible
//!   task, persisted incarnation); the visible ID alone is never a
//!   complete identity.
//! - `ExecutionRequest` is Boards' own idempotent contract, bound to
//!   one task revision and one acceptance criterion, naming the
//!   requester, the effective actor, a verified delegation when one
//!   exists, exactly one destination route and the authorized limits.
//! - `WorkOrderRef` is a Factory-owned reference Boards only links.
//!   `WorkOrderSpec` survives solely as the exchange name
//!   ([`WORK_ORDER_SPEC_EXCHANGE_NAME`]): the authority over an
//!   admitted work order belongs to Factory, and nothing in this
//!   module coordinates one.
//! - `RunRef` is a runtime-owned reference Boards only records.
//!
//! Delivery state is derived from observed receipts only: `pending`,
//! `admitted`, `rejected`. `unknown-result` is a Boards-side overlay
//! for "delivered, response not yet reconciled"; it is never carried
//! by a receipt. Receiving a result receipt never widens permissions
//! and never accredits a criterion by itself: that judgement stays
//! with the evidence rules (HDB-31), and this module never moves a
//! task to `Done`.
//!
//! Receipt binding is fail-closed and oracle-free: a receipt whose
//! tenant, source, task, incarnation, revision, criterion, work
//! order or actor does not echo the stored request is rejected with
//! a value-free code; a receipt that echoes the request faithfully
//! but whose revision or criterion is no longer current is kept as
//! history and accredits nothing current.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::claims::{
    is_claim_provider, verify_delegation, ClaimError, DelegationGrant, VerifiedPrincipal,
};
use crate::evidence::{criterion_identity, is_sha256_hex, sha256_hex, ExecutionResult};
use crate::extension::TaskIdentity;

/// Schema identifier of the versioned execution request DTO.
pub const EXECUTION_SCHEMA_VERSION: &str = "hodei-boards/execution-request@1";

/// Schema identifier of the versioned execution receipt DTO.
pub const EXECUTION_RECEIPT_SCHEMA_VERSION: &str = "hodei-boards/execution-receipt@1";

/// Action a delegation grant must list for an execution request.
/// The delegated resource scope follows the claim convention: the
/// visible task identifier inside the grant's verified account.
pub const EXECUTION_ACTION: &str = "execution.request";

/// Exchange name for the Factory work-order document a `Factory` route
/// request may reference. Name only: the authority over the admitted
/// work order belongs to Factory, never to Boards.
pub const WORK_ORDER_SPEC_EXCHANGE_NAME: &str = "WorkOrderSpec";

/// Declared authority owner recorded on a [`WorkOrderRef`] minted by
/// the link helper.
pub const WORK_ORDER_AUTHORITY: &str = "factory";

/// Runtime label of the deterministic reference executor.
pub const REFERENCE_RUNTIME: &str = "reference-harness";

/// Maximum accepted delivery attempts declared on one request.
pub const MAX_DELIVERIES_CAP: u32 = 100;

/// Maximum receipt sequence this contract interprets. This single
/// bound is shared by receipt validation here and by the durable
/// service, which ingests and enumerates consumer sequences
/// `1..=MAX_RECEIPT_SEQUENCE` through journal point lookups; a
/// larger bound would make enumeration probe thousands of absent
/// keys per projection, so sequences above it are malformed
/// everywhere, consistently.
pub const MAX_RECEIPT_SEQUENCE: u64 = 64;

const MAX_ID_LEN: usize = 256;
const MAX_TEXT_LEN: usize = 2048;
const MAX_REF_LEN: usize = 512;

fn is_clean_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
        && value.trim() == value
}

fn is_optional_clean(value: &Option<String>, max: usize) -> bool {
    value
        .as_deref()
        .is_none_or(|text| is_clean_token(text, max))
}

/// Failure of execution contract validation. Field paths only: no
/// value from another scope ever appears here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionError {
    /// A field failed hygiene or a cross-field invariant.
    InvalidField(&'static str),
    /// The DTO schema version is not interpreted here.
    UnsupportedVersion(String),
    /// A presented delegation did not verify; the reason is the
    /// shared claim-contract reason, without grant content.
    DelegationDenied(&'static str),
}

impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField(field) => write!(f, "invalid execution field {field}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported execution schema {version}")
            }
            Self::DelegationDenied(reason) => write!(f, "delegation denied: {reason}"),
        }
    }
}

impl std::error::Error for ExecutionError {}

fn invalid(field: &'static str) -> ExecutionError {
    ExecutionError::InvalidField(field)
}

fn check_principal_hygiene(
    principal: &VerifiedPrincipal,
    field: &'static str,
) -> Result<(), ExecutionError> {
    if principal.subject.is_empty()
        || principal.subject.len() > 2048
        || principal.subject.chars().any(char::is_control)
    {
        return Err(invalid(field));
    }
    if !crate::claims::is_principal_kind(&principal.kind) {
        return Err(invalid(field));
    }
    if let Some(account) = &principal.account {
        if account.is_empty() || account.len() > 2048 || account.chars().any(char::is_control) {
            return Err(invalid(field));
        }
    }
    Ok(())
}

/// The single destination route selected by one request. Selecting
/// one route is a type-level fact: a request cannot name two routes,
/// and a `Factory` route never implies Boards coordinates Factory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionRoute {
    /// The deterministic in-process reference executor (demo grade).
    ReferenceHarness,
    /// Hodei Factory, linked by `WorkOrderRef` only.
    Factory,
    /// Any other external runner named by `destination`.
    ExternalRunner,
}

impl ExecutionRoute {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReferenceHarness => "reference-harness",
            Self::Factory => "factory",
            Self::ExternalRunner => "external-runner",
        }
    }

    /// Parses a wire name; unknown names are rejected.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "reference-harness" => Some(Self::ReferenceHarness),
            "factory" => Some(Self::Factory),
            "external-runner" => Some(Self::ExternalRunner),
            _ => None,
        }
    }
}

/// Factory-owned work-order reference. Boards links it verbatim and
/// coordinates nothing behind it; the admitted work order's authority
/// (`WorkOrderSpec`) belongs to Factory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkOrderRef {
    /// Factory-minted work-order identity, opaque to Boards.
    pub ref_id: String,
    /// Declared authority owner (`factory` for the exchange helper).
    pub authority: String,
}

impl WorkOrderRef {
    /// Links a Factory work order by its opaque identity.
    #[must_use]
    pub fn factory(ref_id: impl Into<String>) -> Self {
        Self {
            ref_id: ref_id.into(),
            authority: WORK_ORDER_AUTHORITY.to_string(),
        }
    }

    fn validate(&self) -> Result<(), ExecutionError> {
        if !is_clean_token(&self.ref_id, MAX_REF_LEN) {
            return Err(invalid("workOrderRef.refId"));
        }
        if !is_clean_token(&self.authority, 128) {
            return Err(invalid("workOrderRef.authority"));
        }
        Ok(())
    }
}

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

/// Criterion binding copied at issuance: the observed-text identity
/// plus its snapshot. Presentation index is lookup context only,
/// never identity (same rule as evidence HDB-31).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CriterionBinding {
    /// SHA-256 hex identity of the observed criterion text.
    pub criterion_hash: String,
    /// Criterion text snapshot at issuance.
    pub criterion_text: String,
    /// Presentation number at issuance; never identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion_index: Option<u32>,
}

impl CriterionBinding {
    fn validate(&self) -> Result<(), ExecutionError> {
        if !is_sha256_hex(&self.criterion_hash) {
            return Err(invalid("criterion.criterionHash"));
        }
        if self.criterion_text.is_empty()
            || self.criterion_text.len() > MAX_TEXT_LEN
            || self.criterion_text.chars().any(char::is_control)
        {
            return Err(invalid("criterion.criterionText"));
        }
        if criterion_identity(&self.criterion_text) != self.criterion_hash {
            return Err(invalid("criterion.criterionHash"));
        }
        Ok(())
    }
}

/// Authorized bounds carried by the request itself. Exceeding them is
/// a delivery refusal, never a silent widening.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionLimits {
    /// Maximum delivery attempts (at-least-once budget), 1..=100.
    pub max_deliveries: u32,
    /// Delivery deadline as Unix seconds; issuance must precede it.
    pub deadline_unix: i64,
}

impl ExecutionLimits {
    fn validate(&self, issued_at_unix: i64) -> Result<(), ExecutionError> {
        if self.max_deliveries == 0 || self.max_deliveries > MAX_DELIVERIES_CAP {
            return Err(invalid("limits.maxDeliveries"));
        }
        if self.deadline_unix <= issued_at_unix {
            return Err(invalid("limits.deadlineUnix"));
        }
        Ok(())
    }
}

/// Boards' typed execution contract: one idempotent request, bound to
/// one task incarnation revision and one criterion, emitted by a
/// requester for an effective actor over exactly one route.
///
/// The request grants nothing by itself. Who may issue it, whether a
/// presented delegation verifies, and whether the effective actor
/// may write or run are caller-side authority judgements; this type
/// only makes their outcomes reproducible and checkable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionRequest {
    /// Schema identifier; only `EXECUTION_SCHEMA_VERSION` is read.
    pub schema_version: String,
    /// Idempotency identity minted by the issuer. Re-emitting the
    /// same identity with the same content replays; with different
    /// content it conflicts at the outbox, never silently replaces.
    pub request_id: String,
    /// Claim-provider vocabulary the principals were validated under
    /// (`hosted-sql` or `compatible-file`).
    pub provider: String,
    /// Task identity: account, source, visible task, incarnation.
    pub identity: TaskIdentity,
    /// Bare SHA-256 hex of the task file bytes at issuance.
    pub task_revision: String,
    /// Criterion this execution speaks about.
    pub criterion: CriterionBinding,
    /// Who asked for this execution.
    pub requester: VerifiedPrincipal,
    /// Actor in whose name the execution must run, and the only
    /// issuer a result receipt may claim for this request.
    pub effective_actor: VerifiedPrincipal,
    /// Verified delegation for the effective actor, when the
    /// requester is not the effective actor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation: Option<DelegationGrant>,
    /// The single destination route selected by this request.
    pub route: ExecutionRoute,
    /// Destination locator or label inside the selected route.
    pub destination: String,
    /// Authorized delivery bounds.
    pub limits: ExecutionLimits,
    /// Factory work order linked when the route is `factory` and
    /// Factory has already admitted one; `None` until then. Always
    /// `None` on other routes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_order_ref: Option<WorkOrderRef>,
    /// Context capsule this request was minted from, when known
    /// (HDB-30 link; the capsule itself grants nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_capsule_id: Option<String>,
    /// Issuance instant, Unix seconds.
    pub issued_at_unix: i64,
}

impl ExecutionRequest {
    /// Claim-scope convention for delegation verification: the
    /// visible task identifier (see [`EXECUTION_ACTION`]).
    #[must_use]
    pub fn delegation_scope(&self) -> String {
        self.identity.task_id.clone()
    }

    /// Validates hygiene, cross-field invariants and, when a
    /// delegation is presented, its verification. `delegator_may`
    /// is the caller's authority judgement about the delegator
    /// (for example from the hosted authorizer); this function
    /// never invents it.
    pub fn validate(&self, delegator_may: bool, now_unix: i64) -> Result<(), ExecutionError> {
        if self.schema_version != EXECUTION_SCHEMA_VERSION {
            return Err(ExecutionError::UnsupportedVersion(
                self.schema_version.clone(),
            ));
        }
        if !is_clean_token(&self.request_id, MAX_ID_LEN) {
            return Err(invalid("requestId"));
        }
        if !is_claim_provider(&self.provider) {
            return Err(invalid("provider"));
        }
        self.identity.validate().map_err(|_| invalid("identity"))?;
        self.requester
            .validate(&self.provider)
            .map_err(|_| invalid("requester"))?;
        self.effective_actor
            .validate(&self.provider)
            .map_err(|_| invalid("effectiveActor"))?;
        for principal in [&self.requester, &self.effective_actor] {
            if let Some(account) = &principal.account {
                if *account != self.identity.account {
                    return Err(invalid("identity.account"));
                }
            }
        }
        if !is_sha256_hex(&self.task_revision) {
            return Err(invalid("taskRevision"));
        }
        self.criterion.validate()?;
        if !is_clean_token(&self.destination, MAX_REF_LEN) {
            return Err(invalid("destination"));
        }
        self.limits.validate(self.issued_at_unix)?;
        if let Some(work_order) = &self.work_order_ref {
            if self.route != ExecutionRoute::Factory {
                return Err(invalid("workOrderRef.route"));
            }
            work_order.validate()?;
        }
        if !is_optional_clean(&self.context_capsule_id, MAX_ID_LEN) {
            return Err(invalid("contextCapsuleId"));
        }
        if let Some(grant) = &self.delegation {
            verify_delegation(
                grant,
                &self.effective_actor,
                delegator_may,
                EXECUTION_ACTION,
                &self.delegation_scope(),
                now_unix,
            )
            .map_err(|error| match error {
                ClaimError::DelegationDenied { reason } => ExecutionError::DelegationDenied(reason),
                _ => invalid("delegation"),
            })?;
        }
        Ok(())
    }

    /// Canonical compact JSON bytes; the payload identity the
    /// durable outbox hashes.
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

/// One consumed request inside the reference executor: the receipts
/// minted on first consumption and the execution-effect count.
/// Effects are exactly-once *inside this consumer* (deduplicated by
/// request identity); deliveries are at-least-once and counted
/// separately. Neither claims exactly-once execution anywhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumedRequest {
    /// Receipts minted on first consumption, in sequence order.
    pub receipts: Vec<ExecutionReceipt>,
    /// Execution effects produced: 0 or 1 for this consumer.
    pub effects: u64,
}

/// Deterministic reference executor (AC2/AC5): consumes the typed
/// contract in-process with no LLM, no Factory and no scheduler,
/// deduplicates by request identity, and answers with receipts
/// bound to the request's task, revision and criterion. It holds
/// no task and can never move one to `Done`; association is the
/// caller's projection over the receipts.
#[derive(Debug, Clone, Default)]
pub struct ReferenceExecutor {
    consumed: BTreeMap<String, ConsumedRequest>,
    deliveries: BTreeMap<String, u32>,
}

impl ReferenceExecutor {
    /// Builds an empty executor.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of delivery attempts this consumer has seen for one
    /// request identity (duplicates included).
    #[must_use]
    pub fn delivery_count(&self, request_id: &str) -> u32 {
        self.deliveries.get(request_id).copied().unwrap_or(0)
    }

    /// Execution effects this consumer produced for one request
    /// identity: at most 1, however many deliveries arrived.
    #[must_use]
    pub fn effect_count(&self, request_id: &str) -> u64 {
        self.consumed
            .get(request_id)
            .map_or(0, |record| record.effects)
    }

    /// Reconciliation query for a lost response: returns the
    /// originally minted receipts without consuming again, without
    /// counting a delivery and without any new effect. Callers
    /// must reconcile through this before re-emitting (AC4).
    #[must_use]
    pub fn lookup(&self, request_id: &str) -> Option<&[ExecutionReceipt]> {
        self.consumed
            .get(request_id)
            .map(|record| record.receipts.as_slice())
    }

    /// Consumes one delivery of a request and returns its receipts
    /// in sequence order. A repeated delivery of the same request
    /// identity returns the originally minted receipts verbatim
    /// (same IDs, same run, same bytes) and produces no new effect.
    ///
    /// Deterministic rules, in order:
    /// - a request whose route is not `reference-harness` is
    ///   rejected (`route-not-served-by-reference-harness`): this
    ///   consumer is not Factory and never impersonates it;
    /// - a request failing validation (including delegation
    ///   verification with the caller's `delegator_may`) is
    ///   rejected (`invalid-request`) with zero effects;
    /// - otherwise the consumer admits and executes exactly once,
    ///   reporting `pass` when the criterion binding is
    ///   self-consistent.
    pub fn consume(
        &mut self,
        request: &ExecutionRequest,
        delegator_may: bool,
        delivery_attempt: u32,
        now_unix: i64,
    ) -> Vec<ExecutionReceipt> {
        *self
            .deliveries
            .entry(request.request_id.clone())
            .or_insert(0) += 1;
        if let Some(record) = self.consumed.get(&request.request_id) {
            return record.receipts.clone();
        }
        let receipt_id = |sequence: u64| format!("{}:receipt:{sequence}", request.request_id);
        let base = |kind: ReceiptKind, sequence: u64| ExecutionReceipt {
            schema_version: EXECUTION_RECEIPT_SCHEMA_VERSION.to_string(),
            receipt_id: receipt_id(sequence),
            request_id: request.request_id.clone(),
            sequence,
            kind,
            identity: request.identity.clone(),
            task_revision: request.task_revision.clone(),
            criterion_hash: request.criterion.criterion_hash.clone(),
            requester: request.requester.clone(),
            issuer: request.effective_actor.clone(),
            delegation: request.delegation.clone(),
            work_order_ref: request.work_order_ref.clone(),
            run_ref: None,
            result: None,
            reason: None,
            delivery_attempt,
            issued_at_unix: now_unix,
        };
        let rejected = |reason: &str| ExecutionReceipt {
            reason: Some(reason.to_string()),
            ..base(ReceiptKind::Rejected, 1)
        };
        let (receipts, effects) = if request.route != ExecutionRoute::ReferenceHarness {
            (vec![rejected("route-not-served-by-reference-harness")], 0)
        } else if request.validate(delegator_may, now_unix).is_err() {
            (vec![rejected("invalid-request")], 0)
        } else {
            let run_ref = RunRef {
                run_id: format!(
                    "run:reference:{}",
                    &sha256_hex(request.request_id.as_bytes())[..24]
                ),
                runtime: REFERENCE_RUNTIME.to_string(),
            };
            let outcome = if criterion_identity(&request.criterion.criterion_text)
                == request.criterion.criterion_hash
            {
                ExecutionResult::Pass
            } else {
                ExecutionResult::Fail
            };
            (
                vec![
                    ExecutionReceipt {
                        run_ref: Some(run_ref.clone()),
                        ..base(ReceiptKind::Admitted, 1)
                    },
                    ExecutionReceipt {
                        run_ref: Some(run_ref),
                        result: Some(outcome),
                        ..base(ReceiptKind::Result, 2)
                    },
                ],
                1,
            )
        };
        self.consumed.insert(
            request.request_id.clone(),
            ConsumedRequest {
                receipts: receipts.clone(),
                effects,
            },
        );
        receipts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claims::{
        DelegationGrant, PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
    };

    const NOW: i64 = 1_900_000_000;
    const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn principal(subject: &str, kind: &str) -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: subject.to_string(),
            kind: kind.to_string(),
            account: Some("acme".to_string()),
        }
    }

    fn requester() -> VerifiedPrincipal {
        principal("hrn:hodei:iam:global:acme:User/alice", PRINCIPAL_USER)
    }

    fn effective() -> VerifiedPrincipal {
        principal(
            "hrn:hodei:iam:global:acme:ServiceAccount/runner",
            PRINCIPAL_SERVICE_ACCOUNT,
        )
    }

    fn delegation() -> DelegationGrant {
        DelegationGrant {
            grant_id: "grant-1".to_string(),
            executor_subject: effective().subject.clone(),
            executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
            executor_account: Some("acme".to_string()),
            delegator_subject: requester().subject.clone(),
            delegator_kind: PRINCIPAL_USER.to_string(),
            delegator_account: Some("acme".to_string()),
            account: "acme".to_string(),
            actions: vec![EXECUTION_ACTION.to_string()],
            resources: vec!["HDB-1".to_string()],
            expires_at_unix: NOW + 3600,
        }
    }

    fn sample_request() -> ExecutionRequest {
        let text = "Criterion holds";
        ExecutionRequest {
            schema_version: EXECUTION_SCHEMA_VERSION.to_string(),
            request_id: "exec-1".to_string(),
            provider: PROVIDER_HOSTED_SQL.to_string(),
            identity: TaskIdentity {
                account: "acme".to_string(),
                source_id: "home-repo".to_string(),
                task_id: "HDB-1".to_string(),
                incarnation: Some("inc-1".to_string()),
            },
            task_revision: REVISION.to_string(),
            criterion: CriterionBinding {
                criterion_hash: criterion_identity(text),
                criterion_text: text.to_string(),
                criterion_index: Some(1),
            },
            requester: requester(),
            effective_actor: effective(),
            delegation: Some(delegation()),
            route: ExecutionRoute::ReferenceHarness,
            destination: REFERENCE_RUNTIME.to_string(),
            limits: ExecutionLimits {
                max_deliveries: 3,
                deadline_unix: NOW + 3600,
            },
            work_order_ref: None,
            context_capsule_id: Some("capsule-1".to_string()),
            issued_at_unix: NOW,
        }
    }

    fn current() -> CurrentBinding {
        let request = sample_request();
        CurrentBinding::new(
            REVISION,
            Some("inc-1".to_string()),
            vec![request.criterion.criterion_hash.clone()],
        )
    }

    #[test]
    fn request_validates_and_digest_is_stable() {
        let request = sample_request();
        request.validate(true, NOW).expect("valid request");
        assert_eq!(request.digest(), request.digest());
        let mut tampered = sample_request();
        tampered.criterion.criterion_text = "Criterion holds!".to_string();
        assert!(tampered.validate(true, NOW).is_err());
    }

    #[test]
    fn delegation_must_verify_against_effective_actor_and_authority() {
        let request = sample_request();
        // Without the delegator-authority judgement it fails closed.
        assert!(matches!(
            request.validate(false, NOW),
            Err(ExecutionError::DelegationDenied(_))
        ));
        let mut wrong_executor = sample_request();
        wrong_executor
            .delegation
            .as_mut()
            .expect("grant")
            .executor_subject = "hrn:hodei:iam:global:acme:ServiceAccount/other".to_string();
        assert!(wrong_executor.validate(true, NOW).is_err());
        let mut expired = sample_request();
        expired.delegation.as_mut().expect("grant").expires_at_unix = NOW - 1;
        assert!(expired.validate(true, NOW).is_err());
    }

    #[test]
    fn work_order_ref_exists_only_on_factory_route() {
        let mut factory = sample_request();
        factory.route = ExecutionRoute::Factory;
        factory.destination = "factory".to_string();
        factory.work_order_ref = Some(WorkOrderRef::factory("wo-7"));
        factory.validate(true, NOW).expect("factory route valid");
        let mut mislabeled = sample_request();
        mislabeled.work_order_ref = Some(WorkOrderRef::factory("wo-7"));
        assert!(mislabeled.validate(true, NOW).is_err());
        assert_eq!(WORK_ORDER_SPEC_EXCHANGE_NAME, "WorkOrderSpec");
    }

    #[test]
    fn harness_deduplicates_by_identity_and_counts_deliveries_apart_from_effects() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let first = harness.consume(&request, true, 1, NOW);
        let second = harness.consume(&request, true, 2, NOW);
        assert_eq!(first, second);
        assert_eq!(first.len(), 2);
        assert_eq!(first[1].kind, ReceiptKind::Result);
        assert_eq!(first[1].result, Some(ExecutionResult::Pass));
        assert_eq!(harness.delivery_count("exec-1"), 2);
        assert_eq!(harness.effect_count("exec-1"), 1);
        let looked_up = harness.lookup("exec-1").expect("known request");
        assert_eq!(looked_up, first.as_slice());
        assert_eq!(harness.delivery_count("exec-1"), 2);
    }

    #[test]
    fn harness_rejects_factory_route_without_impersonating_factory() {
        let mut request = sample_request();
        request.route = ExecutionRoute::Factory;
        request.destination = "factory".to_string();
        let mut harness = ReferenceExecutor::new();
        let receipts = harness.consume(&request, true, 1, NOW);
        assert_eq!(receipts[0].kind, ReceiptKind::Rejected);
        assert_eq!(
            receipts[0].reason.as_deref(),
            Some("route-not-served-by-reference-harness")
        );
        assert_eq!(harness.effect_count("exec-1"), 0);
    }

    #[test]
    fn evaluate_distinguishes_current_historical_and_rejected_without_oracles() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let receipts = harness.consume(&request, true, 1, NOW);
        let result = &receipts[1];
        assert_eq!(
            evaluate_receipt(&request, result, &current(), true, NOW),
            Ok(ReceiptVerdict::Current)
        );
        // Revision moved on: faithful echo, now historical.
        let moved = CurrentBinding::new(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            Some("inc-1".to_string()),
            current().criterion_hashes,
        );
        assert_eq!(
            evaluate_receipt(&request, result, &moved, true, NOW),
            Ok(ReceiptVerdict::Historical)
        );
        // Criterion edited away: historical.
        let edited = CurrentBinding::new(REVISION, Some("inc-1".to_string()), vec![]);
        assert_eq!(
            evaluate_receipt(&request, result, &edited, true, NOW),
            Ok(ReceiptVerdict::Historical)
        );
        // Foreign tenant and foreign source get the same code: no oracle.
        let mut foreign_tenant = result.clone();
        foreign_tenant.identity.account = "other-tenant".to_string();
        let mut foreign_source = result.clone();
        foreign_source.identity.source_id = "other-repo".to_string();
        assert_eq!(
            evaluate_receipt(&request, &foreign_tenant, &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
        assert_eq!(
            evaluate_receipt(&request, &foreign_source, &current(), true, NOW),
            evaluate_receipt(&request, &foreign_tenant, &current(), true, NOW)
        );
        // Foreign incarnation and foreign actor likewise never current.
        let mut foreign_incarnation = result.clone();
        foreign_incarnation.identity.incarnation = Some("inc-9".to_string());
        assert_eq!(
            evaluate_receipt(&request, &foreign_incarnation, &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
        let mut foreign_actor = result.clone();
        foreign_actor.issuer = principal(
            "hrn:hodei:iam:global:acme:ServiceAccount/intruder",
            PRINCIPAL_SERVICE_ACCOUNT,
        );
        assert_eq!(
            evaluate_receipt(&request, &foreign_actor, &current(), true, NOW),
            Err(ReceiptRejectionCode::ActorMismatch)
        );
        // A foreign requester echo never binds either.
        let mut foreign_requester = result.clone();
        foreign_requester.requester =
            principal("hrn:hodei:iam:global:acme:User/mallory", PRINCIPAL_USER);
        assert_eq!(
            evaluate_receipt(&request, &foreign_requester, &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
        // Another request's receipt never answers this request.
        let mut other_request = result.clone();
        other_request.request_id = "exec-2".to_string();
        assert_eq!(
            evaluate_receipt(&request, &other_request, &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
    }

    #[test]
    fn delivery_state_tolerates_out_of_order_receipts() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let receipts = harness.consume(&request, true, 1, NOW);
        let reversed = vec![receipts[1].clone(), receipts[0].clone()];
        assert_eq!(derive_delivery_state(&reversed), DeliveryState::Admitted);
        assert_eq!(
            latest_result_receipt(&reversed).map(|r| r.sequence),
            Some(2)
        );
        assert_eq!(derive_delivery_state(&[]), DeliveryState::Pending);
    }

    #[test]
    fn invented_work_order_on_non_factory_route_never_binds() {
        // Reference route: a receipt inventing a Factory work order
        // the request never named is a binding mismatch, never a
        // current association with a false Factory link.
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let mut receipts = harness.consume(&request, true, 1, NOW);
        receipts[1].work_order_ref = Some(WorkOrderRef::factory("wo-fake-never-admitted"));
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
        // External-runner route: same fail-closed rule.
        let mut external = request.clone();
        external.route = ExecutionRoute::ExternalRunner;
        external.destination = "external-runner".to_string();
        assert_eq!(
            evaluate_receipt(&external, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
    }

    #[test]
    fn factory_route_receipt_may_carry_work_order_assigned_after_issuance() {
        // Factory may admit and assign the work order after the
        // request was issued without one; that link still binds.
        let mut request = sample_request();
        request.route = ExecutionRoute::Factory;
        request.destination = "factory".to_string();
        let mut harness = ReferenceExecutor::new();
        let mut receipts = harness.consume(&sample_request(), true, 1, NOW);
        receipts[1].work_order_ref = Some(WorkOrderRef::factory("wo-assigned-later"));
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Ok(ReceiptVerdict::Current)
        );
        // But a Factory receipt naming a different work order than
        // the linked one still mismatches.
        let mut linked = request.clone();
        linked.work_order_ref = Some(WorkOrderRef::factory("wo-7"));
        assert_eq!(
            evaluate_receipt(&linked, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
    }

    #[test]
    fn receipt_sequence_boundary_is_the_shared_limit() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let mut receipts = harness.consume(&request, true, 1, NOW);
        receipts[1].sequence = MAX_RECEIPT_SEQUENCE;
        receipts[1].receipt_id = format!("{}-at-boundary", receipts[1].receipt_id);
        receipts[1]
            .validate()
            .expect("sequence at the bound is valid");
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Ok(ReceiptVerdict::Current)
        );
        receipts[1].sequence = MAX_RECEIPT_SEQUENCE + 1;
        assert_eq!(
            receipts[1].validate(),
            Err(ExecutionError::InvalidField("sequence"))
        );
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::Malformed)
        );
    }

    #[test]
    fn result_receipt_without_run_is_malformed() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let mut receipts = harness.consume(&request, true, 1, NOW);
        receipts[1].run_ref = None;
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::Malformed)
        );
    }
}
