//! Shared claim contract for reserving work (HDB-29 / AG-01).
//!
//! A claim is a reservation of one coordination scope (one task) with a
//! holder, a monotonically increasing generation, a lease expiry and a
//! declared effective provider. Two providers implement this contract:
//! the compatible file provider (existing filesystem locks of the local
//! profile) and the hosted SQL provider (the operation journal lease of
//! HDB-22). The decision rules here are pure and shared: providers only
//! persist the records these functions produce.
//!
//! Invariants enforced here, fail-closed:
//! - At most one valid holder per scope at any time. A competing claim
//!   against an active lease is contention, never a second reservation.
//! - Generation only increases. A token from an older generation (or
//!   from the other provider) never confirms a mutation after succession.
//! - An expired lease does NOT prove the holder stopped. While
//!   unresolved (indeterminate) operations remain, the scope stays
//!   quarantined and no successor acquires valid property, however much
//!   time passes. Only an explicit reconciliation result clears it.
//! - A provider change reconciles instead of duplicating: an active
//!   record from the other provider blocks succession, and the next
//!   generation continues the same monotonic sequence.
//! - Assignee, execution-session and claim references are never a
//!   verified principal and never widen permissions (AC7). Delegation
//!   is admitted only where the provider can verify executor,
//!   delegator, account, actions, resources and validity, bounded by
//!   both authorities and by the grant; providers without verifiable
//!   delegation declare it unsupported instead of announcing it.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Provider identifier of the compatible local profile.
pub const PROVIDER_COMPATIBLE_FILE: &str = "compatible-file";
/// Provider identifier of the hosted SQL profile.
pub const PROVIDER_HOSTED_SQL: &str = "hosted-sql";

/// Principal kind of a human actor verified by the hosted authenticator.
pub const PRINCIPAL_USER: &str = "user";
/// Principal kind of an agent actor verified by the hosted authenticator.
pub const PRINCIPAL_SERVICE_ACCOUNT: &str = "service-account";
/// Principal kind of the single local filesystem owner (no credential
/// channel; only valid in the compatible profile).
pub const PRINCIPAL_LOCAL: &str = "local";

/// Maximum scope length in bytes.
pub const MAX_SCOPE_LEN: usize = 512;
/// Maximum principal subject length in bytes.
pub const MAX_SUBJECT_LEN: usize = 2048;
/// Maximum lease time-to-live: 30 days.
pub const MAX_LEASE_TTL_SECS: i64 = 2_592_000;

/// Whether `provider` is a declared claim provider.
#[must_use]
pub fn is_claim_provider(provider: &str) -> bool {
    matches!(provider, PROVIDER_COMPATIBLE_FILE | PROVIDER_HOSTED_SQL)
}

/// Whether the provider can verify delegation grants. Only the hosted
/// SQL provider (verified principals plus the authorizer) can; the
/// compatible file provider declares delegation unsupported.
#[must_use]
pub fn provider_supports_verified_delegation(provider: &str) -> bool {
    provider == PROVIDER_HOSTED_SQL
}

/// Whether `kind` is a declared principal kind.
#[must_use]
pub fn is_principal_kind(kind: &str) -> bool {
    matches!(
        kind,
        PRINCIPAL_USER | PRINCIPAL_SERVICE_ACCOUNT | PRINCIPAL_LOCAL
    )
}

/// An actor identity as presented to the claim contract.
///
/// In the hosted profile this is built only from a verified principal
/// (`Iam::User` for a person, `Iam::ServiceAccount` for an agent). In
/// the compatible profile it is the declared local actor; it is never
/// derived from the task assignee, an execution session or a claim
/// reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedPrincipal {
    /// Canonical subject (verified HRN in hosted profiles).
    pub subject: String,
    /// One of `user`, `service-account`, `local`.
    pub kind: String,
    /// Verified account; `None` only for the local kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

impl VerifiedPrincipal {
    /// Builds and validates a principal for `provider`.
    pub fn new(
        subject: impl Into<String>,
        kind: &str,
        account: Option<String>,
        provider: &str,
    ) -> Result<Self, ClaimError> {
        let principal = Self {
            subject: subject.into(),
            kind: kind.to_string(),
            account,
        };
        principal.validate(provider)?;
        Ok(principal)
    }

