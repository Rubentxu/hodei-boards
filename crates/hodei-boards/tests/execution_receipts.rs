//! HDB-35 (INT-01) integration: durable execution outbox over the
//! HST-02 journal, deterministic reference consumer, idempotent
//! receipts, lost-response reconciliation, oracle-free cross-scope
//! rejection, and the CLI demo never touching the task file.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_execution::{
    ExecutionService, ExecutionServiceError, EXECUTION_OUTBOX_ACTION, RECEIPT_PROBE_LIMIT,
};
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    context_hrn, criterion_identity, CriterionBinding, CurrentBinding, DelegationGrant,
    ExecutionLimits, ExecutionReceipt, ExecutionRequest, ExecutionRoute, ReceiptKind,
    ReceiptRejectionCode, ReferenceExecutor, RunRef, VerifiedPrincipal, WorkOrderRef,
    EXECUTION_ACTION, EXECUTION_RECEIPT_SCHEMA_VERSION, EXECUTION_SCHEMA_VERSION,
    MAX_RECEIPT_SEQUENCE, PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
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
async fn issue_replays_idempotently_and_conflicts_on_different_content() {
    let (service, store) = service();
    let request = sample_request("exec-issue");
    let first = service.issue(&request, true, NOW).await.expect("issue");
    assert!(!first.replayed);
    let second = service.issue(&request, true, NOW).await.expect("replay");
    assert!(second.replayed);
    assert_eq!(second.request, request);
    assert_eq!(service.pending_requests().await.expect("pending").len(), 1);
    let stored = service
        .read_request("exec-issue")
        .await
        .expect("read")
        .expect("present");
    assert_eq!(stored, request);
    // The journal operation is confirmed (operational request confirmed).
    let record = store
        .get("exec-request:exec-issue")
        .await
        .expect("get")
        .expect("record");
    assert_eq!(record.state.to_string(), "confirmed");
    assert_eq!(record.confirmed_ref_value.as_deref(), Some(REVISION));
    // Same identity, different criterion: conflict, never replacement.
    let mut tampered = request.clone();
    tampered.criterion = CriterionBinding {
        criterion_hash: criterion_identity("Other criterion"),
        criterion_text: "Other criterion".to_string(),
        criterion_index: Some(1),
    };
    let error = service
        .issue(&tampered, true, NOW)
        .await
        .expect_err("conflict");
    assert!(matches!(
        error,
        ExecutionServiceError::PayloadMismatch { .. }
    ));
    assert_eq!(service.pending_requests().await.expect("pending").len(), 1);
    let _ = EXECUTION_OUTBOX_ACTION;
}

#[tokio::test]
async fn duplicate_delivery_keeps_receipts_unique_and_effects_single() {
    let (service, _store) = service();
    let request = sample_request("exec-dup");
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut harness = ReferenceExecutor::new();
    let first = service
        .deliver("exec-dup", &mut harness, &current, true, NOW, false)
        .await
        .expect("deliver 1");
    assert_eq!(first.attempt, 1);
    assert!(first.verdicts.iter().all(|v| v.verdict == "current"));
    assert!(service
        .pending_requests()
        .await
        .expect("pending")
        .is_empty());
    let second = service
        .deliver("exec-dup", &mut harness, &current, true, NOW, false)
        .await
        .expect("deliver 2");
    assert_eq!(second.attempt, 2);
    assert!(second.verdicts.iter().all(|v| v.verdict == "duplicate"));
    let projection = service
        .projection("exec-dup", &current, true, NOW)
        .await
        .expect("projection");
    assert_eq!(projection.state, "admitted");
    assert_eq!(projection.receipts.len(), 2);
    assert_eq!(projection.delivery_attempts, 2);
    assert_eq!(harness.delivery_count("exec-dup"), 2);
    assert_eq!(harness.effect_count("exec-dup"), 1);
    assert_eq!(
        projection.current_result.expect("result").request_id,
        "exec-dup"
    );
}

