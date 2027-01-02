//! Hosted SQL claim provider over the HDB-22 operation journal
//! (HDB-29 / AG-01).
//!
//! The journal lease is the durable fencing authority: one lease per
//! claim scope (source + hashed claim ref) with a monotonic
//! generation, and succession refused while operations are prepared
//! or indeterminate. This service adapts that lease to the shared
//! claim contract (`hodei_boards_core::claims`): holder, generation,
//! lease expiry, quarantine and provider are decided by the same pure
//! functions as the compatible file provider, then persisted here.
//!
//! Declared seams, fail-closed:
//! - The journal lease (holder + generation + durable expiry) is
//!   the cross-process authority: acquisition is a CAS on the
//!   snapshot the claimant observed when it decided, inside one
//!   store transaction, so a second process that read the same
//!   empty or expired scope loses fail-closed instead of minting
//!   a second live generation. Released tombstones are durable:
//!   release stamps the journal lease (writer and generation
//!   retained) in the same conditional store step, so every
//!   process reconciles the tombstone from the journal and
//!   reclaiming after a release — by the same holder included —
//!   is a succession to the next generation, blocked while
//!   operations remain unresolved. A legacy journal
//!   lease with unknown expiry (0, written before the durable
//!   column) never admits a different holder unless this
//!   instance's registry record coincides with the journal lease
//!   in generation and holder; a stale registry key alone never
//!   bypasses that guard. The registry is reconciled against the
//!   journal lease on every read: a record superseded in the
//!   journal never authorizes through a stale registry, and a
//!   coinciding record takes its expiry from the journal, and a
//!   durable release stamps the coinciding record released.
//!   Fencing across actors and successors is unaffected, and
//!   every older generation stays fenced at the journal
//!   confirmation point.
//! - Quarantine is never stored from the registry alone: it is
//!   recomputed from the journal `unresolved` list on every read, so
//!   only journal reconciliation (`reconcile`) clears it.
//! - Delegation is verified here and only here: the executor must be
//!   the verified presenting principal, the delegator must be a
//!   different verified principal of the same account who independently
//!   may write the task (decided by the shared authorizer), and the
//!   grant must list the `claim` action over this exact scope within
//!   its validity. Assignee, session and claim references never
//!   substitute for either principal.
//! - A claim never grants read/write permission: claiming requires
//!   write authority (direct or verified-delegated) up front, and
//!   mutation confirmation revalidates both layers.
//! - Per-operation verification (HDB-411): acquisition-time
//!   verification ages with the session, so renewals and mutation
//!   confirmations re-intersect current permissions (principal,
//!   executor, resource, action) through the core
//!   `authorize_operation`, including expiry and this service's
//!   revocation snapshot ([`HostedClaimService::revoke_delegation`]).
//!   Revoking a grant mid-session refuses renewal and confirmation
//!   from that moment on without rewriting the claim: local
//!   drafts and provisional intentions stay preserved and resuming
//!   requires a fresh authorization. Session-aware entry points
//!   (`claim_with_session`, `renew_authorized`,
//!   `assert_confirmation_authorized`) take the caller's verified
//!   work session (built from the authenticated context, never
//!   from client literals) and enforce the exact claim/session
//!   binding through the core session-aware checks; the legacy
//!   entry points stay for unbound records and tokens.
//! - Quotas (HDB-410): a configured [`ClaimQuotaPolicy`] bounds how
//!   many live claims one verified user or agent may hold. The
//!   check runs in acquisition before anything is persisted, over
//!   the joint journal-reconciled view of every instance sharing
//!   this store in the process (the same process serial that
//!   already serializes claimants here), and a release returns
//!   its slot exactly once. The store exposes no lease-enumeration
//!   API yet, so the joint limit across *processes* is NOT_RUN:
//!   each process enforces its policy over the leases it can
//!   reconcile, while per-scope exclusivity stays CAS-enforced
//!   across processes as before. The default policy is unlimited.
//! - Recoverable journey (HDB-78 / DIST-CLA2): reserving from two
//!   machines composes the journal primitives of DIST-SYN2 instead
//!   of minting a second operation identity. The caller's operation
//!   key is consulted before anything is emitted; an existing
//!   operation (prepared, indeterminate, confirmed or failed) is
//!   adopted with its conserved draft and never re-emitted, a
//!   semantic change under the same key is rejected, and a lost
//!   prepare response is recovered by consulting the key again.
//!   While an operation is unresolved, silence and lease expiry
//!   never reassign the scope: succession stays quarantined until
//!   reconciliation or a valid confirmation plus release.
//! - Offline session (HDB-78): when the selected provider does not
//!   respond, the session keeps a provisional intent in its own
//!   registry only. It writes no journal lease, grants no global
//!   exclusivity and yields no token; its draft survives its own
//!   expiry, and confirming it rechecks the observed generation
//!   against the authority before any global claim is attempted.
//! - Client journey (HDB-366): the generation is the fencing
//!   token for every dependent mutation. Renewal repeats under
//!   the same generation and refuses typed once the lease
//!   expires; expiry alone never releases the lease row or
//!   frees a scope with unresolved operations. Release stamps
//!   a durable tombstone exactly once — a duplicate release
//!   refuses without clearing quarantine or touching a
//!   successor. Recovery consults the operation key and adopts
//!   the conserved draft, so repeating recovery or confirmation
//!   replays the same receipt instead of re-emitting, and a
//!   substituted older generation fails closed at renew and
//!   confirm while the proposal stays preserved. A successor
//!   operation chains onto the last confirmed head of the
//!   claim scope, so its confirmation CAS holds across a relay
//!   instead of requiring an empty ref.
//!
//! # Layering (HDB-171)
//!
//! - `lease` — journal-lease snapshot reading and registry
//!   reconciliation (`current_record` and its lease snapshot).
//! - `acquire` — the conditional CAS acquisition transition
//!   (`claim`) over the observed lease snapshot.
//! - `renew` / `release` — holder lease extension and the
//!   durable release stamp plus registry tombstone of a valid
//!   release.
//! - `recover` — recoverable-journey helpers: provisional
//!   intentions, identity-checked adoption of an existing
//!   operation, and journal confirmation.
//!
//! Coordination stays on this facade: `claim_operation`,
//! `claim_next_operation`, `recover_claim_operation` and
//! `confirm_provisional` compose those transitions here, in the
//! original order and with the original guards, so no rule is
//! duplicated and the private modules form no cycle.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::claims::{
    explain_eligibility, AuthorizationVerdict, ClaimLookup, EligibilityInput, EligibilityReport,
    FileClaimStore, CLAIM_SCOPE_SHARED_SERVICE, CLAIM_SCOPE_UNKNOWN,
};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    authorize_operation, check_confirmation_with_session, verify_delegation, ClaimError,
    ClaimQuotaPolicy, ClaimRecord, ClaimToken, DelegationAuditRecord, DelegationGrant,
    OperationAuthorization, VerifiedPrincipal as ClaimPrincipal, WorkSession,
    PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{
    OpStoreError, OperationRecord, OperationStore, PrepareOperation, SourceProfile,
};
use hodei_hrn::Hrn;
use tokio::sync::Mutex;

use crate::hosted::{HostedAuthorizer, HostedError, TrustedScope};

mod acquire;
mod lease;
mod recover;
mod release;
mod renew;

/// Failure of a hosted claim operation. Messages carry no policy
/// content and no withheld-record identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedClaimError {
    /// Shared claim-contract failure.
    Claim(ClaimError),
    /// The task/source is absent, foreign or not visible.
    NotFound,
    /// The verified principal lacks write authority for the task
    /// (directly and by verified delegation).
    NotAuthorized,
    /// Hosted storage failed. Fail-closed: never treated as free.
    Storage,
    /// A hosted authorization failure that is not a visible denial.
    Hosted(HostedError),
}

