//! Shared contract scenarios run against every OperationStore profile
//! (local SQLite and hosted PostgreSQL), so both adapters must prove
//! identical journal, fencing, projection and outbox semantics.

use std::sync::Arc;

use hodei_boards_store::{
    ActorProvenance, AuditOutboxEvent, ConfirmOperation, ObservedOutcome, OpStoreError,
    OperationState, OperationStore, OperationalReceiptInput, PrepareOperation, ProjectionEntry,
    RebuildProjection, SourceProfile,
};

pub const REF: &str = "refs/heads/main";

pub fn source(name: &str) -> String {
    format!("hrn:hodei:boards:global:acme:BacklogSource/{name}")
}

/// A verified actor HRN longer than 256 bytes (resource path dominates).
pub fn long_actor_hrn() -> String {
    format!("hrn:hodei:boards:global:acme:Principal/{}", "u".repeat(280))
}

pub fn prepare(
    key: &str,
    source_key: &str,
    payload: &[u8],
    writer: &str,
    generation: i64,
    expected_old: Option<&str>,
    profile: SourceProfile,
) -> PrepareOperation {
    PrepareOperation {
        idempotency_key: key.to_string(),
        source_key: source_key.to_string(),
        ref_name: REF.to_string(),
        payload: payload.to_vec(),
        profile,
        expected_old_ref_value: expected_old.map(str::to_string),
        writer_id: writer.to_string(),
        generation,
    }
}

pub fn confirm(
    key: &str,
    writer: &str,
    generation: i64,
    commit: &str,
    ref_value: &str,
    expected_old: Option<&str>,
) -> ConfirmOperation {
    ConfirmOperation {
        idempotency_key: key.to_string(),
        writer_id: writer.to_string(),
        generation,
        confirmed_commit: commit.to_string(),
        confirmed_ref_value: ref_value.to_string(),
        expected_old_ref_value: expected_old.map(str::to_string),
    }
}

pub fn audit_event(
    event_id: &str,
    operation_key: &str,
    outcome: &str,
    source_key: &str,
    commit: Option<&str>,
    ref_value: Option<&str>,
) -> AuditOutboxEvent {
    AuditOutboxEvent {
        event_id: event_id.to_string(),
        operation_key: Some(operation_key.to_string()),
        action: "task.mutate".to_string(),
        provenance: ActorProvenance::Verified {
            actor_hrn: long_actor_hrn(),
            account: "acme".to_string(),
        },
        source_key: Some(source_key.to_string()),
        outcome: outcome.to_string(),
        confirmed_commit: commit.map(str::to_string),
        confirmed_ref_value: ref_value.map(str::to_string),
    }
}

