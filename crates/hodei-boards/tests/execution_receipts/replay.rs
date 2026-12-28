//! Replay and reconciliation tests: idempotent issue, duplicate
//! delivery, lost responses reconciled without re-emission,
//! out-of-order receipts, fresh-consumer replay and delivery
//! after a lost response reconciled by lookup.

use super::*;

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
