//! Characterization of the partial-receipt journey through the
//! public core API only (HDB-183).
//!
//! A partial result receipt — one that reports an outcome but
//! carries no associated run — must classify as malformed and never
//! as an accepted current result, however faithful its identity
//! echo and however passing its outcome. The same holds for an
//! admitted receipt stripped of every execution link. These
//! outcomes are pinned here so the private-module extraction of
//! the request contract and the reference executor keeps them
//! equivalent.

use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    criterion_identity, CriterionBinding, CurrentBinding, DelegationGrant, ExecutionError,
    ExecutionLimits, ExecutionRequest, ExecutionResult, ExecutionRoute, ReceiptRejectionCode,
    ReceiptVerdict, ReferenceExecutor, VerifiedPrincipal, EXECUTION_ACTION,
    EXECUTION_SCHEMA_VERSION, PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
};

const NOW: i64 = 1_900_000_000;
const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn requester() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:User/alice".to_string(),
        kind: PRINCIPAL_USER.to_string(),
        account: Some("acme".to_string()),
    }
}

fn effective() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:ServiceAccount/runner".to_string(),
        kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        account: Some("acme".to_string()),
    }
}

fn delegation() -> DelegationGrant {
    DelegationGrant {
        grant_id: "grant-1".to_string(),
        executor_subject: effective().subject.clone(),
        executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        executor_account: Some("acme".to_string()),
        delegator_subject: requester().subject.clone(),
        delegator_kind: PRINCIPAL_USER.to_string(),
        delegator_account: Some("acme".to_string()),
        account: "acme".to_string(),
        actions: vec![EXECUTION_ACTION.to_string()],
        resources: vec!["HDB-1".to_string()],
        expires_at_unix: NOW + 3600,
    }
}

fn sample_request() -> ExecutionRequest {
    let text = "Criterion holds";
    ExecutionRequest {
        schema_version: EXECUTION_SCHEMA_VERSION.to_string(),
        request_id: "exec-partial-1".to_string(),
        provider: PROVIDER_HOSTED_SQL.to_string(),
        identity: TaskIdentity {
            account: "acme".to_string(),
            source_id: "home-repo".to_string(),
            task_id: "HDB-1".to_string(),
            incarnation: Some("inc-1".to_string()),
        },
        task_revision: REVISION.to_string(),
        criterion: CriterionBinding {
            criterion_hash: criterion_identity(text),
            criterion_text: text.to_string(),
            criterion_index: Some(1),
        },
        requester: requester(),
        effective_actor: effective(),
        delegation: Some(delegation()),
        route: ExecutionRoute::ReferenceHarness,
        destination: "reference-harness".to_string(),
        limits: ExecutionLimits {
            max_deliveries: 3,
            deadline_unix: NOW + 3600,
        },
        work_order_ref: None,
        context_capsule_id: None,
        issued_at_unix: NOW,
    }
}

fn current_for(request: &ExecutionRequest) -> CurrentBinding {
    CurrentBinding::new(
        REVISION,
        Some("inc-1".to_string()),
        vec![request.criterion.criterion_hash.clone()],
    )
}

#[test]
fn intact_result_receipt_is_current_control() {
    let request = sample_request();
    let mut harness = ReferenceExecutor::new();
    let receipts = harness.consume(&request, true, 1, NOW);
    let result = &receipts[1];
    result.validate().expect("intact result receipt validates");
    assert_eq!(
        hodei_boards_core::evaluate_receipt(&request, result, &current_for(&request), true, NOW),
        Ok(ReceiptVerdict::Current)
    );
}

#[test]
fn result_receipt_without_run_is_malformed_and_never_accepted() {
    let request = sample_request();
    let mut harness = ReferenceExecutor::new();
    let mut receipts = harness.consume(&request, true, 1, NOW);
    // Partial receipt: the passing outcome survives intact, only
    // the associated run is missing.
    receipts[1].run_ref = None;
    assert_eq!(receipts[1].result, Some(ExecutionResult::Pass));
    assert_eq!(
        receipts[1].validate(),
        Err(ExecutionError::InvalidField("runRef"))
    );
    assert_eq!(
        hodei_boards_core::evaluate_receipt(
            &request,
            &receipts[1],
            &current_for(&request),
            true,
            NOW
        ),
        Err(ReceiptRejectionCode::Malformed)
    );
}

#[test]
fn admitted_receipt_without_execution_link_is_malformed_and_never_accepted() {
    let request = sample_request();
    let mut harness = ReferenceExecutor::new();
    let mut receipts = harness.consume(&request, true, 1, NOW);
    receipts[0].run_ref = None;
    assert_eq!(
        receipts[0].validate(),
        Err(ExecutionError::InvalidField("workOrderRef"))
    );
    assert_eq!(
        hodei_boards_core::evaluate_receipt(
            &request,
            &receipts[0],
            &current_for(&request),
            true,
            NOW
        ),
        Err(ReceiptRejectionCode::Malformed)
    );
}

#[test]
fn result_receipt_without_outcome_is_malformed_and_never_accepted() {
    let request = sample_request();
    let mut harness = ReferenceExecutor::new();
    let mut receipts = harness.consume(&request, true, 1, NOW);
    receipts[1].result = None;
    assert_eq!(
        receipts[1].validate(),
        Err(ExecutionError::InvalidField("result"))
    );
    assert_eq!(
        hodei_boards_core::evaluate_receipt(
            &request,
            &receipts[1],
            &current_for(&request),
            true,
            NOW
        ),
        Err(ReceiptRejectionCode::Malformed)
    );
}