impl fmt::Display for HostedClaimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Claim(error) => write!(f, "{error}"),
            Self::NotFound => f.write_str("resource not found"),
            Self::NotAuthorized => f.write_str("not authorized to claim this task"),
            Self::Storage => f.write_str("hosted claim storage unavailable"),
            Self::Hosted(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for HostedClaimError {}

impl From<ClaimError> for HostedClaimError {
    fn from(error: ClaimError) -> Self {
        Self::Claim(error)
    }
}

impl From<OpStoreError> for HostedClaimError {
    fn from(error: OpStoreError) -> Self {
        match error {
            OpStoreError::UnresolvedEffects { count } => Self::Claim(ClaimError::Quarantined {
                unresolved_operations: count.max(1) as u64,
            }),
            OpStoreError::StaleGeneration { current, presented } => {
                Self::Claim(ClaimError::StaleGeneration {
                    current: current.max(0) as u64,
                    presented: presented.max(0) as u64,
                })
            }
            OpStoreError::LeaseContended {
                holder_subject,
                generation,
                lease_expires_at_unix,
            } => Self::Claim(ClaimError::Contended {
                holder_subject,
                generation: generation.max(0) as u64,
                lease_expires_at_unix,
            }),
            _ => Self::Storage,
        }
    }
}

impl From<HostedError> for HostedClaimError {
    fn from(error: HostedError) -> Self {
        match error {
            HostedError::NotFound => Self::NotFound,
            other => Self::Hosted(other),
        }
    }
}

/// Builds the shared principal view of a verified context. The kind
/// comes from the verified subject HRN resource type (`User` for a
/// person, `ServiceAccount` for an agent); anything else fails closed.
pub fn claim_principal(context: &VerifiedContext) -> Result<ClaimPrincipal, HostedClaimError> {
    let subject = context.principal().subject().as_str();
    let parsed: Hrn = subject
        .parse()
        .map_err(|_| HostedClaimError::Claim(ClaimError::InvalidInput("principal subject")))?;
    let kind = match parsed.resource_type() {
        "User" => PRINCIPAL_USER,
        "ServiceAccount" => PRINCIPAL_SERVICE_ACCOUNT,
        _ => {
            return Err(HostedClaimError::Claim(ClaimError::InvalidInput(
                "principal kind",
            )))
        }
    };
    ClaimPrincipal::new(
        subject,
        kind,
        Some(context.account().as_str().to_string()),
        PROVIDER_HOSTED_SQL,
    )
    .map_err(HostedClaimError::Claim)
}

fn kind_of_subject(subject: &str) -> Option<String> {
    let parsed: Hrn = subject.parse().ok()?;
    match parsed.resource_type() {
        "User" => Some(PRINCIPAL_USER.to_string()),
        "ServiceAccount" => Some(PRINCIPAL_SERVICE_ACCOUNT.to_string()),
        _ => None,
    }
}

/// Maximum bytes accepted for a recoverable claim operation key.
/// Mirrors the journal idempotency-key bound.
pub const MAX_CLAIM_OPERATION_KEY_LEN: usize = 512;

/// A local, provisional reservation intention of one offline
/// session (HDB-78 / DIST-CLA2).
///
/// This is deliberately not a [`ClaimRecord`] and produces no
/// [`ClaimToken`]: it is written only to this service instance's
/// registry, never to the journal lease, the compatible file
/// store or any other machine, so it grants no global exclusivity
/// and blocks no successor. It conserves the caller's draft
/// verbatim and the generation the session observed before going
/// offline; confirming it rechecks that generation against the
/// selected authority before a global claim is attempted. Expiry
/// of the intention never deletes the draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionalClaimIntent {
    /// Canonical source HRN the intention targets.
    pub source_key: String,
    /// Task reserved provisionally (source + task is the scope).
    pub task_id: String,
    /// Verified principal that owns the intention.
    pub principal: ClaimPrincipal,
    /// Recoverable operation identity reused when the intention is
    /// later emitted to the journal (never a second identity).
    pub operation_key: String,
    /// Caller's draft, conserved verbatim until confirmation or
    /// explicit discard.
    pub draft: Vec<u8>,
    /// Generation observed when the session went offline (`0` when
    /// no lease had been observed).
    pub observed_generation: u64,
    /// Provisional expiry as Unix seconds. Passing it preserves
    /// the draft; it confers and removes no exclusivity.
    pub provisional_expires_at_unix: i64,
}

impl ProvisionalClaimIntent {
    /// Whether the provisional horizon has passed at `now_unix`.
    /// Expiry never deletes the intent or its draft.
    #[must_use]
    pub fn is_expired_at(&self, now_unix: i64) -> bool {
        now_unix >= self.provisional_expires_at_unix
    }

    /// Whether this intention excludes any other machine. Always
    /// `false`: only a confirmed journal lease excludes globally.
    #[must_use]
    pub const fn grants_global_exclusivity(&self) -> bool {
        false
    }
}

/// Outcome of [`HostedClaimService::claim_operation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOperationOutcome {
    /// The global claim was acquired and the operation journaled
    /// under the caller's key in one journey; the operation waits
    /// in `Prepared` for its own confirmation.
    Claimed {
        /// The confirmed global claim record.
        record: ClaimRecord,
        /// The journaled operation under generation `record`.
        operation: OperationRecord,
    },
    /// An operation already existed under the caller's key and was
    /// adopted instead of re-emitted (lost-response recovery). Its
    /// conserved draft rides back verbatim; `record` is the current
    /// claim when the caller still holds the operation generation.
    AdoptedExisting {
        /// The existing journal operation, unchanged.
        operation: OperationRecord,
        /// Current claim record, when the caller still holds it.
        record: Option<ClaimRecord>,
        /// Conserved operation payload, recovered by key.
        draft: Vec<u8>,
    },
    /// The selected provider did not respond. Only a local
    /// provisional intention was kept: no journal lease was
    /// written and no other machine is blocked.
    Provisional(ProvisionalClaimIntent),
}

/// Outcome of [`HostedClaimService::claim_next_operation`] and
/// [`HostedClaimService::recover_claim_operation`] (HDB-85).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextClaimOperationOutcome {
    /// Exactly one task was reserved through the existing
    /// recoverable claim journey. `operation_key` is the journal
    /// identity that reserved it and `draft` its conserved
    /// payload; recovering repeats the same key and draft.
    Claimed {
        /// Reserved task identifier.
        task_id: String,
        /// Journal operation identity used for this reservation.
        operation_key: String,
        /// Confirmed claim record at the operation generation.
        record: ClaimRecord,
        /// Journal operation under that record generation.
        operation: OperationRecord,
        /// Conserved operation payload, recovered verbatim.
        draft: Vec<u8>,
        /// Candidates skipped before this one: fresh
        /// ineligibility at confirmation (authoritative path)
        /// or contention during the claim loop.
        skipped: Vec<crate::task_claims::NextSkippedCandidate>,
        /// Whether an existing operation was adopted by key.
        recovered_existing: bool,
    },
    /// The selected provider did not respond for this task. Only
    /// a local provisional intention exists: no journal lease was
    /// written and no global exclusivity was granted. The loop
    /// stops here instead of provisionally reserving another task.
    Provisional {
        /// Task the provisional intention targets.
        task_id: String,
        /// Operation identity reserved for later emission.
        operation_key: String,
        /// Local provisional intention, draft included.
        intent: ProvisionalClaimIntent,
        /// Candidates skipped by contention before this one.
        skipped: Vec<crate::task_claims::NextSkippedCandidate>,
    },
    /// No candidate could be reserved; every skip carries its
    /// typed reason and no new reservation was minted.
    NoWork {
        /// Candidates skipped during the loop, in order.
        skipped: Vec<crate::task_claims::NextSkippedCandidate>,
    },
}

