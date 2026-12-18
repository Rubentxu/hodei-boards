#![cfg(feature = "hosted-postgres")]
//! HDB-36 (OPS-01) PostgreSQL leg of the restore contract. The
//! hdb36 runner drives two phases against a temporary PostgreSQL
//! instance: `seed` writes a pending operation, a confirmed head, an
//! undelivered audit event and an execution-request receipt; the
//! runner then dumps the database with `pg_dump`, restores it into a
//! fresh database with `pg_restore`, and runs `verify`, which must
//! recover the same durable records, refuse a new writer while the
//! restored operation is unresolved, reconcile it, fence the old
//! writer generation and replay the operational receipt by dedup.

use std::sync::Arc;

use hodei_boards_store::{
    payload_hash, ActorProvenance, AuditOutboxEvent, ConfirmOperation, ObservedOutcome,
    OpStoreError, OperationState, OperationStore, OperationalReceiptInput, PrepareOperation,
    SourceProfile,
};

const REF: &str = "refs/heads/main";
const SOURCE: &str = "hrn:hodei:boards:global:acme:BacklogSource/ops-restore-pg";

fn prepare(key: &str, payload: &[u8], writer: &str, generation: i64) -> PrepareOperation {
    PrepareOperation {
        idempotency_key: key.to_string(),
        source_key: SOURCE.to_string(),
        ref_name: REF.to_string(),
        payload: payload.to_vec(),
        profile: SourceProfile::ServiceManaged,
        expected_old_ref_value: None,
        writer_id: writer.to_string(),
        generation,
    }
}

fn audit_event(event_id: &str, operation_key: &str) -> AuditOutboxEvent {
    AuditOutboxEvent {
        event_id: event_id.to_string(),
        operation_key: Some(operation_key.to_string()),
        action: "task.mutate".to_string(),
        provenance: ActorProvenance::ExternalDeclared {
            declared_author: "ops-restore-test".to_string(),
        },
        source_key: Some(SOURCE.to_string()),
        outcome: "prepared".to_string(),
        confirmed_commit: None,
        confirmed_ref_value: None,
    }
}

fn request_receipt(payload: &[u8]) -> OperationalReceiptInput {
    OperationalReceiptInput {
        idempotency_key: "exec:req-pg".to_string(),
        source_key: SOURCE.to_string(),
        ref_name: REF.to_string(),
        kind: "execution-request".to_string(),
        payload: payload.to_vec(),
        detail: "{\"request\":\"exec-pg\"}".to_string(),
    }
}

#[tokio::test]
async fn postgres_restore_recovers_pending_and_receipts() {
    let url = std::env::var("OPS_RECOVERY_PG_URL")
        .expect("OPS_RECOVERY_PG_URL is set by the hdb36 runner");
    let phase = std::env::var("OPS_RECOVERY_PHASE").unwrap_or_default();
    let store = Arc::new(
        hodei_boards_store::PgOperationStore::connect(&url)
            .await
            .expect("connect postgres store"),
    );

    if phase == "seed" {
        let lease = store
            .acquire_writer(SOURCE, REF, "writer-old", None, 0)
            .await
            .expect("acquire old writer");
        assert_eq!(lease.generation, 1);
        store
            .prepare_and_enqueue_audit(
                prepare("op-pending", b"pending-payload", "writer-old", 1),
                Some(audit_event("ev-pending", "op-pending")),
            )
            .await
            .expect("prepare pending");
        store
            .prepare_and_enqueue_audit(prepare("op-done", b"done-payload", "writer-old", 1), None)
            .await
            .expect("prepare done");
        store
            .confirm_and_enqueue_audit(
                ConfirmOperation {
                    idempotency_key: "op-done".to_string(),
                    writer_id: "writer-old".to_string(),
                    generation: 1,
                    confirmed_commit: "commit-1".to_string(),
                    confirmed_ref_value: "ref-1".to_string(),
                    expected_old_ref_value: None,
                },
                None,
            )
            .await
            .expect("confirm done");
        store
            .record_operational_receipt(request_receipt(b"request-payload"))
            .await
            .expect("record execution request");
        return;
    }

    assert_eq!(phase, "verify", "phase must be seed or verify");
    let pending = store
        .get("op-pending")
        .await
        .expect("get pending")
        .expect("pending recovered from restored dump");
    assert_eq!(pending.state, OperationState::Prepared);
    assert_eq!(pending.source_key, SOURCE);
    assert_eq!(pending.ref_name, REF);
    assert_eq!(pending.payload_hash, payload_hash(b"pending-payload"));
    assert_eq!(
        store.confirmed_head(SOURCE, REF).await.expect("head"),
        Some("ref-1".to_string())
    );
    let pending_audit = store.pending_audit().await.expect("pending audit");
    assert!(
        pending_audit
            .iter()
            .any(|r| r.event.event_id == "ev-pending" && !r.delivered),
        "audit outbox recovered undelivered"
    );
    let stored = store
        .operational_receipt("exec:req-pg")
        .await
        .expect("receipt lookup")
        .expect("execution request recovered");
    assert_eq!(stored.detail, "{\"request\":\"exec-pg\"}");

    let expected_new = store.current_writer(SOURCE, REF).await.expect("read lease");
    let err = store
        .acquire_writer(SOURCE, REF, "writer-new", expected_new, 0)
        .await
        .expect_err("new writer refused while pending");
    assert!(
        matches!(err, OpStoreError::UnresolvedEffects { .. }),
        "expected UnresolvedEffects, got {err:?}"
    );
    let reconciled = store
        .reconcile(
            "op-pending",
            ObservedOutcome::Present {
                confirmed_commit: "commit-2".to_string(),
                confirmed_ref_value: "ref-2".to_string(),
            },
        )
        .await
        .expect("reconcile pending");
    assert_eq!(reconciled.state, OperationState::Confirmed);
    let expected_new = store.current_writer(SOURCE, REF).await.expect("read lease");
    let lease = store
        .acquire_writer(SOURCE, REF, "writer-new", expected_new, 0)
        .await
        .expect("new writer after reconcile");
    assert_eq!(lease.generation, 2);
    let err = store
        .prepare_and_enqueue_audit(prepare("op-stale", b"stale", "writer-old", 1), None)
        .await
        .expect_err("old generation fenced");
    assert!(
        matches!(err, OpStoreError::StaleGeneration { .. }),
        "expected StaleGeneration, got {err:?}"
    );
    let replay = store
        .record_operational_receipt(request_receipt(b"request-payload"))
        .await
        .expect("dedup replay");
    assert_eq!(replay.payload_hash, payload_hash(b"request-payload"));
    let err = store
        .record_operational_receipt(request_receipt(b"different-payload"))
        .await
        .expect_err("conflicting payload rejected");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "expected PayloadMismatch, got {err:?}"
    );
}
