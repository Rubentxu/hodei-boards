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
//!   a second live generation. Released tombstones still live in
//!   the in-process registry; the journal lease generation is
//!   retained until a successor acquires it. A legacy journal
//!   lease with unknown expiry (0, written before the durable
//!   column) never admits a different holder unless this
//!   instance's registry record coincides with the journal lease
//!   in generation and holder; a stale registry key alone never
//!   bypasses that guard. The registry is reconciled against the
//!   journal lease on every read: a record superseded in the
//!   journal never authorizes through a stale registry, and a
//!   coinciding record takes its expiry from the journal.
//!   Reclaiming after one's own release resumes the journal
//!   generation (the journal has no release transition); fencing
//!   across actors and successors is unaffected, and every older
//!   generation stays fenced at the journal confirmation point.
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

use std::collections::BTreeMap;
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
    check_confirmation, decide_claim, decide_release, decide_renew, verify_delegation,
    with_unresolved, ClaimError, ClaimRecord, ClaimRequest, ClaimToken, DelegationGrant,
    VerifiedPrincipal as ClaimPrincipal, PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER,
    PROVIDER_COMPATIBLE_FILE, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{
    payload_hash, ConfirmOperation, OpStoreError, OperationRecord, OperationState, OperationStore,
    PrepareOperation, SourceProfile, WriterLease,
};
use hodei_hrn::Hrn;
use tokio::sync::Mutex;

use crate::hosted::{HostedAuthorizer, HostedError, TrustedScope};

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
        /// Candidates skipped by contention before this one.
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

