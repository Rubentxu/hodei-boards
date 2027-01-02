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
//!
//! Four concepts are kept apart as separate types (HDB-405 / DOC-5):
//! an [`Assignment`] names the responsible principal of a task, a
//! [`WorkSession`] names one executor's attempt, and a [`ClaimRecord`]
//! is the reservation a session may hold over the task. Each carries
//! its own vigencia (expiry): an assignment may lapse, a session
//! expires at its own instant and a claim lease expires at its own.
//! None of the transitions defined here reads or writes the task's
//! functional status: expiring a session neither closes the task nor
//! proves abandonment, and replacing the executor session never
//! changes the responsible principal of the assignment. A declared
//! display name is carried for presentation only and is never an
//! identity: authority always comes from the verified principal a
//! surface authenticated, never from a self-declared name.
//!
//! Per-operation delegation verification (HDB-411): verifying a
//! grant once at claim acquisition is not enough, because the grant
//! can expire or be revoked while the session lives. Every
//! subsequent operation (renew, mutation confirmation, executor
//! replacement) re-intersects the currently-valid permissions of
//! principal, agent executor, resource and action through
//! [`authorize_operation`]: the presenting principal must be the
//! verified executor the grant names (or hold direct authority),
//! the delegator must still hold authority computed by the caller,
//! the grant must list the exact action and resource, and it must
//! be neither expired nor revoked at operation time. A revocation
//! therefore refuses renewal and confirmation from that moment on
//! without rewriting anything: the refusal itself has no effect on
//! the claim record, and work already produced locally stays
//! preserved outside the claim (a fenced mutation closure never
//! runs), so resuming requires a fresh authorization. Each granted
//! operation also produces a [`DelegationAuditRecord`] naming
//! delegator and executor with ids and references only — never
//! secrets. When the applicable policy requires an independent
//! reviewer, [`authorize_operation`] with `review_author` set also
//! refuses self-review by the work's author. Boards access granted
//! through this contract never by itself grants access to a Git
//! repository: these pure functions take no repository path, ref
//! or command, and surfaces must not derive Git capability from a
//! Boards claim, token or session.

use std::collections::HashSet;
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
    /// Work session the holder acquired the claim through, when the
    /// reserving surface binds claims to sessions (HDB-405). Legacy
    /// records written before the binding existed carry `None` and
    /// stay readable; session-aware confirmation
    /// (`check_confirmation_with_session`) enforces the binding,
    /// while the legacy confirmation path ignores it. Expiring the
    /// bound session never rewrites this record: the claim keeps its
    /// own lease vigencia until released or succeeded under the
    /// shared rules above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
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
            session_id: self.session_id.clone(),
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
    /// Work session the claim was acquired through, when bound
    /// (HDB-405). Tokens minted before session binding carry `None`;
    /// a token minted by [`ClaimRecord::token`] carries the record's
    /// binding so session-aware confirmation can compare them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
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
            session_id: None,
        }
    }

    /// Binds this token to the work session that acquired it.
    #[must_use]
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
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
    /// The principal already holds `current` active claims, so a
    /// new slot would exceed the configured quota `limit` for its
    /// bucket (HDB-410). Carries counts only, never holder content.
    QuotaExceeded {
        /// Bucket whose quota is exhausted.
        bucket: QuotaBucket,
        /// Configured maximum active claims for the bucket.
        limit: u32,
        /// Active claims the principal already holds in the bucket.
        current: u32,
    },
}

/// Bucket a claim quota applies to, by verified principal kind
/// (HDB-410): a person is bounded by the per-user quota and an
/// agent (service account) by the per-agent quota. The single
/// local owner has no bucket: its profile has no second principal
/// whose concurrency could be bounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaBucket {
    /// Verified user principal.
    User,
    /// Verified service-account (agent) principal.
    Agent,
}

impl QuotaBucket {
    /// Stable lowercase name (`user` / `agent`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
        }
    }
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
            Self::QuotaExceeded {
                bucket,
                limit,
                current,
            } => write!(
                f,
                "{} claim quota exceeded: {current} active claim(s) against a limit of {limit}",
                bucket.as_str()
            ),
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

/// Verifies a delegation grant for one action over one scope,
/// without revocation knowledge.
///
/// Equivalent to [`verify_delegation_current`] with an empty
/// revocation set: expiry, identity, account, action and resource
/// are enforced, but a grant revoked after acquisition still
/// verifies here. Operation-time surfaces (renew, confirmation,
/// replacement) must use [`verify_delegation_current`] or
/// [`authorize_operation`] so a mid-session revocation refuses
/// from that moment on; this legacy entry point remains for the
/// acquisition-time shape [`ClaimRequest::validate`] consumes.
/// It is also used, without revocation, by the execution plane (`execution/request.rs:275`, `execution/receipt.rs:335`).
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
    verify_delegation_current(
        grant,
        executor,
        delegator_may,
        action,
        resource_scope,
        now_unix,
        &HashSet::new(),
    )
}

/// Verifies a delegation grant for one action over one scope at
/// operation time (HDB-411), including revocation.
///
/// Like [`verify_delegation`], plus: a grant whose id appears in
/// `revoked_grant_ids` (the caller's current revocation snapshot)
/// is refused even when otherwise valid and unexpired. Callers
/// recompute `delegator_may` at operation time from the delegator's
/// current authority, so the intersection always reflects vigencia
/// now, never at acquisition.
#[allow(clippy::too_many_arguments)]
pub fn verify_delegation_current(
    grant: &DelegationGrant,
    executor: &VerifiedPrincipal,
    delegator_may: bool,
    action: &str,
    resource_scope: &str,
    now_unix: i64,
    revoked_grant_ids: &HashSet<String>,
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
    if revoked_grant_ids.contains(&grant.grant_id) {
        return Err(denied("grant revoked"));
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

/// Secret-free registration of one authorized delegated operation
/// (HDB-411).
///
/// Produced by [`authorize_operation`] for every granted operation
/// so the delegator and the executor stay registered without any
/// credential material: the record carries only grant identity,
/// verified principal subjects/kinds/accounts, the action and
/// resource scope, the optional work-session reference and
/// vigencia facts. It has no field that could hold a token or
/// secret, and surfaces persist or emit it verbatim as the local
/// evidence of who delegated what to whom (see also
/// [`DelegationGrant`] presentation rules: a mere context
/// reference never verifies, and this record never authorizes by
/// itself — later operations re-verify from the live grant).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationAuditRecord {
    /// Grant that authorized the operation; `None` for an operation
    /// authorized by the principal's direct authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    /// Delegator verified subject (the principal itself on the
    /// direct path).
    pub delegator_subject: String,
    /// Delegator verified principal kind.
    pub delegator_kind: String,
    /// Delegator verified account, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegator_account: Option<String>,
    /// Executor verified subject (the presenting principal).
    pub executor_subject: String,
    /// Executor verified principal kind.
    pub executor_kind: String,
    /// Executor verified account, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_account: Option<String>,
    /// Account both parties belong to; `None` only for direct
    /// local-profile operations without a verified account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Authorized action, exactly as granted or directly held.
    pub action: String,
    /// Authorized resource scope, exactly as granted.
    pub resource_scope: String,
    /// Work session the operation ran under, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Operation authorization instant as Unix seconds.
    pub authorized_at_unix: i64,
    /// Grant expiry the authorization relied on; `None` on the
    /// direct path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_expires_at_unix: Option<i64>,
}

impl DelegationAuditRecord {
    fn from_grant(
        grant: &DelegationGrant,
        action: &str,
        resource_scope: &str,
        now_unix: i64,
        session_id: Option<&str>,
    ) -> Self {
        Self {
            grant_id: Some(grant.grant_id.clone()),
            delegator_subject: grant.delegator_subject.clone(),
            delegator_kind: grant.delegator_kind.clone(),
            delegator_account: grant.delegator_account.clone(),
            executor_subject: grant.executor_subject.clone(),
            executor_kind: grant.executor_kind.clone(),
            executor_account: grant.executor_account.clone(),
            account: Some(grant.account.clone()),
            action: action.to_string(),
            resource_scope: resource_scope.to_string(),
            session_id: session_id.map(str::to_string),
            authorized_at_unix: now_unix,
            grant_expires_at_unix: Some(grant.expires_at_unix),
        }
    }

    fn from_direct(
        principal: &VerifiedPrincipal,
        action: &str,
        resource_scope: &str,
        now_unix: i64,
        session_id: Option<&str>,
    ) -> Self {
        Self {
            grant_id: None,
            delegator_subject: principal.subject.clone(),
            delegator_kind: principal.kind.clone(),
            delegator_account: principal.account.clone(),
            executor_subject: principal.subject.clone(),
            executor_kind: principal.kind.clone(),
            executor_account: principal.account.clone(),
            account: principal.account.clone(),
            action: action.to_string(),
            resource_scope: resource_scope.to_string(),
            session_id: session_id.map(str::to_string),
            authorized_at_unix: now_unix,
            grant_expires_at_unix: None,
        }
    }
}

/// Inputs of one per-operation authorization intersection
/// (HDB-411). Every `*_may` flag is computed by the caller at
/// operation time from verified contexts (never self-asserted by
/// the client); this crate only intersects them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationAuthorization<'a> {
    /// Effective provider the principal is validated against.
    pub provider: &'a str,
    /// Verified presenting principal (the executor on the
    /// delegated path), built only from an authenticated context.
    pub principal: &'a VerifiedPrincipal,
    /// Delegation grant presented for this operation, when acting
    /// by delegation. `None` means the direct path.
    pub grant: Option<&'a DelegationGrant>,
    /// Whether the delegator currently holds authority for the
    /// action over the resource, recomputed now by the caller
    /// (e.g. the hosted authorizer over the delegator's verified
    /// context). Ignored on the direct path.
    pub delegator_may: bool,
    /// Whether the presenting principal currently holds direct
    /// authority for the action over the resource, recomputed now
    /// by the caller. Required on the direct path; on the
    /// delegated path it neither widens nor narrows the grant.
    pub direct_may: bool,
    /// Caller's current snapshot of revoked grant ids.
    pub revoked_grant_ids: &'a HashSet<String>,
    /// Requested action; must be listed exactly in the grant.
    pub action: &'a str,
    /// Requested resource scope (task/project scope as written);
    /// must match the grant exactly.
    pub resource_scope: &'a str,
    /// Operation time as Unix seconds (injected for determinism).
    pub now_unix: i64,
    /// Work session the operation runs under, when bound; carried
    /// into the audit record only. Session vigencia itself is
    /// enforced by the session-aware claim checks, not here.
    pub session_id: Option<&'a str>,
    /// Author of the work under review when the applicable policy
    /// requires review independence; `None` when it does not.
    /// Under an independence policy the presenting principal must
    /// differ from this author.
    pub review_author: Option<&'a VerifiedPrincipal>,
}