#[tokio::test]
async fn lost_response_reads_unknown_and_reconciles_without_reemit() {
    let (service, _store) = service();
    let request = sample_request("exec-lost");
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut harness = ReferenceExecutor::new();
    let report = service
        .deliver("exec-lost", &mut harness, &current, true, NOW, true)
        .await
        .expect("deliver lost");
    assert!(report.response_lost);
    let lost = service
        .projection("exec-lost", &current, true, NOW)
        .await
        .expect("projection");
    assert_eq!(lost.state, "unknown-result");
    assert!(lost.unknown_result);
    assert!(lost.current_result.is_none());
    assert_eq!(service.pending_requests().await.expect("pending").len(), 1);
    let reconciled = service
        .reconcile("exec-lost", &harness, &current, true, NOW)
        .await
        .expect("reconcile");
    assert!(reconciled.reconciled);
    assert_eq!(reconciled.verdicts.len(), 2);
    let after = service
        .projection("exec-lost", &current, true, NOW)
        .await
        .expect("projection");
    assert_eq!(after.state, "admitted");
    assert_eq!(after.delivery_attempts, 1);
    assert_eq!(harness.delivery_count("exec-lost"), 1);
    assert_eq!(harness.effect_count("exec-lost"), 1);
    // A second reconcile is a no-op observation, never a delivery.
    let again = service
        .reconcile("exec-lost", &harness, &current, true, NOW)
        .await
        .expect("reconcile again");
    assert!(again.reconciled && again.verdicts.is_empty());
    assert_eq!(harness.delivery_count("exec-lost"), 1);
    // Unknown request: generic not-found, no oracle.
    let missing = service
        .reconcile("exec-nope", &harness, &current, true, NOW)
        .await
        .expect_err("missing");
    assert_eq!(missing, ExecutionServiceError::NotFound);
}

#[tokio::test]
async fn out_of_order_and_duplicate_receipts_associate_once() {
    let (service, _store) = service();
    let request = sample_request("exec-ooo");
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut harness = ReferenceExecutor::new();
    let minted = harness.consume(&request, true, 1, NOW);
    for receipt in minted.iter().rev() {
        let outcome = service
            .ingest_receipt("exec-ooo", receipt, &current, true, NOW)
            .await
            .expect("ingest");
        assert_eq!(outcome.verdict, "current");
    }
    let duplicate = service
        .ingest_receipt("exec-ooo", &minted[1], &current, true, NOW)
        .await
        .expect("duplicate ingest");
    assert_eq!(duplicate.verdict, "duplicate");
    let projection = service
        .projection("exec-ooo", &current, true, NOW)
        .await
        .expect("projection");
    assert_eq!(projection.receipts.len(), 2);
    assert_eq!(
        projection.current_result.as_ref().expect("result").sequence,
        2
    );
    assert_eq!(projection.state, "admitted");
}

#[tokio::test]
async fn cross_scope_receipts_are_rejected_without_oracles() {
    let (service, _store) = service();
    let request = sample_request("exec-scope");
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut harness = ReferenceExecutor::new();
    let minted = harness.consume(&request, true, 1, NOW);
    let genuine = minted[1].clone();
    service
        .ingest_receipt("exec-scope", &genuine, &current, true, NOW)
        .await
        .expect("genuine");

    let mut cases: Vec<ExecutionReceipt> = Vec::new();
    let mut by_tenant = genuine.clone();
    by_tenant.identity.account = "tenant-a".to_string();
    cases.push(by_tenant);
    let mut by_tenant_b = genuine.clone();
    by_tenant_b.identity.account = "tenant-b".to_string();
    cases.push(by_tenant_b);
    let mut by_source = genuine.clone();
    by_source.identity.source_id = "other-repo".to_string();
    cases.push(by_source);
    let mut by_incarnation = genuine.clone();
    by_incarnation.identity.incarnation = Some("inc-9".to_string());
    cases.push(by_incarnation);
    let mut by_task = genuine.clone();
    by_task.identity.task_id = "HDB-9".to_string();
    cases.push(by_task);
    let mut by_revision = genuine.clone();
    by_revision.task_revision =
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string();
    cases.push(by_revision);
    let mut by_criterion = genuine.clone();
    by_criterion.criterion_hash = criterion_identity("Foreign criterion");
    cases.push(by_criterion);
    let mut by_requester = genuine.clone();
    by_requester.requester = VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:User/mallory".to_string(),
        kind: PRINCIPAL_USER.to_string(),
        account: Some("acme".to_string()),
    };
    cases.push(by_requester);

    let mut errors = Vec::new();
    for forged in &cases {
        let mut forged = forged.clone();
        forged.receipt_id = format!("{}-forged", forged.receipt_id);
        // Distinct sequence space is not needed: binding fails first.
        let error = service
            .ingest_receipt("exec-scope", &forged, &current, true, NOW)
            .await
            .expect_err("cross-scope rejected");
        errors.push(error);
    }
    assert!(
        errors.iter().all(|e| *e == errors[0]),
        "all binding errors identical: {errors:?}"
    );
    assert_eq!(
        errors[0],
        ExecutionServiceError::ReceiptRejected {
            code: ReceiptRejectionCode::BindingMismatch
        }
    );

    let mut by_actor = genuine.clone();
    by_actor.issuer = VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:ServiceAccount/intruder".to_string(),
        kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        account: Some("acme".to_string()),
    };
    by_actor.receipt_id = format!("{}-actor", by_actor.receipt_id);
    let actor_error = service
        .ingest_receipt("exec-scope", &by_actor, &current, true, NOW)
        .await
        .expect_err("foreign actor rejected");
    assert_eq!(
        actor_error,
        ExecutionServiceError::ReceiptRejected {
            code: ReceiptRejectionCode::ActorMismatch
        }
    );

    // Delegation echo removed: actor binding fails too.
    let mut no_delegation = genuine.clone();
    no_delegation.delegation = None;
    no_delegation.receipt_id = format!("{}-nodeleg", no_delegation.receipt_id);
    let deleg_error = service
        .ingest_receipt("exec-scope", &no_delegation, &current, true, NOW)
        .await
        .expect_err("delegation echo required");
    assert_eq!(deleg_error, actor_error);

    // The genuine association is untouched by every forgery.
    let projection = service
        .projection("exec-scope", &current, true, NOW)
        .await
        .expect("projection");
    assert_eq!(projection.receipts.len(), 1);
    assert!(projection.current_result.is_some());
}

