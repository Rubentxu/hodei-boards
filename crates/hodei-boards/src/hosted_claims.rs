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

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::claims::{
    explain_eligibility, AuthorizationVerdict, ClaimLookup, EligibilityInput, EligibilityReport,
    FileClaimStore,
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
use hodei_boards_store::{OpStoreError, OperationStore, WriterLease};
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
        if principal.account.as_deref() != Some(scope.account()) {
            return Err(HostedClaimError::NotFound);
        }
        let (grant, delegator_may) = match &delegation {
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
                // verify_delegation inside decide_claim enforces the
                // grant bounds; surface its verdict before any lease.
                verify_delegation(grant, &principal, may, "claim", task_id, now_unix)?;
                (Some(grant.clone()), may)
            }
            None => {
                if !self.authorizer.can_write_task(context, scope, task_id) {
                    return Err(HostedClaimError::NotAuthorized);
                }
                (None, false)
            }
        };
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
