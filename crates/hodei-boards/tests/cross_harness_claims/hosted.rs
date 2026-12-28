//! Hosted in-process journeys: two service instances over the same
//! operation journal.

use super::*;

/// AC1+AC3 (hosted): a second service instance over the same journal
/// must not treat the first instance's live lease as expired merely
/// because its own in-process registry has never seen the expiry.
/// The same principal through the second instance reclaims the same
/// generation (adoption), and the original token stays valid.
#[tokio::test]
async fn second_hosted_instance_cannot_steal_live_lease_unknown_expiry() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims through instance A");
    assert_eq!(first.generation, 1);
    let alice_token = first.token().expect("alice token");

    let error = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_100, None, None)
        .await
        .expect_err("instance B must not steal a lease whose expiry it cannot prove");
    assert!(
        matches!(error, HostedClaimError::Claim(ClaimError::Contended { .. })),
        "{error:?}"
    );

    // Same principal, fresh instance: adoption at the same generation.
    let adopted = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_100, None, None)
        .await
        .expect("recovering alice adopts through instance B");
    assert_eq!(
        adopted.generation, 1,
        "adoption resumes the journal generation"
    );

    service_a
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 1_200, None)
        .await
        .expect("original token still confirms after adoption");
}

/// AC1 (hosted, simultaneous): both instances claim the same empty
/// scope at the same barrier release. Exactly one obtains a claim.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_hosted_instances_exactly_one_claim_wins() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;
    let bob_subject = claim_principal(&bob).expect("bob principal").subject;

    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let spawn_claim = {
        let barrier = barrier.clone();
        move |service: Arc<HostedClaimService>, who: VerifiedContext| {
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                service
                    .claim(&who, &scope(), "HDB-1", 3_600, 1_000, None, None)
                    .await
            })
        }
    };
    let alice_attempt = spawn_claim(service_a.clone(), alice.clone());
    let bob_attempt = spawn_claim(service_b.clone(), bob.clone());
    barrier.wait().await;
    let alice_result = alice_attempt.await.expect("alice attempt");
    let bob_result = bob_attempt.await.expect("bob attempt");

    let outcomes = [(&alice_subject, &alice_result), (&bob_subject, &bob_result)];
    let winners: Vec<&String> = outcomes
        .iter()
        .filter(|(_, result)| result.is_ok())
        .map(|(subject, _)| *subject)
        .collect();
    assert_eq!(
        winners.len(),
        1,
        "exactly one instance may win: alice={alice_result:?} bob={bob_result:?}"
    );
    let winner_subject = winners[0].as_str();
    let winner_record = if winner_subject == alice_subject.as_str() {
        alice_result.expect("alice won")
    } else {
        bob_result.expect("bob won")
    };
    assert_eq!(winner_record.generation, 1);
    assert_eq!(
        winner_record.holder_subject.as_deref(),
        Some(winner_subject)
    );
    let lease = store
        .current_writer(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("lease")
        .expect("lease exists");
    assert_eq!(lease.writer_id, winner_subject);
    assert_eq!(lease.generation, 1);
}

/// AC2 (hosted): after a legitimate succession performed through
/// instance B (adopt, release, bob claims generation 2), instance
/// A's generation-1 token is fenced at A's own confirmation and
/// renewal points and at the journal prepare point.
#[tokio::test]
async fn stale_token_fenced_across_hosted_instances() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims through instance A");
    let alice_token = first.token().expect("alice token");

    // Legit succession driven entirely through instance B.
    let adopted = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_100, None, None)
        .await
        .expect("alice adopts through instance B");
    assert_eq!(adopted.generation, 1);
    service_b
        .release(
            &alice,
            &scope(),
            "HDB-1",
            &adopted.token().expect("adopted token"),
        )
        .await
        .expect("alice releases through instance B");
    let second = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_110, None, None)
        .await
        .expect("bob succeeds through instance B");
    assert_eq!(second.generation, 2);
    let bob_token = second.token().expect("bob token");

    // Instance A's stale registry must never authorize anything.
    let error = service_a
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 1_120, None)
        .await
        .expect_err("superseded token must not confirm through instance A");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
    );
    let error = service_a
        .renew(&alice, &scope(), "HDB-1", &alice_token, 3_600, 1_120)
        .await
        .expect_err("superseded token must not renew through instance A");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. })
                | HostedClaimError::Claim(ClaimError::Expired { .. })
        ),
        "{error:?}"
    );
    let fenced = store
        .prepare_and_enqueue_audit(
            prepare(
                "HDB-1",
                "op-stale-cross",
                &alice_subject,
                1,
                b"stale-payload",
            ),
            None,
        )
        .await
        .expect_err("journal fences the superseded generation");
    assert!(
        matches!(
            fenced,
            OpStoreError::StaleGeneration {
                current: 2,
                presented: 1
            }
        ),
        "{fenced:?}"
    );

    service_b
        .assert_confirmation(&scope(), "HDB-1", &bob_token, 1_120, None)
        .await
        .expect("successor token confirms through instance B");
}

