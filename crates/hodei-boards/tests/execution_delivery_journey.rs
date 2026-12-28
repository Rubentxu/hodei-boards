//! HDB-186 characterization of confirmed versus unknown delivery
//! over the public API only: two otherwise identical requests,
//! one delivered with its response observed and one delivered
//! with the response lost. The confirmed delivery must report
//! admitted with a current result and leave the outbox; the lost
//! one must report unknown-result (never admitted) with no
//! result, while both journal exactly one attempt. Reconciling
//! the lost one through the consumer lookup converges it to
//! admitted without any new attempt or effect. This file pins,
//! before `task_execution.rs` is split into the private
//! `dispatch`, `delivery`, `local_profile` and `demo` submodules
//! behind its facade, the visible delivery outcomes and attempt
//! counts. The refactor must keep every assertion here green
//! unchanged.

use std::sync::Arc;

use hodei_boards::task_execution::ExecutionService;
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    context_hrn, criterion_identity, CriterionBinding, CurrentBinding, DelegationGrant,
    DeliveryState, ExecutionLimits, ExecutionRequest, ExecutionRoute, ReferenceExecutor,
    VerifiedPrincipal, EXECUTION_ACTION, EXECUTION_SCHEMA_VERSION, PRINCIPAL_SERVICE_ACCOUNT,
    PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{OperationStore, SqliteOperationStore};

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

fn sample_request(id: &str) -> ExecutionRequest {
    let text = "Criterion holds";
    ExecutionRequest {
        schema_version: EXECUTION_SCHEMA_VERSION.to_string(),
        request_id: id.to_string(),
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
            max_deliveries: 5,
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

fn service() -> (ExecutionService, Arc<SqliteOperationStore>) {
    let store = Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let source = context_hrn("acme", "BacklogSource", "home-repo").expect("source hrn");
    let service =
        ExecutionService::new(store.clone() as Arc<dyn OperationStore>, source).expect("service");
    (service, store)
}

#[tokio::test]
async fn confirmed_and_unknown_deliveries_report_their_true_state() {
    let (service, _store) = service();
    let confirmed = sample_request("exec-hdb186-confirmed");
    let unknown = sample_request("exec-hdb186-unknown");
    service
        .issue(&confirmed, true, NOW)
        .await
        .expect("issue confirmed");
    service
        .issue(&unknown, true, NOW)
        .await
        .expect("issue unknown");
    let current = current_for(&confirmed);
    assert_eq!(
        service.pending_requests().await.expect("pending"),
        vec![
            "exec-hdb186-confirmed".to_string(),
            "exec-hdb186-unknown".to_string(),
        ]
    );

    // Confirmed delivery: the destination answered, so the
    // delivery reports admitted with a current result and the
    // outbox row leaves the pending set.
    let mut harness = ReferenceExecutor::new();
    let confirmed_report = service
        .deliver(
            "exec-hdb186-confirmed",
            &mut harness,
            &current,
            true,
            NOW,
            false,
        )
        .await
        .expect("deliver confirmed");
    assert!(!confirmed_report.response_lost);
    assert_eq!(confirmed_report.attempt, 1);
    assert_eq!(confirmed_report.verdicts.len(), 2);
    assert!(confirmed_report
        .verdicts
        .iter()
        .all(|verdict| verdict.verdict == "current"));
    let confirmed_projection = service
        .projection("exec-hdb186-confirmed", &current, true, NOW)
        .await
        .expect("projection confirmed");
    assert_eq!(confirmed_projection.state, "admitted");
    assert_eq!(confirmed_projection.delivery_state, DeliveryState::Admitted);
    assert!(!confirmed_projection.unknown_result);
    assert_eq!(confirmed_projection.delivery_attempts, 1);
    assert_eq!(confirmed_projection.receipts.len(), 2);
    assert_eq!(
        confirmed_projection
            .current_result
            .expect("current result")
            .sequence,
        2
    );
    assert_eq!(
        service.pending_requests().await.expect("pending"),
        vec!["exec-hdb186-unknown".to_string()]
    );

    // Unconfirmed delivery: the consumer ran but its response was
    // lost, so the delivery reports unknown-result (never
    // admitted), accredits no result and stays pending, with the
    // same single journaled attempt as the confirmed one.
    let unknown_report = service
        .deliver(
            "exec-hdb186-unknown",
            &mut harness,
            &current,
            true,
            NOW,
            true,
        )
        .await
        .expect("deliver unknown");
    assert!(unknown_report.response_lost);
    assert_eq!(unknown_report.attempt, 1);
    assert!(unknown_report.verdicts.is_empty());
    let unknown_projection = service
        .projection("exec-hdb186-unknown", &current, true, NOW)
        .await
        .expect("projection unknown");
    assert_eq!(unknown_projection.state, "unknown-result");
    assert_ne!(unknown_projection.state, "admitted");
    assert_eq!(unknown_projection.delivery_state, DeliveryState::Pending);
    assert!(unknown_projection.unknown_result);
    assert!(unknown_projection.current_result.is_none());
    assert!(unknown_projection.receipts.is_empty());
    assert_eq!(
        unknown_projection.delivery_attempts,
        confirmed_projection.delivery_attempts
    );
    assert_eq!(unknown_projection.delivery_attempts, 1);
    assert_eq!(
        service.pending_requests().await.expect("pending"),
        vec!["exec-hdb186-unknown".to_string()]
    );
    assert_eq!(harness.delivery_count("exec-hdb186-unknown"), 1);
    assert_eq!(harness.effect_count("exec-hdb186-unknown"), 1);
    assert_eq!(harness.delivery_count("exec-hdb186-confirmed"), 1);
    assert_eq!(harness.effect_count("exec-hdb186-confirmed"), 1);

    // Reconciliation converges the unknown delivery to admitted
    // through the consumer lookup alone: no new attempt, no new
    // effect, and the attempt count stays coherent at one.
    let reconciled = service
        .reconcile("exec-hdb186-unknown", &harness, &current, true, NOW)
        .await
        .expect("reconcile unknown");
    assert!(reconciled.reconciled);
    assert_eq!(reconciled.verdicts.len(), 2);
    assert!(reconciled
        .verdicts
        .iter()
        .all(|verdict| verdict.verdict == "current"));
    let converged = service
        .projection("exec-hdb186-unknown", &current, true, NOW)
        .await
        .expect("projection converged");
    assert_eq!(converged.state, "admitted");
    assert!(!converged.unknown_result);
    assert_eq!(converged.delivery_attempts, 1);
    assert!(converged.current_result.is_some());
    assert_eq!(harness.delivery_count("exec-hdb186-unknown"), 1);
    assert_eq!(harness.effect_count("exec-hdb186-unknown"), 1);
    assert!(service
        .pending_requests()
        .await
        .expect("pending converged")
        .is_empty());
}