/// Intersects the currently-valid permissions of principal, agent
/// executor, resource and action for one operation (HDB-411) and,
/// on success, registers it in a secret-free
/// [`DelegationAuditRecord`].
///
/// Fail-closed on every mismatch: a malformed principal for the
/// provider, a grant that does not verify now (wrong executor,
/// wrong account, expired, revoked, action or resource outside
/// the grant, delegator authority lapsed), a direct operation
/// without current direct authority, and — when `review_author`
/// is set — a reviewer identical to the author are all refused.
/// The result never exceeds the grant nor either party's current
/// authority, and a refusal produces no record and no effect.
pub fn authorize_operation(
    authorization: &OperationAuthorization<'_>,
) -> Result<DelegationAuditRecord, ClaimError> {
    authorization.principal.validate(authorization.provider)?;
    if let Some(author) = authorization.review_author {
        if authorization.principal == author {
            return Err(denied("self-review requires an independent reviewer"));
        }
    }
    match authorization.grant {
        Some(grant) => {
            verify_delegation_current(
                grant,
                authorization.principal,
                authorization.delegator_may,
                authorization.action,
                authorization.resource_scope,
                authorization.now_unix,
                authorization.revoked_grant_ids,
            )?;
            Ok(DelegationAuditRecord::from_grant(
                grant,
                authorization.action,
                authorization.resource_scope,
                authorization.now_unix,
                authorization.session_id,
            ))
        }
        None => {
            if !authorization.direct_may {
                return Err(denied("principal lacks current authority for the action"));
            }
            Ok(DelegationAuditRecord::from_direct(
                authorization.principal,
                authorization.action,
                authorization.resource_scope,
                authorization.now_unix,
                authorization.session_id,
            ))
        }
    }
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
        session_id: None,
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
///
/// Session-aware surfaces must use [`decide_renew_with_session`]:
/// this entry point presents no session, so a record bound to a
/// session (HDB-405) refuses renewal here instead of silently
/// ignoring its binding, while unbound legacy records and tokens
/// renew exactly as before.
pub fn decide_renew(
    existing: Option<&ClaimRecord>,
    token: &ClaimToken,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimError> {
    decide_renew_with_session(existing, token, None, lease_ttl_secs, now_unix)
}

/// Session-aware renew decision (HDB-411): [`decide_renew`] rules
/// plus the exact session binding [`check_confirmation_with_session`]
/// enforces — record, token and presented session must name the
/// same session (same id, scope and holder executor) with a live
/// window at `now_unix`. Unbound legacy records and tokens renew
/// exactly as under [`decide_renew`] when no session is presented
/// and refuse a presented one; any mismatch fails closed and
/// produces no renewed record, so a refused renewal writes
/// nothing and any local work stays preserved for a fresh
/// authorization.
pub fn decide_renew_with_session(
    existing: Option<&ClaimRecord>,
    token: &ClaimToken,
    session: Option<&WorkSession>,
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
    match (&existing.session_id, &token.session_id) {
        (Some(bound), Some(named)) if bound != named => {
            return Err(invalid("session binding"));
        }
        (Some(_), None) | (None, Some(_)) => return Err(invalid("session binding")),
        _ => {}
    }
    let Some(bound_id) = &existing.session_id else {
        return match session {
            None => {
                let mut renewed = existing;
                renewed.lease_expires_at_unix = now_unix + lease_ttl_secs;
                Ok(renewed)
            }
            Some(_) => Err(invalid("session binding")),
        };
    };
    let Some(session) = session else {
        return Err(invalid("session binding"));
    };
    if session.session_id != *bound_id || session.scope != existing.scope {
        return Err(invalid("session binding"));
    }
    if !session.executor_matches(&holder_principal(&existing)?) {
        return Err(ClaimError::WrongHolder);
    }
    if now_unix < session.started_at_unix {
        return Err(invalid("session not started"));
    }
    if session.is_expired_at(now_unix) {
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

/// Maximum configurable per-bucket claim quota (HDB-410). A limit
/// of zero would bar the principal permanently and is refused as
/// invalid input instead of being silently stored.
pub const MAX_CLAIM_QUOTA: u32 = 1_000_000;

/// Configurable concurrency quotas per verified principal
/// (HDB-410): how many scopes one user, and one agent, may hold
/// with a live lease at the same time. `None` per bucket means
/// unlimited, which is the default policy, so providers that do
/// not configure quotas keep their historical behavior. Quotas
/// bound only *new* slots: re-claiming a scope the principal
/// already actively holds renews that same slot and never needs
/// spare capacity, and releasing a claim returns its slot
/// exactly once because the released tombstone no longer counts
/// as active while a duplicate release fails without touching
/// the count again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimQuotaPolicy {
    /// Maximum live claims of one verified user principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_user: Option<u32>,
    /// Maximum live claims of one verified agent principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_agent: Option<u32>,
}

impl Default for ClaimQuotaPolicy {
    /// The unlimited policy: no bucket is bounded.
    fn default() -> Self {
        Self::unlimited()
    }
}

impl ClaimQuotaPolicy {
    /// No bucket bounded (historical behavior).
    #[must_use]
    pub const fn unlimited() -> Self {
        Self {
            max_per_user: None,
            max_per_agent: None,
        }
    }

    /// Builds a policy from the two bucket limits.
    #[must_use]
    pub const fn new(max_per_user: Option<u32>, max_per_agent: Option<u32>) -> Self {
        Self {
            max_per_user,
            max_per_agent,
        }
    }

    /// Whether neither bucket is bounded.
    #[must_use]
    pub const fn is_unlimited(&self) -> bool {
        self.max_per_user.is_none() && self.max_per_agent.is_none()
    }

    /// Fails closed on a zero or absurd limit.
    pub fn validate(&self) -> Result<(), ClaimError> {
        for limit in [self.max_per_user, self.max_per_agent]
            .into_iter()
            .flatten()
        {
            if limit == 0 || limit > MAX_CLAIM_QUOTA {
                return Err(invalid("quota limit"));
            }
        }
        Ok(())
    }

    /// Bucket `kind` counts against, or `None` for the local
    /// principal and unknown kinds (no quota applies there).
    #[must_use]
    pub fn bucket_for(kind: &str) -> Option<QuotaBucket> {
        if kind == PRINCIPAL_USER {
            Some(QuotaBucket::User)
        } else if kind == PRINCIPAL_SERVICE_ACCOUNT {
            Some(QuotaBucket::Agent)
        } else {
            None
        }
    }

    /// Configured limit for `kind`, or `None` when unlimited (or
    /// when the kind has no bucket).
    #[must_use]
    pub fn limit_for(&self, kind: &str) -> Option<u32> {
        match Self::bucket_for(kind) {
            Some(QuotaBucket::User) => self.max_per_user,
            Some(QuotaBucket::Agent) => self.max_per_agent,
            None => None,
        }
    }
}

/// Facts of a quota admission decision (HDB-410): how many live
/// claims the principal already holds in its bucket, whether the
/// acquisition under decision would consume a *new* slot, and the
/// limit it is measured against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaAdmission {
    /// Bucket measured, or `None` for bucket-less principals.
    pub bucket: Option<QuotaBucket>,
    /// Configured limit, or `None` when unlimited.
    pub limit: Option<u32>,
    /// Live claims of this principal in the bucket, excluding a
    /// live claim of the acquiring scope itself.
    pub current_active: u32,
    /// Whether acquiring `acquiring_scope` consumes a new slot.
    pub new_slot: bool,
}

/// Counts live claims against the quota policy without refusing
/// (HDB-410). Only active, unexpired records held by this exact
/// principal count: released tombstones and expired leases freed
/// their slot already, while a quarantined but still-active lease
/// keeps holding its slot until reconciled and released. A live
/// claim of `acquiring_scope` by this principal is the slot being
/// renewed, so it is excluded from the count and reports
/// `new_slot: false`.
pub fn quota_admission(
    active_records: &[ClaimRecord],
    principal: &VerifiedPrincipal,
    policy: &ClaimQuotaPolicy,
    now_unix: i64,
    acquiring_scope: &str,
) -> Result<QuotaAdmission, ClaimError> {
    policy.validate()?;
    check_scope(acquiring_scope)?;
    let holds_acquiring = active_records.iter().any(|record| {
        record.scope == acquiring_scope
            && record.is_active_at(now_unix)
            && record.holder_matches(principal)
    });
    let current_active = active_records
        .iter()
        .filter(|record| {
            record.scope != acquiring_scope
                && record.is_active_at(now_unix)
                && record.holder_matches(principal)
        })
        .count() as u32;
    Ok(QuotaAdmission {
        bucket: ClaimQuotaPolicy::bucket_for(&principal.kind),
        limit: policy.limit_for(&principal.kind),
        current_active,
        new_slot: !holds_acquiring,
    })
}

/// Admits or refuses a new claim slot under the quota policy
/// (HDB-410), returning the admission facts on success. Refusal
/// is the typed [`ClaimError::QuotaExceeded`]; the caller must
/// run this *before* persisting anything, so a refused claim
/// leaves no record behind. Renewals of an already-held scope
/// (`new_slot: false`) always pass, even at the limit.
pub fn check_quota(
    active_records: &[ClaimRecord],
    principal: &VerifiedPrincipal,
    policy: &ClaimQuotaPolicy,
    now_unix: i64,
    acquiring_scope: &str,
) -> Result<QuotaAdmission, ClaimError> {
    let admission = quota_admission(active_records, principal, policy, now_unix, acquiring_scope)?;
    if admission.new_slot {
        if let (Some(bucket), Some(limit)) = (admission.bucket, admission.limit) {
            if admission.current_active >= limit {
                return Err(ClaimError::QuotaExceeded {
                    bucket,
                    limit,
                    current: admission.current_active,
                });
            }
        }
    }
    Ok(admission)
}

/// One candidate waiting to claim a scope, as presented to the
/// aging policy (HDB-410). `base_priority` is the caller's own
/// preference score (higher wins) before waiting time is
/// credited; `enqueued_at_unix` is when the candidate started
/// waiting for its scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingCandidate {
    /// Scope the candidate waits to claim.
    pub scope: String,
    /// Unix seconds when the candidate started waiting.
    pub enqueued_at_unix: i64,
    /// Whether the underlying task is currently blocked (for
    /// example on an unfinished dependency). Blocked candidates
    /// are the documented exception to aging: they cannot run,
    /// so their waiting time must not buy precedence.
    pub blocked: bool,
    /// Unix seconds when the task last became unblocked, when
    /// known. Time before this instant does not count as waiting.
    pub unblocked_at_unix: Option<i64>,
    /// Caller preference score before aging (higher wins).
    pub base_priority: i64,
}

impl WaitingCandidate {
    /// Instant waiting starts accruing from: the later of the
    /// enqueue time and the last unblock time. A candidate that
    /// sat blocked before becoming ready only waits from when it
    /// became runnable.
    #[must_use]
    pub fn effective_start_unix(&self) -> i64 {
        match self.unblocked_at_unix {
            Some(unblocked) => self.enqueued_at_unix.max(unblocked),
            None => self.enqueued_at_unix,
        }
    }

    /// Measured waiting time at `now_unix`, or `None` while
    /// blocked: blocked time is reported as no wait at all, never
    /// as accrued precedence. The measure saturates at zero for
    /// a clock reading before the effective start.
    #[must_use]
    pub fn measured_wait_secs_at(&self, now_unix: i64) -> Option<i64> {
        if self.blocked {
            return None;
        }
        Some((now_unix - self.effective_start_unix()).max(0))
    }

    /// Aging-credited priority at `now_unix`: `base_priority`
    /// plus one point per full `aging_step_secs` of measured
    /// wait, or `None` while blocked. Because the credit grows
    /// without bound for a runnable candidate, a sustained
    /// arrival stream of fresh higher-base candidates cannot
    /// starve it forever (HDB-410): each arrival's base advantage
    /// is eventually overtaken by accrued waiting time.
    pub fn effective_priority_at(
        &self,
        now_unix: i64,
        aging_step_secs: i64,
    ) -> Result<Option<i64>, ClaimError> {
        if aging_step_secs <= 0 {
            return Err(invalid("aging step"));
        }
        let Some(wait) = self.measured_wait_secs_at(now_unix) else {
            return Ok(None);
        };
        Ok(Some(self.base_priority + wait / aging_step_secs))
    }
}

/// Orders waiting candidates by aging-credited priority
/// (HDB-410): highest effective priority first, then earliest
/// effective start, then scope name, so equal candidates keep a
/// deterministic stable order that never depends on arrival
/// bursts. Blocked candidates are excluded entirely (the aging
/// exception documented on [`WaitingCandidate::blocked`]): they
/// accrue no wait and claim no precedence until runnable again,
/// from when their measured wait restarts at the unblock time.
pub fn order_waiting_candidates(
    candidates: &[WaitingCandidate],
    now_unix: i64,
    aging_step_secs: i64,
) -> Result<Vec<WaitingCandidate>, ClaimError> {
    if aging_step_secs <= 0 {
        return Err(invalid("aging step"));
    }
    let mut decorated: Vec<(WaitingCandidate, i64, i64)> = Vec::new();
    for candidate in candidates {
        check_scope(&candidate.scope)?;
        if let Some(priority) = candidate.effective_priority_at(now_unix, aging_step_secs)? {
            decorated.push((
                candidate.clone(),
                priority,
                candidate.effective_start_unix(),
            ));
        }
    }
    decorated.sort_by(|left, right| {
        right
            .1
            .cmp(&left.1)
            .then_with(|| left.2.cmp(&right.2))
            .then_with(|| left.0.scope.cmp(&right.0.scope))
    });
    Ok(decorated
        .into_iter()
        .map(|(candidate, _, _)| candidate)
        .collect())
}

/// Maximum declared display-name length in bytes.
pub const MAX_DECLARED_NAME_LEN: usize = 512;
/// Maximum work-session identifier length in bytes.
pub const MAX_SESSION_ID_LEN: usize = MAX_SCOPE_LEN;

fn check_declared_name(name: &Option<String>) -> Result<(), ClaimError> {
    if let Some(name) = name {
        if name.is_empty()
            || name.len() > MAX_DECLARED_NAME_LEN
            || name.chars().any(char::is_control)
        {
            return Err(invalid("declared name"));
        }
    }
    Ok(())
}

fn check_session_id(session_id: &str) -> Result<(), ClaimError> {
    if session_id.is_empty()
        || session_id.len() > MAX_SESSION_ID_LEN
        || session_id
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(invalid("session id"));
    }
    Ok(())
}

