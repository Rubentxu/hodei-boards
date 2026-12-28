//! Durable rollback journey for the local SQLite profile (HDB-181).
//!
//! A transaction that fails part-way must leave no trace: neither
//! the journal row (nor its conserved payload), nor a state change,
//! nor a confirmed head, nor an outbox row. Retrying with the same
//! idempotency key and the corrected audit event then applies the
//! operation exactly once, and identical replays keep returning the
//! single stored record. This pins the transaction boundary before
//! the SQLite module is split by responsibility.

mod common;

use common::{audit_event, confirm, prepare, source, REF};
use hodei_boards_store::{
    OpStoreError, OperationState, OperationStore, ProjectionEntry, RebuildProjection,
    SourceProfile, SqliteOperationStore,
};

#[tokio::test]
async fn sqlite_failed_transaction_rolls_back_and_retry_does_not_duplicate() {
    let dir = std::env::temp_dir().join(format!(
        "hdb181-rollback-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let db_path = dir.join("operational-state").join("ops.db");
    let src = source("rollback-hdb181");

    let store = SqliteOperationStore::open_local(&db_path).expect("open local store");
    store
        .acquire_writer(&src, REF, "writer-a", None, 0)
        .await
        .expect("acquire writer");

    // Seed outbox row whose id the failing transactions will collide
    // with, presenting a different event under the same identity.
    let seed = audit_event("ev-seed", "op-seed", "seeded", &src, None, None);
    store.enqueue_audit(seed.clone()).await.expect("seed audit");

    // Phase 1: prepare fails when its audit event collides with the
    // seeded row, so the operation insert must roll back with it.
    let colliding_prepare = audit_event("ev-seed", "op-rollback", "prepared", &src, None, None);
    let err = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-rollback",
                &src,
                b"rollback-body",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            Some(colliding_prepare),
        )
        .await
        .expect_err("colliding audit must fail the prepare");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { ref key } if key == "ev-seed"),
        "unexpected: {err:?}"
    );
    assert_eq!(
        store.get("op-rollback").await.expect("get after failure"),
        None,
        "rolled-back prepare leaves no journal row"
    );
    assert_eq!(
        store
            .queued("op-rollback")
            .await
            .expect("queued after failure"),
        None,
        "rolled-back prepare conserves no payload"
    );
    let err = store
        .receipt("op-rollback")
        .await
        .expect_err("rolled-back prepare has no receipt");
    assert!(
        matches!(err, OpStoreError::NotFound { ref key } if key == "op-rollback"),
        "unexpected: {err:?}"
    );
    assert!(
        store
            .pending_queue(&src, REF)
            .await
            .expect("pending queue after failure")
            .is_empty(),
        "rolled-back prepare queues nothing"
    );
    assert!(
        store
            .unresolved(&src, REF)
            .await
            .expect("unresolved after failure")
            .is_empty(),
        "rolled-back prepare leaves nothing unresolved"
    );
    let pending = store.pending_audit().await.expect("pending audit");
    assert_eq!(pending.len(), 1, "only the seed event remains: {pending:?}");
    assert_eq!(pending[0].event, seed, "seed event kept verbatim");

    // The rollback is durable, not just invisible in this handle.
    drop(store);
    let store = SqliteOperationStore::open_local(&db_path).expect("reopen local store");
    assert_eq!(
        store.get("op-rollback").await.expect("get after reopen"),
        None,
        "rolled-back prepare stays gone after reopen"
    );

    // Phase 2: retrying with the same idempotency key and a corrected
    // audit event applies exactly once.
    let ev_prepare = audit_event(
        "ev-op-rollback-prepare",
        "op-rollback",
        "prepared",
        &src,
        None,
        None,
    );
    let rec = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-rollback",
                &src,
                b"rollback-body",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            Some(ev_prepare.clone()),
        )
        .await
        .expect("retry prepare with same key");
    assert_eq!(rec.state, OperationState::Prepared);
    assert_eq!(
        store.get("op-rollback").await.expect("get after retry"),
        Some(rec.clone())
    );
    let queued = store
        .queued("op-rollback")
        .await
        .expect("queued after retry")
        .expect("retried operation is queued");
    assert_eq!(queued.payload, b"rollback-body".to_vec());
    assert_eq!(
        store
            .pending_queue(&src, REF)
            .await
            .expect("pending queue after retry")
            .len(),
        1,
        "retry queues exactly one operation"
    );
    assert_eq!(
        store
            .unresolved(&src, REF)
            .await
            .expect("unresolved after retry")
            .len(),
        1,
        "retry leaves exactly one unresolved operation"
    );
    assert_eq!(
        store.pending_audit().await.expect("pending audit").len(),
        2,
        "seed plus retry event, nothing more"
    );

    // Identical replay returns the same record and duplicates nothing.
    let replay = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-rollback",
                &src,
                b"rollback-body",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            Some(ev_prepare),
        )
        .await
        .expect("identical prepare replay");
    assert_eq!(replay, rec, "replay returns the single stored record");
    assert_eq!(
        store
            .pending_queue(&src, REF)
            .await
            .expect("pending queue after replay")
            .len(),
        1,
        "replay queues no duplicate"
    );
    assert_eq!(
        store.pending_audit().await.expect("pending audit").len(),
        2,
        "replay enqueues no duplicate event"
    );

    // Phase 3: a confirm failing on its audit event rolls back the
    // state change and the confirmed head together.
    let colliding_confirm = audit_event(
        "ev-seed",
        "op-rollback",
        "confirmed",
        &src,
        Some("c-rollback"),
        Some("r-rollback"),
    );
    let err = store
        .confirm_and_enqueue_audit(
            confirm(
                "op-rollback",
                "writer-a",
                1,
                "c-rollback",
                "r-rollback",
                None,
            ),
            Some(colliding_confirm),
        )
        .await
        .expect_err("colliding audit must fail the confirm");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { ref key } if key == "ev-seed"),
        "unexpected: {err:?}"
    );
    let after = store
        .get("op-rollback")
        .await
        .expect("get after failed confirm")
        .expect("operation survives failed confirm");
    assert_eq!(
        after.state,
        OperationState::Prepared,
        "failed confirm leaves the operation prepared"
    );
    assert_eq!(after.confirmed_commit, None);
    assert_eq!(after.confirmed_ref_value, None);
    assert_eq!(
        store
            .confirmed_head(&src, REF)
            .await
            .expect("confirmed head after failed confirm"),
        None,
        "failed confirm sets no confirmed head"
    );
    assert_eq!(
        store.pending_audit().await.expect("pending audit").len(),
        2,
        "failed confirm enqueues nothing"
    );

    // Phase 4: retrying the confirm with a corrected audit event
    // applies once; an identical replay duplicates nothing.
    let ev_confirm = audit_event(
        "ev-op-rollback-confirm",
        "op-rollback",
        "confirmed",
        &src,
        Some("c-rollback"),
        Some("r-rollback"),
    );
    let confirmed = store
        .confirm_and_enqueue_audit(
            confirm(
                "op-rollback",
                "writer-a",
                1,
                "c-rollback",
                "r-rollback",
                None,
            ),
            Some(ev_confirm.clone()),
        )
        .await
        .expect("retry confirm with same key");
    assert_eq!(confirmed.state, OperationState::Confirmed);
    assert_eq!(confirmed.confirmed_commit.as_deref(), Some("c-rollback"));
    assert_eq!(confirmed.confirmed_ref_value.as_deref(), Some("r-rollback"));
    assert_eq!(
        store
            .confirmed_head(&src, REF)
            .await
            .expect("confirmed head after retry"),
        Some("r-rollback".to_string())
    );
    assert!(
        store
            .pending_queue(&src, REF)
            .await
            .expect("pending queue after confirm")
            .is_empty(),
        "confirmed operation leaves the queue"
    );
    assert_eq!(
        store.pending_audit().await.expect("pending audit").len(),
        3,
        "seed, prepare and confirm events only"
    );

    let replayed = store
        .confirm_and_enqueue_audit(
            confirm(
                "op-rollback",
                "writer-a",
                1,
                "c-rollback",
                "r-rollback",
                None,
            ),
            Some(ev_confirm),
        )
        .await
        .expect("identical confirm replay");
    assert_eq!(replayed, confirmed, "confirm replay returns stored record");
    assert_eq!(
        store.pending_audit().await.expect("pending audit").len(),
        3,
        "confirm replay enqueues no duplicate event"
    );

    // Phase 5: the projection rebuilt from the confirmed revision is
    // served by the projection query and cleared without touching
    // the confirmed head.
    let head = store
        .rebuild_projection(RebuildProjection {
            source_key: src.clone(),
            ref_name: REF.to_string(),
            confirmed_commit: "c-rollback".to_string(),
            confirmed_ref_value: "r-rollback".to_string(),
            entries: vec![ProjectionEntry {
                item_id: "task-1".to_string(),
                content: "content-1".to_string(),
            }],
        })
        .await
        .expect("rebuild projection");
    assert_eq!(head.confirmed_commit, "c-rollback");
    assert_eq!(head.entries.len(), 1);
    assert_eq!(
        store.projection(&src, REF).await.expect("projection query"),
        Some(head),
        "projection query returns the rebuilt head"
    );
    store
        .clear_projection(&src, REF)
        .await
        .expect("clear projection");
    assert_eq!(
        store
            .projection(&src, REF)
            .await
            .expect("projection after clear"),
        None
    );
    assert_eq!(
        store
            .confirmed_head(&src, REF)
            .await
            .expect("confirmed head after clear"),
        Some("r-rollback".to_string()),
        "clearing the projection keeps the confirmed head"
    );

    std::fs::remove_dir_all(&dir).ok();
}
