//! Recoverable-journey helpers: provisional intentions, adoption and confirmation (HDB-171).

use hodei_authz::VerifiedContext;
use hodei_boards_core::{ClaimError, VerifiedPrincipal as ClaimPrincipal};
use hodei_boards_store::{
    payload_hash, ConfirmOperation, OpStoreError, OperationRecord, OperationState, SourceProfile,
};

use super::{
    claim_principal, ClaimOperationOutcome, HostedClaimError, HostedClaimService,
    ProvisionalClaimIntent,
};
use crate::hosted::TrustedScope;

#[allow(clippy::too_many_arguments)]
pub(super) async fn provisional_intent(
    service: &HostedClaimService,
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
    service
        .verify_claim_authority(context, scope, task_id, now_unix, &None)
        .await?;
    service
        .register_provisional(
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

pub(super) async fn provisional(
    service: &HostedClaimService,
    scope: &TrustedScope,
    task_id: &str,
    operation_key: &str,
) -> Option<ProvisionalClaimIntent> {
    service
        .provisional
        .lock()
        .await
        .get(&HostedClaimService::provisional_key(
            &scope.source_hrn().canonical(),
            task_id,
            operation_key,
        ))
        .cloned()
}

pub(super) async fn discard_provisional(
    service: &HostedClaimService,
    scope: &TrustedScope,
    task_id: &str,
    operation_key: &str,
) {
    service
        .provisional
        .lock()
        .await
        .remove(&HostedClaimService::provisional_key(
            &scope.source_hrn().canonical(),
            task_id,
            operation_key,
        ));
}

/// Validates an existing journal operation against this claim
/// journey (source, claim ref, writer, profile, draft hash).
/// A mismatch is an identity error: a semantic change under
/// the same key requires a new operation identity.
pub(super) fn check_claim_operation_identity(
    existing: &OperationRecord,
    source_key: &str,
    task_id: &str,
    principal: &ClaimPrincipal,
    draft: &[u8],
) -> Result<(), HostedClaimError> {
    let same = existing.source_key == source_key
        && existing.ref_name == HostedClaimService::claim_ref(task_id)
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
pub(super) async fn adopt_existing_operation(
    service: &HostedClaimService,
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
            let current = service.current_record(scope, task_id, now_unix).await?;
            current.filter(|record| record.generation == generation)
        }
    };
    if existing.state == OperationState::Confirmed && record.is_none() {
        // The operation landed, but its generation no longer
        // holds: adopting it as a live claim would resurrect
        // a fenced token. Fail closed instead.
        let current_generation = service
            .current_record(scope, task_id, now_unix)
            .await?
            .map_or(0, |record| record.generation);
        return Err(HostedClaimError::Claim(ClaimError::StaleGeneration {
            current: current_generation,
            presented: generation,
        }));
    }
    let draft = match service.store.queued(operation_key).await {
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

pub(super) async fn confirm_claim_operation(
    service: &HostedClaimService,
    context: &VerifiedContext,
    scope: &TrustedScope,
    task_id: &str,
    operation_key: &str,
    confirmed_commit: &str,
    confirmed_ref_value: &str,
    now_unix: i64,
) -> Result<OperationRecord, HostedClaimError> {
    HostedClaimService::check_operation_key(operation_key)?;
    let principal = claim_principal(context)?;
    if principal.account.as_deref() != Some(scope.account()) {
        return Err(HostedClaimError::NotFound);
    }
    // Authority is revalidated at confirmation time: write
    // authority revoked after prepare must not confirm.
    if !service.authorizer.can_write_task(context, scope, task_id) {
        return Err(HostedClaimError::NotAuthorized);
    }
    let source_key = scope.source_hrn().canonical();
    let operation = service
        .store
        .get(operation_key)
        .await?
        .ok_or(HostedClaimError::Claim(ClaimError::InvalidInput(
            "operation key",
        )))?;
    if operation.source_key != source_key
        || operation.ref_name != HostedClaimService::claim_ref(task_id)
        || operation.writer_id != principal.subject
        || operation.profile != SourceProfile::ServiceManaged
    {
        return Err(HostedClaimError::Claim(ClaimError::InvalidInput(
            "operation identity",
        )));
    }
    let current = service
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
    let confirmed = service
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