fn holder_principal(record: &ClaimRecord) -> Result<VerifiedPrincipal, ClaimError> {
    Ok(VerifiedPrincipal {
        subject: record
            .holder_subject
            .clone()
            .ok_or_else(|| invalid("claim holder"))?,
        kind: record
            .holder_kind
            .clone()
            .ok_or_else(|| invalid("claim holder"))?,
        account: record.holder_account.clone(),
    })
}

/// Functional responsibility for one task (HDB-405 / DOC-5): the
/// principal the task is assigned to, kept apart from whoever
/// executes it in a [`WorkSession`] and from any claim reservation.
///
/// Vigencia: `expires_at_unix: None` means the assignment stands
/// until it is explicitly changed; some assignments carry an expiry.
/// A lapsed assignment lapses on its own clock only: it never closes
/// the task, and no session or claim expiry lapses it implicitly.
///
/// The optional `declared_name` is a self-declared display name. It
/// is presentation data only: [`Assignment::is_responsible`] compares
/// verified principals (subject, kind, account) and never consults
/// it, so a declared name grants no authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assignment {
    /// Task/scope the responsibility covers.
    pub scope: String,
    /// Responsible verified principal.
    pub responsible: VerifiedPrincipal,
    /// Self-declared display name, when presented. Never authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_name: Option<String>,
    /// Assignment expiry as Unix seconds; `None` never expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix: Option<i64>,
}