    /// Validates kind/provider coherence and subject hygiene.
    pub fn validate(&self, provider: &str) -> Result<(), ClaimError> {
        if !is_claim_provider(provider) {
            return Err(ClaimError::InvalidInput("provider"));
        }
        if self.subject.is_empty()
            || self.subject.len() > MAX_SUBJECT_LEN
            || self.subject.chars().any(char::is_control)
        {
            return Err(ClaimError::InvalidInput("principal subject"));
        }
        if !is_principal_kind(&self.kind) {
            return Err(ClaimError::InvalidInput("principal kind"));
        }
        match (provider, self.kind.as_str()) {
            (PROVIDER_HOSTED_SQL, PRINCIPAL_USER | PRINCIPAL_SERVICE_ACCOUNT) => {
                match &self.account {
                    Some(account) if !account.is_empty() && account.len() <= MAX_SUBJECT_LEN => {}
                    _ => return Err(ClaimError::InvalidInput("principal account")),
                }
            }
            (PROVIDER_COMPATIBLE_FILE, PRINCIPAL_LOCAL) => {
                if self.account.is_some() {
                    return Err(ClaimError::InvalidInput("local principal account"));
                }
            }
            _ => return Err(ClaimError::InvalidInput("principal kind for provider")),
        }
        Ok(())
    }
}

/// Durable claim record of one scope under its effective provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimRecord {
    /// Coordination scope (task identifier as written).
    pub scope: String,
    /// Effective provider: `compatible-file` or `hosted-sql`.
    pub provider: String,
    /// `active` or `released` (released keeps a tombstone generation).
    pub status: String,
    /// Holder subject, retained on the released tombstone for audit.
    pub holder_subject: Option<String>,
    /// Holder principal kind.
    pub holder_kind: Option<String>,
    /// Holder verified account, when the provider verifies one.
    pub holder_account: Option<String>,
    /// Monotonically increasing fencing generation.
    pub generation: u64,
    /// Lease expiry as Unix seconds; expiry alone never proves stop.
    pub lease_expires_at_unix: i64,
    /// Canonical-source revision observed when the claim was granted.
    /// A moved revision means an external writer intervened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_revision: Option<String>,
    /// True while unresolved operations block succession.
    #[serde(default)]
    pub quarantined: bool,
    /// Count of unresolved (prepared/indeterminate) operations.
    #[serde(default)]
    pub unresolved_operations: u64,
}

impl ClaimRecord {
    /// Whether the record is an active lease at `now_unix`.
    #[must_use]
    pub fn is_active_at(&self, now_unix: i64) -> bool {
        self.status == "active" && now_unix < self.lease_expires_at_unix
    }

    /// Whether the record blocks succession at `now_unix` (quarantine
    /// blocks regardless of the clock).
    #[must_use]
    pub fn blocks_succession_at(&self, now_unix: i64) -> bool {
        self.quarantined
            || self.unresolved_operations > 0
            || (self.status == "active" && now_unix < self.lease_expires_at_unix)
    }

    /// Whether `principal` is the recorded holder.
    #[must_use]
    pub fn holder_matches(&self, principal: &VerifiedPrincipal) -> bool {
        self.holder_subject.as_deref() == Some(principal.subject.as_str())
            && self.holder_kind.as_deref() == Some(principal.kind.as_str())
            && self.holder_account == principal.account
    }

    /// The confirmation token this record currently legitimizes.
    #[must_use]
    pub fn token(&self) -> Option<ClaimToken> {
        Some(ClaimToken {
            scope: self.scope.clone(),
            provider: self.provider.clone(),
            holder_subject: self.holder_subject.clone()?,
            holder_kind: self.holder_kind.clone()?,
            holder_account: self.holder_account.clone(),
            generation: self.generation,
        })
    }
}

/// Proof of holding a claim, presented at mutation confirmation.
///
/// Holding a token never grants read/write permission by itself; the
/// confirmation point revalidates generation, holder, provider, lease,
/// quarantine and observed revision before any mutation proceeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimToken {
    /// Scope the claim covers.
    pub scope: String,
    /// Provider that granted the claim.
    pub provider: String,
    /// Holder subject.
    pub holder_subject: String,
    /// Holder principal kind.
    pub holder_kind: String,
    /// Holder verified account, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_account: Option<String>,
    /// Fencing generation at grant time.
    pub generation: u64,
}

