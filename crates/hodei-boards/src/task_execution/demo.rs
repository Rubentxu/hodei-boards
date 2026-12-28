//! Deterministic in-process demonstration (HDB-186): the
//! reference-executor walkthrough (duplicate delivery,
//! out-of-order receipts, lost-response reconciliation,
//! cross-scope rejection, stale history and the explicit
//! Factory absence) kept separate from the production dispatch
//! and delivery paths. Extracted verbatim from the
//! `task_execution` facade, which re-exports [`super::run_demo`]
//! at its original `task_execution::run_demo` path; it only
//! drives the public service surface.

use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    sha256_hex, CurrentBinding, ExecutionRoute, ReceiptKind, ReferenceExecutor, VerifiedPrincipal,
    WorkOrderRef, PRINCIPAL_LOCAL,
};

use super::{
    build_local_request, current_binding, DeliveryProjection, ExecutionService,
    ExecutionServiceError,
};

fn projection_summary(projection: &DeliveryProjection) -> serde_json::Value {
    serde_json::json!({
        "state": projection.state,
        "deliveryAttempts": projection.delivery_attempts,
        "receipts": projection.receipts.len(),
        "currentResult": projection.current_result.as_ref().map(|receipt| serde_json::json!({
            "receiptId": receipt.receipt_id,
            "sequence": receipt.sequence,
            "result": receipt.result.map(|result| result.as_str()),
            "runRef": receipt.run_ref.as_ref().map(|run| run.run_id.clone()),
        })),
        "verdicts": projection.receipts.iter().map(|r| r.verdict).collect::<Vec<_>>(),
    })
}