impl Assignment {
    /// Builds and validates an assignment for `provider`.
    pub fn new(
        scope: impl Into<String>,
        responsible: VerifiedPrincipal,
        declared_name: Option<String>,
        expires_at_unix: Option<i64>,
        provider: &str,
    ) -> Result<Self, ClaimError> {
        let assignment = Self {
            scope: scope.into(),
            responsible,
            declared_name,
            expires_at_unix,
        };
        assignment.validate(provider)?;
        Ok(assignment)
    }

    /// Builds assignments from legacy task assignee strings (the
    /// declared names a Backlog.md `assignee:` list carries).
    ///
    /// Blank entries are skipped, as the views already treat them as
    /// absent. Each surviving name becomes the declared name of a
    /// local-profile principal: the conversion preserves legacy data
    /// for display and continuity, it does not verify anyone. A
    /// surface with authenticated principals must build
    /// [`Assignment::new`] from the verified principal instead.
    #[must_use]
    pub fn from_legacy_assignees(scope: &str, assignees: &[String]) -> Vec<Self> {
        assignees
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .filter_map(|name| {
                Self::new(
                    scope,
                    VerifiedPrincipal {
                        subject: name.to_string(),
                        kind: PRINCIPAL_LOCAL.to_string(),
                        account: None,
                    },
                    Some(name.to_string()),
                    None,
                    PROVIDER_COMPATIBLE_FILE,
                )
                .ok()
            })
            .collect()
    }

    /// Validates scope, principal coherence for `provider`, the
    /// declared name hygiene and the optional expiry.
    pub fn validate(&self, provider: &str) -> Result<(), ClaimError> {
        check_scope(&self.scope)?;
        self.responsible.validate(provider)?;
        check_declared_name(&self.declared_name)?;
        if let Some(expires) = self.expires_at_unix {
            if expires <= 0 {
                return Err(invalid("assignment expiry"));
            }
        }
        Ok(())
    }

    /// Whether `principal` is the responsible principal. Compares
    /// the verified principal (subject, kind, account) only; the
    /// declared name is never consulted.
    #[must_use]
    pub fn is_responsible(&self, principal: &VerifiedPrincipal) -> bool {
        self.responsible == *principal
    }

    /// Whether the assignment's own vigencia has lapsed at `now`.
    #[must_use]
    pub fn has_expired_at(&self, now_unix: i64) -> bool {
        self.expires_at_unix
            .is_some_and(|expires| now_unix >= expires)
    }

    /// Whether the assignment stands at `now`.
    #[must_use]
    pub fn is_current_at(&self, now_unix: i64) -> bool {
        !self.has_expired_at(now_unix)
    }
}

/// One executor's attempt at a task (HDB-405 / DOC-5): a distinct
/// execution session of a verified executor principal over a scope.
///
/// Identity is the `session_id`: two sessions of the same user are
/// different sessions even when the executor principal and the
/// declared name coincide. Vigencia is the session's own window
/// `[started_at_unix, expires_at_unix)`: an expired session can no
/// longer confirm through the session-aware path, but its expiry
/// rewrites nothing else — not the assignment, not the claim record
/// or its lease, and not the task's functional status. Expiry never
/// proves abandonment; abandonment is not inferred from the clock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkSession {
    /// Session identity; unique per attempt, never a name.
    pub session_id: String,
    /// Task/scope the session attempts.
    pub scope: String,
    /// Executor verified principal.
    pub executor: VerifiedPrincipal,
    /// Self-declared display name, when presented. Never authority:
    /// two sessions sharing a declared name remain distinct and no
    /// check compares names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_name: Option<String>,
    /// Session start as Unix seconds (inclusive).
    pub started_at_unix: i64,
    /// Session expiry as Unix seconds (exclusive).
    pub expires_at_unix: i64,
}

impl WorkSession {
    /// Builds and validates a session for `provider`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session_id: impl Into<String>,
        scope: impl Into<String>,
        executor: VerifiedPrincipal,
        declared_name: Option<String>,
        started_at_unix: i64,
        expires_at_unix: i64,
        provider: &str,
    ) -> Result<Self, ClaimError> {
        let session = Self {
            session_id: session_id.into(),
            scope: scope.into(),
            executor,
            declared_name,
            started_at_unix,
            expires_at_unix,
        };
        session.validate(provider)?;
        Ok(session)
    }

    /// Validates identifiers, executor coherence for `provider`,
    /// declared-name hygiene and a positive bounded window.
    pub fn validate(&self, provider: &str) -> Result<(), ClaimError> {
        check_session_id(&self.session_id)?;
        check_scope(&self.scope)?;
        self.executor.validate(provider)?;
        check_declared_name(&self.declared_name)?;
        let ttl = self.expires_at_unix.checked_sub(self.started_at_unix);
        if self.started_at_unix < 0
            || ttl.is_none_or(|ttl| ttl <= 0 || ttl > MAX_LEASE_TTL_SECS)
        {
            return Err(invalid("session window"));
        }
        Ok(())
    }

    /// Whether this is the same session as `other` (identity is the
    /// session id; the declared name plays no part).
    #[must_use]
    pub fn is_same_session(&self, other: &Self) -> bool {
        self.session_id == other.session_id
    }

    /// Whether `principal` is this session's executor. Compares
    /// verified principals only; the declared name is never consulted.
    #[must_use]
    pub fn executor_matches(&self, principal: &VerifiedPrincipal) -> bool {
        self.executor == *principal
    }

    /// Whether the session window covers `now`
    /// (`started_at_unix <= now < expires_at_unix`).
    #[must_use]
    pub fn is_active_at(&self, now_unix: i64) -> bool {
        self.started_at_unix <= now_unix && now_unix < self.expires_at_unix
    }

    /// Whether the session's own vigencia has lapsed at `now`.
    /// Expiry says nothing about the task, the assignment or the
    /// executor's intent.
    #[must_use]
    pub fn is_expired_at(&self, now_unix: i64) -> bool {
        now_unix >= self.expires_at_unix
    }
}