#[tokio::test]
async fn moved_revision_keeps_history_and_accredits_nothing_current() {
    let (service, _store) = service();
    let request = sample_request("exec-stale");
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut harness = ReferenceExecutor::new();
    service
        .deliver("exec-stale", &mut harness, &current, true, NOW, false)
        .await
        .expect("deliver");
    let moved = CurrentBinding::new(
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        Some("inc-1".to_string()),
        current.criterion_hashes.clone(),
    );
    let stale = service
        .projection("exec-stale", &moved, true, NOW)
        .await
        .expect("projection");
    assert!(stale.current_result.is_none());
    assert_eq!(stale.state, "admitted");
    assert!(stale.receipts.iter().all(|r| r.verdict == "historical"));
    // Edited criterion: also history only.
    let edited = CurrentBinding::new(REVISION, Some("inc-1".to_string()), vec![]);
    let edited_projection = service
        .projection("exec-stale", &edited, true, NOW)
        .await
        .expect("projection");
    assert!(edited_projection.current_result.is_none());
}

#[tokio::test]
async fn factory_linkage_and_receipt_attribution_stay_distinct() {
    let (service, _store) = service();
    let mut request = sample_request("exec-factory");
    request.route = ExecutionRoute::Factory;
    request.destination = "factory".to_string();
    request.work_order_ref = Some(WorkOrderRef::factory("wo-42"));
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let admitted = ExecutionReceipt {
        schema_version: EXECUTION_RECEIPT_SCHEMA_VERSION.to_string(),
        receipt_id: "exec-factory:receipt:1".to_string(),
        request_id: "exec-factory".to_string(),
        sequence: 1,
        kind: ReceiptKind::Admitted,
        identity: request.identity.clone(),
        task_revision: REVISION.to_string(),
        criterion_hash: request.criterion.criterion_hash.clone(),
        requester: requester(),
        issuer: effective(),
        delegation: Some(delegation()),
        work_order_ref: Some(WorkOrderRef::factory("wo-42")),
        run_ref: Some(RunRef {
            run_id: "run:factory:7".to_string(),
            runtime: "factory".to_string(),
        }),
        result: None,
        reason: None,
        delivery_attempt: 1,
        issued_at_unix: NOW,
    };
    let result_receipt = ExecutionReceipt {
        result: Some(hodei_boards_core::ExecutionResult::Pass),
        ..admitted.clone()
    };
    let mut result_receipt = result_receipt;
    result_receipt.kind = ReceiptKind::Result;
    result_receipt.receipt_id = "exec-factory:receipt:2".to_string();
    result_receipt.sequence = 2;
    service
        .ingest_receipt("exec-factory", &admitted, &current, true, NOW)
        .await
        .expect("admitted");
    service
        .ingest_receipt("exec-factory", &result_receipt, &current, true, NOW)
        .await
        .expect("result");
    let projection = service
        .projection("exec-factory", &current, true, NOW)
        .await
        .expect("projection");
    let current_result = projection.current_result.expect("current result");
    // AC6: requester, effective actor, grant, work order and run
    // remain distinct references on the stored receipt.
    assert_eq!(current_result.requester, requester());
    assert_ne!(
        current_result.requester.subject,
        current_result.issuer.subject
    );
    assert_eq!(current_result.issuer, effective());
    assert_eq!(
        current_result.delegation.as_ref().expect("grant").grant_id,
        "grant-1"
    );
    assert_eq!(
        current_result
            .work_order_ref
            .as_ref()
            .expect("work order")
            .ref_id,
        "wo-42"
    );
    assert_eq!(
        current_result.run_ref.as_ref().expect("run").run_id,
        "run:factory:7"
    );
    assert_ne!(current_result.issuer.subject, "wo-42");
    assert_eq!(projection.work_order_ref.expect("linked").ref_id, "wo-42");
    assert_eq!(projection.run_ref.expect("run").run_id, "run:factory:7");
    // A different work-order echo is a binding mismatch.
    let mut wrong_order = result_receipt;
    wrong_order.work_order_ref = Some(WorkOrderRef::factory("wo-other"));
    wrong_order.receipt_id = "exec-factory:receipt:3".to_string();
    wrong_order.sequence = 3;
    let error = service
        .ingest_receipt("exec-factory", &wrong_order, &current, true, NOW)
        .await
        .expect_err("foreign work order");
    assert_eq!(
        error,
        ExecutionServiceError::ReceiptRejected {
            code: ReceiptRejectionCode::BindingMismatch
        }
    );
}

