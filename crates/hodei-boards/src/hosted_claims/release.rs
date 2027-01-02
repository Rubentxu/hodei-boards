//! Claim release: the pure tombstone decision persisted as a
//! durable journal-lease release before the registry copy.

use hodei_authz::VerifiedContext;
use hodei_boards_core::{decide_release, ClaimError, ClaimRecord, ClaimToken};

use super::{claim_principal, now_unix, HostedClaimError, HostedClaimService};
use crate::hosted::TrustedScope;

pub(super) async fn release(
    service: &HostedClaimService,
    context: &VerifiedContext,
    scope: &TrustedScope,
    task_id: &str,
    token: &ClaimToken,
) -> Result<ClaimRecord, HostedClaimError> {
    let _serial = service.claim_lock.lock().await;
    let principal = claim_principal(context)?;
    if !token.matches_principal(&principal) {
        return Err(HostedClaimError::Claim(ClaimError::WrongHolder));
    }
    let source_key = scope.source_hrn().canonical();
    let now = now_unix();
    let existing = service.current_record(scope, task_id, now).await?;
    let record = decide_release(existing.as_ref(), token)?;
    // Persist the transition on the journal lease first: the
    // release must survive this process (and fence the released
    // generation in every other process) even when the same
    // holder claims again afterwards. The store stamps the
    // release only while the lease still names this writer at
    // this generation, so a release racing a successor loses
    // fail-closed and touches nothing; the registry tombstone
    // below is written only after the durable stamp lands.
    service
        .store
        .release_writer(
            &source_key,
            &HostedClaimService::claim_ref(task_id),
            &principal.subject,
            token.generation as i64,
            now,
        )
        .await?;
    let key = HostedClaimService::registry_key(&source_key, task_id);
    service.registry.lock().await.insert(key, record.clone());
    // The durable release returned this slot exactly once
    // (HDB-410): a duplicate release already refused above in
    // `decide_release` before reaching this point, so observing
    // the tombstone here can never free extra capacity.
    super::acquire::quota_observe(service, &source_key, &record).await;
    Ok(record)
}