/// Binds an active claim record to the work session its holder is
/// executing through (HDB-405).
///
/// Fails closed unless the session is on the claim's scope, its
/// executor is the recorded holder and the session window covers
/// `now_unix` (before its start or after its expiry: `Expired` /
/// invalid input). Binding never changes holder, generation or the
/// claim lease; rebinding a record already bound to another session
/// is refused — succession goes through [`replace_executor_session`].
pub fn bind_claim_to_session(
    record: &ClaimRecord,
    session: &WorkSession,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimError> {
    if record.status != "active" {
        return Err(ClaimError::NotHeld);
    }
    if session.scope != record.scope {
        return Err(invalid("session scope"));
    }
    if !session.executor_matches(&holder_principal(record)?) {
        return Err(ClaimError::WrongHolder);
    }
    if now_unix < session.started_at_unix {
        return Err(invalid("session not started"));
    }
    if session.is_expired_at(now_unix) {
        return Err(ClaimError::Expired {
            generation: record.generation,
        });
    }
    if let Some(bound) = &record.session_id {
        if bound != &session.session_id {
            return Err(invalid("session binding"));
        }
    }
    let mut bound = record.clone();
    bound.session_id = Some(session.session_id.clone());
    Ok(bound)
}

/// Replaces the executor session of a claim (HDB-405): the new
/// session's executor becomes the claim holder at the next fencing
/// generation, with the new session's expiry as the new lease.
///
/// The [`Assignment`] is borrowed immutably and returned nowhere:
/// the responsible principal cannot change through this transition,
/// by construction. The task's functional status is not an input,
/// so it cannot move either. Every older token is fenced by the
/// generation increase, exactly as in ordinary succession.
/// Quarantine blocks the replacement like any succession, and a
/// replacement under a lapsed assignment is refused.
pub fn replace_executor_session(
    assignment: &Assignment,
    existing: &ClaimRecord,
    new_session: &WorkSession,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimError> {
    if assignment.scope != existing.scope || new_session.scope != existing.scope {
        return Err(invalid("scope"));
    }
    if assignment.has_expired_at(now_unix) {
        return Err(invalid("assignment"));
    }
    new_session.validate(&existing.provider)?;
    if existing.status != "active" {
        return Err(ClaimError::NotHeld);
    }
    if existing.quarantined || existing.unresolved_operations > 0 {
        return Err(ClaimError::Quarantined {
            unresolved_operations: existing.unresolved_operations.max(1),
        });
    }
    if now_unix < new_session.started_at_unix {
        return Err(invalid("session not started"));
    }
    if new_session.is_expired_at(now_unix) {
        return Err(ClaimError::Expired {
            generation: existing.generation,
        });
    }
    Ok(ClaimRecord {
        scope: existing.scope.clone(),
        provider: existing.provider.clone(),
        status: "active".to_string(),
        holder_subject: Some(new_session.executor.subject.clone()),
        holder_kind: Some(new_session.executor.kind.clone()),
        holder_account: new_session.executor.account.clone(),
        generation: existing.generation + 1,
        lease_expires_at_unix: new_session.expires_at_unix,
        observed_revision: existing.observed_revision.clone(),
        quarantined: false,
        unresolved_operations: 0,
        session_id: Some(new_session.session_id.clone()),
    })
}

/// Authorized executor replacement (HDB-411): the surface gate
/// [`replace_executor_session`] deliberately lacks.
///
/// The pure transition above accepts no caller identity, so any
/// in-process caller could substitute the executor (goldfish
/// HDB-405). Surfaces exposing replacement must route through this
/// gate: `caller` is the verified principal from the authenticated
/// context, and authorization requires either that the caller is
/// the assignment's responsible principal, or a delegation grant
/// that (a) names the responsible as delegator, (b) verifies now
/// for the `replace_executor` action over this scope under
/// [`verify_delegation_current`] (executor identity, account,
/// action, resource, unexpired, unrevoked, delegator authority
/// recomputed by the caller), with `caller` as executor. Every
/// other case fails closed with no effect. On success it delegates
/// to [`replace_executor_session`], which keeps the responsible
/// principal and the task status untouched by construction.
#[allow(clippy::too_many_arguments)]
pub fn replace_executor_session_authorized(
    assignment: &Assignment,
    existing: &ClaimRecord,
    new_session: &WorkSession,
    now_unix: i64,
    caller: &VerifiedPrincipal,
    grant: Option<&DelegationGrant>,
    delegator_may: bool,
    revoked_grant_ids: &HashSet<String>,
) -> Result<ClaimRecord, ClaimError> {
    caller.validate(&existing.provider)?;
    if assignment.scope != existing.scope {
        return Err(invalid("scope"));
    }
    if !assignment.is_responsible(caller) {
        let Some(grant) = grant else {
            return Err(denied(
                "executor replacement requires the responsible or a verified delegation",
            ));
        };
        if grant.delegator_subject != assignment.responsible.subject
            || grant.delegator_kind != assignment.responsible.kind
            || grant.delegator_account != assignment.responsible.account
        {
            return Err(denied("delegator is not the responsible principal"));
        }
        verify_delegation_current(
            grant,
            caller,
            delegator_may,
            "replace_executor",
            &existing.scope,
            now_unix,
            revoked_grant_ids,
        )?;
    }
    replace_executor_session(assignment, existing, new_session, now_unix)
}

/// Session-aware confirmation (HDB-405): the legacy
/// [`check_confirmation`] rules plus, when the record is bound to a
/// work session, the presenting session must be that exact session
/// (same id, scope and holder executor) with a live window at
/// `now_unix`, and the token must name the same session. Fail-closed
/// on every mismatch.
///
/// Records and tokens without a binding (`session_id: None`, the
/// legacy shape) confirm exactly as under [`check_confirmation`]
/// when no session is presented, and refuse a presented session.
/// Session expiries fail here without touching the claim record:
/// its lease keeps its own vigencia, its status stays as written,
/// and the task status is never consulted.
pub fn check_confirmation_with_session(
    existing: Option<&ClaimRecord>,
    token: &ClaimToken,
    session: Option<&WorkSession>,
    now_unix: i64,
    current_revision: Option<&str>,
) -> Result<(), ClaimError> {
    let Some(record) = existing else {
        return Err(ClaimError::NotHeld);
    };
    check_confirmation(existing, token, now_unix, current_revision)?;
    match (&record.session_id, &token.session_id) {
        (Some(bound), Some(named)) if bound != named => {
            return Err(invalid("session binding"));
        }
        (Some(_), None) | (None, Some(_)) => return Err(invalid("session binding")),
        _ => {}
    }
    let Some(bound_id) = &record.session_id else {
        return match session {
            None => Ok(()),
            Some(_) => Err(invalid("session binding")),
        };
    };
    let Some(session) = session else {
        return Err(invalid("session binding"));
    };
    if session.session_id != *bound_id || session.scope != record.scope {
        return Err(invalid("session binding"));
    }
    if !session.executor_matches(&holder_principal(record)?) {
        return Err(ClaimError::WrongHolder);
    }
    if now_unix < session.started_at_unix {
        return Err(invalid("session not started"));
    }
    if session.is_expired_at(now_unix) {
        return Err(ClaimError::Expired {
            generation: record.generation,
        });
    }
    Ok(())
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

    fn maria() -> VerifiedPrincipal {
        hosted("hrn:example:maria", PRINCIPAL_USER)
    }

    fn agent(subject: &str) -> VerifiedPrincipal {
        hosted(subject, PRINCIPAL_SERVICE_ACCOUNT)
    }

    fn maria_assignment() -> Assignment {
        Assignment::new(
            "TASK-1",
            maria(),
            Some("María".to_string()),
            None,
            PROVIDER_HOSTED_SQL,
        )
        .expect("assignment")
    }

    fn session(
        id: &str,
        scope: &str,
        executor: VerifiedPrincipal,
        provider: &str,
        start: i64,
        expires: i64,
    ) -> WorkSession {
        WorkSession::new(
            id,
            scope,
            executor,
            Some("María".to_string()),
            start,
            expires,
            provider,
        )
        .expect("session")
    }

    #[test]
    fn maria_changes_agent_without_changing_responsible() {
        // AC1: María (responsible) swaps executor agent-1 for agent-2;
        // the assignment and the functional task status do not move.
        let assignment = maria_assignment();
        let before = assignment.clone();
        let task_status = "In Progress";
        let session_a = session(
            "sess-a",
            "TASK-1",
            agent("hrn:example:agent-1"),
            PROVIDER_HOSTED_SQL,
            100,
            1_000,
        );
        let record = decide_claim(
            None,
            &request(agent("hrn:example:agent-1"), PROVIDER_HOSTED_SQL, 100),
        )
        .expect("agent-1 claim");
        let bound = bind_claim_to_session(&record, &session_a, 110).expect("bind session a");
        assert_eq!(bound.session_id.as_deref(), Some("sess-a"));
        let old_token = bound.token().expect("old token");
        assert_eq!(old_token.session_id.as_deref(), Some("sess-a"));

        let session_b = session(
            "sess-b",
            "TASK-1",
            agent("hrn:example:agent-2"),
            PROVIDER_HOSTED_SQL,
            120,
            2_000,
        );
        let replaced =
            replace_executor_session(&assignment, &bound, &session_b, 130).expect("replace");
        assert_eq!(
            *replaced.holder_subject.as_ref().expect("holder"),
            "hrn:example:agent-2"
        );
        assert_eq!(replaced.generation, 2);
        assert_eq!(replaced.session_id.as_deref(), Some("sess-b"));
        assert_eq!(replaced.lease_expires_at_unix, 2_000);
        // Responsible unchanged, task status untouched (not an input).
        assert_eq!(assignment, before);
        assert!(assignment.is_responsible(&maria()));
        assert_eq!(task_status, "In Progress");
        // Old token is fenced by the generation increase.
        let error = check_confirmation_with_session(
            Some(&replaced),
            &old_token,
            Some(&session_b),
            140,
            None,
        )
        .expect_err("previous executor token fenced");
        assert!(
            matches!(error, ClaimError::StaleGeneration { .. }),
            "{error:?}"
        );
        let new_token = replaced.token().expect("new token");
        check_confirmation_with_session(Some(&replaced), &new_token, Some(&session_b), 140, None)
            .expect("new executor session confirms");
    }

    #[test]
    fn expiring_session_neither_closes_task_nor_proves_abandonment() {
        // AC1: expiry is a clock fact about the session only. The
        // claim record keeps its own lease and status, the assignment
        // keeps standing, and nothing marks abandonment.
        let assignment = maria_assignment();
        let task_status = "In Progress";
        let executor = agent("hrn:example:agent-1");
        let sess = session(
            "sess-a",
            "TASK-1",
            executor.clone(),
            PROVIDER_HOSTED_SQL,
            100,
            200,
        );
        let mut req = request(executor, PROVIDER_HOSTED_SQL, 100);
        req.lease_ttl_secs = 900; // claim lease until 1000, session until 200
        let record = decide_claim(None, &req).expect("claim");
        let bound = bind_claim_to_session(&record, &sess, 110).expect("bind");
        let token = bound.token().expect("token");

        assert!(sess.is_active_at(150));
        assert!(sess.is_expired_at(300));
        let error = check_confirmation_with_session(Some(&bound), &token, Some(&sess), 300, None)
            .expect_err("expired session cannot confirm");
        assert!(matches!(error, ClaimError::Expired { .. }), "{error:?}");
        // The claim's own vigencia did not lapse with the session:
        assert_eq!(bound.status, "active");
        assert_eq!(bound.lease_expires_at_unix, 1_000);
        check_confirmation(Some(&bound), &token, 300, None)
            .expect("legacy path: claim lease itself still valid");
        // Responsibility and functional status are untouched.
        assert!(assignment.is_current_at(300));
        assert!(assignment.is_responsible(&maria()));
        assert_eq!(task_status, "In Progress");
    }

    #[test]
    fn extreme_session_window_is_rejected_without_overflow() {
        // Regression (goldfish, HDB-405): expires - started overflowed
        // in debug for started = -1, expires = i64::MAX, panicking
        // instead of returning the typed validation error.
        let error = WorkSession::new(
            "sess-extreme",
            "TASK-1",
            agent("hrn:example:agent-1"),
            None,
            -1,
            i64::MAX,
            PROVIDER_HOSTED_SQL,
        )
        .expect_err("overflowing window rejected");
        assert!(
            matches!(error, ClaimError::InvalidInput("session window")),
            "{error:?}"
        );
        // The reversed extreme underflows the same way.
        let error = WorkSession::new(
            "sess-extreme-reversed",
            "TASK-1",
            agent("hrn:example:agent-1"),
            None,
            i64::MAX,
            i64::MIN,
            PROVIDER_HOSTED_SQL,
        )
        .expect_err("underflowing window rejected");
        assert!(
            matches!(error, ClaimError::InvalidInput("session window")),
            "{error:?}"
        );
        // The normal window still validates.
        session(
            "sess-ok",
            "TASK-1",
            agent("hrn:example:agent-1"),
            PROVIDER_HOSTED_SQL,
            100,
            1_000,
        );
    }

    #[test]
    fn two_sessions_of_same_user_are_distinct() {
        // AC2: same verified user, same declared name, different
        // session ids and independent vigencias.
        let a = session("sess-a", "TASK-1", maria(), PROVIDER_HOSTED_SQL, 100, 200);
        let b = session("sess-b", "TASK-2", maria(), PROVIDER_HOSTED_SQL, 100, 1_000);
        assert!(!a.is_same_session(&b));
        assert!(a.executor_matches(&maria()) && b.executor_matches(&maria()));

        let mut req_a = request(maria(), PROVIDER_HOSTED_SQL, 100);
        req_a.lease_ttl_secs = 900;
        let claim_a = bind_claim_to_session(&decide_claim(None, &req_a).expect("claim a"), &a, 110)
            .expect("bind a");
        let mut req_b = request(maria(), PROVIDER_HOSTED_SQL, 100);
        req_b.scope = "TASK-2".to_string();
        req_b.lease_ttl_secs = 900;
        let claim_b = bind_claim_to_session(&decide_claim(None, &req_b).expect("claim b"), &b, 110)
            .expect("bind b");

        // Expiring a leaves b (and its claim) fully live.
        let token_a = claim_a.token().expect("token a");
        let error = check_confirmation_with_session(Some(&claim_a), &token_a, Some(&a), 300, None)
            .expect_err("session a expired");
        assert!(matches!(error, ClaimError::Expired { .. }), "{error:?}");
        assert!(b.is_active_at(300));
        let token_b = claim_b.token().expect("token b");
        check_confirmation_with_session(Some(&claim_b), &token_b, Some(&b), 300, None)
            .expect("session b unaffected");
    }

    #[test]
    fn declared_name_grants_no_authority() {
        // AC2: a principal whose subject literally equals the
        // declared display name is not the responsible principal;
        // only the verified principal matches.
        let assignment = maria_assignment();
        assert!(assignment.is_responsible(&maria()));
        let impostor = VerifiedPrincipal {
            subject: "María".to_string(),
            kind: PRINCIPAL_USER.to_string(),
            account: Some("acme".to_string()),
        };
        assert!(!assignment.is_responsible(&impostor));
        let wrong_kind = hosted("hrn:example:maria", PRINCIPAL_SERVICE_ACCOUNT);
        assert!(!assignment.is_responsible(&wrong_kind));

        // A session declaring María's name but executed by somebody
        // else cannot bind to the real holder's claim.
        let record = decide_claim(
            None,
            &request(agent("hrn:example:agent-1"), PROVIDER_HOSTED_SQL, 100),
        )
        .expect("claim");
        let fake = session(
            "sess-fake",
            "TASK-1",
            agent("hrn:example:mallory"),
            PROVIDER_HOSTED_SQL,
            100,
            1_000,
        );
        assert_eq!(fake.declared_name.as_deref(), Some("María"));
        let error = bind_claim_to_session(&record, &fake, 110)
            .expect_err("declared name is not the holder");
        assert!(matches!(error, ClaimError::WrongHolder), "{error:?}");
    }

    #[test]
    fn replacement_refuses_quarantine_and_lapsed_assignment() {
        let assignment = maria_assignment();
        let session_b = session(
            "sess-b",
            "TASK-1",
            agent("hrn:example:agent-2"),
            PROVIDER_HOSTED_SQL,
            120,
            2_000,
        );
        let record = decide_claim(
            None,
            &request(agent("hrn:example:agent-1"), PROVIDER_HOSTED_SQL, 100),
        )
        .expect("claim");
        let quarantined = with_unresolved(record, 1);
        let error = replace_executor_session(&assignment, &quarantined, &session_b, 130)
            .expect_err("quarantine blocks succession");
        assert!(matches!(error, ClaimError::Quarantined { .. }), "{error:?}");
        let lapsed = Assignment::new("TASK-1", maria(), None, Some(120), PROVIDER_HOSTED_SQL)
            .expect("lapsed assignment");
        let active = decide_claim(
            None,
            &request(agent("hrn:example:agent-1"), PROVIDER_HOSTED_SQL, 100),
        )
        .expect("claim");
        let error = replace_executor_session(&lapsed, &active, &session_b, 130)
            .expect_err("lapsed assignment cannot receive a new executor");
        assert!(
            matches!(error, ClaimError::InvalidInput("assignment")),
            "{error:?}"
        );
    }

    #[test]
    fn legacy_records_and_assignees_remain_readable() {
        // AC2: pre-HDB-405 serialized shapes (no session_id) still
        // deserialize, and serialize back without the new key.
        let legacy_record = r#"{"scope":"TASK-1","provider":"compatible-file","status":"active","holder_subject":"alice","holder_kind":"local","holder_account":null,"generation":3,"lease_expires_at_unix":1000,"observed_revision":null,"quarantined":false,"unresolved_operations":0}"#;
        let record: ClaimRecord = serde_json::from_str(legacy_record).expect("legacy claim record");
        assert_eq!(record.session_id, None);
        let rewritten = serde_json::to_string(&record).expect("serialize");
        assert!(!rewritten.contains("session_id"), "{rewritten}");

        let legacy_token = r#"{"scope":"TASK-1","provider":"compatible-file","holder_subject":"alice","holder_kind":"local","holder_account":null,"generation":3}"#;
        let token: ClaimToken = serde_json::from_str(legacy_token).expect("legacy token");
        assert_eq!(token.session_id, None);
        check_confirmation(Some(&record), &token, 500, None)
            .expect("legacy confirmation unchanged");

        // Legacy assignee lists convert without verification claims.
        let converted = Assignment::from_legacy_assignees(
            "TASK-1",
            &["maria".to_string(), "  ".to_string(), "jon".to_string()],
        );
        assert_eq!(converted.len(), 2);
        assert_eq!(converted[0].declared_name.as_deref(), Some("maria"));
        assert_eq!(converted[0].responsible.kind, PRINCIPAL_LOCAL);
        assert!(converted[0].is_current_at(i64::MAX));

        // Bound records round-trip with their session binding.
        let bound_json = serde_json::to_string(&ClaimRecord {
            session_id: Some("sess-a".to_string()),
            ..record.clone()
        })
        .expect("serialize bound");
        assert!(bound_json.contains("\"session_id\":\"sess-a\""));
        let back: ClaimRecord = serde_json::from_str(&bound_json).expect("bound round-trip");
        assert_eq!(back.session_id.as_deref(), Some("sess-a"));
    }

    // ---- HDB-411: per-operation delegation verification ----

    fn operation_auth<'a>(
        principal: &'a VerifiedPrincipal,
        grant: Option<&'a DelegationGrant>,
        revoked: &'a HashSet<String>,
    ) -> OperationAuthorization<'a> {
        OperationAuthorization {
            provider: PROVIDER_HOSTED_SQL,
            principal,
            grant,
            delegator_may: true,
            direct_may: false,
            revoked_grant_ids: revoked,
            action: "write",
            resource_scope: "TASK-1",
            now_unix: 500,
            session_id: Some("sess-a"),
            review_author: None,
        }
    }

    fn write_grant() -> DelegationGrant {
        let mut grant = grant();
        grant.actions = vec!["claim".to_string(), "write".to_string()];
        grant
    }

    #[test]
    fn revoked_grant_denies_operation_and_renewal_without_effect() {
        // AC1/AC3: revoking mid-session refuses further operations.
        // The grant verified at acquisition; once its id enters the
        // revocation snapshot, authorization and renewal refuse
        // and the claim record is left exactly as written.
        let executor = hosted("hrn:example:agent", PRINCIPAL_SERVICE_ACCOUNT);
        let grant = write_grant();
        let empty = HashSet::new();
        authorize_operation(&operation_auth(&executor, Some(&grant), &empty))
            .expect("valid before revocation");

        let mut req = request(executor.clone(), PROVIDER_HOSTED_SQL, 100);
        req.delegation = Some(write_grant());
        req.delegator_may = true;
        req.lease_ttl_secs = 900;
        let record = decide_claim(None, &req).expect("delegated claim");
        let sess = session(
            "sess-a",
            "TASK-1",
            executor.clone(),
            PROVIDER_HOSTED_SQL,
            100,
            5_000,
        );
        let bound = bind_claim_to_session(&record, &sess, 110).expect("bind");
        let token = bound.token().expect("token");
        let renewed = decide_renew_with_session(Some(&bound), &token, Some(&sess), 900, 200)
            .expect("renewal while grant current");
        assert_eq!(renewed.lease_expires_at_unix, 1_100);

        let revoked: HashSet<String> = ["grant-1".to_string()].into_iter().collect();
        let error = authorize_operation(&operation_auth(&executor, Some(&grant), &revoked))
            .expect_err("revoked grant must deny the operation");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );
        // No renewal record is produced from the denied operation:
        // the stored lease still ends where the last grant left it.
        assert_eq!(bound.lease_expires_at_unix, 1_000);
        assert_eq!(bound.generation, 1);
    }

    #[test]
    fn expired_token_and_wrong_resource_deny_without_effect() {
        // AC1/AC3: expired grant, foreign resource (audience) and
        // foreign account all fail closed before any effect.
        let executor = hosted("hrn:example:agent", PRINCIPAL_SERVICE_ACCOUNT);
        let empty = HashSet::new();

        let mut expired = write_grant();
        expired.expires_at_unix = 500;
        let error = authorize_operation(&operation_auth(&executor, Some(&expired), &empty))
            .expect_err("expired at operation time");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );

        let grant = write_grant();
        let mut auth = operation_auth(&executor, Some(&grant), &empty);
        auth.resource_scope = "TASK-9";
        let error = authorize_operation(&auth).expect_err("resource outside the grant");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );

        let foreign = VerifiedPrincipal {
            subject: "hrn:example:agent".to_string(),
            kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
            account: Some("other".to_string()),
        };
        let error = authorize_operation(&operation_auth(&foreign, Some(&write_grant()), &empty))
            .expect_err("account outside the grant");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn audit_record_registers_delegator_and_executor_without_secrets() {
        // AC2: delegator and executor are registered; no secret
        // material can appear because the record has no such field.
        let executor = hosted("hrn:example:agent", PRINCIPAL_SERVICE_ACCOUNT);
        let empty = HashSet::new();
        let record = authorize_operation(&operation_auth(&executor, Some(&write_grant()), &empty))
            .expect("authorized operation");
        assert_eq!(record.grant_id.as_deref(), Some("grant-1"));
        assert_eq!(record.delegator_subject, "hrn:example:alice");
        assert_eq!(record.delegator_kind, PRINCIPAL_USER);
        assert_eq!(record.executor_subject, "hrn:example:agent");
        assert_eq!(record.executor_kind, PRINCIPAL_SERVICE_ACCOUNT);
        assert_eq!(record.account.as_deref(), Some("acme"));
        assert_eq!(record.action, "write");
        assert_eq!(record.resource_scope, "TASK-1");
        assert_eq!(record.session_id.as_deref(), Some("sess-a"));
        let serialized = serde_json::to_string(&record).expect("serialize audit");
        let value: serde_json::Value = serde_json::from_str(&serialized).expect("audit as json");
        let keys: Vec<&str> = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        for forbidden in ["token", "secret", "credential", "password"] {
            assert!(
                !keys
                    .iter()
                    .any(|key| key.to_lowercase().contains(forbidden)),
                "audit must carry no {forbidden} field: {keys:?}"
            );
            assert!(
                !serialized.to_lowercase().contains(forbidden),
                "{serialized}"
            );
        }
    }

    #[test]
    fn self_review_denied_only_when_independence_is_required() {
        // AC2: with an independence policy the author cannot review
        // their own work; without one (review_author None) the same
        // principal operates normally, and an independent reviewer
        // always passes.
        let author = hosted("hrn:example:agent", PRINCIPAL_SERVICE_ACCOUNT);
        let empty = HashSet::new();
        let grant = write_grant();
        let mut auth = operation_auth(&author, Some(&grant), &empty);
        auth.review_author = Some(&author);
        let error = authorize_operation(&auth).expect_err("self-review refused");
        assert!(
            matches!(error, ClaimError::DelegationDenied { reason } if reason.contains("self-review")),
            "{error:?}"
        );

        let reviewer = hosted("hrn:example:alice", PRINCIPAL_USER);
        let grant = write_grant();
        let mut auth = operation_auth(&author, Some(&grant), &empty);
        auth.review_author = Some(&reviewer);
        authorize_operation(&auth).expect("independent operation passes");

        let grant = write_grant();
        let mut auth = operation_auth(&author, Some(&grant), &empty);
        auth.review_author = None;
        authorize_operation(&auth).expect("no independence policy, no refusal");
    }

    #[test]
    fn delegated_agent_is_confined_to_the_granted_resource() {
        // AC3 (resource plane): the delegated agent operates on its
        // granted scope and is refused on any other; the direct
        // path requires current direct authority and a lapsed
        // delegator authority refuses even a valid grant.
        let executor = hosted("hrn:example:agent", PRINCIPAL_SERVICE_ACCOUNT);
        let empty = HashSet::new();
        let grant = write_grant();
        authorize_operation(&operation_auth(&executor, Some(&grant), &empty))
            .expect("granted resource");
        let mut auth = operation_auth(&executor, Some(&grant), &empty);
        auth.resource_scope = "TASK-2";
        assert!(
            authorize_operation(&auth).is_err(),
            "other resource refused"
        );

        let mut auth = operation_auth(&executor, Some(&grant), &empty);
        auth.delegator_may = false;
        assert!(
            authorize_operation(&auth).is_err(),
            "lapsed delegator refused"
        );

        let mut direct = operation_auth(&executor, None, &empty);
        direct.direct_may = false;
        assert!(
            authorize_operation(&direct).is_err(),
            "no direct authority refused"
        );
        direct.direct_may = true;
        let record = authorize_operation(&direct).expect("direct authority");
        assert_eq!(record.grant_id, None);
        assert_eq!(record.delegator_subject, record.executor_subject);
    }

    #[test]
    fn renew_with_session_fails_closed_without_touching_the_record() {
        // AC1/AC4 (claim plane): an expired, mismatched or absent
        // session refuses renewal and produces no record, so the
        // stored claim keeps its lease and local work is preserved
        // for a fresh authorization. Legacy unbound renewal is
        // unchanged (regression plane, asserted last).
        let executor = agent("hrn:example:agent-1");
        let sess = session(
            "sess-a",
            "TASK-1",
            executor.clone(),
            PROVIDER_HOSTED_SQL,
            100,
            200,
        );
        let mut req = request(executor, PROVIDER_HOSTED_SQL, 100);
        req.lease_ttl_secs = 900;
        let record = decide_claim(None, &req).expect("claim");
        let bound = bind_claim_to_session(&record, &sess, 110).expect("bind");
        let token = bound.token().expect("token");

        let error = decide_renew_with_session(Some(&bound), &token, Some(&sess), 900, 300)
            .expect_err("expired session cannot renew");
        assert!(matches!(error, ClaimError::Expired { .. }), "{error:?}");
        let error = decide_renew_with_session(Some(&bound), &token, None, 900, 150)
            .expect_err("bound record refuses session-less renewal");
        assert!(
            matches!(error, ClaimError::InvalidInput("session binding")),
            "{error:?}"
        );
        let bare_token = ClaimToken::new(
            "TASK-1",
            PROVIDER_HOSTED_SQL,
            &agent("hrn:example:agent-1"),
            1,
        );
        let error = decide_renew_with_session(Some(&bound), &bare_token, Some(&sess), 900, 150)
            .expect_err("session-less token cannot renew a bound record");
        assert!(
            matches!(error, ClaimError::InvalidInput("session binding")),
            "{error:?}"
        );
        assert_eq!(bound.lease_expires_at_unix, 1_000);
        assert_eq!(bound.status, "active");

        // Legacy plane: unbound record + unbound token renew exactly
        // as before, and decide_renew refuses presented sessions
        // there just as check_confirmation_with_session does.
        let renewed = decide_renew_with_session(
            Some(&record),
            &record.token().expect("legacy token"),
            None,
            60,
            150,
        )
        .expect("legacy renewal unchanged");
        assert_eq!(renewed.lease_expires_at_unix, 210);
        assert_eq!(renewed.generation, 1);
    }

    #[test]
    fn executor_replacement_requires_responsible_or_verified_delegation() {
        // AC1 gate (goldfish HDB-405): substituting the executor
        // without being the responsible — and without a verified
        // delegation from the responsible, current at operation
        // time — is refused; both authorized shapes succeed and
        // the responsible never changes.
        let assignment = maria_assignment();
        let record = decide_claim(
            None,
            &request(agent("hrn:example:agent-1"), PROVIDER_HOSTED_SQL, 100),
        )
        .expect("claim");
        let session_b = session(
            "sess-b",
            "TASK-1",
            agent("hrn:example:agent-2"),
            PROVIDER_HOSTED_SQL,
            120,
            2_000,
        );
        let empty = HashSet::new();
        let mallory = agent("hrn:example:mallory");
        let error = replace_executor_session_authorized(
            &assignment,
            &record,
            &session_b,
            130,
            &mallory,
            None,
            false,
            &empty,
        )
        .expect_err("stranger cannot substitute the executor");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );

        let replaced = replace_executor_session_authorized(
            &assignment,
            &record,
            &session_b,
            130,
            &maria(),
            None,
            false,
            &empty,
        )
        .expect("responsible replaces directly");
        assert_eq!(
            replaced.holder_subject.as_deref(),
            Some("hrn:example:agent-2")
        );
        assert!(assignment.is_responsible(&maria()));

        // Delegated replacement: caller is the new executor's
        // operator agent-2, delegating from María (responsible).
        let grant = DelegationGrant {
            grant_id: "grant-replace".to_string(),
            executor_subject: "hrn:example:agent-2".to_string(),
            executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
            executor_account: Some("acme".to_string()),
            delegator_subject: "hrn:example:maria".to_string(),
            delegator_kind: PRINCIPAL_USER.to_string(),
            delegator_account: Some("acme".to_string()),
            account: "acme".to_string(),
            actions: vec!["replace_executor".to_string()],
            resources: vec!["TASK-1".to_string()],
            expires_at_unix: 5_000,
        };
        let caller = agent("hrn:example:agent-2");
        let replaced = replace_executor_session_authorized(
            &assignment,
            &record,
            &session_b,
            130,
            &caller,
            Some(&grant),
            true,
            &empty,
        )
        .expect("verified delegation replaces");
        assert_eq!(replaced.generation, record.generation + 1);

        let revoked: HashSet<String> = ["grant-replace".to_string()].into_iter().collect();
        let error = replace_executor_session_authorized(
            &assignment,
            &record,
            &session_b,
            130,
            &caller,
            Some(&grant),
            true,
            &revoked,
        )
        .expect_err("revoked delegation cannot replace");
        assert!(
            matches!(error, ClaimError::DelegationDenied { .. }),
            "{error:?}"
        );
    }

    fn held(scope: &str, principal: &VerifiedPrincipal, expiry: i64) -> ClaimRecord {
        ClaimRecord {
            scope: scope.to_string(),
            provider: PROVIDER_HOSTED_SQL.to_string(),
            status: "active".to_string(),
            holder_subject: Some(principal.subject.clone()),
            holder_kind: Some(principal.kind.clone()),
            holder_account: principal.account.clone(),
            generation: 1,
            lease_expires_at_unix: expiry,
            observed_revision: None,
            quarantined: false,
            unresolved_operations: 0,
            session_id: None,
        }
    }

    #[test]
    fn quota_counts_only_live_slots_of_the_bucket() {
        let alice = hosted("hrn:alice", PRINCIPAL_USER);
        let agent = hosted("hrn:ingest", PRINCIPAL_SERVICE_ACCOUNT);
        let policy = ClaimQuotaPolicy::new(Some(2), Some(1));
        let records = vec![
            held("TASK-1", &alice, 5_000),
            held("TASK-2", &alice, 5_000),
            held("TASK-3", &alice, 500), // expired at now=1_000
            held("TASK-4", &agent, 5_000),
        ];
        // Alice is at her user limit for a third scope.
        let error = check_quota(&records, &alice, &policy, 1_000, "TASK-9")
            .expect_err("third live user claim exceeds the quota");
        assert_eq!(
            error,
            ClaimError::QuotaExceeded {
                bucket: QuotaBucket::User,
                limit: 2,
                current: 2,
            }
        );
        // Renewing a held scope needs no new slot, even at the limit.
        let admission = check_quota(&records, &alice, &policy, 1_000, "TASK-1")
            .expect("renewal of a held scope is not a new slot");
        assert!(!admission.new_slot);
        assert_eq!(admission.current_active, 1);
        // The agent bucket is independent of the user bucket.
        let error = check_quota(&records, &agent, &policy, 1_000, "TASK-9")
            .expect_err("second live agent claim exceeds the quota");
        assert_eq!(
            error,
            ClaimError::QuotaExceeded {
                bucket: QuotaBucket::Agent,
                limit: 1,
                current: 1,
            }
        );
        // A released tombstone freed its slot exactly once.
        let mut released = held("TASK-2", &alice, 5_000);
        released.status = "released".to_string();
        let records = vec![records[0].clone(), released];
        check_quota(&records, &alice, &policy, 1_000, "TASK-9")
            .expect("released slot admits one new claim");
        // Unlimited policy and bucket-less local principal never refuse.
        check_quota(
            &records,
            &alice,
            &ClaimQuotaPolicy::unlimited(),
            1_000,
            "TASK-9",
        )
        .expect("unlimited policy admits");
        let local_owner = local("owner");
        let local_records = vec![held("TASK-1", &local_owner, 5_000)];
        let admission = check_quota(&local_records, &local_owner, &policy, 1_000, "TASK-2")
            .expect("local principal has no quota bucket");
        assert_eq!(admission.bucket, None);
        // Zero limits fail closed as invalid input.
        let error = check_quota(
            &records,
            &alice,
            &ClaimQuotaPolicy::new(Some(0), None),
            1_000,
            "TASK-9",
        )
        .expect_err("zero quota is invalid");
        assert!(
            matches!(error, ClaimError::InvalidInput("quota limit")),
            "{error:?}"
        );
    }

    fn candidate(
        scope: &str,
        enqueued_at_unix: i64,
        blocked: bool,
        unblocked_at_unix: Option<i64>,
        base_priority: i64,
    ) -> WaitingCandidate {
        WaitingCandidate {
            scope: scope.to_string(),
            enqueued_at_unix,
            blocked,
            unblocked_at_unix,
            base_priority,
        }
    }

    #[test]
    fn aging_lets_a_long_waiter_overtake_sustained_fresh_arrivals() {
        // Sustained load: a stream of fresh base-5 candidates at
        // t=600 never starves the base-0 waiter enqueued at t=0,
        // because each 60s of measured wait credits one point.
        let waiter = candidate("TASK-OLD", 0, false, None, 0);
        assert_eq!(waiter.measured_wait_secs_at(600), Some(600));
        assert_eq!(
            waiter.effective_priority_at(600, 60).expect("priority"),
            Some(10)
        );
        let fresh: Vec<WaitingCandidate> = (0..50)
            .map(|index| candidate(&format!("TASK-F{index}"), 600, false, None, 5))
            .collect();
        let mut all = vec![waiter];
        all.extend(fresh);
        let ordered = order_waiting_candidates(&all, 600, 60).expect("order");
        assert_eq!(ordered[0].scope, "TASK-OLD");
        // Equal effective priority falls back to effective start,
        // then scope, so the order is deterministic.
        let tied = vec![
            candidate("TASK-B", 100, false, None, 1),
            candidate("TASK-A", 100, false, None, 1),
        ];
        let ordered = order_waiting_candidates(&tied, 100, 60).expect("order");
        assert_eq!(ordered[0].scope, "TASK-A");
        assert_eq!(ordered[1].scope, "TASK-B");
        assert!(matches!(
            order_waiting_candidates(&tied, 100, 0),
            Err(ClaimError::InvalidInput("aging step"))
        ));
    }

    #[test]
    fn blocked_candidates_accrue_no_waiting_precedence() {
        // Exception: while blocked a candidate is excluded and
        // reports no wait; after unblocking, its measured wait
        // restarts at the unblock instant, not at enqueue time.
        let blocked = candidate("TASK-BLOCKED", 0, true, None, 99);
        assert_eq!(blocked.measured_wait_secs_at(10_000), None);
        assert_eq!(
            blocked.effective_priority_at(10_000, 60).expect("priority"),
            None
        );
        let ordered = order_waiting_candidates(
            &[blocked, candidate("TASK-READY", 9_000, false, None, 0)],
            10_000,
            60,
        )
        .expect("order");
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0].scope, "TASK-READY");
        let unblocked = candidate("TASK-BLOCKED", 0, false, Some(9_940), 0);
        assert_eq!(unblocked.measured_wait_secs_at(10_000), Some(60));
        assert_eq!(
            unblocked
                .effective_priority_at(10_000, 60)
                .expect("priority"),
            Some(1)
        );
    }
}