#[tokio::test]
async fn delegation_and_limits_fail_closed() {
    let (service, _store) = service();
    let request = sample_request("exec-deleg");
    // delegator_may=false: issue refuses before any journal write.
    let denied = service
        .issue(&request, false, NOW)
        .await
        .expect_err("denied");
    assert!(matches!(
        denied,
        ExecutionServiceError::Contract(hodei_boards_core::ExecutionError::DelegationDenied(_))
    ));
    assert!(service
        .pending_requests()
        .await
        .expect("pending")
        .is_empty());
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut harness = ReferenceExecutor::new();
    // After one delivery the delegated receipts verify only while
    // the delegator authority judgement holds.
    service
        .deliver("exec-deleg", &mut harness, &current, true, NOW, false)
        .await
        .expect("deliver");
    let unverified = service
        .projection("exec-deleg", &current, false, NOW)
        .await
        .expect("projection");
    assert!(unverified.current_result.is_none());
    assert!(unverified
        .receipts
        .iter()
        .all(|r| r.verdict == "unverifiable"));

    // Delivery budget and deadline.
    let mut limited = sample_request("exec-limited");
    limited.limits.max_deliveries = 1;
    limited.delegation = None;
    service.issue(&limited, false, NOW).await.expect("issue");
    let limited_current = current_for(&limited);
    let mut harness = ReferenceExecutor::new();
    service
        .deliver(
            "exec-limited",
            &mut harness,
            &limited_current,
            false,
            NOW,
            false,
        )
        .await
        .expect("first");
    let exhausted = service
        .deliver(
            "exec-limited",
            &mut harness,
            &limited_current,
            false,
            NOW,
            false,
        )
        .await
        .expect_err("budget exhausted");
    assert_eq!(exhausted, ExecutionServiceError::DeliveriesExhausted);

    let mut late = sample_request("exec-late");
    late.delegation = None;
    late.limits.deadline_unix = NOW + 10;
    service.issue(&late, false, NOW).await.expect("issue");
    let late_current = current_for(&late);
    let past = service
        .deliver(
            "exec-late",
            &mut harness,
            &late_current,
            false,
            NOW + 11,
            false,
        )
        .await
        .expect_err("deadline");
    assert_eq!(past, ExecutionServiceError::DeadlineExceeded);
}

