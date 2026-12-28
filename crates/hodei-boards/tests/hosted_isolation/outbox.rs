//! Outbox delivery test: a pending audit event is not
//! delivered until the outbox is drained.

use super::*;

#[tokio::test]
async fn ac5_outbox_pending_is_not_delivered_until_drained() {
    use hodei_boards::audit::{verified_provenance, AuditRecord};
    use hodei_boards_store::{AuditOutboxEvent, OperationStore, SqliteOperationStore};
    let store = SqliteOperationStore::in_memory().expect("store");
    let sink = InMemoryAuditSink::new();
    let context = context_for("tok-alice-SECRET").await;
    store
        .enqueue_audit(AuditOutboxEvent {
            event_id: "ev-hdb33-outbox".to_string(),
            operation_key: Some("op-hdb33".to_string()),
            action: "task.create".to_string(),
            provenance: verified_provenance(&context),
            source_key: Some("hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string()),
            outcome: "confirmed".to_string(),
            confirmed_commit: Some("c33".to_string()),
            confirmed_ref_value: Some("r33".to_string()),
        })
        .await
        .expect("enqueue");
    // Pending is not delivered: the sink is still empty.
    assert_eq!(store.pending_audit().await.expect("pending").len(), 1);
    assert!(sink.records().is_empty());
    let delivered = drain_audit_outbox(&store, &sink).await.expect("drain");
    assert_eq!(delivered, 1);
    assert!(store.pending_audit().await.expect("pending").is_empty());
    let records = sink.records();
    assert_eq!(records.len(), 1);
    let record: &AuditRecord = &records[0];
    assert_eq!(record.operation_key.as_deref(), Some("op-hdb33"));
    assert_eq!(record.confirmed_commit.as_deref(), Some("c33"));
    assert_eq!(record.actor_kind, "verified");
    assert!(!format!("{record:?}").contains("tok-alice-SECRET"));
}