/// Outcome of [`HostedClaimService::confirm_provisional`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisionalOutcome {
    /// The generation check passed and a global claim now holds.
    Confirmed(ClaimRecord),
    /// A live or quarantined successor blocks confirmation. The
    /// holder facts are shown only because the caller holds write
    /// authority over this source; the draft stays preserved in
    /// the returned intent (and in the session registry).
    Preserved {
        /// The unconsumed provisional intention, draft included.
        intent: ProvisionalClaimIntent,
        /// Current holder subject, when an authorized caller may
        /// see it.
        holder_subject: Option<String>,
        /// Current generation of the blocking record.
        generation: u64,
        /// Blocking lease expiry as Unix seconds (`0` when the
        /// block is quarantine without a holder view).
        lease_expires_at_unix: i64,
    },
}

/// One reservation presented to a batch renewal: the task and
/// the token the caller believes still holds it. Batch renewal
/// never invents a holder: every item is re-authorized and
/// re-decided against the current journal record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRenewalRequest {
    /// Task the reservation covers.
    pub task_id: String,
    /// Token presented for that task.
    pub token: ClaimToken,
}

impl BatchRenewalRequest {
    /// Builds one batch item from a task id and its token.
    #[must_use]
    pub fn new(task_id: impl Into<String>, token: ClaimToken) -> Self {
        Self {
            task_id: task_id.into(),
            token,
        }
    }
}

/// Per-reservation result of a batch renewal. Exactly one of
/// `renewed` and `error` is present: a refused item writes
/// nothing and emits no activity, so `error` items never carry
/// a renewed record. `current` is the record read back after a
/// refusal (when one exists) so callers can show lease expiry
/// and its distance from the server instant regardless of the
/// record state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRenewalOutcome {
    /// Task this outcome speaks about, in request order.
    pub task_id: String,
    /// Renewed record, when the renewal succeeded.
    pub renewed: Option<ClaimRecord>,
    /// Typed refusal, when the renewal was refused.
    pub error: Option<HostedClaimError>,
    /// Current record snapshot after a refusal, when readable.
    pub current: Option<ClaimRecord>,
}

impl BatchRenewalOutcome {
    /// Whether this reservation was renewed.
    #[must_use]
    pub const fn is_renewed(&self) -> bool {
        self.renewed.is_some()
    }

    /// Lease expiry (Unix seconds) of the renewed record, or of
    /// the current snapshot after a refusal. Expiry is shown
    /// regardless of record state; `None` only when no record
    /// could be read.
    #[must_use]
    pub fn lease_expires_at_unix(&self) -> Option<i64> {
        self.renewed
            .as_ref()
            .or(self.current.as_ref())
            .map(|record| record.lease_expires_at_unix)
    }

    /// Signed seconds from `server_now_unix` to the lease
    /// expiry: positive while the lease is live under server
    /// time, negative once server time has passed it. The
    /// server instant is the only clock consulted, so a skewed
    /// local clock never moves this value.
    #[must_use]
    pub fn expiry_offset_from(&self, server_now_unix: i64) -> Option<i64> {
        self.lease_expires_at_unix()
            .map(|expires| expires - server_now_unix)
    }
}

/// Report of [`HostedClaimService::renew_batch`]: one outcome per
/// requested reservation, in request order, all decided at the
/// single `server_now_unix` instant the caller supplied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRenewalReport {
    /// Server instant every item was decided against.
    pub server_now_unix: i64,
    /// Per-reservation outcomes, in request order.
    pub outcomes: Vec<BatchRenewalOutcome>,
}

impl BatchRenewalReport {
    /// How many reservations were renewed.
    #[must_use]
    pub fn renewed_count(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|outcome| outcome.is_renewed())
            .count()
    }

    /// How many reservations were refused.
    #[must_use]
    pub fn refused_count(&self) -> usize {
        self.outcomes.len() - self.renewed_count()
    }
}

/// Hosted claim service over an operation store and the shared
/// authorizer. One instance serializes claimants in-process;
/// across processes acquisition is conditional on the observed
/// journal lease snapshot, and the journal generation fences
/// stale holders at mutation confirmation.
pub struct HostedClaimService {
    store: Arc<dyn OperationStore>,
    authorizer: Arc<HostedAuthorizer>,
    file_store: Option<FileClaimStore>,
    registry: Mutex<BTreeMap<String, ClaimRecord>>,
    provisional: Mutex<BTreeMap<String, ProvisionalClaimIntent>>,
    claim_lock: Mutex<()>,
    /// Revoked delegation grant ids (HDB-411). Ids only — grants
    /// themselves are presented per operation and never stored
    /// here with credential material. The snapshot is re-read at
    /// every acquisition, renewal and authorized confirmation, so
    /// a revocation refuses operations from that moment on.
    revoked_grants: Mutex<HashSet<String>>,
    /// Per-user / per-agent live-claim quotas (HDB-410). Unlimited
    /// unless configured with [`Self::with_quota_policy`].
    quota_policy: ClaimQuotaPolicy,
}

impl HostedClaimService {
    /// Builds the service over a journal store and evaluator.
    #[must_use]
    pub fn new(store: Arc<dyn OperationStore>, authorizer: Arc<HostedAuthorizer>) -> Self {
        Self {
            store,
            authorizer,
            file_store: None,
            registry: Mutex::new(BTreeMap::new()),
            provisional: Mutex::new(BTreeMap::new()),
            claim_lock: Mutex::new(()),
            revoked_grants: Mutex::new(HashSet::new()),
            quota_policy: ClaimQuotaPolicy::unlimited(),
        }
    }

    /// Configures the per-user / per-agent live-claim quotas
    /// (HDB-410) enforced at acquisition. An invalid policy (a
    /// zero or absurd limit) refuses every new claim slot with
    /// the typed quota error input instead of being ignored.
    /// Instances sharing one store should carry the same policy
    /// for the joint limit to mean the same thing everywhere.
    #[must_use]
    pub fn with_quota_policy(mut self, policy: ClaimQuotaPolicy) -> Self {
        self.quota_policy = policy;
        self
    }

    /// The configured quota policy (HDB-410).
    #[must_use]
    pub const fn quota_policy(&self) -> ClaimQuotaPolicy {
        self.quota_policy
    }

    /// Attaches the compatible file store of the same backlog so a
    /// live file-profile reservation blocks a hosted one (and the
    /// generation sequence continues across the provider change).
    #[must_use]
    pub fn with_file_store(mut self, file_store: FileClaimStore) -> Self {
        self.file_store = Some(file_store);
        self
    }

    /// Revokes one delegation grant id (HDB-411): from this moment
    /// on, acquisitions, renewals and authorized confirmations
    /// presenting that grant fail closed. Claims already granted
    /// keep their records (nothing is rewritten or deleted);
    /// local drafts and provisional intentions stay preserved, and
    /// resuming work requires a fresh authorization. Only the id
    /// is stored — never grant or credential material.
    pub async fn revoke_delegation(&self, grant_id: &str) {
        self.revoked_grants
            .lock()
            .await
            .insert(grant_id.to_string());
    }

    /// Whether `grant_id` is currently revoked (diagnostics/tests).
    #[must_use]
    pub async fn is_delegation_revoked(&self, grant_id: &str) -> bool {
        self.revoked_grants.lock().await.contains(grant_id)
    }

    pub(super) async fn revoked_grants_snapshot(&self) -> HashSet<String> {
        self.revoked_grants.lock().await.clone()
    }

    /// Matches a presented delegator context against the grant it
    /// claims to act under and recomputes the delegator's current
    /// write authority for the task (HDB-411). Shared by
    /// acquisition, renewal and authorized confirmation so the
    /// delegator plane of the intersection cannot diverge.
    pub(super) fn delegation_delegator_may(
        &self,
        grant: &DelegationGrant,
        delegator_context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
    ) -> Result<bool, HostedClaimError> {
        let delegator = claim_principal(delegator_context)?;
        if delegator.subject != grant.delegator_subject
            || delegator.kind != grant.delegator_kind
            || delegator.account != grant.delegator_account
            || delegator.account.as_deref() != Some(scope.account())
        {
            return Err(HostedClaimError::Claim(ClaimError::DelegationDenied {
                reason: "delegator does not match the grant",
            }));
        }
        Ok(self
            .authorizer
            .can_write_task(delegator_context, scope, task_id))
    }