/// AC4+AC3 (hosted): harness A crashes with an indeterminate
/// operation. A fresh instance B sees the operation unresolved at
/// any clock time, adopts it by identity (re-prepare replays the one
/// stored record; a different payload is refused), reconciles the
/// observed effect exactly once, and the same principal then
/// reclaims the same journal generation.
#[tokio::test]
async fn hosted_recovery_adopts_operation_without_duplicating_effects() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims through instance A");
    let alice_token = first.token().expect("alice token");
    let prepared = store
        .prepare_and_enqueue_audit(
            prepare(
                "HDB-1",
                "op-recover",
                &alice_subject,
                1,
                b"recover-payload-op",
            ),
            None,
        )
        .await
        .expect("alice prepares the operation");
    assert_eq!(prepared.state, OperationState::Prepared);
    store
        .mark_indeterminate("op-recover", &alice_subject, 1, "crash window")
        .await
        .expect("crash leaves the operation indeterminate");

    // Instance B: the incompatible writer is quarantined at any clock.
    let error = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_000_000, None, None)
        .await
        .expect_err("live indeterminate operation blocks instance B forever");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::Quarantined { .. })
        ),
        "{error:?}"
    );
    // Even the holder's fresh instance cannot claim past it; recovery
    // adopts the operation at the journal, it does not re-claim over it.
    let error = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000_000, None, None)
        .await
        .expect_err("holder recovery also stops at the live operation");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::Quarantined { .. })
        ),
        "{error:?}"
    );

    // Adoption: exactly one unresolved record, replayed by identity.
    let unresolved = store
        .unresolved(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("list unresolved");
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].idempotency_key, "op-recover");
    assert_eq!(unresolved[0].state, OperationState::Indeterminate);
    let replayed = store
        .prepare_and_enqueue_audit(
            prepare(
                "HDB-1",
                "op-recover",
                &alice_subject,
                1,
                b"recover-payload-op",
            ),
            None,
        )
        .await
        .expect("re-prepare adopts the stored record");
    assert_eq!(replayed, unresolved[0]);
    let mismatched = store
        .prepare_and_enqueue_audit(
            prepare(
                "HDB-1",
                "op-recover",
                &alice_subject,
                1,
                b"different-payload",
            ),
            None,
        )
        .await
        .expect_err("a different payload under the same identity is refused");
    assert!(
        matches!(mismatched, OpStoreError::PayloadMismatch { .. }),
        "{mismatched:?}"
    );
    let still_one = store
        .unresolved(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("list unresolved again");
    assert_eq!(still_one.len(), 1, "adoption duplicated no operation");

    // Reconcile the observed effect once; replaying the confirm is a no-op.
    let reconciled = store
        .reconcile(
            "op-recover",
            ObservedOutcome::Present {
                confirmed_commit: "commit-rec".to_string(),
                confirmed_ref_value: "ref-rec".to_string(),
            },
        )
        .await
        .expect("effect present");
    assert_eq!(reconciled.state, OperationState::Confirmed);
    let replayed_confirm = store
        .confirm_and_enqueue_audit(
            ConfirmOperation {
                idempotency_key: "op-recover".to_string(),
                writer_id: alice_subject.clone(),
                generation: 1,
                confirmed_commit: "commit-rec".to_string(),
                confirmed_ref_value: "ref-rec".to_string(),
                expected_old_ref_value: None,
            },
            None,
        )
        .await
        .expect("identical confirm replays without a second effect");
    assert_eq!(replayed_confirm, reconciled);
    let head = store
        .confirmed_head(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("confirmed head")
        .expect("head recorded once");
    assert_eq!(head, "ref-rec");
    let different_confirm = store
        .confirm_and_enqueue_audit(
            ConfirmOperation {
                idempotency_key: "op-recover".to_string(),
                writer_id: alice_subject.clone(),
                generation: 1,
                confirmed_commit: "commit-other".to_string(),
                confirmed_ref_value: "ref-other".to_string(),
                expected_old_ref_value: None,
            },
            None,
        )
        .await
        .expect_err("a different confirm after reconciliation is refused");
    assert!(
        matches!(different_confirm, OpStoreError::InvalidTransition { .. }),
        "{different_confirm:?}"
    );

    // Same principal reclaims the same journal generation through B;
    // instance A's original token remains the adopted one.
    let adopted = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 2_000, None, None)
        .await
        .expect("alice reclaims after reconciliation");
    assert_eq!(adopted.generation, 1, "recovery resumes generation 1");
    service_a
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 2_010, None)
        .await
        .expect("pre-crash token is the adopted token");
}

