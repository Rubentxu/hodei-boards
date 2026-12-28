//! Holder lease renewal (HDB-171).

use hodei_authz::VerifiedContext;
use hodei_boards_core::{decide_renew, ClaimError, ClaimRecord, ClaimToken};

use super::{claim_principal, lease, HostedClaimError, HostedClaimService};
use crate::hosted::TrustedScope;

pub(super) async fn renew(
    service: &HostedClaimService,
    context: &VerifiedContext,
    scope: &TrustedScope,
    task_id: &str,
    token: &ClaimToken,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ClaimRecord, HostedClaimError> {
    let _serial = service.claim_lock.lock().await;
    let principal = claim_principal(context)?;
    if !token.matches_principal(&principal) {
        return Err(HostedClaimError::Claim(ClaimError::WrongHolder));
    }
    if !service.authorizer.can_write_task(context, scope, task_id) {
        return Err(HostedClaimError::NotAuthorized);
    }
    let (existing, expected_lease) =
        lease::current_record_and_lease(service, scope, task_id, now_unix).await?;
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
    let lease = service
        .store
        .acquire_writer(
            &source_key,
            &HostedClaimService::claim_ref(task_id),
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
    let key = HostedClaimService::registry_key(&source_key, task_id);
    service.registry.lock().await.insert(key, record.clone());
    Ok(record)
}