/// Serializes claim acquisition across every service instance in
/// this process, so simultaneous incompatible claimants (even
/// through different harnesses sharing one journal) cannot both be
/// granted. Across processes this serial does not apply: the
/// store-level CAS on the journal lease snapshot (see `claim`) is
/// the cross-process acquisition authority, and the journal lease
/// generation remains the fencing authority at mutation
/// confirmation. The serial only keeps in-process claimants from
/// racing their registry updates.
static HOSTED_CLAIM_SERIAL: std::sync::OnceLock<Arc<Mutex<()>>> = std::sync::OnceLock::new();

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
        }
    }

    /// Attaches the compatible file store of the same backlog so a
    /// live file-profile reservation blocks a hosted one (and the
    /// generation sequence continues across the provider change).
    #[must_use]
    pub fn with_file_store(mut self, file_store: FileClaimStore) -> Self {
        self.file_store = Some(file_store);
        self
    }

    fn registry_key(source_key: &str, task_id: &str) -> String {
        format!("{source_key}\n{task_id}")
    }

    fn claim_ref(task_id: &str) -> String {
        format!("claim:{}", sha256_hex(task_id.as_bytes()))
    }

    fn record_from_lease(
        task_id: &str,
        lease: &WriterLease,
    ) -> Result<ClaimRecord, HostedClaimError> {
        let kind = kind_of_subject(&lease.writer_id).ok_or(HostedClaimError::Storage)?;
        let account = lease
            .writer_id
            .parse::<Hrn>()
            .ok()
            .map(|hrn| hrn.account().to_string());
        Ok(ClaimRecord {
            scope: task_id.to_string(),
            provider: PROVIDER_HOSTED_SQL.to_string(),
            status: "active".to_string(),
            holder_subject: Some(lease.writer_id.clone()),
            holder_kind: Some(kind),
            holder_account: account,
            generation: lease.generation.max(0) as u64,
            // Durable expiry persisted with the journal lease row
            // (0 only for legacy rows written before the column).
            lease_expires_at_unix: lease.lease_expires_at_unix,
            observed_revision: None,
            quarantined: false,
            unresolved_operations: 0,
        })
    }

    async fn journal_lease(
        &self,
        source_key: &str,
        task_id: &str,
    ) -> Result<Option<WriterLease>, HostedClaimError> {
        Ok(self
            .store
            .current_writer(source_key, &Self::claim_ref(task_id))
            .await?)
    }

    async fn refresh_quarantine(
        &self,
        source_key: &str,
        task_id: &str,
        record: ClaimRecord,
    ) -> Result<ClaimRecord, HostedClaimError> {
        let unresolved = self
            .store
            .unresolved(source_key, &Self::claim_ref(task_id))
            .await?;
        Ok(with_unresolved(record, unresolved.len() as u64))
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
        Ok(self
            .current_record_and_lease(scope, task_id, now_unix)
            .await?
            .0)
    }

    /// Like [`Self::current_record`], plus the journal lease snapshot
    /// the record was reconciled against. Callers that go on to
    /// acquire must present exactly this snapshot as the CAS
    /// expectation: it is the lease their decision was taken
    /// against, so a concurrent winner invalidates the acquisition.
    async fn current_record_and_lease(
        &self,
        scope: &TrustedScope,
        task_id: &str,
        now_unix: i64,
    ) -> Result<(Option<ClaimRecord>, Option<WriterLease>), HostedClaimError> {
        let source_key = scope.source_hrn().canonical();
        let held = {
            let registry = self.registry.lock().await;
            registry
                .get(&Self::registry_key(&source_key, task_id))
                .cloned()
        };
        let journal_lease = self.journal_lease(&source_key, task_id).await?;
        let journal = match &journal_lease {
            Some(lease) => Some(Self::record_from_lease(task_id, lease)?),
            None => None,
        };
        let record = match held {
            Some(registry_record) => {
                // The journal lease is the durable authority: a
                // registry record it superseded (different holder or
                // generation) must never authorize through this
                // instance. A released tombstone whose lease still
                // matches stays authoritative for succession order.
                // When holder and generation coincide, the journal
                // expiry (when durable) overrides the registry one:
                // a renewal made through another instance must not
                // leave this instance deciding on a stale expiry.
                let superseded = journal.as_ref().is_some_and(|journal_record| {
                    journal_record.generation != registry_record.generation
                        || journal_record.holder_subject != registry_record.holder_subject
                });
                if superseded {
                    journal
                } else {
                    let mut record = registry_record;
                    if let Some(expiry) = journal_lease
                        .as_ref()
                        .map(|lease| lease.lease_expires_at_unix)
                        .filter(|expiry| *expiry != 0)
                    {
                        record.lease_expires_at_unix = expiry;
                    }
                    Some(record)
                }
            }
            None => journal,
        };
        let record = match record {
            Some(record) => Some(
                self.refresh_quarantine(&source_key, task_id, record)
                    .await?,
            ),
            None => None,
        };
        if let Some(file_store) = &self.file_store {
            let file_record = file_store
                .current(task_id)
                .map_err(|_| HostedClaimError::Storage)?;
            if let Some(file_record) = file_record {
                let now = now_unix;
                if file_record.provider == PROVIDER_COMPATIBLE_FILE
                    && (record.is_none()
                        || file_record.generation
                            >= record.as_ref().map(|r| r.generation).unwrap_or(0))
                    && file_record.blocks_succession_at(now)
                {
                    // The effective record is the file one while it
                    // blocks succession; claim() refuses with
                    // ProviderMismatch derived from this ordering.
                    if record
                        .as_ref()
                        .is_none_or(|sql| !sql.blocks_succession_at(now))
                    {
                        return Ok((Some(file_record), journal_lease));
                    }
                }
            }
        }
        Ok((record, journal_lease))
    }

    /// Verifies account residency and write authority (direct or
    /// verified-delegated) for one claim attempt. Shared by `claim`
    /// and the recoverable/provisional journey so provider
    /// selection by authority cannot diverge between paths. Returns
    /// the validated grant clone and the delegator-may flag.
    fn verify_claim_authority(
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
                let may = self
                    .authorizer
                    .can_write_task(delegator_context, scope, task_id);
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
        let _process_serial = HOSTED_CLAIM_SERIAL
            .get_or_init(|| Arc::new(Mutex::new(())))
            .lock()
            .await;
        let _serial = self.claim_lock.lock().await;
        let principal = claim_principal(context)?;
        let (grant, delegator_may) =
            self.verify_claim_authority(context, scope, task_id, now_unix, &delegation)?;
        let request = ClaimRequest {
            scope: task_id.to_string(),
            provider: PROVIDER_HOSTED_SQL.to_string(),
            principal: principal.clone(),
            lease_ttl_secs,
            now_unix,
            observed_revision,
            delegation: grant,
            delegator_may,
        };
        let (existing, expected_lease) = self
            .current_record_and_lease(scope, task_id, now_unix)
            .await?;
        // A journal lease with unknown expiry (0: legacy rows) never
        // admits a different holder when the effective record comes
        // from the journal. The in-process registry may only supply
        // a known expiry or release when its record coincides with
        // the journal lease in generation and holder; a stale key
        // left over from an earlier generation of this same
        // principal must never bypass the guard against the current
        // holder. The holder itself may always reclaim (adoption
        // resumes the journal generation), and an unresolved
        // operation still quarantines via decide_claim.
        let registry_matches_journal = {
            let registry = self.registry.lock().await;
            registry
                .get(&Self::registry_key(
                    &scope.source_hrn().canonical(),
                    task_id,
                ))
                .is_some_and(|record| {
                    expected_lease.as_ref().is_some_and(|lease| {
                        record.generation == lease.generation.max(0) as u64
                            && record.holder_subject.as_deref() == Some(lease.writer_id.as_str())
                    })
                })
        };
        let journal_unknown_expiry = expected_lease
            .as_ref()
            .is_some_and(|lease| lease.lease_expires_at_unix == 0);
        if journal_unknown_expiry && !registry_matches_journal {
            if let Some(existing) = &existing {
                if existing.provider == PROVIDER_HOSTED_SQL
                    && existing.status == "active"
                    && existing.lease_expires_at_unix == 0
                    && existing.unresolved_operations == 0
                    && !existing.holder_matches(&principal)
                {
                    return Err(HostedClaimError::Claim(ClaimError::Contended {
                        holder_subject: existing.holder_subject.clone(),
                        generation: existing.generation,
                        lease_expires_at_unix: existing.lease_expires_at_unix,
                    }));
                }
            }
        }
        let decided = decide_claim(existing.as_ref(), &request)?;
        // Conditional acquisition: the store commits only if the
        // journal lease is still the snapshot this decision was
        // taken against (holder, generation, durable expiry). A
        // concurrent process that acquired first makes this call
        // lose fail-closed with Contended instead of minting a
        // second live generation. The decided expiry is persisted
        // with the lease row.
        let source_key = scope.source_hrn().canonical();
        let lease = self
            .store
            .acquire_writer(
                &source_key,
                &Self::claim_ref(task_id),
                &principal.subject,
                expected_lease,
                decided.lease_expires_at_unix,
            )
            .await?;
        if lease.writer_id != principal.subject
            || lease.lease_expires_at_unix != decided.lease_expires_at_unix
        {
            // The lease moved to another writer while acquiring
            // (another process): never return a claim we do not hold.
            return Err(HostedClaimError::Claim(ClaimError::StaleGeneration {
                current: lease.generation.max(0) as u64,
                presented: decided.generation,
            }));
        }
        let mut record = decided;
        record.generation = lease.generation.max(0) as u64;
        record.provider = PROVIDER_HOSTED_SQL.to_string();
        let key = Self::registry_key(&source_key, task_id);
        self.registry.lock().await.insert(key, record.clone());
        Ok(record)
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
        let principal = claim_principal(context)?;
        self.verify_claim_authority(context, scope, task_id, now_unix, &None)?;
        self.register_provisional(
            principal,
            &scope.source_hrn().canonical(),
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
        self.provisional
            .lock()
            .await
            .get(&Self::provisional_key(
                &scope.source_hrn().canonical(),
                task_id,
                operation_key,
            ))
            .cloned()
    }

    /// Discards the kept provisional intent (draft included) for
    /// one scope and operation key. Never touches the journal.
    pub async fn discard_provisional(
        &self,
        scope: &TrustedScope,
        task_id: &str,
        operation_key: &str,
    ) {
        self.provisional.lock().await.remove(&Self::provisional_key(
            &scope.source_hrn().canonical(),
            task_id,
            operation_key,
        ));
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
        self.verify_claim_authority(context, scope, &intent.task_id, now_unix, &None)?;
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

    /// Validates an existing journal operation against this claim
    /// journey (source, claim ref, writer, profile, draft hash).
    /// A mismatch is an identity error: a semantic change under
    /// the same key requires a new operation identity.
    fn check_claim_operation_identity(
        &self,
        existing: &OperationRecord,
        source_key: &str,
        task_id: &str,
        principal: &ClaimPrincipal,
        draft: &[u8],
    ) -> Result<(), HostedClaimError> {
        let same = existing.source_key == source_key
            && existing.ref_name == Self::claim_ref(task_id)
            && existing.writer_id == principal.subject
            && existing.profile == SourceProfile::ServiceManaged
            && existing.payload_hash == payload_hash(draft);
        if same {
            Ok(())
        } else {
            Err(HostedClaimError::Claim(ClaimError::InvalidInput(
                "operation identity",
            )))
        }
    }

    /// Adopts an operation found by key: conserved draft back,
    /// current record only while the operation generation still
    /// holds. Never prepares or claims again.
    async fn adopt_existing_operation(
        &self,
        scope: &TrustedScope,
        task_id: &str,
        operation_key: &str,
        existing: OperationRecord,
        caller_draft: &[u8],
        now_unix: i64,
    ) -> Result<ClaimOperationOutcome, HostedClaimError> {
        let generation = existing.generation.max(0) as u64;
        let record = match existing.state {
            OperationState::Failed => None,
            _ => {
                let current = self.current_record(scope, task_id, now_unix).await?;
                current.filter(|record| record.generation == generation)
            }
        };
        if existing.state == OperationState::Confirmed && record.is_none() {
            // The operation landed, but its generation no longer
            // holds: adopting it as a live claim would resurrect
            // a fenced token. Fail closed instead.
            let current_generation = self
                .current_record(scope, task_id, now_unix)
                .await?
                .map_or(0, |record| record.generation);
            return Err(HostedClaimError::Claim(ClaimError::StaleGeneration {
                current: current_generation,
                presented: generation,
            }));
        }
        let draft = match self.store.queued(operation_key).await {
            Ok(Some(queued)) => queued.payload,
            Ok(None) | Err(OpStoreError::MissingPayload { .. }) => caller_draft.to_vec(),
            Err(error) => return Err(error.into()),
        };
        Ok(ClaimOperationOutcome::AdoptedExisting {
            operation: existing,
            record,
            draft,
        })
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
        self.verify_claim_authority(context, scope, task_id, now_unix, &delegation)?;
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
            self.check_claim_operation_identity(
                &existing,
                &source_key,
                task_id,
                &principal,
                draft,
            )?;
            return self
                .adopt_existing_operation(scope, task_id, operation_key, existing, draft, now_unix)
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
        let prepare = PrepareOperation {
            idempotency_key: operation_key.to_string(),
            source_key: source_key.clone(),
            ref_name: Self::claim_ref(task_id),
            payload: draft.to_vec(),
            profile: SourceProfile::ServiceManaged,
            expected_old_ref_value: None,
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
                        self.check_claim_operation_identity(
                            &existing,
                            &source_key,
                            task_id,
                            &principal,
                            draft,
                        )?;
                        self.adopt_existing_operation(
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
        Self::check_operation_key(operation_key)?;
        let principal = claim_principal(context)?;
        if principal.account.as_deref() != Some(scope.account()) {
            return Err(HostedClaimError::NotFound);
        }
        // Authority is revalidated at confirmation time: write
        // authority revoked after prepare must not confirm.
        if !self.authorizer.can_write_task(context, scope, task_id) {
            return Err(HostedClaimError::NotAuthorized);
        }
        let source_key = scope.source_hrn().canonical();
        let operation = self
            .store
            .get(operation_key)
            .await?
            .ok_or(HostedClaimError::Claim(ClaimError::InvalidInput(
                "operation key",
            )))?;
        if operation.source_key != source_key
            || operation.ref_name != Self::claim_ref(task_id)
            || operation.writer_id != principal.subject
            || operation.profile != SourceProfile::ServiceManaged
        {
            return Err(HostedClaimError::Claim(ClaimError::InvalidInput(
                "operation identity",
            )));
        }
        let current = self
            .current_record(scope, task_id, now_unix)
            .await?
            .ok_or(HostedClaimError::Claim(ClaimError::NotHeld))?;
        // Generation, holder and lease rechecked against the
        // refreshed record before confirming. The operation's own
        // prepared state legitimately counts as unresolved in the
        // record, so the generic confirmation quarantine check
        // (meant for later mutations) must not reject the very
        // operation being confirmed here; the store confirmation
        // fences generation again at its own point.
        let operation_generation = operation.generation.max(0) as u64;
        if current.generation != operation_generation {
            return Err(HostedClaimError::Claim(ClaimError::StaleGeneration {
                current: current.generation,
                presented: operation_generation,
            }));
        }
        if current.status != "active" {
            return Err(HostedClaimError::Claim(ClaimError::NotHeld));
        }
        if !current.holder_matches(&principal) {
            return Err(HostedClaimError::Claim(ClaimError::WrongHolder));
        }
        if now_unix >= current.lease_expires_at_unix {
            return Err(HostedClaimError::Claim(ClaimError::Expired {
                generation: current.generation,
            }));
        }
        let confirmed = self
            .store
            .confirm_and_enqueue_audit(
                ConfirmOperation {
                    idempotency_key: operation_key.to_string(),
                    writer_id: principal.subject.clone(),
                    generation: operation.generation,
                    confirmed_commit: confirmed_commit.to_string(),
                    confirmed_ref_value: confirmed_ref_value.to_string(),
                    expected_old_ref_value: operation.expected_old_ref_value.clone(),
                },
                None,
            )
            .await?;
        Ok(confirmed)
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
    /// are the caller's fresh snapshot.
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
    pub async fn renew(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        token: &ClaimToken,
        lease_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<ClaimRecord, HostedClaimError> {
        let _serial = self.claim_lock.lock().await;
        let principal = claim_principal(context)?;
        if !token.matches_principal(&principal) {
            return Err(HostedClaimError::Claim(ClaimError::WrongHolder));
        }
        if !self.authorizer.can_write_task(context, scope, task_id) {
            return Err(HostedClaimError::NotAuthorized);
        }
        let (existing, expected_lease) = self
            .current_record_and_lease(scope, task_id, now_unix)
            .await?;
        let record = decide_renew(existing.as_ref(), token, lease_ttl_secs, now_unix)?;
        let source_key = scope.source_hrn().canonical();
        // Persist the renewed expiry in the journal lease row,
        // conditionally on the snapshot the renewal was decided
        // against: a renewal visible only in this process would
        // let another process succeed at the old durable expiry
        // while the holder believes itself renewed.
        let expected_lease = expected_lease.ok_or(HostedClaimError::Claim(ClaimError::NotHeld))?;
        if expected_lease.generation.max(0) as u64 != token.generation
            || expected_lease.writer_id != principal.subject
        {
            return Err(HostedClaimError::Claim(ClaimError::StaleGeneration {
                current: expected_lease.generation.max(0) as u64,
                presented: token.generation,
            }));
        }
        let lease = self
            .store
            .acquire_writer(
                &source_key,
                &Self::claim_ref(task_id),
                &principal.subject,
                Some(expected_lease),
                record.lease_expires_at_unix,
            )
            .await?;
        if lease.generation.max(0) as u64 != token.generation
            || lease.lease_expires_at_unix != record.lease_expires_at_unix
        {
            return Err(HostedClaimError::Claim(ClaimError::StaleGeneration {
                current: lease.generation.max(0) as u64,
                presented: token.generation,
            }));
        }
        let key = Self::registry_key(&source_key, task_id);
        self.registry.lock().await.insert(key, record.clone());
        Ok(record)
    }

    /// Releases the caller's claim, leaving the registry tombstone.
    /// The journal lease generation is retained until a successor
    /// acquires it, which keeps every older token fenced.
    pub async fn release(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        token: &ClaimToken,
    ) -> Result<ClaimRecord, HostedClaimError> {
        let _serial = self.claim_lock.lock().await;
        let principal = claim_principal(context)?;
        if !token.matches_principal(&principal) {
            return Err(HostedClaimError::Claim(ClaimError::WrongHolder));
        }
        let source_key = scope.source_hrn().canonical();
        let existing = self.current_record(scope, task_id, now_unix()).await?;
        let record = decide_release(existing.as_ref(), token)?;
        let key = Self::registry_key(&source_key, task_id);
        self.registry.lock().await.insert(key, record.clone());
        Ok(record)
    }

    /// Confirmation check for a claim-gated mutation: the shared
    /// contract revalidated against the refreshed hosted record.
    /// Callers running journal operations additionally confirm at the
    /// journal point, where a fenced generation is refused by the
    /// store itself.
    pub async fn assert_confirmation(
        &self,
        scope: &TrustedScope,
        task_id: &str,
        token: &ClaimToken,
        now_unix: i64,
        current_revision: Option<&str>,
    ) -> Result<(), HostedClaimError> {
        let existing = self.current_record(scope, task_id, now_unix).await?;
        Ok(check_confirmation(
            existing.as_ref(),
            token,
            now_unix,
            current_revision,
        )?)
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