#[tokio::test]
async fn invented_work_order_on_reference_route_is_rejected() {
    let (service, _store) = service();
    let request = sample_request("exec-wo-invent");
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut harness = ReferenceExecutor::new();
    let minted = harness.consume(&request, true, 1, NOW);
    let mut forged = minted[1].clone();
    forged.work_order_ref = Some(WorkOrderRef::factory("wo-fake-factory-never-admitted"));
    let error = service
        .ingest_receipt("exec-wo-invent", &forged, &current, true, NOW)
        .await
        .expect_err("invented work order rejected");
    assert_eq!(
        error,
        ExecutionServiceError::ReceiptRejected {
            code: ReceiptRejectionCode::BindingMismatch
        }
    );
    let projection = service
        .projection("exec-wo-invent", &current, true, NOW)
        .await
        .expect("projection");
    assert!(projection.current_result.is_none());
    assert!(projection.work_order_ref.is_none());
    assert!(projection.receipts.is_empty());

    // Factory route still works when the work order is assigned
    // after issuance: the receipt link binds only there.
    let mut factory = sample_request("exec-wo-late");
    factory.route = ExecutionRoute::Factory;
    factory.destination = "factory".to_string();
    service
        .issue(&factory, true, NOW)
        .await
        .expect("issue factory");
    let factory_current = current_for(&factory);
    let mut late = minted[1].clone();
    late.request_id = "exec-wo-late".to_string();
    late.receipt_id = "exec-wo-late:receipt:2".to_string();
    late.work_order_ref = Some(WorkOrderRef::factory("wo-assigned-late"));
    let outcome = service
        .ingest_receipt("exec-wo-late", &late, &factory_current, true, NOW)
        .await
        .expect("factory assignment binds");
    assert_eq!(outcome.verdict, "current");
    let projection = service
        .projection("exec-wo-late", &factory_current, true, NOW)
        .await
        .expect("projection");
    assert_eq!(
        projection.work_order_ref.expect("linked").ref_id,
        "wo-assigned-late"
    );
}

#[tokio::test]
async fn receipt_sequence_boundary_matches_core_limit() {
    assert_eq!(RECEIPT_PROBE_LIMIT, MAX_RECEIPT_SEQUENCE);
    let (service, _store) = service();
    let request = sample_request("exec-seq-boundary");
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut harness = ReferenceExecutor::new();
    let minted = harness.consume(&request, true, 1, NOW);
    let mut at_bound = minted[1].clone();
    at_bound.sequence = MAX_RECEIPT_SEQUENCE;
    at_bound.receipt_id = format!("{}-at-bound", at_bound.receipt_id);
    let outcome = service
        .ingest_receipt("exec-seq-boundary", &at_bound, &current, true, NOW)
        .await
        .expect("sequence at the shared bound ingests");
    assert_eq!(outcome.verdict, "current");
    let mut past_bound = minted[1].clone();
    past_bound.sequence = MAX_RECEIPT_SEQUENCE + 1;
    past_bound.receipt_id = format!("{}-past-bound", past_bound.receipt_id);
    assert_eq!(
        past_bound.validate(),
        Err(hodei_boards_core::ExecutionError::InvalidField("sequence"))
    );
    let error = service
        .ingest_receipt("exec-seq-boundary", &past_bound, &current, true, NOW)
        .await
        .expect_err("sequence past the shared bound rejected");
    assert_eq!(
        error,
        ExecutionServiceError::ReceiptRejected {
            code: ReceiptRejectionCode::Malformed
        }
    );
}

#[tokio::test]
async fn fresh_consumer_replay_reports_duplicates_without_burning_attempts() {
    let (service, _store) = service();
    let request = sample_request("exec-fresh-replay");
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut first_consumer = ReferenceExecutor::new();
    let first = service
        .deliver(
            "exec-fresh-replay",
            &mut first_consumer,
            &current,
            true,
            NOW,
            false,
        )
        .await
        .expect("deliver in first process");
    assert_eq!(first.attempt, 1);
    assert!(first.verdicts.iter().all(|v| v.verdict == "current"));

    // A fresh consumer (another CLI process) that never saw the
    // request replays the stored receipts as duplicates: no new
    // attempt journaled, no consumer call, no payload collision.
    let mut fresh_consumer = ReferenceExecutor::new();
    let replay = service
        .deliver(
            "exec-fresh-replay",
            &mut fresh_consumer,
            &current,
            true,
            NOW,
            false,
        )
        .await
        .expect("cross-process replay");
    assert_eq!(replay.attempt, 1);
    assert!(replay.verdicts.iter().all(|v| v.verdict == "duplicate"));
    assert_eq!(fresh_consumer.delivery_count("exec-fresh-replay"), 0);
    assert_eq!(fresh_consumer.effect_count("exec-fresh-replay"), 0);
    let projection = service
        .projection("exec-fresh-replay", &current, true, NOW)
        .await
        .expect("projection");
    assert_eq!(projection.delivery_attempts, 1);
    assert_eq!(projection.receipts.len(), 2);
    assert_eq!(projection.state, "admitted");
}