impl ClaimToken {
    /// Builds a token from a verified principal and a generation.
    #[must_use]
    pub fn new(
        scope: impl Into<String>,
        provider: impl Into<String>,
        principal: &VerifiedPrincipal,
        generation: u64,
    ) -> Self {
        Self {
            scope: scope.into(),
            provider: provider.into(),
            holder_subject: principal.subject.clone(),
            holder_kind: principal.kind.clone(),
            holder_account: principal.account.clone(),
            generation,
        }
    }

    /// Whether this token names `principal` on `scope`/`provider`.
    #[must_use]
    pub fn matches_principal(&self, principal: &VerifiedPrincipal) -> bool {
        self.holder_subject == principal.subject
            && self.holder_kind == principal.kind
            && self.holder_account == principal.account
    }
}

/// Failure of a claim operation. Variants carry no policy content and
/// no data beyond the coordination facts the caller already presented
/// or the visible holder of the contested scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimError {
    /// Another holder owns an active lease of the scope.
    Contended {
        /// Current holder subject, when the caller may see it.
        holder_subject: Option<String>,
        /// Current generation.
        generation: u64,
        /// Current lease expiry (Unix seconds).
        lease_expires_at_unix: i64,
    },
    /// Unresolved operations keep the scope quarantined; succession is
    /// refused until an explicit reconciliation clears them.
    Quarantined {
        /// Unresolved operations still blocking the scope.
        unresolved_operations: u64,
    },
    /// The record belongs to the other provider; a provider change
    /// must release and reconcile first, never double-reserve.
    ProviderMismatch {
        /// Provider of the current record.
        current_provider: String,
        /// Provider presented by the caller.
        presented_provider: String,
    },
    /// The presented generation is not the current generation.
    StaleGeneration {
        /// Current generation.
        current: u64,
        /// Presented generation.
        presented: u64,
    },
    /// The lease expired before this operation.
    Expired {
        /// Generation whose lease expired.
        generation: u64,
    },
    /// No active claim exists for the scope.
    NotHeld,
    /// The caller is not the recorded holder.
    WrongHolder,
    /// The provider does not offer verifiable delegation.
    DelegationUnsupported,
    /// The presented delegation does not verify for this action.
    DelegationDenied {
        /// Static reason code; never carries grant or policy content.
        reason: &'static str,
    },
    /// The canonical revision moved since the claim observed it (an
    /// external writer intervened); confirmation fails closed.
    RevisionMoved,
    /// Input does not satisfy the claim contract.
    InvalidInput(&'static str),
}

impl fmt::Display for ClaimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contended {
                generation,
                lease_expires_at_unix,
                ..
            } => write!(
                f,
                "scope is held by another actor (generation {generation}, lease expires at {lease_expires_at_unix})"
            ),
            Self::Quarantined {
                unresolved_operations,
            } => write!(
                f,
                "{unresolved_operations} unresolved operation(s) keep the scope quarantined until reconciled"
            ),
            Self::ProviderMismatch {
                current_provider,
                presented_provider,
            } => write!(
                f,
                "scope is coordinated by {current_provider}, not {presented_provider}; reconcile the provider change first"
            ),
            Self::StaleGeneration { current, presented } => write!(
                f,
                "stale claim generation: current {current}, presented {presented}"
            ),
            Self::Expired { generation } => {
                write!(f, "claim generation {generation} has expired")
            }
            Self::NotHeld => f.write_str("no active claim holds this scope"),
            Self::WrongHolder => f.write_str("caller is not the claim holder"),
            Self::DelegationUnsupported => {
                f.write_str("the effective claim provider does not support verified delegation")
            }
            Self::DelegationDenied { reason } => {
                write!(f, "delegation does not verify: {reason}")
            }
            Self::RevisionMoved => f.write_str(
                "the canonical revision moved since the claim was granted; an external writer intervened",
            ),
            Self::InvalidInput(field) => write!(f, "invalid {field}"),
        }
    }
}

impl std::error::Error for ClaimError {}

fn invalid(field: &'static str) -> ClaimError {
    ClaimError::InvalidInput(field)
}