    fn registry_key(source_key: &str, task_id: &str) -> String {
        format!("{source_key}\n{task_id}")
    }

    fn claim_ref(task_id: &str) -> String {
        format!("claim:{}", sha256_hex(task_id.as_bytes()))
    }

    /// Current record of a scope under the hosted provider, with
    /// quarantine recomputed from the journal. A live compatible-file
    /// record (when a file store is attached) is reported as the
    /// existing record so provider changes reconcile, never duplicate.
    pub async fn current_record(
        &self,
        scope: &TrustedScope,
        task_id: &str,
        now_unix: i64,
    ) -> Result<Option<ClaimRecord>, HostedClaimError> {
        lease::current_record(self, scope, task_id, now_unix).await
    }

    /// Verifies account residency and write authority (direct or
    /// verified-delegated) for one claim attempt. Shared by `claim`
    /// and the recoverable/provisional journey so provider
    /// selection by authority cannot diverge between paths. Returns
    /// the validated grant clone and the delegator-may flag.
    async fn verify_claim_authority(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        now_unix: i64,
        delegation: &Option<(DelegationGrant, VerifiedContext)>,
    ) -> Result<(Option<DelegationGrant>, bool), HostedClaimError> {
        let principal = claim_principal(context)?;
        if principal.account.as_deref() != Some(scope.account()) {
            return Err(HostedClaimError::NotFound);
        }
        match delegation {
            Some((grant, delegator_context)) => {
                let may =
                    self.delegation_delegator_may(grant, delegator_context, scope, task_id)?;
                // A grant revoked after issuance never acquires
                // (HDB-411); the snapshot is re-read on every call.
                if self
                    .revoked_grants_snapshot()
                    .await
                    .contains(&grant.grant_id)
                {
                    return Err(HostedClaimError::Claim(ClaimError::DelegationDenied {
                        reason: "grant revoked",
                    }));
                }
                // verify_delegation also runs inside decide_claim;
                // surface its verdict before any lease is touched.
                verify_delegation(grant, &principal, may, "claim", task_id, now_unix)?;
                Ok((Some(grant.clone()), may))
            }
            None => {
                if !self.authorizer.can_write_task(context, scope, task_id) {
                    return Err(HostedClaimError::NotAuthorized);
                }
                Ok((None, false))
            }
        }
    }

    /// Acquires or renews a hosted claim for the verified principal.
    ///
    /// Direct claims require the principal's own write authority over
    /// the task. Delegated claims (`delegation` carries the grant and
    /// the delegator's verified context) require the grant to verify
    /// against the executor and the delegator to independently hold
    /// write authority; the claim then never exceeds either bound.
    /// Neither path is satisfiable by an assignee, session or claim
    /// reference, and holding the resulting claim grants no permission
    /// by itself.
    #[allow(clippy::too_many_arguments)]
    pub async fn claim(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        lease_ttl_secs: i64,
        now_unix: i64,
        observed_revision: Option<String>,
        delegation: Option<(DelegationGrant, VerifiedContext)>,
    ) -> Result<ClaimRecord, HostedClaimError> {
        acquire::claim(
            self,
            context,
            scope,
            task_id,
            lease_ttl_secs,
            now_unix,
            observed_revision,
            delegation,
            None,
        )
        .await
    }

    /// Acquires or renews a hosted claim bound to the caller's
    /// verified work session (HDB-411). `session` must be built by
    /// the caller from its authenticated context (executor equal
    /// to the presenting principal, this task as scope, live
    /// window) — never from client literals; a session whose
    /// executor, scope or window does not verify refuses before
    /// anything is acquired. The returned record (and tokens
    /// minted from it) carry the binding, so later renewals and
    /// confirmations through the authorized entry points enforce
    /// the exact session. The journal lease carries no session
    /// column: the binding lives in this service's registry
    /// record and is honored while holder and generation coincide
    /// with the journal (see `lease` reconciliation).
    #[allow(clippy::too_many_arguments)]
    pub async fn claim_with_session(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        lease_ttl_secs: i64,
        now_unix: i64,
        observed_revision: Option<String>,
        delegation: Option<(DelegationGrant, VerifiedContext)>,
        session: Option<&WorkSession>,
    ) -> Result<ClaimRecord, HostedClaimError> {
        acquire::claim(
            self,
            context,
            scope,
            task_id,
            lease_ttl_secs,
            now_unix,
            observed_revision,
            delegation,
            session,
        )
        .await
    }

    fn provisional_key(source_key: &str, task_id: &str, operation_key: &str) -> String {
        format!("{source_key}\n{task_id}\n{operation_key}")
    }

    fn check_operation_key(operation_key: &str) -> Result<(), HostedClaimError> {
        if operation_key.is_empty()
            || operation_key.len() > MAX_CLAIM_OPERATION_KEY_LEN
            || operation_key.chars().any(char::is_control)
        {
            return Err(HostedClaimError::Claim(ClaimError::InvalidInput(
                "operation key",
            )));
        }
        Ok(())
    }