#[tokio::test]
async fn deliver_after_lost_response_reconciles_by_lookup_without_new_attempt() {
    let (service, _store) = service();
    let request = sample_request("exec-lost-redeliver");
    service.issue(&request, true, NOW).await.expect("issue");
    let current = current_for(&request);
    let mut harness = ReferenceExecutor::new();
    let lost = service
        .deliver(
            "exec-lost-redeliver",
            &mut harness,
            &current,
            true,
            NOW,
            true,
        )
        .await
        .expect("deliver with lost response");
    assert!(lost.response_lost);
    assert_eq!(lost.attempt, 1);

    // Re-delivering without an explicit reconcile must not emit a
    // second effect blindly: the pending attempt reconciles
    // through the consumer lookup, with no new attempt journaled.
    let second = service
        .deliver(
            "exec-lost-redeliver",
            &mut harness,
            &current,
            true,
            NOW,
            false,
        )
        .await
        .expect("re-deliver reconciles by lookup");
    assert_eq!(second.attempt, 1);
    assert!(!second.response_lost);
    assert_eq!(second.verdicts.len(), 2);
    assert!(second.verdicts.iter().all(|v| v.verdict == "current"));
    assert_eq!(harness.delivery_count("exec-lost-redeliver"), 1);
    assert_eq!(harness.effect_count("exec-lost-redeliver"), 1);
    let projection = service
        .projection("exec-lost-redeliver", &current, true, NOW)
        .await
        .expect("projection");
    assert_eq!(projection.delivery_attempts, 1);
    assert_eq!(projection.state, "admitted");
    assert!(projection.current_result.is_some());
}

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb35-{tag}-{}-{nanos}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Execution Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Execution Work.md")
}

fn write_task(root: &Path) {
    fs::write(
        task_path(root),
        "---\nid: TASK-1\ntitle: Execution Work\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Execution result associates without closing\n<!-- AC:END -->\n",
    )
    .expect("write task");
}

fn run_bin(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run binary")
}

#[test]
fn cli_demo_and_state_never_touch_the_task_file() {
    let root = unique_project("cli");
    write_task(&root);
    let before = fs::read(task_path(&root)).expect("task bytes");

    let demo = run_bin(
        &root,
        &[
            "task",
            "execution",
            "demo",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(
        demo.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&demo.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&demo.stdout).expect("demo json");
    assert_eq!(report["ok"], true, "report: {report}");
    assert_eq!(report["factoryPresent"], false);
    assert_eq!(report["harness"]["mainDeliveries"], 2);
    assert_eq!(report["harness"]["mainEffects"], 1);
    assert_eq!(report["crossTenantCode"], "binding-mismatch");
    assert_eq!(report["crossActorCode"], "actor-mismatch");
    assert_eq!(report["staleCurrentResult"], serde_json::Value::Null);
    assert_eq!(fs::read(task_path(&root)).expect("after"), before);

    // Durable across processes: a fresh CLI process reads the same
    // projection; a lost response in one process stays visible.
    let issued = run_bin(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--request-id",
            "exec-cli-1",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(
        issued.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&issued.stderr)
    );
    let lost = run_bin(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-cli-1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--lose-response",
            "--json",
        ],
    );
    assert_eq!(
        lost.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&lost.stderr)
    );
    let state = run_bin(
        &root,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--request",
            "exec-cli-1",
            "--json",
        ],
    );
    assert_eq!(
        state.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&state.stderr)
    );
    let projection: serde_json::Value = serde_json::from_slice(&state.stdout).expect("state json");
    assert_eq!(projection["state"], "unknown-result");
    assert_eq!(projection["deliveryAttempts"], 1);
    assert_eq!(fs::read(task_path(&root)).expect("after"), before);
    let _ = fs::remove_dir_all(&root);
}

