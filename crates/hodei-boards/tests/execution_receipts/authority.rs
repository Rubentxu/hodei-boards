//! Authority and rejection tests: oracle-free cross-scope
//! rejection, moved revisions, factory linkage kept distinct
//! from receipt attribution, delegation and limits failing
//! closed, invented work orders and the receipt sequence
//! boundary matching the core limit.

use super::*;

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