fn check_scope(scope: &str) -> Result<(), ClaimError> {
    if scope.is_empty() || scope.len() > MAX_SCOPE_LEN || scope.chars().any(char::is_control) {
        return Err(invalid("scope"));
    }
    Ok(())
}

fn check_ttl(ttl_secs: i64) -> Result<(), ClaimError> {
    if ttl_secs <= 0 || ttl_secs > MAX_LEASE_TTL_SECS {
        return Err(invalid("lease ttl"));
    }
    Ok(())
}

/// A delegation grant as presented to a verifying provider.
///
/// A mere context reference (an assignee name, a session id, a claim
/// string) is not a grant and never verifies: every field below must
/// be present, coherent and within validity, and the delegator must
/// independently hold authority for the action over the resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationGrant {
    /// Grant identity.
    pub grant_id: String,
    /// Executor subject the grant names.
    pub executor_subject: String,
    /// Executor principal kind (`user` or `service-account`).
    pub executor_kind: String,
    /// Executor verified account.
    pub executor_account: Option<String>,
    /// Delegator subject.
    pub delegator_subject: String,
    /// Delegator principal kind (`user` or `service-account`).
    pub delegator_kind: String,
    /// Delegator verified account.
    pub delegator_account: Option<String>,
    /// Account both parties must belong to.
    pub account: String,
    /// Granted actions; the requested action must be listed exactly.
    pub actions: Vec<String>,
    /// Granted resource scopes; the requested scope must match exactly.
    pub resources: Vec<String>,
    /// Grant expiry as Unix seconds.
    pub expires_at_unix: i64,
}

fn denied(reason: &'static str) -> ClaimError {
    ClaimError::DelegationDenied { reason }
}

/// Verifies a delegation grant for one action over one scope.
///
/// Fail-closed on every mismatch: the executor must be the verified
/// principal presenting the claim, both parties must belong to the
/// grant account, the grant must be unexpired and must list the exact
/// action and scope, and `delegator_may` (computed by the caller from
/// the delegator's own verified authority, e.g. the hosted authorizer)
/// must hold. The result never exceeds the grant nor either party.
pub fn verify_delegation(
    grant: &DelegationGrant,
    executor: &VerifiedPrincipal,
    delegator_may: bool,
    action: &str,
    resource_scope: &str,
    now_unix: i64,
) -> Result<(), ClaimError> {
    if grant.grant_id.is_empty()
        || grant.grant_id.len() > MAX_SUBJECT_LEN
        || grant.grant_id.chars().any(char::is_control)
    {
        return Err(invalid("grant id"));
    }
    if executor.kind == PRINCIPAL_LOCAL {
        return Err(denied("local principal cannot receive delegation"));
    }
    if grant.executor_subject != executor.subject || grant.executor_kind != executor.kind {
        return Err(denied("executor does not match the verified principal"));
    }
    if grant.executor_account != executor.account {
        return Err(denied(
            "executor account does not match the verified principal",
        ));
    }
    if !matches!(
        grant.delegator_kind.as_str(),
        PRINCIPAL_USER | PRINCIPAL_SERVICE_ACCOUNT
    ) {
        return Err(denied("delegator is not a verified principal"));
    }
    if grant.delegator_subject.is_empty() || grant.delegator_subject == grant.executor_subject {
        return Err(denied("delegator must be a different verified principal"));
    }
    if grant.account.is_empty()
        || executor.account.as_deref() != Some(grant.account.as_str())
        || grant.delegator_account.as_deref() != Some(grant.account.as_str())
        || grant.executor_account.as_deref() != Some(grant.account.as_str())
    {
        return Err(denied("account does not match the grant account"));
    }
    if now_unix >= grant.expires_at_unix {
        return Err(denied("grant expired"));
    }
    if !grant.actions.iter().any(|candidate| candidate == action) {
        return Err(denied("action not granted"));
    }
    if !grant
        .resources
        .iter()
        .any(|candidate| candidate == resource_scope)
    {
        return Err(denied("resource not granted"));
    }
    if !delegator_may {
        return Err(denied("delegator lacks authority for the action"));
    }
    Ok(())
}

