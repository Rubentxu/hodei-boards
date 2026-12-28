//! Claim release and its registry tombstone (HDB-171).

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
    let existing = service.current_record(scope, task_id, now_unix()).await?;
    let record = decide_release(existing.as_ref(), token)?;
    let key = HostedClaimService::registry_key(&source_key, task_id);
    service.registry.lock().await.insert(key, record.clone());
    Ok(record)
}
