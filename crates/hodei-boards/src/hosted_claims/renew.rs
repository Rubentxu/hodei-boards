//! Holder lease renewal with per-operation authorization
//! (HDB-171 acquisition shape, HDB-411 verification).

use hodei_authz::VerifiedContext;
use hodei_boards_core::{
    authorize_operation, decide_renew_with_session, ClaimError, ClaimRecord, ClaimToken,
    DelegationAuditRecord, DelegationGrant, OperationAuthorization, WorkSession,
    PROVIDER_HOSTED_SQL,
};

use super::{
    claim_principal, lease, BatchRenewalOutcome, BatchRenewalReport, BatchRenewalRequest,
    HostedClaimError, HostedClaimService,
};
use crate::hosted::TrustedScope;

/// Renews after intersecting current permissions (see
/// `HostedClaimService::renew_authorized`). The facade's legacy
/// `renew` calls this with no session and no delegation, which
/// preserves the direct-authority-only shape for unbound records.
#[allow(clippy::too_many_arguments)]
pub(super) async fn renew_authorized(
    service: &HostedClaimService,
    context: &VerifiedContext,
    scope: &TrustedScope,
    task_id: &str,
    token: &ClaimToken,
    session: Option<&WorkSession>,
    delegation: Option<(DelegationGrant, VerifiedContext)>,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<(ClaimRecord, DelegationAuditRecord), HostedClaimError> {
    let _serial = service.claim_lock.lock().await;
    let principal = claim_principal(context)?;
    if !token.matches_principal(&principal) {
        return Err(HostedClaimError::Claim(ClaimError::WrongHolder));
    }
    if principal.account.as_deref() != Some(scope.account()) {
        return Err(HostedClaimError::NotFound);
    }
    let direct_may = service.authorizer.can_write_task(context, scope, task_id);
    let (grant, delegator_may) = match &delegation {
        Some((grant, delegator_context)) => (
            Some(grant),
            service.delegation_delegator_may(grant, delegator_context, scope, task_id)?,
        ),
        None => (None, false),
    };
    if grant.is_none() && !direct_may {
        return Err(HostedClaimError::NotAuthorized);
    }
    // Re-intersect vigencia at operation time (HDB-411): an
    // expired or revoked grant, or a lapsed delegator authority,
    // refuses here — before any lease snapshot is read for
    // mutation — so the refusal writes nothing.
    let snapshot = service.revoked_grants_snapshot().await;
    let audit = authorize_operation(&OperationAuthorization {
        provider: PROVIDER_HOSTED_SQL,
        principal: &principal,
        grant,
        delegator_may,
        direct_may,
        revoked_grant_ids: &snapshot,
        action: "claim",
        resource_scope: task_id,
        now_unix,
        session_id: session
            .map(|session| session.session_id.as_str())
            .or(token.session_id.as_deref()),
        review_author: None,
    })?;
    let (existing, expected_lease) =
        lease::current_record_and_lease(service, scope, task_id, now_unix).await?;
    let record =
        decide_renew_with_session(existing.as_ref(), token, session, lease_ttl_secs, now_unix)?;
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
    Ok((record, audit))
}

/// Batch form of the legacy direct renewal (see
/// `HostedClaimService::renew_batch`). Items run sequentially
/// in request order, each re-authorized and re-decided through
/// the single-item path at the same server instant: a refusal
/// is captured per item and never rolls back renewals already
/// persisted, and the refused reservation is left untouched.
/// The current snapshot is read back after a refusal only so
/// lease expiry stays reportable; a failed read omits it
/// instead of masking the original refusal.
#[allow(clippy::too_many_arguments)]
pub(super) async fn renew_batch(
    service: &HostedClaimService,
    context: &VerifiedContext,
    scope: &TrustedScope,
    requests: &[BatchRenewalRequest],
    lease_ttl_secs: i64,
    server_now_unix: i64,
) -> BatchRenewalReport {
    let mut outcomes = Vec::with_capacity(requests.len());
    for request in requests {
        let outcome = match service
            .renew(
                context,
                scope,
                &request.task_id,
                &request.token,
                lease_ttl_secs,
                server_now_unix,
            )
            .await
        {
            Ok(record) => BatchRenewalOutcome {
                task_id: request.task_id.clone(),
                renewed: Some(record),
                error: None,
                current: None,
            },
            Err(error) => {
                let current = service
                    .current_record(scope, &request.task_id, server_now_unix)
                    .await
                    .ok()
                    .flatten();
                BatchRenewalOutcome {
                    task_id: request.task_id.clone(),
                    renewed: None,
                    error: Some(error),
                    current,
                }
            }
        };
        outcomes.push(outcome);
    }
    BatchRenewalReport {
        server_now_unix,
        outcomes,
    }
}