/// AC1 (hosted, sequential steal through a stale registry key):
/// bob claims generation 1 through B and releases it there, adopts
/// generation 1 through A (A keeps a bob generation-1 registry key),
/// alice succeeds generation 2 through B with a live lease, and
/// bob's re-claim through A must be Contended. A stale registry key
/// must never bypass the unknown-expiry guard for alice's lease.
#[tokio::test]
async fn stale_registry_key_cannot_steal_successor_lease() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;

    let first = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("bob claims via B");
    assert_eq!(first.generation, 1);
    service_b
        .release(&bob, &scope(), "HDB-1", &first.token().expect("bob token"))
        .await
        .expect("bob releases via B");

    // Bob adopts generation 1 through A: registry_A gains the stale key.
    let adopted = service_a
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_100, None, None)
        .await
        .expect("bob adopts via A");
    assert_eq!(adopted.generation, 1);

    // Alice succeeds generation 2 through B, live lease.
    let second = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_110, None, None)
        .await
        .expect("alice succeeds via B");
    assert_eq!(second.generation, 2);
    let alice_token = second.token().expect("alice token");
    assert!(second.lease_expires_at_unix > 1_120, "alice lease is live");

    let reclaim = service_a
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_120, None, None)
        .await;
    assert!(
        matches!(
            reclaim,
            Err(HostedClaimError::Claim(ClaimError::Contended { .. }))
        ),
        "bob must be contended by alice's live gen2 lease, got {reclaim:?}"
    );

    service_b
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 1_130, None)
        .await
        .expect("alice token still confirms");
}

/// AC1/AC3 (hosted, crash): with the lease expiry durable in the
/// journal, a fresh instance (empty registry, as after a holder
/// crash) both honours a renewal the holder made elsewhere and
/// succeeds once that durable expiry has passed. Before durable
/// expiry this wedged forever: unknown expiry denied every
/// different holder at any clock.
#[tokio::test]
async fn durable_expiry_and_renewal_survive_holder_crash() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims through A");
    let alice_token = first.token().expect("alice token");
    // Renewal through A extends the lease to 2000 + 3600 = 5600.
    service_a
        .renew(&alice, &scope(), "HDB-1", &alice_token, 3_600, 2_000)
        .await
        .expect("alice renews through A");

    // Past the original expiry (4600) but inside the renewal: the
    // fresh instance B must still contend.
    let error = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 5_000, None, None)
        .await
        .expect_err("renewed durable expiry still blocks a fresh instance");
    assert!(
        matches!(error, HostedClaimError::Claim(ClaimError::Contended { .. })),
        "{error:?}"
    );

    // After the durable expiry passes, succession works from B.
    let second = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 5_700, None, None)
        .await
        .expect("bob succeeds after the durable expiry passes");
    assert_eq!(second.generation, 2);

    let error = service_a
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 5_800, None)
        .await
        .expect_err("crashed holder token is fenced after succession");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
    );
}