fn run_ok(project: &Path, args: &[&str]) -> serde_json::Value {
    let output = run_bin(project, args);
    assert_eq!(
        output.status.code(),
        Some(0),
        "args {args:?} stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("json stdout")
}

fn cli_state(project: &Path, request_id: &str) -> serde_json::Value {
    run_ok(
        project,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--request",
            request_id,
            "--json",
        ],
    )
}

#[test]
fn cli_replay_reconcile_and_readonly_state_across_processes() {
    let root = unique_project("replay");
    write_task(&root);
    let before = fs::read(task_path(&root)).expect("task bytes");

    // Issue once, then deliver twice in separate invocations: the
    // second must replay the stored receipts as duplicates with
    // exit 0, without burning a new attempt or colliding.
    run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--request-id",
            "exec-cli-replay",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let first = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-cli-replay",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(first["delivery"]["attempt"], 1);
    assert!(first["delivery"]["verdicts"]
        .as_array()
        .expect("verdicts")
        .iter()
        .all(|v| v["verdict"] == "current"));
    let second = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-cli-replay",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(second["delivery"]["attempt"], 1);
    assert!(
        second["delivery"]["verdicts"]
            .as_array()
            .expect("verdicts")
            .iter()
            .all(|v| v["verdict"] == "duplicate"),
        "second verdicts: {}",
        second["delivery"]["verdicts"]
    );
    let state = cli_state(&root, "exec-cli-replay");
    assert_eq!(state["deliveryAttempts"], 1);
    assert_eq!(state["receipts"].as_array().expect("receipts").len(), 2);

    // Reconcile after success: lookup finds stored receipts, no
    // new delivery attempt is journaled.
    let reconciled = run_ok(
        &root,
        &[
            "task",
            "execution",
            "reconcile",
            "TASK-1",
            "--request",
            "exec-cli-replay",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(reconciled["reconcile"]["reconciled"], true);
    assert_eq!(reconciled["reemitted"], false);
    assert_eq!(cli_state(&root, "exec-cli-replay")["deliveryAttempts"], 1);

    // Re-delivering after a lost response in a fresh process: the
    // lookup confirms this consumer holds nothing, so exactly one
    // re-emission happens and its verdicts are reported openly.
    run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--request-id",
            "exec-cli-lost",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-cli-lost",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--lose-response",
            "--json",
        ],
    );
    assert_eq!(cli_state(&root, "exec-cli-lost")["state"], "unknown-result");
    let recovered = run_ok(
        &root,
        &[
            "task",
            "execution",
            "reconcile",
            "TASK-1",
            "--request",
            "exec-cli-lost",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(recovered["reconcile"]["reconciled"], true);
    assert_eq!(recovered["reemitted"], true);
    assert_eq!(
        recovered["reconcile"]["verdicts"]
            .as_array()
            .expect("verdicts")
            .len(),
        2
    );
    assert!(recovered["reconcile"]["verdicts"]
        .as_array()
        .expect("verdicts")
        .iter()
        .all(|v| v["verdict"] == "current"));
    let recovered_state = cli_state(&root, "exec-cli-lost");
    assert_eq!(recovered_state["state"], "admitted");
    assert_eq!(recovered_state["deliveryAttempts"], 2);

    // The deterministic identity excludes the actor: the same
    // binding asked by another actor collides fail-closed.
    let alice = run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let bob = run_bin(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "bob",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(bob.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bob.stderr).contains("already exists with different content"),
        "bob stderr: {}",
        String::from_utf8_lossy(&bob.stderr)
    );
    let _ = alice;

    assert_eq!(fs::read(task_path(&root)).expect("after"), before);
    let _ = fs::remove_dir_all(&root);

    // state without --request is read-only: on a fresh project it
    // emits nothing and fails with a clear error; after a real
    // issue it reads the deterministic request back untouched.
    let fresh = unique_project("state-readonly");
    write_task(&fresh);
    let missing = run_bin(
        &fresh,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("no execution request to read"),
        "missing stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    let issued = run_ok(
        &fresh,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let read_back = run_ok(
        &fresh,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(read_back["requestId"], issued["request"]["requestId"]);
    assert_eq!(read_back["state"], "pending");
    assert_eq!(read_back["deliveryAttempts"], 0);
    let _ = fs::remove_dir_all(&fresh);
}