/// Runs the deterministic in-process demo (AC2-AC6): duplicate
/// delivery, out-of-order receipts, lost response reconciled
/// before re-emission, cross-scope and cross-actor rejection,
/// stale-revision history, and the explicit Factory absence.
/// Returns a JSON report; every step boolean was really exercised.
/// Nothing here writes the task file.
pub async fn run_demo(
    service: &ExecutionService,
    project: &ProjectContext,
    task: &Task,
    criterion_index: u32,
    actor: &str,
    now_unix: i64,
) -> Result<serde_json::Value, ExecutionServiceError> {
    let current = current_binding(project, task)?;
    let mut harness = ReferenceExecutor::new();
    let base = build_local_request(
        project,
        task,
        criterion_index,
        actor,
        ExecutionRoute::ReferenceHarness,
        None,
        None,
        5,
        now_unix,
    )?;
    let steps: Vec<(&str, bool)> = Vec::new();
    let mut steps = steps;

    let main_id = format!("{}-main", base.request_id);
    let mut main_request = base.clone();
    main_request.request_id = main_id.clone();
    let issued = service.issue(&main_request, false, now_unix).await?;
    let first = service
        .deliver(&main_id, &mut harness, &current, false, now_unix, false)
        .await?;
    let second = service
        .deliver(&main_id, &mut harness, &current, false, now_unix, false)
        .await?;
    let main_projection = service
        .projection(&main_id, &current, false, now_unix)
        .await?;
    steps.push((
        "duplicate_delivery_deduplicated",
        !issued.replayed
            && first.attempt == 1
            && second.attempt == 2
            && second.verdicts.iter().all(|v| v.verdict == "duplicate")
            && main_projection.receipts.len() == 2
            && main_projection.delivery_attempts == 2
            && harness.delivery_count(&main_id) == 2
            && harness.effect_count(&main_id) == 1
            && main_projection.state == "admitted"
            && main_projection.current_result.is_some(),
    ));

    // Lost response, then identical out-of-order late arrival.
    let ooo_id = format!("{}-ooo", base.request_id);
    let mut ooo_request = base.clone();
    ooo_request.request_id = ooo_id.clone();
    service.issue(&ooo_request, false, now_unix).await?;
    let lost = service
        .deliver(&ooo_id, &mut harness, &current, false, now_unix, true)
        .await?;
    let lost_projection = service
        .projection(&ooo_id, &current, false, now_unix)
        .await?;
    let minted = harness.lookup(&ooo_id).expect("harness consumed").to_vec();
    let mut reversed = minted.clone();
    reversed.reverse();
    let mut ooo_ok = lost.response_lost && lost_projection.state == "unknown-result";
    for receipt in &reversed {
        let outcome = service
            .ingest_receipt(&ooo_id, receipt, &current, false, now_unix)
            .await?;
        ooo_ok = ooo_ok && outcome.verdict == "current";
    }
    let ooo_projection = service
        .projection(&ooo_id, &current, false, now_unix)
        .await?;
    ooo_ok = ooo_ok
        && ooo_projection.state == "admitted"
        && ooo_projection.current_result.is_some()
        && ooo_projection.receipts.len() == 2;
    steps.push(("out_of_order_receipts_associated", ooo_ok));

    // Lost response reconciled through lookup, never re-emitted.
    let lost_id = format!("{}-lost", base.request_id);
    let mut lost_request = base.clone();
    lost_request.request_id = lost_id.clone();
    service.issue(&lost_request, false, now_unix).await?;
    service
        .deliver(&lost_id, &mut harness, &current, false, now_unix, true)
        .await?;
    let before = service
        .projection(&lost_id, &current, false, now_unix)
        .await?;
    let reconciled = service
        .reconcile(&lost_id, &harness, &current, false, now_unix)
        .await?;
    let after = service
        .projection(&lost_id, &current, false, now_unix)
        .await?;
    steps.push((
        "lost_response_reconciled_before_reemit",
        before.state == "unknown-result"
            && reconciled.reconciled
            && after.state == "admitted"
            && after.delivery_attempts == 1
            && harness.delivery_count(&lost_id) == 1
            && harness.effect_count(&lost_id) == 1
            && after.current_result.is_some(),
    ));

    // Cross-tenant and cross-actor receipts: value-free codes.
    let forged_tenant = {
        let mut forged = minted[1].clone();
        forged.identity.account = "other-tenant".to_string();
        forged.receipt_id = format!("{}-forged-tenant", forged.receipt_id);
        forged
    };
    let tenant_code = match service
        .ingest_receipt(&ooo_id, &forged_tenant, &current, false, now_unix)
        .await
    {
        Err(ExecutionServiceError::ReceiptRejected { code }) => Some(code.as_str()),
        _ => None,
    };
    let forged_actor = {
        let mut forged = minted[1].clone();
        forged.issuer = VerifiedPrincipal {
            subject: "mallory".to_string(),
            kind: PRINCIPAL_LOCAL.to_string(),
            account: None,
        };
        forged.receipt_id = format!("{}-forged-actor", forged.receipt_id);
        forged
    };
    let actor_code = match service
        .ingest_receipt(&ooo_id, &forged_actor, &current, false, now_unix)
        .await
    {
        Err(ExecutionServiceError::ReceiptRejected { code }) => Some(code.as_str()),
        _ => None,
    };
    steps.push((
        "cross_scope_and_actor_receipts_rejected",
        tenant_code == Some("binding-mismatch") && actor_code == Some("actor-mismatch"),
    ));

    // Stale revision: faithful history, accredits nothing current.
    let moved = CurrentBinding::new(
        sha256_hex(b"moved-revision"),
        current.incarnation.clone(),
        current.criterion_hashes.clone(),
    );
    let stale = service
        .projection(&main_id, &moved, false, now_unix)
        .await?;
    steps.push((
        "stale_revision_is_history_only",
        stale.current_result.is_none()
            && !stale.receipts.is_empty()
            && stale.receipts.iter().all(|r| r.verdict == "historical"),
    ));

    // Factory route without Factory: explicit rejection, no effect.
    let factory_id = format!("{}-factory", base.request_id);
    let mut factory_request = build_local_request(
        project,
        task,
        criterion_index,
        actor,
        ExecutionRoute::Factory,
        Some("factory".to_string()),
        Some(factory_id.clone()),
        3,
        now_unix,
    )?;
    factory_request.work_order_ref = Some(WorkOrderRef::factory("wo-linked-by-boards"));
    service.issue(&factory_request, false, now_unix).await?;
    service
        .deliver(&factory_id, &mut harness, &current, false, now_unix, false)
        .await?;
    let factory_projection = service
        .projection(&factory_id, &current, false, now_unix)
        .await?;
    steps.push((
        "factory_absent_reference_rejects_explicitly",
        factory_projection.state == "rejected"
            && harness.effect_count(&factory_id) == 0
            && factory_projection
                .receipts
                .first()
                .and_then(|r| r.receipt.reason.as_deref())
                == Some("route-not-served-by-reference-harness"),
    ));

    let all_ok = steps.iter().all(|(_, ok)| *ok);
    Ok(serde_json::json!({
        "demo": "hdb35-reference-execution",
        "ok": all_ok,
        "factoryPresent": false,
        "llmUsed": false,
        "schedulerUsed": false,
        "taskStatusTouched": false,
        "steps": steps.iter().map(|(name, ok)| serde_json::json!({"name": name, "ok": ok})).collect::<Vec<_>>(),
        "requests": {
            "main": main_id,
            "outOfOrder": ooo_id,
            "lostResponse": lost_id,
            "factoryRoute": factory_id,
        },
        "harness": {
            "mainDeliveries": harness.delivery_count(&main_id),
            "mainEffects": harness.effect_count(&main_id),
            "outOfOrderDeliveries": harness.delivery_count(&ooo_id),
            "outOfOrderEffects": harness.effect_count(&ooo_id),
            "lostDeliveries": harness.delivery_count(&lost_id),
            "lostEffects": harness.effect_count(&lost_id),
            "factoryEffects": harness.effect_count(&factory_id),
        },
        "projections": {
            "main": projection_summary(&main_projection),
            "outOfOrder": projection_summary(&ooo_projection),
            "lostAfterReconcile": projection_summary(&after),
        },
        "crossTenantCode": tenant_code,
        "crossActorCode": actor_code,
        "staleCurrentResult": stale.current_result,
        "receiptKinds": {
            "admitted": ReceiptKind::Admitted.as_str(),
            "result": ReceiptKind::Result.as_str(),
        },
    }))
}