/// Runs the full journal contract against one empty store.
pub async fn run_contract_suite(store: Arc<dyn OperationStore>) {
    let src = source("home-repo-hdb");
    let src2 = source("service-repo-hdb");
    let src3 = source("writerless-hdb");

    // Prepare without a lease is refused.
    let err = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-no-writer",
                &src3,
                b"p",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect_err("prepare without lease must fail");
    assert!(
        matches!(err, OpStoreError::NoWriter { .. }),
        "unexpected: {err:?}"
    );

    // AC1/AC4: first writer takes generation 1.
    let lease = store
        .acquire_writer(&src, REF, "writer-a", None, 0)
        .await
        .expect("acquire");
    assert_eq!(lease.generation, 1);
    let lease_again = store
        .acquire_writer(&src, REF, "writer-a", Some(lease.clone()), 0)
        .await
        .expect("re-acquire");
    assert_eq!(lease_again.generation, 1, "same holder keeps generation");

    // AC1: prepare + audit in one transaction; replay is a single result.
    let ev_prepare = audit_event("ev-op1-prepare", "op-1", "prepared", &src, None, None);
    let rec = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-1",
                &src,
                b"payload-1",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            Some(ev_prepare.clone()),
        )
        .await
        .expect("prepare op-1");
    assert_eq!(rec.state, OperationState::Prepared);
    let replay = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-1",
                &src,
                b"payload-1",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            Some(ev_prepare),
        )
        .await
        .expect("replay op-1");
    assert_eq!(replay, rec, "same identity+payload replays one record");
    let pending = store.pending_audit().await.expect("pending");
    assert_eq!(
        pending.len(),
        1,
        "replay must not enqueue a second event: {pending:?}"
    );
    assert!(
        pending[0].event.provenance.identity().len() > 256,
        "actor HRN kept whole"
    );
    assert_eq!(pending[0].event.provenance.identity(), long_actor_hrn());

    // Offline conservation (HDB-74): the queued copy carries the
    // original body with its destination, and the hash alone (what a
    // remote journal keeps) is never mistaken for the body.
    let queued = store
        .queued("op-1")
        .await
        .expect("queued op-1")
        .expect("op-1 is queued");
    assert_eq!(
        queued.record, rec,
        "queued destination is the journaled operation"
    );
    assert_eq!(
        queued.payload,
        b"payload-1".to_vec(),
        "original body conserved"
    );
    let queue = store.pending_queue(&src, REF).await.expect("pending queue");
    assert!(
        queue
            .iter()
            .any(|q| q.record.idempotency_key == "op-1" && q.payload == b"payload-1".to_vec()),
        "op-1 sits in the local queue with its body: {queue:?}"
    );

    // AC1: same identity, different payload is rejected.
    let err = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-1",
                &src,
                b"payload-other",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect_err("payload mismatch must fail");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "unexpected: {err:?}"
    );

    // Prepare replay identity: a NEW audit event on an identical replay
    // is enqueued like on a first prepare, while a replay presenting a
    // different profile or expected-old value is rejected as a payload
    // mismatch with no state change and no event enqueued.
    let ev_ra = audit_event(
        "ev-opra-prepare",
        "op-replay-audit",
        "prepared",
        &src,
        None,
        None,
    );
    let ra = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-replay-audit",
                &src,
                b"payload-ra",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            Some(ev_ra),
        )
        .await
        .expect("prepare op-replay-audit");
    let pending_before = store.pending_audit().await.expect("pending").len();
    let ev_ra_late = audit_event(
        "ev-opra-late",
        "op-replay-audit",
        "prepared-late",
        &src,
        None,
        None,
    );
    let ra_replay = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-replay-audit",
                &src,
                b"payload-ra",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            Some(ev_ra_late.clone()),
        )
        .await
        .expect("replay with new audit event");
    assert_eq!(ra_replay, ra, "identical replay returns the stored record");
    assert!(
        store
            .audit_event("ev-opra-late")
            .await
            .expect("lookup late event")
            .is_some(),
        "prepare replay must enqueue its new audit event"
    );
    assert_eq!(
        store.pending_audit().await.expect("pending").len(),
        pending_before + 1,
        "exactly the new event was enqueued"
    );
    let ra_replay_again = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-replay-audit",
                &src,
                b"payload-ra",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            Some(ev_ra_late),
        )
        .await
        .expect("replay with same audit event again");
    assert_eq!(ra_replay_again, ra);
    assert_eq!(
        store.pending_audit().await.expect("pending").len(),
        pending_before + 1,
        "identical event stays stored once"
    );
    let ev_bad_profile = audit_event(
        "ev-opra-bad-profile",
        "op-replay-audit",
        "prepared",
        &src,
        None,
        None,
    );
    let err = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-replay-audit",
                &src,
                b"payload-ra",
                "writer-a",
                1,
                None,
                SourceProfile::ServiceManaged,
            ),
            Some(ev_bad_profile),
        )
        .await
        .expect_err("different profile on replay must fail");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "unexpected: {err:?}"
    );
    assert!(
        store
            .audit_event("ev-opra-bad-profile")
            .await
            .expect("lookup rejected event")
            .is_none(),
        "rejected replay enqueues no audit event"
    );
    assert_eq!(
        store.get("op-replay-audit").await.expect("get").as_ref(),
        Some(&ra),
        "rejected replay changes no state"
    );
    let ev_bad_expected = audit_event(
        "ev-opra-bad-expected",
        "op-replay-audit",
        "prepared",
        &src,
        None,
        None,
    );
    let err = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-replay-audit",
                &src,
                b"payload-ra",
                "writer-a",
                1,
                Some("rX"),
                SourceProfile::ExternalRemote,
            ),
            Some(ev_bad_expected),
        )
        .await
        .expect_err("different expected-old on replay must fail");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "unexpected: {err:?}"
    );
    assert!(
        store
            .audit_event("ev-opra-bad-expected")
            .await
            .expect("lookup rejected event")
            .is_none(),
        "rejected replay enqueues no audit event"
    );
    assert_eq!(
        store.get("op-replay-audit").await.expect("get").as_ref(),
        Some(&ra),
        "rejected replay changes no state"
    );
    let ra_failed = store
        .fail("op-replay-audit", "writer-a", 1, "replay probe cleanup")
        .await
        .expect("fail replay probe");
    assert_eq!(ra_failed.state, OperationState::Failed);

    // AC2/AC3: external confirmation advances the confirmed head once.
    let ev_confirm = audit_event(
        "ev-op1-confirm",
        "op-1",
        "confirmed",
        &src,
        Some("c1"),
        Some("r1"),
    );
    let confirmed = store
        .confirm_and_enqueue_audit(
            confirm("op-1", "writer-a", 1, "c1", "r1", None),
            Some(ev_confirm),
        )
        .await
        .expect("confirm op-1");
    assert_eq!(confirmed.state, OperationState::Confirmed);
    assert_eq!(confirmed.profile, SourceProfile::ExternalRemote);
    assert_eq!(
        store.confirmed_head(&src, REF).await.expect("head"),
        Some("r1".to_string())
    );
    let receipt = store.receipt("op-1").await.expect("receipt");
    assert_eq!(receipt.state, OperationState::Confirmed);
    assert_eq!(receipt.confirmed_commit.as_deref(), Some("c1"));
    let replay_confirm = store
        .confirm_and_enqueue_audit(confirm("op-1", "writer-a", 1, "c1", "r1", None), None)
        .await
        .expect("confirm replay");
    assert_eq!(replay_confirm, confirmed, "one confirmation per operation");

    // CAS: a wrong expected-old is rejected and the operation stays prepared.
    store
        .prepare_and_enqueue_audit(
            prepare(
                "op-2",
                &src,
                b"payload-2",
                "writer-a",
                1,
                Some("r1"),
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("prepare op-2");
    let err = store
        .confirm_and_enqueue_audit(
            confirm("op-2", "writer-a", 1, "c2", "r2", Some("WRONG")),
            None,
        )
        .await
        .expect_err("stale CAS must fail");
    assert!(
        matches!(err, OpStoreError::StaleRef { .. }),
        "unexpected: {err:?}"
    );
    let still = store
        .get("op-2")
        .await
        .expect("get op-2")
        .expect("op-2 exists");
    assert_eq!(still.state, OperationState::Prepared);
    store
        .confirm_and_enqueue_audit(confirm("op-2", "writer-a", 1, "c2", "r2", Some("r1")), None)
        .await
        .expect("confirm op-2");
    assert_eq!(
        store.confirmed_head(&src, REF).await.expect("head"),
        Some("r2".to_string())
    );

    // AC3 fail-before-commit: failed is terminal, head does not move.
    store
        .prepare_and_enqueue_audit(
            prepare(
                "op-3",
                &src,
                b"payload-3",
                "writer-a",
                1,
                Some("r2"),
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("prepare op-3");
    let failed = store
        .fail("op-3", "writer-a", 1, "write refused")
        .await
        .expect("fail op-3");
    assert_eq!(failed.state, OperationState::Failed);
    let err = store
        .confirm_and_enqueue_audit(confirm("op-3", "writer-a", 1, "c3", "r3", Some("r2")), None)
        .await
        .expect_err("confirm after fail must fail");
    assert!(
        matches!(err, OpStoreError::InvalidTransition { .. }),
        "unexpected: {err:?}"
    );
    assert_eq!(
        store.confirmed_head(&src, REF).await.expect("head"),
        Some("r2".to_string())
    );

    // AC3/AC4: crash after write -> indeterminate; successor is blocked
    // until reconciliation resolves the pending effect.
    store
        .prepare_and_enqueue_audit(
            prepare(
                "op-4",
                &src,
                b"payload-4",
                "writer-a",
                1,
                Some("r2"),
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("prepare op-4");
    let ind = store
        .mark_indeterminate(
            "op-4",
            "writer-a",
            1,
            "process died after push, before journal confirm",
        )
        .await
        .expect("mark indeterminate op-4");
    assert_eq!(ind.state, OperationState::Indeterminate);
    let expected_b = store.current_writer(&src, REF).await.expect("read lease");
    let err = store
        .acquire_writer(&src, REF, "writer-b", expected_b, 0)
        .await
        .expect_err("successor must be blocked by indeterminate effect");
    assert!(
        matches!(err, OpStoreError::UnresolvedEffects { count: 1 }),
        "unexpected: {err:?}"
    );
    let reconciled = store
        .reconcile(
            "op-4",
            ObservedOutcome::Present {
                confirmed_commit: "c4".to_string(),
                confirmed_ref_value: "r4".to_string(),
            },
        )
        .await
        .expect("reconcile op-4 present");
    assert_eq!(reconciled.state, OperationState::Confirmed);
    assert_eq!(reconciled.confirmed_commit.as_deref(), Some("c4"));
    assert_eq!(
        store.confirmed_head(&src, REF).await.expect("head"),
        Some("r4".to_string())
    );

    // AC4: after recovery the successor takes generation 2 and the
    // previous writer is fenced out.
    let expected_b = store.current_writer(&src, REF).await.expect("read lease");
    let lease2 = store
        .acquire_writer(&src, REF, "writer-b", expected_b, 0)
        .await
        .expect("successor acquire");
    assert_eq!(lease2.generation, 2);
    assert_eq!(lease2.writer_id, "writer-b");
    let err = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-stale",
                &src,
                b"stale",
                "writer-a",
                1,
                Some("r4"),
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect_err("stale writer prepare must fail");
    assert!(
        matches!(
            err,
            OpStoreError::StaleGeneration {
                current: 2,
                presented: 1
            }
        ),
        "unexpected: {err:?}"
    );

    store
        .prepare_and_enqueue_audit(
            prepare(
                "op-5",
                &src,
                b"payload-5",
                "writer-b",
                2,
                Some("r4"),
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("prepare op-5");
    let err = store
        .confirm_and_enqueue_audit(confirm("op-5", "writer-a", 1, "c5", "r5", Some("r4")), None)
        .await
        .expect_err("stale confirm must fail");
    assert!(
        matches!(
            err,
            OpStoreError::StaleGeneration {
                current: 2,
                presented: 1
            }
        ),
        "unexpected: {err:?}"
    );
    let c5 = store
        .confirm_and_enqueue_audit(confirm("op-5", "writer-b", 2, "c5", "r5", Some("r4")), None)
        .await
        .expect("confirm op-5");
    assert_eq!(
        store.confirmed_head(&src, REF).await.expect("head"),
        Some("r5".to_string())
    );
    let c5_replay = store
        .confirm_and_enqueue_audit(confirm("op-5", "writer-b", 2, "c5", "r5", Some("r4")), None)
        .await
        .expect("confirm op-5 replay");
    assert_eq!(c5_replay, c5);

    // AC3: indeterminate resolved absent -> failed, head unchanged.
    store
        .prepare_and_enqueue_audit(
            prepare(
                "op-6",
                &src,
                b"payload-6",
                "writer-b",
                2,
                Some("r5"),
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("prepare op-6");
    store
        .mark_indeterminate("op-6", "writer-b", 2, "crash after local write")
        .await
        .expect("indeterminate op-6");
    let rec6 = store
        .reconcile("op-6", ObservedOutcome::Absent)
        .await
        .expect("reconcile absent");
    assert_eq!(rec6.state, OperationState::Failed);
    assert_eq!(
        store.confirmed_head(&src, REF).await.expect("head"),
        Some("r5".to_string())
    );
    let rec6_replay = store
        .reconcile("op-6", ObservedOutcome::Absent)
        .await
        .expect("reconcile replay");
    assert_eq!(rec6_replay.state, OperationState::Failed);

    // AC5: projections rebuild from a confirmed revision; losing and
    // rebuilding changes neither tasks nor accepted events (audit count).
    let pending_before = store.pending_audit().await.expect("pending").len();
    let rebuild = RebuildProjection {
        source_key: src.clone(),
        ref_name: REF.to_string(),
        confirmed_commit: "c2".to_string(),
        confirmed_ref_value: "r2".to_string(),
        entries: vec![
            ProjectionEntry {
                item_id: "TASK-1".to_string(),
                content: "title one".to_string(),
            },
            ProjectionEntry {
                item_id: "TASK-2".to_string(),
                content: "title two".to_string(),
            },
        ],
    };
    let head1 = store
        .rebuild_projection(rebuild.clone())
        .await
        .expect("rebuild projection");
    assert_eq!(head1.entries.len(), 2);
    store
        .clear_projection(&src, REF)
        .await
        .expect("clear projection");
    assert!(store
        .projection(&src, REF)
        .await
        .expect("projection")
        .is_none());
    let head2 = store
        .rebuild_projection(rebuild)
        .await
        .expect("rebuild after loss");
    assert_eq!(
        head1, head2,
        "rebuild is deterministic from the confirmed revision"
    );
    assert_eq!(
        store.pending_audit().await.expect("pending").len(),
        pending_before,
        "rebuild invents no audit events"
    );
    let err = store
        .rebuild_projection(RebuildProjection {
            source_key: src.clone(),
            ref_name: REF.to_string(),
            confirmed_commit: "c-never".to_string(),
            confirmed_ref_value: "r-never".to_string(),
            entries: vec![],
        })
        .await
        .expect_err("unconfirmed rebuild must fail");
    assert!(
        matches!(err, OpStoreError::StaleRef { .. }),
        "unexpected: {err:?}"
    );

    // AC5: operational receipt has its own authority; keeping it needs
    // no commit and confirms no canonical mutation.
    let op_receipt = OperationalReceiptInput {
        idempotency_key: "remote-run-1".to_string(),
        source_key: src.clone(),
        ref_name: REF.to_string(),
        kind: "remote-execution".to_string(),
        payload: b"runner-result-ok".to_vec(),
        detail: "exit 0".to_string(),
    };
    let kept = store
        .record_operational_receipt(op_receipt.clone())
        .await
        .expect("keep receipt");
    assert_eq!(kept.kind, "remote-execution");
    let kept_replay = store
        .record_operational_receipt(op_receipt.clone())
        .await
        .expect("receipt replay");
    assert_eq!(kept_replay, kept);
    assert!(
        store.get("remote-run-1").await.expect("get").is_none(),
        "operational receipt is no journal operation"
    );
    assert_eq!(
        store.confirmed_head(&src, REF).await.expect("head"),
        Some("r5".to_string())
    );
    let mut other = op_receipt;
    other.payload = b"runner-result-different".to_vec();
    let err = store
        .record_operational_receipt(other)
        .await
        .expect_err("receipt payload mismatch");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "unexpected: {err:?}"
    );

    // AC2: service-managed profile confirms on the durable service ref;
    // external publication is a separate, later step.
    let lease_s = store
        .acquire_writer(&src2, REF, "svc-writer", None, 0)
        .await
        .expect("acquire svc");
    assert_eq!(lease_s.generation, 1);
    store
        .prepare_and_enqueue_audit(
            prepare(
                "op-svc",
                &src2,
                b"svc-payload",
                "svc-writer",
                1,
                None,
                SourceProfile::ServiceManaged,
            ),
            None,
        )
        .await
        .expect("prepare svc");
    let svc = store
        .confirm_and_enqueue_audit(confirm("op-svc", "svc-writer", 1, "cs1", "rs1", None), None)
        .await
        .expect("confirm svc");
    assert_eq!(svc.profile, SourceProfile::ServiceManaged);
    assert_eq!(
        svc.publication_state, "pending",
        "publication is separate from confirmation"
    );
    let published = store
        .mark_published("op-svc")
        .await
        .expect("mark published");
    assert_eq!(published.publication_state, "published");
    let err = store
        .mark_published("op-1")
        .await
        .expect_err("external profile has no publication step");
    assert!(
        matches!(err, OpStoreError::InvalidTransition { .. }),
        "unexpected: {err:?}"
    );

    // AC7/AC8: outbox stays pending until the owner sink confirms;
    // enqueue dedupes by identity and preserves the full actor HRN.
    let ev = audit_event(
        "ev-deliver-1",
        "op-2",
        "confirmed",
        &src,
        Some("c2"),
        Some("r2"),
    );
    let queued = store.enqueue_audit(ev.clone()).await.expect("enqueue");
    assert!(!queued.delivered);
    let queued_again = store
        .enqueue_audit(ev.clone())
        .await
        .expect("enqueue replay");
    assert_eq!(queued_again.event.event_id, "ev-deliver-1");
    assert_eq!(
        store
            .pending_audit()
            .await
            .expect("pending")
            .iter()
            .filter(|r| r.event.event_id == "ev-deliver-1")
            .count(),
        1,
        "redelivery keeps one pending event"
    );
    let delivered = store
        .mark_audit_delivered("ev-deliver-1", "sink-seq-42")
        .await
        .expect("mark delivered");
    assert!(delivered.delivered);
    assert_eq!(delivered.delivery_ref.as_deref(), Some("sink-seq-42"));
    assert_eq!(
        delivered.event.provenance.identity(),
        long_actor_hrn(),
        "HRN intact after delivery"
    );
    let after = store
        .audit_event("ev-deliver-1")
        .await
        .expect("audit lookup")
        .expect("event exists");
    assert!(after.delivered);
    let mut tampered = ev;
    tampered.outcome = "tampered".to_string();
    let err = store
        .enqueue_audit(tampered)
        .await
        .expect_err("event identity mismatch");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "unexpected: {err:?}"
    );

    // AC8: external provenance stays declared, never verified.
    let external = AuditOutboxEvent {
        event_id: "ev-external-1".to_string(),
        operation_key: None,
        action: "task.import".to_string(),
        provenance: ActorProvenance::ExternalDeclared {
            declared_author: "External Dev <dev@example.invalid>".to_string(),
        },
        source_key: Some(src.clone()),
        outcome: "observed".to_string(),
        confirmed_commit: Some("c-ext".to_string()),
        confirmed_ref_value: Some("r-ext".to_string()),
    };
    let stored = store
        .enqueue_audit(external)
        .await
        .expect("enqueue external");
    assert_eq!(stored.event.provenance.kind(), "external-declared");
    match &stored.event.provenance {
        ActorProvenance::ExternalDeclared { declared_author } => {
            assert_eq!(declared_author, "External Dev <dev@example.invalid>");
        }
        other => panic!("declared author became verified: {other:?}"),
    }
}

/// Concurrent identical prepares (possibly through two store handles over
/// one backend) must all replay the single stored record: a loser of the
/// insert race replays instead of surfacing the raw uniqueness failure,
/// and every distinct audit event carried by a caller is enqueued once.
pub async fn run_concurrent_prepare_suite(
    store_a: Arc<dyn OperationStore>,
    store_b: Arc<dyn OperationStore>,
) {
    let src = source("conc-repo-hdb");
    let lease = store_a
        .acquire_writer(&src, REF, "writer-conc", None, 0)
        .await
        .expect("acquire conc writer");
    assert_eq!(lease.generation, 1);

    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..8 {
        let store = if i % 2 == 0 {
            store_a.clone()
        } else {
            store_b.clone()
        };
        let event = audit_event(
            &format!("ev-conc-{i}"),
            "op-conc",
            "prepared",
            &src,
            None,
            None,
        );
        let src_c = src.clone();
        tasks.spawn(async move {
            store
                .prepare_and_enqueue_audit(
                    prepare(
                        "op-conc",
                        &src_c,
                        b"conc-payload",
                        "writer-conc",
                        1,
                        None,
                        SourceProfile::ExternalRemote,
                    ),
                    Some(event),
                )
                .await
        });
    }
    let mut records = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        let result = joined.expect("concurrent prepare task panicked");
        records.push(result.expect("concurrent identical prepare must replay, not fail raw"));
    }
    assert_eq!(records.len(), 8);
    assert!(
        records.iter().all(|record| record == &records[0]),
        "every concurrent prepare replays the one stored record: {records:?}"
    );
    assert_eq!(records[0].state, OperationState::Prepared);
    let stored = store_a
        .get("op-conc")
        .await
        .expect("get conc")
        .expect("one stored operation");
    assert_eq!(stored, records[0]);
    for i in 0..8 {
        assert!(
            store_a
                .audit_event(&format!("ev-conc-{i}"))
                .await
                .expect("lookup conc event")
                .is_some(),
            "audit event ev-conc-{i} from a concurrent prepare was enqueued"
        );
    }
    let failed = store_a
        .fail("op-conc", "writer-conc", 1, "concurrent probe cleanup")
        .await
        .expect("fail conc probe");
    assert_eq!(failed.state, OperationState::Failed);
}

/// Durable lease release: the stamp survives in the lease row,
/// re-acquiring a released generation is a succession (next
/// generation, blocked by unresolved operations) for the same
/// writer included, and a duplicate release of a superseded
/// generation touches nothing.
pub async fn run_lease_release_suite(store: Arc<dyn OperationStore>) {
    let src = source("release-lease-hdb");

    let lease = store
        .acquire_writer(&src, REF, "writer-a", None, 100)
        .await
        .expect("acquire generation 1");
    assert_eq!(lease.generation, 1);
    assert!(!lease.is_released());

    // Release without a lease row fails closed.
    let err = store
        .release_writer(&source("release-nowhere-hdb"), REF, "writer-a", 1, 50)
        .await
        .expect_err("release without lease must fail");
    assert!(
        matches!(err, OpStoreError::NoWriter { .. }),
        "unexpected: {err:?}"
    );

    // The stamp persists with writer and generation retained.
    let released = store
        .release_writer(&src, REF, "writer-a", 1, 50)
        .await
        .expect("release generation 1");
    assert_eq!(released.generation, 1);
    assert_eq!(released.writer_id, "writer-a");
    assert_eq!(released.released_at_unix, 50);
    let stored = store
        .current_writer(&src, REF)
        .await
        .expect("read lease")
        .expect("lease exists");
    assert_eq!(stored, released);

    // The released generation no longer validates as writer, even
    // before any successor exists: a prepare at generation 1 is
    // fenced and leaves nothing behind.
    let err = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-release-fenced",
                &src,
                b"payload-release-fenced",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect_err("released generation must not validate as writer");
    assert!(
        matches!(err, OpStoreError::StaleGeneration { .. }),
        "unexpected: {err:?}"
    );

    // Duplicate release of the still-current generation replays
    // the stored tombstone unchanged (original stamp kept).
    let replay = store
        .release_writer(&src, REF, "writer-a", 1, 60)
        .await
        .expect("duplicate release replays");
    assert_eq!(replay, released);

    // A wrong generation is refused and changes nothing.
    let err = store
        .release_writer(&src, REF, "writer-a", 99, 70)
        .await
        .expect_err("release of wrong generation must fail");
    assert!(
        matches!(
            err,
            OpStoreError::StaleGeneration {
                current: 1,
                presented: 99
            }
        ),
        "unexpected: {err:?}"
    );

    // Re-acquiring after release — same writer included — is a
    // succession to generation 2 with the stamp cleared.
    let successor = store
        .acquire_writer(&src, REF, "writer-a", Some(released.clone()), 200)
        .await
        .expect("same writer succeeds after release");
    assert_eq!(successor.generation, 2);
    assert_eq!(successor.released_at_unix, 0);

    // After succession the new generation validates as writer and
    // the released one stays fenced.
    let err = store
        .prepare_and_enqueue_audit(
            prepare(
                "op-release-old-generation",
                &src,
                b"payload-release-old",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect_err("superseded generation must not validate as writer");
    assert!(
        matches!(
            err,
            OpStoreError::StaleGeneration {
                current: 2,
                presented: 1
            }
        ),
        "unexpected: {err:?}"
    );
    store
        .prepare_and_enqueue_audit(
            prepare(
                "op-release-successor",
                &src,
                b"payload-release-successor",
                "writer-a",
                2,
                None,
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("successor generation validates as writer");
    store
        .fail(
            "op-release-successor",
            "writer-a",
            2,
            "release fencing probe cleanup",
        )
        .await
        .expect("fail successor probe");

    // Duplicating the old release now that generation 2 holds
    // fails stale and leaves the successor lease untouched.
    let err = store
        .release_writer(&src, REF, "writer-a", 1, 80)
        .await
        .expect_err("superseded release must fail");
    assert!(
        matches!(
            err,
            OpStoreError::StaleGeneration {
                current: 2,
                presented: 1
            }
        ),
        "unexpected: {err:?}"
    );
    let held = store
        .current_writer(&src, REF)
        .await
        .expect("read lease")
        .expect("lease exists");
    assert_eq!(held, successor);

    // An indeterminate operation blocks succession after release
    // for a different writer and for the releasing writer alike,
    // until explicit reconciliation.
    store
        .prepare_and_enqueue_audit(
            prepare(
                "op-release-indeterminate",
                &src,
                b"payload-release",
                "writer-a",
                2,
                None,
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("prepare at generation 2");
    store
        .mark_indeterminate("op-release-indeterminate", "writer-a", 2, "crash window")
        .await
        .expect("operation becomes indeterminate");
    let released2 = store
        .release_writer(&src, REF, "writer-a", 2, 90)
        .await
        .expect("release generation 2");
    for writer in ["writer-b", "writer-a"] {
        let err = store
            .acquire_writer(&src, REF, writer, Some(released2.clone()), 300)
            .await
            .expect_err("succession blocked while indeterminate");
        assert!(
            matches!(err, OpStoreError::UnresolvedEffects { .. }),
            "unexpected for {writer}: {err:?}"
        );
    }
    store
        .reconcile("op-release-indeterminate", ObservedOutcome::Absent)
        .await
        .expect("reconcile absent");
    let third = store
        .acquire_writer(&src, REF, "writer-b", Some(released2), 300)
        .await
        .expect("successor after reconciliation");
    assert_eq!(third.generation, 3);
    assert_eq!(third.writer_id, "writer-b");
    assert_eq!(third.released_at_unix, 0);
}