    /// Builds and registers a provisional intent in this session
    /// only. Caller must already hold verified write authority
    /// (direct or delegated) for the scope: this helper touches no
    /// store, so nothing global can be granted or leaked here.
    async fn register_provisional(
        &self,
        principal: ClaimPrincipal,
        source_key: &str,
        task_id: &str,
        operation_key: &str,
        draft: Vec<u8>,
        observed_generation: u64,
        provisional_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<ProvisionalClaimIntent, HostedClaimError> {
        Self::check_operation_key(operation_key)?;
        if provisional_ttl_secs <= 0 {
            return Err(HostedClaimError::Claim(ClaimError::InvalidInput(
                "provisional ttl",
            )));
        }
        let intent = ProvisionalClaimIntent {
            source_key: source_key.to_string(),
            task_id: task_id.to_string(),
            principal,
            operation_key: operation_key.to_string(),
            draft,
            observed_generation,
            provisional_expires_at_unix: now_unix.saturating_add(provisional_ttl_secs),
        };
        self.provisional.lock().await.insert(
            Self::provisional_key(source_key, task_id, operation_key),
            intent.clone(),
        );
        Ok(intent)
    }

    /// Conserves a provisional intention for an offline session
    /// (HDB-78). Requires direct write authority; delegated
    /// sessions reach the same shape through
    /// [`Self::claim_operation`], which verifies delegation first.
    /// The intent is local to this service instance: no journal
    /// lease or file claim is written, so no other machine is
    /// blocked and no global exclusivity is granted. Re-registering
    /// the same source+task+operation key replaces the kept copy.
    #[allow(clippy::too_many_arguments)]
    pub async fn provisional_intent(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        operation_key: &str,
        draft: Vec<u8>,
        observed_generation: u64,
        provisional_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<ProvisionalClaimIntent, HostedClaimError> {
        recover::provisional_intent(
            self,
            context,
            scope,
            task_id,
            operation_key,
            draft,
            observed_generation,
            provisional_ttl_secs,
            now_unix,
        )
        .await
    }

    /// Returns the provisional intent this session keeps for one
    /// scope and operation key, even past its provisional expiry:
    /// expiry preserves the draft instead of deleting it.
    pub async fn provisional(
        &self,
        scope: &TrustedScope,
        task_id: &str,
        operation_key: &str,
    ) -> Option<ProvisionalClaimIntent> {
        recover::provisional(self, scope, task_id, operation_key).await
    }

    /// Discards the kept provisional intent (draft included) for
    /// one scope and operation key. Never touches the journal.
    pub async fn discard_provisional(
        &self,
        scope: &TrustedScope,
        task_id: &str,
        operation_key: &str,
    ) {
        recover::discard_provisional(self, scope, task_id, operation_key).await
    }

    /// Confirms a provisional intention against the selected
    /// authority (HDB-78). The observed generation is rechecked
    /// first: a successor generation that is live or quarantined
    /// at `now_unix` preserves the intent (draft included) and
    /// reports its holder, generation and expiry to this
    /// authorized caller instead of reassigning by silence. Only
    /// when no blocking successor stands does the ordinary claim
    /// run and consume the intent. Direct write authority is
    /// required, exactly as for a direct claim.
    pub async fn confirm_provisional(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        intent: &ProvisionalClaimIntent,
        lease_ttl_secs: i64,
        now_unix: i64,
        observed_revision: Option<String>,
    ) -> Result<ProvisionalOutcome, HostedClaimError> {
        let principal = claim_principal(context)?;
        if intent.principal != principal {
            return Err(HostedClaimError::Claim(ClaimError::WrongHolder));
        }
        if intent.source_key != scope.source_hrn().canonical() {
            return Err(HostedClaimError::Claim(ClaimError::InvalidInput(
                "provisional scope",
            )));
        }
        self.verify_claim_authority(context, scope, &intent.task_id, now_unix, &None)
            .await?;
        let observed = self
            .current_record(scope, &intent.task_id, now_unix)
            .await?;
        if let Some(current) = &observed {
            let successor_moved = current.generation > intent.observed_generation
                && !current.holder_matches(&principal);
            if successor_moved && current.blocks_succession_at(now_unix) {
                return Ok(ProvisionalOutcome::Preserved {
                    intent: intent.clone(),
                    holder_subject: current.holder_subject.clone(),
                    generation: current.generation,
                    lease_expires_at_unix: current.lease_expires_at_unix,
                });
            }
        }
        match self
            .claim(
                context,
                scope,
                &intent.task_id,
                lease_ttl_secs,
                now_unix,
                observed_revision,
                None,
            )
            .await
        {
            Ok(record) => {
                self.discard_provisional(scope, &intent.task_id, &intent.operation_key)
                    .await;
                Ok(ProvisionalOutcome::Confirmed(record))
            }
            Err(HostedClaimError::Claim(ClaimError::Contended {
                holder_subject,
                generation,
                lease_expires_at_unix,
            })) => Ok(ProvisionalOutcome::Preserved {
                intent: intent.clone(),
                holder_subject,
                generation,
                lease_expires_at_unix,
            }),
            Err(HostedClaimError::Claim(ClaimError::Quarantined { .. })) => {
                Ok(ProvisionalOutcome::Preserved {
                    intent: intent.clone(),
                    holder_subject: observed
                        .as_ref()
                        .and_then(|record| record.holder_subject.clone()),
                    generation: observed
                        .as_ref()
                        .map_or(intent.observed_generation, |record| record.generation),
                    lease_expires_at_unix: observed
                        .as_ref()
                        .map_or(0, |record| record.lease_expires_at_unix),
                })
            }
            Err(error) => Err(error),
        }
    }

    /// Recoverable claim journey from two machines (HDB-78):
    /// consults the journal by `operation_key` before emitting,
    /// acquires the global claim and journals `draft` as the
    /// operation payload under that same key, and adopts any
    /// existing result after a lost response instead of
    /// re-emitting. Contention surfaces as the ordinary typed
    /// claim error; when the winner's prepared operation makes
    /// the decision quarantine first, an already-authorized
    /// caller instead receives `Contended` enriched with the
    /// current holder, generation and expiry (never shown to
    /// unauthorized or foreign-account callers). When the
    /// selected provider does not respond (`Storage` on the
    /// consult or the claim), only a local
    /// [`ClaimOperationOutcome::Provisional`] intent is kept.
    /// `observed_generation` is the base the session saw before
    /// going offline, recorded on that provisional intent.
    #[allow(clippy::too_many_arguments)]
    pub async fn claim_operation(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        operation_key: &str,
        draft: &[u8],
        observed_generation: u64,
        lease_ttl_secs: i64,
        provisional_ttl_secs: i64,
        now_unix: i64,
        observed_revision: Option<String>,
        delegation: Option<(DelegationGrant, VerifiedContext)>,
    ) -> Result<ClaimOperationOutcome, HostedClaimError> {
        Self::check_operation_key(operation_key)?;
        let principal = claim_principal(context)?;
        self.verify_claim_authority(context, scope, task_id, now_unix, &delegation)
            .await?;
        let source_key = scope.source_hrn().canonical();
        // Consult first (DIST-SYN2): an existing operation under
        // this key is the recovered result, never a re-emission.
        // A backend failure here means the selected provider is
        // not responding: keep only a provisional intention.
        let existing = match self.store.get(operation_key).await {
            Ok(existing) => existing,
            Err(OpStoreError::Backend(_)) => {
                let intent = self
                    .register_provisional(
                        principal,
                        &source_key,
                        task_id,
                        operation_key,
                        draft.to_vec(),
                        observed_generation,
                        provisional_ttl_secs,
                        now_unix,
                    )
                    .await?;
                return Ok(ClaimOperationOutcome::Provisional(intent));
            }
            Err(error) => return Err(error.into()),
        };
        if let Some(existing) = existing {
            recover::check_claim_operation_identity(
                &existing,
                &source_key,
                task_id,
                &principal,
                draft,
            )?;
            return recover::adopt_existing_operation(
                self,
                scope,
                task_id,
                operation_key,
                existing,
                draft,
                now_unix,
            )
            .await;
        }
        let record = match self
            .claim(
                context,
                scope,
                task_id,
                lease_ttl_secs,
                now_unix,
                observed_revision,
                delegation,
            )
            .await
        {
            Ok(record) => record,
            Err(HostedClaimError::Storage) => {
                let intent = self
                    .register_provisional(
                        principal,
                        &source_key,
                        task_id,
                        operation_key,
                        draft.to_vec(),
                        observed_generation,
                        provisional_ttl_secs,
                        now_unix,
                    )
                    .await?;
                return Ok(ClaimOperationOutcome::Provisional(intent));
            }
            Err(error @ HostedClaimError::Claim(ClaimError::Quarantined { .. })) => {
                // Authorized-loser visibility (HDB-78 criterion 1,
                // review fix): the winner's prepared operation makes
                // the pure decision quarantine before contention, so
                // the raw error carries no holder facts. Authority
                // was already verified above (`verify_claim_authority`
                // passed before any store read on this path), so the
                // current record facts may be shown exactly as in
                // `ProvisionalOutcome::Preserved`. Unauthorized
                // callers never reach this arm: `NotAuthorized` and
                // foreign-account `NotFound` return earlier and
                // reveal no holder data. The direct `claim` path
                // keeps the pure `Quarantined` contract unchanged.
                match self.current_record(scope, task_id, now_unix).await {
                    Ok(Some(current)) => {
                        return Err(HostedClaimError::Claim(ClaimError::Contended {
                            holder_subject: current.holder_subject.clone(),
                            generation: current.generation,
                            lease_expires_at_unix: current.lease_expires_at_unix,
                        }));
                    }
                    _ => return Err(error),
                }
            }
            Err(error) => return Err(error),
        };
        // Chain onto the last confirmed head of this claim
        // scope: a successor operation prepared after a relay
        // must confirm against the head its predecessor left,
        // not against an empty ref. The generation just
        // acquired fences every other writer, so the head
        // cannot move between this read and the confirmation.
        let expected_old_ref_value = self
            .store
            .confirmed_head(&source_key, &Self::claim_ref(task_id))
            .await?;
        let prepare = PrepareOperation {
            idempotency_key: operation_key.to_string(),
            source_key: source_key.clone(),
            ref_name: Self::claim_ref(task_id),
            payload: draft.to_vec(),
            profile: SourceProfile::ServiceManaged,
            expected_old_ref_value,
            writer_id: principal.subject.clone(),
            generation: record.generation as i64,
        };
        match self.store.prepare_and_enqueue_audit(prepare, None).await {
            Ok(operation) => Ok(ClaimOperationOutcome::Claimed { record, operation }),
            Err(prepare_error) => {
                // The prepare response may have been lost after
                // the journal committed. Consult by key before
                // any re-emission: adopt what actually landed,
                // and fail closed (never re-prepare blindly)
                // when nothing can be consulted.
                match self.store.get(operation_key).await {
                    Ok(Some(existing)) => {
                        recover::check_claim_operation_identity(
                            &existing,
                            &source_key,
                            task_id,
                            &principal,
                            draft,
                        )?;
                        recover::adopt_existing_operation(
                            self,
                            scope,
                            task_id,
                            operation_key,
                            existing,
                            draft,
                            now_unix,
                        )
                        .await
                    }
                    Ok(None) => Err(prepare_error.into()),
                    Err(error) => Err(error.into()),
                }
            }
        }
    }

    /// Confirms a journaled claim operation at the journal point,
    /// after rechecking write authority and the claim generation
    /// (HDB-78). A revocation published between prepare and
    /// confirm fails closed with `NotAuthorized`, and a fenced or
    /// released generation fails closed as well; both leave the
    /// operation untouched for consultation, and silence never
    /// confirms on the caller's behalf. Direct write authority is
    /// required, exactly as for a direct claim.
    pub async fn confirm_claim_operation(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        operation_key: &str,
        confirmed_commit: &str,
        confirmed_ref_value: &str,
        now_unix: i64,
    ) -> Result<OperationRecord, HostedClaimError> {
        recover::confirm_claim_operation(
            self,
            context,
            scope,
            task_id,
            operation_key,
            confirmed_commit,
            confirmed_ref_value,
            now_unix,
        )
        .await
    }

    fn next_claim_operation_key(base: &str, task_id: &str) -> Result<String, HostedClaimError> {
        let key = format!("{base}:next:{task_id}");
        Self::check_operation_key(&key)?;
        Ok(key)
    }

    fn next_claim_draft(candidate: &crate::task_claims::NextCandidate) -> Vec<u8> {
        format!(
            "next-claim\ntask={}\npriority={}\npriority-rank={}\ndependents={}\nordinal={}\ntie-break={}",
            candidate.task_id,
            candidate.priority.as_deref().unwrap_or("-"),
            candidate.priority_rank,
            candidate.dependents_count,
            candidate
                .ordinal
                .map(|ordinal| ordinal.to_string())
                .unwrap_or_else(|| "-".to_string()),
            candidate.tie_break_keys().join(","),
        )
        .into_bytes()
    }

    /// Reserves exactly one of the ranked eligible `candidates`
    /// for the verified principal (HDB-85 / DIST-AG1), composing
    /// [`Self::claim_operation`] instead of minting a second
    /// reservation mechanism. The per-candidate journal identity
    /// is derived deterministically from the caller's
    /// `operation_key_base`, so a retry with the same base and the
    /// same candidate consults and adopts the existing operation
    /// under that key and never re-emits it. Contended or
    /// quarantined candidates are skipped with their typed reason
    /// recorded; a provisional (provider-down) result stops the
    /// loop; any other typed failure aborts fail-closed. Callers
    /// must rank `candidates` against a fresh authoritative
    /// corpus (never a readiness index): this service revalidates
    /// authority and claim state, but task status and dependencies
    /// are the caller's fresh snapshot. Callers that hold the
    /// corpus at confirmation time should prefer
    /// [`Self::claim_next_authoritative`], which re-derives the
    /// ranking inside the authority in the same step.
    pub async fn claim_next_operation(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        candidates: &[crate::task_claims::NextCandidate],
        operation_key_base: &str,
        lease_ttl_secs: i64,
        provisional_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<NextClaimOperationOutcome, HostedClaimError> {
        Self::check_operation_key(operation_key_base)?;
        let mut skipped: Vec<crate::task_claims::NextSkippedCandidate> = Vec::new();
        for candidate in candidates {
            if !candidate.eligibility.eligible {
                skipped.push(crate::task_claims::NextSkippedCandidate {
                    task_id: candidate.task_id.clone(),
                    reason: "not eligible against the authoritative corpus".to_string(),
                });
                continue;
            }
            let operation_key =
                Self::next_claim_operation_key(operation_key_base, &candidate.task_id)?;
            let draft = Self::next_claim_draft(candidate);
            let observed_generation = candidate.eligibility.claim_generation.unwrap_or(0);
            match self
                .claim_operation(
                    context,
                    scope,
                    &candidate.task_id,
                    &operation_key,
                    &draft,
                    observed_generation,
                    lease_ttl_secs,
                    provisional_ttl_secs,
                    now_unix,
                    None,
                    None,
                )
                .await
            {
                Ok(ClaimOperationOutcome::Claimed { record, operation }) => {
                    return Ok(NextClaimOperationOutcome::Claimed {
                        task_id: candidate.task_id.clone(),
                        operation_key,
                        record,
                        operation,
                        draft,
                        skipped,
                        recovered_existing: false,
                    });
                }
                Ok(ClaimOperationOutcome::AdoptedExisting {
                    operation,
                    record: Some(record),
                    draft: recovered_draft,
                }) => {
                    return Ok(NextClaimOperationOutcome::Claimed {
                        task_id: candidate.task_id.clone(),
                        operation_key,
                        record,
                        operation,
                        draft: recovered_draft,
                        skipped,
                        recovered_existing: true,
                    });
                }
                Ok(ClaimOperationOutcome::AdoptedExisting { .. }) => {
                    skipped.push(crate::task_claims::NextSkippedCandidate {
                        task_id: candidate.task_id.clone(),
                        reason: "adopted operation no longer holds the task".to_string(),
                    });
                }
                Ok(ClaimOperationOutcome::Provisional(intent)) => {
                    return Ok(NextClaimOperationOutcome::Provisional {
                        task_id: candidate.task_id.clone(),
                        operation_key,
                        intent,
                        skipped,
                    });
                }
                Err(HostedClaimError::Claim(
                    error @ (ClaimError::Contended { .. } | ClaimError::Quarantined { .. }),
                )) => {
                    skipped.push(crate::task_claims::NextSkippedCandidate {
                        task_id: candidate.task_id.clone(),
                        reason: error.to_string(),
                    });
                }
                Err(error) => return Err(error),
            }
        }
        Ok(NextClaimOperationOutcome::NoWork { skipped })
    }

    /// Compact reason for a candidate the fresh confirmation
    /// pass found ineligible: the ordered eligibility reason
    /// codes, any visible blocking dependencies (hidden or
    /// missing ones are only counted, never named), and the
    /// valid next action from the report's resume condition.
    fn fresh_skip_reason(report: &EligibilityReport) -> String {
        let mut reason = format!(
            "not eligible at confirmation ({})",
            report.reasons.join(", ")
        );
        if !report.visible_blocking_dependencies.is_empty() {
            reason.push_str(&format!(
                "; blocking dependencies: {}",
                report.visible_blocking_dependencies.join(", ")
            ));
        }
        if report.hidden_or_missing_dependencies > 0 {
            reason.push_str(&format!(
                "; hidden or missing dependencies: {}",
                report.hidden_or_missing_dependencies
            ));
        }
        reason.push_str(&format!("; valid action: {}", report.resume_condition));
        reason
    }

    /// Selects and reserves the next task in one authoritative
    /// step (HDB-407): eligibility, dependencies, authorization
    /// and claim state are re-explained against `visible_tasks`
    /// at confirmation time — never against a ranking a caller
    /// computed earlier — then the ranked survivors reserve
    /// through [`Self::claim_next_operation`], where authority
    /// and claim state are revalidated again at acquisition.
    /// `visible_tasks` must be the corpus as read for this
    /// confirmation (only tasks the principal may read) and
    /// `config` its configuration; a dependency that became
    /// blocked after an earlier preview therefore prevents the
    /// reservation here instead of being carried by a stale
    /// candidate. Initial-status tasks the fresh pass finds
    /// ineligible ride back as typed skips ahead of any
    /// contention skips, each naming its blocking dependencies
    /// and valid action, so the answer explains the choice
    /// without the caller re-deriving it. A retry with the
    /// same `operation_key_base` recovers the same reservation
    /// through the existing operation identity.
    ///
    /// Snapshot limit (TOCTOU): dependencies and task status are
    /// evaluated only against the `visible_tasks` slice as read
    /// for this call; a change landing after that read is not
    /// detected here. What stays fresh at acquisition is claim
    /// state (journal consult and lease fencing) and authority
    /// (reverified in `claim_operation`), so a corpus flip can
    /// only slip through between the slice read and acquisition,
    /// never through a stale ranking or a stale reservation.
    /// Direct authority only: verified delegation is not accepted
    /// by this signature; it is wired at the surface that holds
    /// the executor identity.
    #[allow(clippy::too_many_arguments)]
    pub async fn claim_next_authoritative(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        visible_tasks: &[Task],
        config: &BacklogConfig,
        operation_key_base: &str,
        lease_ttl_secs: i64,
        provisional_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<NextClaimOperationOutcome, HostedClaimError> {
        Self::check_operation_key(operation_key_base)?;
        let principal = claim_principal(context)?;
        let mut reports = Vec::with_capacity(visible_tasks.len());
        let mut freshly_skipped: Vec<crate::task_claims::NextSkippedCandidate> = Vec::new();
        for task in visible_tasks {
            let mut report = self
                .explain_eligibility(
                    context,
                    scope,
                    task,
                    visible_tasks,
                    config,
                    now_unix,
                    hodei_boards_backlog::claims::task_revision(task),
                )
                .await?;
            // The caller's own prepared (not yet confirmed)
            // operation makes the journal report the scope
            // quarantined; recovery must still reach
            // `claim_operation`, which consults the operation
            // identity and adopts it. A fresh operation key
            // under the same holder quarantines there instead.
            // Only the claim dimension is whitened, and only
            // while every other dimension still passes
            // (dependencies resolved, authorized, freshness not
            // stale): a dependency blocked after the prepare
            // must ride back as a fresh skip below instead of
            // being adopted by identity downstream.
            let own_unresolved = report.claim_state == "quarantined"
                && report.claim_holder_subject.as_deref() == Some(principal.subject.as_str())
                && report.is_ready
                && report.authorization != "denied"
                && report.freshness != "stale";
            if own_unresolved {
                report.eligible = true;
            }
            if !report.eligible
                && hodei_boards_backlog::task::is_initial_status(&report.status, config)
            {
                freshly_skipped.push(crate::task_claims::NextSkippedCandidate {
                    task_id: report.task_id.clone(),
                    reason: Self::fresh_skip_reason(&report),
                });
            }
            reports.push(report);
        }
        let ranked = crate::task_claims::rank_next_candidates(
            crate::task_claims::build_next_candidates(visible_tasks, &reports, config),
        );
        let outcome = self
            .claim_next_operation(
                context,
                scope,
                &ranked,
                operation_key_base,
                lease_ttl_secs,
                provisional_ttl_secs,
                now_unix,
            )
            .await?;
        Ok(match outcome {
            NextClaimOperationOutcome::Claimed {
                task_id,
                operation_key,
                record,
                operation,
                draft,
                skipped,
                recovered_existing,
            } => {
                let mut all_skipped = freshly_skipped;
                all_skipped.extend(skipped);
                NextClaimOperationOutcome::Claimed {
                    task_id,
                    operation_key,
                    record,
                    operation,
                    draft,
                    skipped: all_skipped,
                    recovered_existing,
                }
            }
            NextClaimOperationOutcome::Provisional {
                task_id,
                operation_key,
                intent,
                skipped,
            } => {
                let mut all_skipped = freshly_skipped;
                all_skipped.extend(skipped);
                NextClaimOperationOutcome::Provisional {
                    task_id,
                    operation_key,
                    intent,
                    skipped: all_skipped,
                }
            }
            NextClaimOperationOutcome::NoWork { skipped } => {
                let mut all_skipped = freshly_skipped;
                all_skipped.extend(skipped);
                NextClaimOperationOutcome::NoWork {
                    skipped: all_skipped,
                }
            }
        })
    }

    /// Recovers one confirmed next-claim reservation by its exact
    /// operation identity and conserved draft (HDB-85 criterion 3).
    /// This never re-selects work: it consults the journal under
    /// `operation_key` through [`Self::claim_operation`], so the
    /// existing operation is adopted unchanged, no second task is
    /// reserved, and a changed draft under the same key fails
    /// closed as an identity mismatch.
    pub async fn recover_claim_operation(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        operation_key: &str,
        draft: &[u8],
        lease_ttl_secs: i64,
        provisional_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<NextClaimOperationOutcome, HostedClaimError> {
        Self::check_operation_key(operation_key)?;
        match self
            .claim_operation(
                context,
                scope,
                task_id,
                operation_key,
                draft,
                0,
                lease_ttl_secs,
                provisional_ttl_secs,
                now_unix,
                None,
                None,
            )
            .await?
        {
            ClaimOperationOutcome::Claimed { record, operation } => {
                Ok(NextClaimOperationOutcome::Claimed {
                    task_id: task_id.to_string(),
                    operation_key: operation_key.to_string(),
                    record,
                    operation,
                    draft: draft.to_vec(),
                    skipped: Vec::new(),
                    recovered_existing: false,
                })
            }
            ClaimOperationOutcome::AdoptedExisting {
                operation,
                record: Some(record),
                draft: recovered_draft,
            } => Ok(NextClaimOperationOutcome::Claimed {
                task_id: task_id.to_string(),
                operation_key: operation_key.to_string(),
                record,
                operation,
                draft: recovered_draft,
                skipped: Vec::new(),
                recovered_existing: true,
            }),
            ClaimOperationOutcome::AdoptedExisting { .. } => {
                Err(HostedClaimError::Claim(ClaimError::NotHeld))
            }
            ClaimOperationOutcome::Provisional(intent) => {
                Ok(NextClaimOperationOutcome::Provisional {
                    task_id: task_id.to_string(),
                    operation_key: operation_key.to_string(),
                    intent,
                    skipped: Vec::new(),
                })
            }
        }
    }

    /// Renews the caller's own lease; generation and holder are fixed.
    /// Legacy direct entry point: no delegation, no session — a
    /// session-bound record refuses here (fail-closed) while
    /// unbound legacy records renew exactly as before.
    pub async fn renew(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        token: &ClaimToken,
        lease_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<ClaimRecord, HostedClaimError> {
        Ok(self
            .renew_authorized(
                context,
                scope,
                task_id,
                token,
                None,
                None,
                lease_ttl_secs,
                now_unix,
            )
            .await?
            .0)
    }

    /// Renews after intersecting current permissions (HDB-411):
    /// the token holder must be the verified presenting principal,
    /// and the operation must authorize now — directly, or by a
    /// grant that is unexpired, unrevoked, names this principal as
    /// executor for the `claim` action over this task, and whose
    /// delegator still holds write authority (recomputed from the
    /// delegator's verified context). When `session` is presented
    /// it must be the exact session the claim is bound to with a
    /// live window. A refusal writes nothing: the stored lease,
    /// registry record and any local draft stay untouched, and
    /// resuming requires a fresh authorization. On success the
    /// renewed record rides with the secret-free
    /// [`DelegationAuditRecord`] registering delegator and
    /// executor for this operation.
    #[allow(clippy::too_many_arguments)]
    pub async fn renew_authorized(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        token: &ClaimToken,
        session: Option<&WorkSession>,
        delegation: Option<(DelegationGrant, VerifiedContext)>,
        lease_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<(ClaimRecord, DelegationAuditRecord), HostedClaimError> {
        renew::renew_authorized(
            self,
            context,
            scope,
            task_id,
            token,
            session,
            delegation,
            lease_ttl_secs,
            now_unix,
        )
        .await
    }

    /// Renews a batch of the caller's reservations in request
    /// order, deciding every item at the single
    /// `server_now_unix` instant supplied here. The server
    /// instant is the only clock consulted: a skewed local
    /// clock on the presenting client neither extends a lease
    /// the server considers expired nor shortens one the
    /// server still considers live, and no presence or
    /// heartbeat state takes part, so a presence drop cannot
    /// release work. Each item rides the legacy direct renewal
    /// shape on its own: a refused item (revoked, stale,
    /// expired, unauthorized) writes nothing for that
    /// reservation, emits no activity for it, and does not
    /// roll back renewals already persisted for earlier items;
    /// its [`BatchRenewalOutcome`] carries the typed refusal
    /// plus the current record snapshot when readable, so
    /// lease expiry stays visible regardless of state.
    pub async fn renew_batch(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        requests: &[BatchRenewalRequest],
        lease_ttl_secs: i64,
        server_now_unix: i64,
    ) -> BatchRenewalReport {
        renew::renew_batch(
            self,
            context,
            scope,
            requests,
            lease_ttl_secs,
            server_now_unix,
        )
        .await
    }

    /// Releases the caller's claim, leaving a durable tombstone:
    /// the journal lease keeps writer and generation with the
    /// release stamped, so the transition survives this process
    /// and the next claim — by any holder, the releasing one
    /// included — succeeds to a higher generation.
    pub async fn release(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        token: &ClaimToken,
    ) -> Result<ClaimRecord, HostedClaimError> {
        release::release(self, context, scope, task_id, token).await
    }

    /// Confirmation check for a claim-gated mutation: the shared
    /// contract revalidated against the refreshed hosted record.
    /// Callers running journal operations additionally confirm at the
    /// journal point, where a fenced generation is refused by the
    /// store itself.
    ///
    /// Legacy entry point (no verified context, delegation or
    /// session): it revalidates holder, generation, lease,
    /// quarantine and revision for unbound records only — a
    /// session-bound record refuses here. Mutation surfaces that
    /// hold an authenticated context must use
    /// [`Self::assert_confirmation_authorized`] instead.
    pub async fn assert_confirmation(
        &self,
        scope: &TrustedScope,
        task_id: &str,
        token: &ClaimToken,
        now_unix: i64,
        current_revision: Option<&str>,
    ) -> Result<(), HostedClaimError> {
        let existing = self.current_record(scope, task_id, now_unix).await?;
        Ok(check_confirmation_with_session(
            existing.as_ref(),
            token,
            None,
            now_unix,
            current_revision,
        )?)
    }

    /// Authorized confirmation for a claim-gated mutation
    /// (HDB-411): fails closed without effect unless every plane
    /// intersects now — the token holder is the verified
    /// presenting principal in this scope's account; the operation
    /// authorizes directly or by a grant that is unexpired,
    /// unrevoked, names this principal as executor for the `write`
    /// action over this task, and whose delegator still holds
    /// write authority (recomputed from the delegator's verified
    /// context); and the shared claim contract plus the exact
    /// work-session binding (when the record is bound) validate
    /// against the refreshed hosted record. Reports the
    /// secret-free [`DelegationAuditRecord`] for the confirmed
    /// operation. A false identity, account or resource, an
    /// expired or revoked grant, or a dead session refuses before
    /// any mutation proceeds and leaves the record untouched.
    #[allow(clippy::too_many_arguments)]
    pub async fn assert_confirmation_authorized(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        token: &ClaimToken,
        session: Option<&WorkSession>,
        delegation: Option<(DelegationGrant, VerifiedContext)>,
        now_unix: i64,
        current_revision: Option<&str>,
    ) -> Result<DelegationAuditRecord, HostedClaimError> {
        let principal = claim_principal(context)?;
        if !token.matches_principal(&principal) {
            return Err(HostedClaimError::Claim(ClaimError::WrongHolder));
        }
        if principal.account.as_deref() != Some(scope.account()) {
            return Err(HostedClaimError::NotFound);
        }
        let direct_may = self.authorizer.can_write_task(context, scope, task_id);
        let (grant, delegator_may) = match &delegation {
            Some((grant, delegator_context)) => (
                Some(grant),
                self.delegation_delegator_may(grant, delegator_context, scope, task_id)?,
            ),
            None => (None, false),
        };
        if grant.is_none() && !direct_may {
            return Err(HostedClaimError::NotAuthorized);
        }
        let snapshot = self.revoked_grants_snapshot().await;
        let audit = authorize_operation(&OperationAuthorization {
            provider: PROVIDER_HOSTED_SQL,
            principal: &principal,
            grant,
            delegator_may,
            direct_may,
            revoked_grant_ids: &snapshot,
            action: "write",
            resource_scope: task_id,
            now_unix,
            session_id: session
                .map(|session| session.session_id.as_str())
                .or(token.session_id.as_deref()),
            review_author: None,
        })?;
        let existing = self.current_record(scope, task_id, now_unix).await?;
        check_confirmation_with_session(
            existing.as_ref(),
            token,
            session,
            now_unix,
            current_revision,
        )?;
        Ok(audit)
    }

    /// Shared eligibility explanation under the hosted provider. The
    /// caller passes only the tasks the principal may read; the holder
    /// subject is disclosed only to the holder.
    #[allow(clippy::too_many_arguments)]
    pub async fn explain_eligibility(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task: &Task,
        visible_tasks: &[Task],
        config: &BacklogConfig,
        now_unix: i64,
        current_revision: Option<String>,
    ) -> Result<EligibilityReport, HostedClaimError> {
        let principal = claim_principal(context)?;
        let record = self.current_record(scope, &task.id, now_unix).await?;
        let expose_holder = record
            .as_ref()
            .is_some_and(|record| record.holder_matches(&principal));
        let authorization = if self.authorizer.can_write_task(context, scope, &task.id) {
            AuthorizationVerdict::Allowed
        } else {
            AuthorizationVerdict::Denied
        };
        Ok(explain_eligibility(EligibilityInput {
            task,
            visible_tasks,
            config,
            claim: ClaimLookup::Known(record),
            provider: PROVIDER_HOSTED_SQL.to_string(),
            claim_scope_visibility: CLAIM_SCOPE_SHARED_SERVICE.to_string(),
            authorization,
            requesting_principal: Some(principal),
            now_unix,
            current_revision,
            expose_holder,
        }))
    }

    /// Builds the uncomposed-provider report used when no hosted claim
    /// service is attached: authorization and washed dependencies are
    /// still explained, but the claim dimension stays `unknown` and
    /// eligibility refuses (fail-closed) instead of guessing free.
    pub fn explain_without_service(
        context: &VerifiedContext,
        task: &Task,
        visible_tasks: &[Task],
        config: &BacklogConfig,
        authorization: AuthorizationVerdict,
        now_unix: i64,
        current_revision: Option<String>,
    ) -> Result<EligibilityReport, HostedClaimError> {
        let principal = claim_principal(context)?;
        Ok(explain_eligibility(EligibilityInput {
            task,
            visible_tasks,
            config,
            claim: ClaimLookup::Unknown,
            provider: PROVIDER_HOSTED_SQL.to_string(),
            claim_scope_visibility: CLAIM_SCOPE_UNKNOWN.to_string(),
            authorization,
            requesting_principal: Some(principal),
            now_unix,
            current_revision,
            expose_holder: false,
        }))
    }
}

/// Current time as Unix seconds (claim surfaces inject their own).
#[must_use]
pub fn now_unix() -> i64 {
    hodei_boards_backlog::claims::now_unix()
}