/// Request to acquire (or renew, for the current holder) a claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRequest {
    /// Scope to reserve.
    pub scope: String,
    /// Effective provider for the scope.
    pub provider: String,
    /// Verified (hosted) or declared local principal requesting.
    pub principal: VerifiedPrincipal,
    /// Lease time-to-live in seconds.
    pub lease_ttl_secs: i64,
    /// Current time as Unix seconds (injected for determinism).
    pub now_unix: i64,
    /// Canonical revision observed by the requester, when known. A
    /// later mismatch at confirmation exposes an external writer.
    pub observed_revision: Option<String>,
    /// Delegation grant presented with the claim, when delegating.
    pub delegation: Option<DelegationGrant>,
    /// Whether the delegator independently holds authority for the
    /// `claim` action over the scope (computed by a verifying provider
    /// from the delegator's verified context, never self-asserted).
    pub delegator_may: bool,
}

impl ClaimRequest {
    /// Validates the request against the delegation rules of its provider.
    pub fn validate(&self) -> Result<(), ClaimError> {
        check_scope(&self.scope)?;
        check_ttl(self.lease_ttl_secs)?;
        self.principal.validate(&self.provider)?;
        if let Some(grant) = &self.delegation {
            if !provider_supports_verified_delegation(&self.provider) {
                return Err(ClaimError::DelegationUnsupported);
            }
            verify_delegation(
                grant,
                &self.principal,
                self.delegator_may,
                "claim",
                &self.scope,
                self.now_unix,
            )?;
        }
        Ok(())
    }
}

fn fresh_record(
    request: &ClaimRequest,
    generation: u64,
    carried_quarantine: (bool, u64),
) -> ClaimRecord {
    ClaimRecord {
        scope: request.scope.clone(),
        provider: request.provider.clone(),
        status: "active".to_string(),
        holder_subject: Some(request.principal.subject.clone()),
        holder_kind: Some(request.principal.kind.clone()),
        holder_account: request.principal.account.clone(),
        generation,
        lease_expires_at_unix: request.now_unix + request.lease_ttl_secs,
        observed_revision: request.observed_revision.clone(),
        quarantined: carried_quarantine.0,
        unresolved_operations: carried_quarantine.1,
    }
}

/// Pure claim decision shared by every provider.
///
/// The current holder re-claiming renews the same generation. An
/// active lease of another holder (or of the other provider) contends.
/// An expired or released record succeeds to the next generation,
/// unless unresolved operations quarantine the scope, which blocks
/// succession at any clock time until explicitly reconciled.
pub fn decide_claim(
    existing: Option<&ClaimRecord>,
    request: &ClaimRequest,
) -> Result<ClaimRecord, ClaimError> {
    request.validate()?;
    let Some(existing) = existing else {
        return Ok(fresh_record(request, 1, (false, 0)));
    };
    if existing.provider != request.provider {
        if existing.quarantined || existing.unresolved_operations > 0 {
            return Err(ClaimError::Quarantined {
                unresolved_operations: existing.unresolved_operations.max(1),
            });
        }
        if existing.is_active_at(request.now_unix) {
            return Err(ClaimError::ProviderMismatch {
                current_provider: existing.provider.clone(),
                presented_provider: request.provider.clone(),
            });
        }
        // Provider change after release/expiry: the generation keeps
        // increasing across providers, never restarting at 1.
        return Ok(fresh_record(
            request,
            existing.generation + 1,
            (existing.quarantined, existing.unresolved_operations),
        ));
    }
    if existing.status == "active"
        && existing.is_active_at(request.now_unix)
        && existing.holder_matches(&request.principal)
    {
        let mut renewed = existing.clone();
        renewed.lease_expires_at_unix = request.now_unix + request.lease_ttl_secs;
        if request.observed_revision.is_some() {
            renewed.observed_revision = request.observed_revision.clone();
        }
        return Ok(renewed);
    }
    if existing.quarantined || existing.unresolved_operations > 0 {
        return Err(ClaimError::Quarantined {
            unresolved_operations: existing.unresolved_operations.max(1),
        });
    }
    if existing.is_active_at(request.now_unix) {
        return Err(ClaimError::Contended {
            holder_subject: existing.holder_subject.clone(),
            generation: existing.generation,
            lease_expires_at_unix: existing.lease_expires_at_unix,
        });
    }
    Ok(fresh_record(
        request,
        existing.generation + 1,
        (existing.quarantined, existing.unresolved_operations),
    ))
}

