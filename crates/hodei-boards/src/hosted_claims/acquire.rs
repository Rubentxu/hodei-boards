//! Conditional claim acquisition over the observed lease snapshot (HDB-171).

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use hodei_authz::VerifiedContext;
use hodei_boards_core::{
    bind_claim_to_session, check_quota, decide_claim, ClaimError, ClaimRecord, ClaimRequest,
    DelegationGrant, WorkSession, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::OperationStore;
use tokio::sync::Mutex;

use super::{claim_principal, lease, HostedClaimError, HostedClaimService};
use crate::hosted::TrustedScope;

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

/// One granted hosted claim remembered for quota accounting
/// (HDB-410). The weak store reference keeps the entry honest:
/// once every service over a store is gone its entries are
/// pruned instead of haunting a later store allocated at the
/// same address, and every count is re-reconciled against the
/// journal before it is trusted.
struct QuotaLedgerEntry {
    store: Weak<dyn OperationStore>,
    record: ClaimRecord,
}

/// Process-wide quota ledger over every store in this process,
/// mirroring [`HOSTED_CLAIM_SERIAL`]'s in-process scope: two
/// service instances sharing one store see each other's grants
/// here, which is what makes their joint quota limit hold. The
/// store trait has no lease-enumeration API, so a second
/// *process* cannot be counted this way — cross-process joint
/// limits are NOT_RUN (see the module docs in `hosted_claims`).
static QUOTA_LEDGER: std::sync::OnceLock<Arc<Mutex<BTreeMap<String, QuotaLedgerEntry>>>> =
    std::sync::OnceLock::new();

fn quota_ledger() -> Arc<Mutex<BTreeMap<String, QuotaLedgerEntry>>> {
    QUOTA_LEDGER
        .get_or_init(|| Arc::new(Mutex::new(BTreeMap::new())))
        .clone()
}

fn quota_ledger_prefix(service: &HostedClaimService, source_key: &str) -> String {
    format!("{:p}\n{source_key}\n", Arc::as_ptr(&service.store))
}

/// Remembers one granted (or released) claim for quota counting.
/// No-op under the unlimited policy, so the default path neither
/// grows the ledger nor changes behavior.
pub(super) async fn quota_observe(
    service: &HostedClaimService,
    source_key: &str,
    record: &ClaimRecord,
) {
    if service.quota_policy().is_unlimited() {
        return;
    }
    let key = format!(
        "{}{}",
        quota_ledger_prefix(service, source_key),
        record.scope
    );
    quota_ledger().lock().await.insert(
        key,
        QuotaLedgerEntry {
            store: Arc::downgrade(&service.store),
            record: record.clone(),
        },
    );
}

/// Journal-reconciled live claims previously granted over this
/// store and source in this process (HDB-410). Entries whose
/// store is gone are pruned; every surviving candidate is
/// re-read through the journal lease snapshot, so a succession
/// or release by anyone wins over the remembered copy. A store
/// read failure fails closed instead of undercounting.
async fn quota_active_records(
    service: &HostedClaimService,
    scope: &TrustedScope,
    source_key: &str,
    now_unix: i64,
) -> Result<Vec<ClaimRecord>, HostedClaimError> {
    let prefix = quota_ledger_prefix(service, source_key);
    let candidates: Vec<String> = {
        let ledger_arc = quota_ledger();
        let mut ledger = ledger_arc.lock().await;
        ledger.retain(|_, entry| entry.store.upgrade().is_some());
        ledger
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .filter_map(|key| key.rsplit('\n').next().map(str::to_string))
            .collect()
    };
    let mut active = Vec::new();
    for task_id in candidates {
        if let Some(record) = lease::current_record_and_lease(service, scope, &task_id, now_unix)
            .await?
            .0
        {
            active.push(record);
        }
    }
    Ok(active)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn claim(
    service: &HostedClaimService,
    context: &VerifiedContext,
    scope: &TrustedScope,
    task_id: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    observed_revision: Option<String>,
    delegation: Option<(DelegationGrant, VerifiedContext)>,
    session: Option<&WorkSession>,
) -> Result<ClaimRecord, HostedClaimError> {
    let _process_serial = HOSTED_CLAIM_SERIAL
        .get_or_init(|| Arc::new(Mutex::new(())))
        .lock()
        .await;
    let _serial = service.claim_lock.lock().await;
    let principal = claim_principal(context)?;
    let (grant, delegator_may) = service
        .verify_claim_authority(context, scope, task_id, now_unix, &delegation)
        .await?;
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
    let (existing, expected_lease) =
        lease::current_record_and_lease(service, scope, task_id, now_unix).await?;
    // A journal lease with unknown expiry (0: legacy rows) never
    // admits a different holder when the effective record comes
    // from the journal. The in-process registry may only supply
    // a known expiry or release when its record coincides with
    // the journal lease in generation and holder; a stale key
    // left over from an earlier generation of this same
    // principal must never bypass the guard against the current
    // holder. The holder itself may reclaim an active lease
    // (adoption resumes the journal generation); a released
    // tombstone instead succeeds to the next generation through
    // decide_claim, and an unresolved operation still
    // quarantines via decide_claim.
    let registry_matches_journal = {
        let registry = service.registry.lock().await;
        registry
            .get(&HostedClaimService::registry_key(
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
    // Bind the verified session before the CAS (HDB-411): the
    // session executor must be the presenting principal itself,
    // and binding refuses a record already bound to another
    // session — succession goes through the authorized
    // replacement gate, never a silent rebind. A refusal here
    // happens before any lease is touched.
    let decided = match session {
        Some(session) => {
            if !session.executor_matches(&principal) {
                return Err(HostedClaimError::Claim(ClaimError::WrongHolder));
            }
            bind_claim_to_session(&decided, session, now_unix)?
        }
        None => decided,
    };
    // Quota admission (HDB-410): counted over the joint,
    // journal-reconciled grants of every instance sharing this
    // store in this process, and refused before anything is
    // persisted — a refused claim leaves no lease behind.
    // Re-claiming a scope this principal already holds is not a
    // new slot and passes even at the limit (see `check_quota`).
    if !service.quota_policy().is_unlimited() {
        let active =
            quota_active_records(service, scope, &scope.source_hrn().canonical(), now_unix).await?;
        check_quota(
            &active,
            &principal,
            &service.quota_policy(),
            now_unix,
            task_id,
        )?;
    }
    // Conditional acquisition: the store commits only if the
    // journal lease is still the snapshot this decision was
    // taken against (holder, generation, durable expiry). A
    // concurrent process that acquired first makes this call
    // lose fail-closed with Contended instead of minting a
    // second live generation. The decided expiry is persisted
    // with the lease row.
    let source_key = scope.source_hrn().canonical();
    let lease = service
        .store
        .acquire_writer(
            &source_key,
            &HostedClaimService::claim_ref(task_id),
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
    let key = HostedClaimService::registry_key(&source_key, task_id);
    service.registry.lock().await.insert(key, record.clone());
    quota_observe(service, &source_key, &record).await;
    Ok(record)
}
