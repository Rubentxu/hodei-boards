//! Boards' typed execution request contract: the idempotent
//! request bound to one task incarnation revision and one
//! criterion, over exactly one destination route.

use serde::{Deserialize, Serialize};

use crate::claims::{
    is_claim_provider, verify_delegation, ClaimError, DelegationGrant, VerifiedPrincipal,
};
use crate::evidence::{criterion_identity, is_sha256_hex, sha256_hex};
use crate::extension::TaskIdentity;

use super::{
    invalid, is_clean_token, is_optional_clean, ExecutionError, MAX_ID_LEN, MAX_REF_LEN,
    MAX_TEXT_LEN,
};

/// Schema identifier of the versioned execution request DTO.
pub const EXECUTION_SCHEMA_VERSION: &str = "hodei-boards/execution-request@1";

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

/// Maximum accepted delivery attempts declared on one request.
pub const MAX_DELIVERIES_CAP: u32 = 100;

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

    pub(super) fn validate(&self) -> Result<(), ExecutionError> {
        if !is_clean_token(&self.ref_id, MAX_REF_LEN) {
            return Err(invalid("workOrderRef.refId"));
        }
        if !is_clean_token(&self.authority, 128) {
            return Err(invalid("workOrderRef.authority"));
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