fn check_token_against_record(
    existing: Option<&ClaimRecord>,
    token: &ClaimToken,
) -> Result<ClaimRecord, ClaimError> {
    let Some(existing) = existing else {
        return Err(ClaimError::NotHeld);
    };
    if existing.provider != token.provider {
        return Err(ClaimError::ProviderMismatch {
            current_provider: existing.provider.clone(),
            presented_provider: token.provider.clone(),
        });
    }
    if existing.scope != token.scope {
        return Err(ClaimError::InvalidInput("token scope"));
    }
    if existing.status != "active" {
        return Err(ClaimError::NotHeld);
    }
    if existing.generation != token.generation {
        return Err(ClaimError::StaleGeneration {
            current: existing.generation,
            presented: token.generation,
        });
    }
    let holder = VerifiedPrincipal {
        subject: token.holder_subject.clone(),
        kind: token.holder_kind.clone(),
        account: token.holder_account.clone(),
    };
    if !existing.holder_matches(&holder) {
        return Err(ClaimError::WrongHolder);
    }
    Ok(existing.clone())
}

/// Pure renew decision: the holder extends its own lease; generation
/// and holder never change, and an expired lease cannot be renewed.
pub fn decide_renew(
    existing: Option<&ClaimRecord>,
    token: &ClaimToken,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimError> {
    check_ttl(lease_ttl_secs)?;
    let existing = check_token_against_record(existing, token)?;
    if now_unix >= existing.lease_expires_at_unix {
        return Err(ClaimError::Expired {
            generation: existing.generation,
        });
    }
    let mut renewed = existing;
    renewed.lease_expires_at_unix = now_unix + lease_ttl_secs;
    Ok(renewed)
}

/// Pure release decision: writes a released tombstone retaining the
/// generation, so the next holder always receives a higher generation
/// and every older token stays fenced. Quarantine, when present, is
/// retained: releasing never clears unresolved operations.
pub fn decide_release(
    existing: Option<&ClaimRecord>,
    token: &ClaimToken,
) -> Result<ClaimRecord, ClaimError> {
    let mut released = check_token_against_record(existing, token)?;
    released.status = "released".to_string();
    Ok(released)
}

/// Pure confirmation check, run inside the same point that would
/// commit a mutation: holder, provider, generation, lease and
/// quarantine must all still validate, and the observed canonical
/// revision must not have moved (external-writer detection).
///
/// Registration alone proves nothing: only a record produced by
/// `decide_claim` for this holder/generation passes, and a moved
/// revision fails closed without conferring fencing on the mover.
pub fn check_confirmation(
    existing: Option<&ClaimRecord>,
    token: &ClaimToken,
    now_unix: i64,
    current_revision: Option<&str>,
) -> Result<(), ClaimError> {
    let existing = check_token_against_record(existing, token)?;
    if now_unix >= existing.lease_expires_at_unix {
        return Err(ClaimError::Expired {
            generation: existing.generation,
        });
    }
    if existing.quarantined || existing.unresolved_operations > 0 {
        return Err(ClaimError::Quarantined {
            unresolved_operations: existing.unresolved_operations.max(1),
        });
    }
    if let (Some(observed), Some(current)) = (&existing.observed_revision, current_revision) {
        if observed != current {
            return Err(ClaimError::RevisionMoved);
        }
    }
    Ok(())
}

/// Sets the unresolved-operation count of a record from an explicit
/// reconciliation observation. This is the only path that clears
/// quarantine: silence and lease expiry never call it.
#[must_use]
pub fn with_unresolved(mut record: ClaimRecord, unresolved_operations: u64) -> ClaimRecord {
    record.unresolved_operations = unresolved_operations;
    record.quarantined = unresolved_operations > 0;
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(subject: &str) -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: subject.to_string(),
            kind: PRINCIPAL_LOCAL.to_string(),
            account: None,
        }
    }

    fn hosted(subject: &str, kind: &str) -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: subject.to_string(),
            kind: kind.to_string(),
            account: Some("acme".to_string()),
        }
    }

    fn request(principal: VerifiedPrincipal, provider: &str, now: i64) -> ClaimRequest {
        ClaimRequest {
            scope: "TASK-1".to_string(),
            provider: provider.to_string(),
            principal,
            lease_ttl_secs: 60,
            now_unix: now,
            observed_revision: None,
            delegation: None,
            delegator_may: false,
        }
    }

    #[test]
    fn competing_claims_never_hold_valid_property_at_once() {
        let first = decide_claim(
            None,
            &request(local("alice"), PROVIDER_COMPATIBLE_FILE, 100),
        )
        .expect("first claim");
        assert_eq!(first.generation, 1);
        let error = decide_claim(
            Some(&first),
            &request(local("bob"), PROVIDER_COMPATIBLE_FILE, 110),
        )
        .expect_err("second actor must contend");
        assert!(matches!(error, ClaimError::Contended { .. }), "{error:?}");
        // Same holder re-claiming renews the same generation.
        let renewed = decide_claim(
            Some(&first),
            &request(local("alice"), PROVIDER_COMPATIBLE_FILE, 120),
        )
        .expect("holder renews by re-claiming");
        assert_eq!(renewed.generation, 1);
        assert_eq!(renewed.lease_expires_at_unix, 180);
    }

    #[test]
    fn stale_token_never_confirms_after_succession() {
        let first = decide_claim(
            None,
            &request(local("alice"), PROVIDER_COMPATIBLE_FILE, 100),
        )
        .expect("first claim");
        let old_token = first.token().expect("token");
        let second = decide_claim(
            Some(&first),
            &request(local("bob"), PROVIDER_COMPATIBLE_FILE, 1_000),
        )
        .expect("successor after expiry without unresolved operations");
        assert_eq!(second.generation, 2);
        let error = check_confirmation(Some(&second), &old_token, 1_010, None)
            .expect_err("old token is fenced");
        assert!(
            matches!(error, ClaimError::StaleGeneration { .. }),
            "{error:?}"
        );
        // Renewing with the old token is fenced the same way.
        let error =
            decide_renew(Some(&second), &old_token, 60, 1_010).expect_err("old token cannot renew");
        assert!(
            matches!(error, ClaimError::StaleGeneration { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn expired_lease_with_unresolved_operations_stays_quarantined() {
        let first = decide_claim(
            None,
            &request(local("alice"), PROVIDER_COMPATIBLE_FILE, 100),
        )
        .expect("first claim");
        let quarantined = with_unresolved(first, 1);
        // Lease expired long ago, but an indeterminate operation lives:
        // silence and the clock never free the scope.
        let error = decide_claim(
            Some(&quarantined),
            &request(local("bob"), PROVIDER_COMPATIBLE_FILE, 1_000_000),
        )
        .expect_err("succession blocked by quarantine");
        assert!(matches!(error, ClaimError::Quarantined { .. }), "{error:?}");
        // Only explicit reconciliation (zero unresolved) frees it.
        let reconciled = with_unresolved(quarantined, 0);
        let second = decide_claim(
            Some(&reconciled),
            &request(local("bob"), PROVIDER_COMPATIBLE_FILE, 1_000_000),
        )
        .expect("successor after reconciliation");
        assert_eq!(second.generation, 2);
    }

    #[test]
    fn provider_change_never_creates_two_independent_reservations() {
        let file = decide_claim(
            None,
            &request(local("alice"), PROVIDER_COMPATIBLE_FILE, 100),
        )
        .expect("file claim");
        let error = decide_claim(
            Some(&file),
            &request(
                hosted("hrn:example:agent", PRINCIPAL_SERVICE_ACCOUNT),
                PROVIDER_HOSTED_SQL,
                110,
            ),
        )
        .expect_err("hosted claim cannot double-reserve a file-held scope");
        assert!(
            matches!(error, ClaimError::ProviderMismatch { .. }),
            "{error:?}"
        );
        // After release, the hosted provider continues the sequence.
        let token = file.token().expect("token");
        let released = decide_release(Some(&file), &token).expect("release");
        let hosted = decide_claim(
            Some(&released),
            &request(
                hosted("hrn:example:agent", PRINCIPAL_SERVICE_ACCOUNT),
                PROVIDER_HOSTED_SQL,
                200,
            ),
        )
        .expect("hosted claim after reconciled release");
        assert_eq!(hosted.generation, 2);
        assert_eq!(hosted.provider, PROVIDER_HOSTED_SQL);
        // And the old file token is fenced under the new provider.
        let error = check_confirmation(Some(&hosted), &token, 210, None)
            .expect_err("cross-provider token is fenced");
        assert!(
            matches!(error, ClaimError::ProviderMismatch { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn moved_revision_blocks_confirmation_without_fencing_the_mover() {
        let mut req = request(local("alice"), PROVIDER_COMPATIBLE_FILE, 100);
        req.observed_revision = Some("rev-1".to_string());
        let record = decide_claim(None, &req).expect("claim");
        let token = record.token().expect("token");
        check_confirmation(Some(&record), &token, 110, Some("rev-1")).expect("same revision");
        let error = check_confirmation(Some(&record), &token, 110, Some("rev-2"))
            .expect_err("external writer moved the revision");
        assert!(matches!(error, ClaimError::RevisionMoved), "{error:?}");
    }

    fn grant() -> DelegationGrant {
        DelegationGrant {
            grant_id: "grant-1".to_string(),
            executor_subject: "hrn:example:agent".to_string(),
            executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
            executor_account: Some("acme".to_string()),
            delegator_subject: "hrn:example:alice".to_string(),
            delegator_kind: PRINCIPAL_USER.to_string(),
            delegator_account: Some("acme".to_string()),
            account: "acme".to_string(),
            actions: vec!["claim".to_string()],
            resources: vec!["TASK-1".to_string()],
            expires_at_unix: 1_000,
        }
    }

    #[test]
    fn delegation_verifies_only_within_grant_and_both_authorities() {
        let executor = hosted("hrn:example:agent", PRINCIPAL_SERVICE_ACCOUNT);
        verify_delegation(&grant(), &executor, true, "claim", "TASK-1", 500)
            .expect("valid delegation");
        // Delegator without authority: denied.
        let error = verify_delegation(&grant(), &executor, false, "claim", "TASK-1", 500)
            .expect_err("delegator must hold authority");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );
        // Action outside the grant: denied.
        let error = verify_delegation(&grant(), &executor, true, "write", "TASK-1", 500)
            .expect_err("action outside grant");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );
        // Resource outside the grant: denied.
        let error = verify_delegation(&grant(), &executor, true, "claim", "TASK-9", 500)
            .expect_err("resource outside grant");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );
        // Expired grant: denied.
        let error = verify_delegation(&grant(), &executor, true, "claim", "TASK-1", 1_000)
            .expect_err("expired grant");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );
        // A different verified executor than the grant names: denied.
        let other = hosted("hrn:example:mallory", PRINCIPAL_SERVICE_ACCOUNT);
        let error = verify_delegation(&grant(), &other, true, "claim", "TASK-1", 500)
            .expect_err("executor mismatch");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn compatible_provider_declares_delegation_unsupported() {
        let mut req = request(local("alice"), PROVIDER_COMPATIBLE_FILE, 100);
        req.delegation = Some(grant());
        let error = decide_claim(None, &req).expect_err("file provider refuses delegation");
        assert!(
            matches!(error, ClaimError::DelegationUnsupported),
            "{error:?}"
        );
        assert!(!provider_supports_verified_delegation(
            PROVIDER_COMPATIBLE_FILE
        ));
        assert!(provider_supports_verified_delegation(PROVIDER_HOSTED_SQL));
    }

    #[test]
    fn wrong_holder_and_expired_renewal_fail_closed() {
        let record = decide_claim(
            None,
            &request(local("alice"), PROVIDER_COMPATIBLE_FILE, 100),
        )
        .expect("claim");
        let mallory = ClaimToken::new("TASK-1", PROVIDER_COMPATIBLE_FILE, &local("mallory"), 1);
        let error = decide_renew(Some(&record), &mallory, 60, 110).expect_err("wrong holder");
        assert!(matches!(error, ClaimError::WrongHolder), "{error:?}");
        let token = record.token().expect("token");
        let error = decide_renew(Some(&record), &token, 60, 1_000).expect_err("expired");
        assert!(matches!(error, ClaimError::Expired { .. }), "{error:?}");
    }
}
