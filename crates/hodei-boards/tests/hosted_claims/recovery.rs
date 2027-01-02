//! Recovery tests: lost prepare responses recovered by key,
//! indeterminate operations quarantined until reconciled, offline
//! provisional intents and next-claim recovery by operation
//! without reserving another task.

use super::*;

#[tokio::test]
async fn hosted_expired_lease_with_indeterminate_stays_quarantined_until_reconcile() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store.clone(), authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_principal = claim_principal(&alice).expect("alice principal");

    service
        .claim(&alice, &scope(), "HDB-1", 60, 1_000, None, None)
        .await
        .expect("alice claims");
    store
        .prepare_and_enqueue_audit(
            prepare("op-indeterminate", &alice_principal.subject, 1),
            None,
        )
        .await
        .expect("alice prepares");
    store
        .mark_indeterminate(
            "op-indeterminate",
            &alice_principal.subject,
            1,
            "crash window",
        )
        .await
        .expect("operation becomes indeterminate");

    // Lease expired long ago, but the indeterminate effect may have
    // landed: succession is refused at any clock time.
    let error = service
        .claim(&bob, &scope(), "HDB-1", 60, 1_000_000, None, None)
        .await
        .expect_err("quarantine blocks succession");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::Quarantined { .. })
        ),
        "{error:?}"
    );
    // And the journal itself refuses a successor lease.
    let bob_principal = claim_principal(&bob).expect("bob principal");
    let expected_bob = store
        .current_writer(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("read lease");
    let journal_error = store
        .acquire_writer(
            &source_hrn().canonical(),
            &claim_ref("HDB-1"),
            &bob_principal.subject,
            expected_bob,
            0,
        )
        .await
        .expect_err("journal refuses succession with unresolved effects");
    assert!(
        matches!(journal_error, OpStoreError::UnresolvedEffects { .. }),
        "{journal_error:?}"
    );

    // Explicit reconciliation (effect absent) clears the quarantine;
    // only then does the successor acquire generation 2.
    store
        .reconcile("op-indeterminate", ObservedOutcome::Absent)
        .await
        .expect("reconcile absent");
    let second = service
        .claim(&bob, &scope(), "HDB-1", 60, 1_000_000, None, None)
        .await
        .expect("bob succeeds after reconciliation");
    assert_eq!(second.generation, 2);
}

/// Criterion 2 (HDB-78): an offline session keeps only a local
/// provisional intention (no journal lease, no global exclusivity,
/// no successor blocked). Its draft survives provisional expiry;
/// confirming rechecks the observed generation: preserved with
/// the live successor's holder/generation/expiry while he holds,
/// confirmed as the next generation once his lease has lapsed
/// with no unresolved operations.
#[tokio::test]
async fn offline_provisional_preserves_draft_and_rechecks_generation() {
    let inner: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let flaky_store = flaky(inner.clone());
    let alice_store: Arc<dyn OperationStore> = flaky_store.clone();
    let service_a = HostedClaimService::new(alice_store, authorizer());
    let service_b = HostedClaimService::new(inner.clone(), authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;
    let bob_subject = claim_principal(&bob).expect("bob principal").subject;

    // Alice's machine cannot reach the provider.
    flaky_store.down.store(true, Ordering::SeqCst);
    let outcome = service_a
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-offline-1",
            b"draft-bytes",
            0,
            60,
            60,
            1_000,
            None,
            None,
        )
        .await
        .expect("offline journey keeps a provisional intent");
    let intent = match outcome {
        ClaimOperationOutcome::Provisional(intent) => intent,
        other => panic!("expected provisional outcome, got {other:?}"),
    };
    assert!(!intent.grants_global_exclusivity());
    assert_eq!(intent.draft, b"draft-bytes".to_vec());
    assert_eq!(intent.observed_generation, 0);
    assert_eq!(intent.provisional_expires_at_unix, 1_060);
    assert!(intent.is_expired_at(5_000));
    // No global lease exists: the provisional blocked nobody.
    assert!(
        inner
            .current_writer(&source_hrn().canonical(), &claim_ref("HDB-1"))
            .await
            .expect("read lease")
            .is_none(),
        "provisional intent must not write the journal lease"
    );
    // A read-only principal cannot even register an intention.
    let ingest = context_for("ingest").await;
    let denied = service_a
        .provisional_intent(
            &ingest,
            &scope(),
            "HDB-1",
            "op-ingest",
            b"x".to_vec(),
            0,
            60,
            1_000,
        )
        .await
        .expect_err("read-only principal must not hold an intention");
    assert!(
        matches!(denied, HostedClaimError::NotAuthorized),
        "{denied:?}"
    );

    // Bob, online on his own machine, confirms globally.
    let bob_record = service_b
        .claim(&bob, &scope(), "HDB-1", 60, 1_000, None, None)
        .await
        .expect("bob claims while alice is offline");
    assert_eq!(bob_record.generation, 1);
    assert_eq!(bob_record.lease_expires_at_unix, 1_060);
    let bob_token = bob_record.token().expect("bob token");

    // Bob cannot confirm Alice's intention for her.
    let wrong_holder = service_b
        .confirm_provisional(&bob, &scope(), &intent, 60, 1_030, None)
        .await
        .expect_err("another principal cannot confirm the intent");
    assert!(
        matches!(
            wrong_holder,
            HostedClaimError::Claim(ClaimError::WrongHolder)
        ),
        "{wrong_holder:?}"
    );

    // Alice reconnects while Bob's lease is live.
    flaky_store.down.store(false, Ordering::SeqCst);
    let preserved = service_a
        .confirm_provisional(&alice, &scope(), &intent, 60, 1_030, None)
        .await
        .expect("generation check preserves the intent");
    match &preserved {
        ProvisionalOutcome::Preserved {
            intent: kept,
            holder_subject,
            generation,
            lease_expires_at_unix,
        } => {
            assert_eq!(kept.draft, b"draft-bytes".to_vec());
            assert_eq!(holder_subject.as_deref(), Some(bob_subject.as_str()));
            assert_eq!(*generation, 1);
            assert_eq!(*lease_expires_at_unix, 1_060);
        }
        other => panic!("expected Preserved, got {other:?}"),
    }
    // Bob still confirms undisturbed; Alice's draft survives even
    // past the provisional expiry, in the session registry.
    service_b
        .assert_confirmation(&scope(), "HDB-1", &bob_token, 1_030, None)
        .await
        .expect("bob undisturbed by the provisional intent");
    let kept = service_a
        .provisional(&scope(), "HDB-1", "op-offline-1")
        .await
        .expect("intent kept after expiry");
    assert_eq!(kept.draft, b"draft-bytes".to_vec());
    assert!(kept.is_expired_at(5_000));

    // After Bob's lease lapses with no unresolved operations, the
    // same intent confirms as generation 2 and is consumed.
    let confirmed = service_a
        .confirm_provisional(&alice, &scope(), &intent, 60, 5_000, None)
        .await
        .expect("confirm after successor lapse");
    match confirmed {
        ProvisionalOutcome::Confirmed(record) => {
            assert_eq!(record.generation, 2);
            assert_eq!(
                record.holder_subject.as_deref(),
                Some(alice_subject.as_str())
            );
            assert_eq!(record.lease_expires_at_unix, 5_060);
        }
        other => panic!("expected Confirmed, got {other:?}"),
    }
    assert!(
        service_a
            .provisional(&scope(), "HDB-1", "op-offline-1")
            .await
            .is_none(),
        "confirmed intent is consumed"
    );
}

/// Criterion 3 (HDB-78): a prepare response lost after the
/// journal committed is recovered by consulting the operation
/// key: the existing operation and its conserved draft are
/// adopted, nothing is re-emitted (prepare ran once, the claim
/// is not renewed), a semantic change under the same key is
/// rejected, and no successor is reassigned by silence while the
/// operation is unresolved. After the operation confirms and
/// the holder validly releases, the successor acquires the next
/// generation and the old token stays fenced.
#[tokio::test]
async fn lost_response_recovers_by_key_and_release_allows_succession() {
    let inner: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let flaky_store = flaky(inner.clone());
    flaky_store
        .lose_prepare_response
        .store(true, Ordering::SeqCst);
    let alice_store: Arc<dyn OperationStore> = flaky_store.clone();
    let service = HostedClaimService::new(alice_store, authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;

    let first = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-lost-1",
            b"work-body",
            0,
            3_600,
            60,
            1_000,
            None,
            None,
        )
        .await
        .expect("lost prepare response still adopts the landed operation");
    let (operation, record) = match first {
        ClaimOperationOutcome::AdoptedExisting {
            operation,
            record,
            draft,
        } => {
            assert_eq!(draft, b"work-body".to_vec(), "conserved draft recovered");
            (operation, record.expect("adopted claim record"))
        }
        other => panic!("expected AdoptedExisting, got {other:?}"),
    };
    assert_eq!(operation.state, OperationState::Prepared);
    assert_eq!(operation.generation, 1);
    assert_eq!(record.generation, 1);
    assert_eq!(record.lease_expires_at_unix, 4_600);
    assert_eq!(flaky_store.prepare_count(), 1, "prepared exactly once");

    // Retry after the lost response: consult-first adoption, no
    // second prepare and no lease renewal (expiry unchanged).
    let retry = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-lost-1",
            b"work-body",
            0,
            3_600,
            60,
            1_010,
            None,
            None,
        )
        .await
        .expect("retry adopts by key");
    match retry {
        ClaimOperationOutcome::AdoptedExisting {
            operation: adopted,
            record: adopted_record,
            draft,
        } => {
            assert_eq!(adopted, operation);
            assert_eq!(draft, b"work-body".to_vec());
            assert_eq!(
                adopted_record.expect("record").lease_expires_at_unix,
                4_600,
                "adoption must not renew or re-claim"
            );
        }
        other => panic!("expected AdoptedExisting, got {other:?}"),
    }
    assert_eq!(flaky_store.prepare_count(), 1, "no duplicate emission");

    // A semantic change under the same key needs a new identity.
    let changed = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-lost-1",
            b"other-body",
            0,
            3_600,
            60,
            1_010,
            None,
            None,
        )
        .await
        .expect_err("different draft under the same key must fail");
    assert!(
        matches!(
            changed,
            HostedClaimError::Claim(ClaimError::InvalidInput("operation identity"))
        ),
        "{changed:?}"
    );

    // Silence reassignment check: long after Alice's lease expiry
    // (4_600) the unresolved operation still blocks Bob. Via
    // `claim_operation` the authorized loser now sees Alice's
    // holder facts (review fix B1) instead of a bare quarantine.
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;
    let quarantined = service
        .claim_operation(
            &bob,
            &scope(),
            "HDB-1",
            "op-bob-1",
            b"bob-body",
            0,
            3_600,
            60,
            100_000,
            None,
            None,
        )
        .await
        .expect_err("unresolved operation blocks silent succession");
    assert!(
        matches!(
            &quarantined,
            HostedClaimError::Claim(ClaimError::Contended {
                holder_subject,
                generation: 1,
                lease_expires_at_unix: 4_600,
            }) if holder_subject.as_deref() == Some(alice_subject.as_str())
        ),
        "authorized loser sees holder facts despite quarantine: {quarantined:?}"
    );

    // Alice confirms her operation (generation rechecked), then
    // validly releases; only then does Bob succeed at generation 2.
    let confirmed = service
        .confirm_claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-lost-1",
            "commit-1",
            "ref-1",
            1_020,
        )
        .await
        .expect("confirm claim operation");
    assert_eq!(confirmed.state, OperationState::Confirmed);
    let old_token = record.token().expect("alice token");
    let released = service
        .release(&alice, &scope(), "HDB-1", &old_token)
        .await
        .expect("valid release");
    assert_eq!(released.status, "released");
    assert_eq!(released.generation, 1);

    let succession = service
        .claim_operation(
            &bob,
            &scope(),
            "HDB-1",
            "op-bob-1",
            b"bob-body",
            1,
            3_600,
            60,
            1_030,
            None,
            None,
        )
        .await
        .expect("successor after valid release");
    match succession {
        ClaimOperationOutcome::Claimed { record, operation } => {
            assert_eq!(record.generation, 2);
            assert_eq!(operation.generation, 2);
            assert_eq!(operation.state, OperationState::Prepared);
        }
        other => panic!("expected Claimed, got {other:?}"),
    }
    let fenced = service
        .assert_confirmation(&scope(), "HDB-1", &old_token, 1_040, None)
        .await
        .expect_err("old generation stays fenced after succession");
    assert!(
        matches!(
            fenced,
            HostedClaimError::Claim(ClaimError::StaleGeneration {
                current: 2,
                presented: 1
            })
        ),
        "{fenced:?}"
    );
}

/// Criterion 3 (HDB-78), indeterminate side: a live but
/// indeterminate operation is adopted without re-emission, blocks
/// succession at any clock time, and only an explicit
/// reconciliation (absent) frees the successor generation.
#[tokio::test]
async fn indeterminate_operation_blocks_succession_until_reconciled() {
    let inner: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(inner.clone(), authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;

    let claimed = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-ind-1",
            b"ind-body",
            0,
            60,
            60,
            1_000,
            None,
            None,
        )
        .await
        .expect("alice claims with operation");
    match claimed {
        ClaimOperationOutcome::Claimed { record, operation } => {
            assert_eq!(record.generation, 1);
            assert_eq!(operation.state, OperationState::Prepared);
        }
        other => panic!("expected Claimed, got {other:?}"),
    }
    inner
        .mark_indeterminate("op-ind-1", &alice_subject, 1, "crash window")
        .await
        .expect("operation becomes indeterminate");

    // Adoption of the indeterminate operation: same key, same
    // conserved draft, no re-emission decision made here.
    let adopted = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-ind-1",
            b"ind-body",
            0,
            60,
            60,
            2_000,
            None,
            None,
        )
        .await
        .expect("indeterminate operation adopted by key");
    match adopted {
        ClaimOperationOutcome::AdoptedExisting {
            operation,
            record,
            draft,
        } => {
            assert_eq!(operation.state, OperationState::Indeterminate);
            assert_eq!(draft, b"ind-body".to_vec());
            assert_eq!(record.expect("record").generation, 1);
        }
        other => panic!("expected AdoptedExisting, got {other:?}"),
    }

    // No reassignment by silence, however much time passes.
    let blocked = service
        .claim(&bob, &scope(), "HDB-1", 60, 1_000_000, None, None)
        .await
        .expect_err("indeterminate effect blocks succession forever");
    assert!(
        matches!(
            blocked,
            HostedClaimError::Claim(ClaimError::Quarantined { .. })
        ),
        "{blocked:?}"
    );

    // Explicit reconciliation (effect absent) fails the operation;
    // adoption then reports the terminal result with no record,
    // and only now does the successor acquire generation 2.
    inner
        .reconcile("op-ind-1", ObservedOutcome::Absent)
        .await
        .expect("reconcile absent");
    let failed = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-ind-1",
            b"ind-body",
            0,
            60,
            60,
            1_000_000,
            None,
            None,
        )
        .await
        .expect("failed operation adopted by key");
    match failed {
        ClaimOperationOutcome::AdoptedExisting {
            operation, record, ..
        } => {
            assert_eq!(operation.state, OperationState::Failed);
            assert!(record.is_none(), "failed operation holds no claim");
        }
        other => panic!("expected AdoptedExisting, got {other:?}"),
    }
    let successor = service
        .claim_operation(
            &bob,
            &scope(),
            "HDB-1",
            "op-bob-ind",
            b"bob-body",
            1,
            60,
            60,
            1_000_000,
            None,
            None,
        )
        .await
        .expect("successor after explicit reconciliation");
    match successor {
        ClaimOperationOutcome::Claimed { record, operation } => {
            assert_eq!(record.generation, 2);
            assert_eq!(operation.generation, 2);
        }
        other => panic!("expected Claimed, got {other:?}"),
    }
}

/// Review minor (b): provisional expiry saturates at `i64::MAX`
/// instead of overflowing near the bound.
#[tokio::test]
async fn provisional_expiry_saturates_near_i64_max() {
    let service = HostedClaimService::new(
        Arc::new(SqliteOperationStore::in_memory().expect("store")),
        authorizer(),
    );
    let alice = context_for("alice").await;
    let intent = service
        .provisional_intent(
            &alice,
            &scope(),
            "HDB-1",
            "op-sat-1",
            b"sat-body".to_vec(),
            0,
            60,
            i64::MAX - 10,
        )
        .await
        .expect("provisional intent near i64::MAX");
    assert_eq!(intent.provisional_expires_at_unix, i64::MAX);
}

/// Criterion 3 (hosted): after a confirmed next-claim reservation
/// whose context delivery failed, recovering by the exact
/// operation identity and conserved draft returns the same
/// reservation without re-emitting the operation and without
/// reserving another task; a changed draft under the same key
/// fails closed.
#[tokio::test]
async fn hosted_next_recovery_by_operation_without_reserving_another() {
    let inner: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let flaky_store = flaky(inner.clone());
    let alice_store: Arc<dyn OperationStore> = flaky_store.clone();
    let service = HostedClaimService::new(alice_store, next_authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let tasks = vec![
        next_task("HDB-1", "high", &[]),
        next_task("HDB-2", "low", &[]),
    ];
    let candidates = ranked_next(&service, &alice, &tasks).await;
    let outcome = service
        .claim_next_operation(
            &alice,
            &scope(),
            &candidates,
            "op-rec-next",
            3_600,
            60,
            1_000,
        )
        .await
        .expect("alice next claim");
    let (operation_key, draft, record, operation) = match &outcome {
        NextClaimOperationOutcome::Claimed {
            task_id,
            operation_key,
            record,
            operation,
            draft,
            ..
        } => {
            assert_eq!(task_id, "HDB-1");
            (
                operation_key.clone(),
                draft.clone(),
                record.clone(),
                operation.clone(),
            )
        }
        other => panic!("expected Claimed, got {other:?}"),
    };
    assert_eq!(flaky_store.prepare_count(), 1, "prepared exactly once");

    // Simulated context-delivery failure after confirmation: the
    // caller keeps only the operation receipt (key + draft) and
    // recovers by operation. Nothing is re-emitted, the lease is
    // not renewed, and HDB-2 stays unreserved.
    let recovered = service
        .recover_claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            &operation_key,
            &draft,
            3_600,
            60,
            1_010,
        )
        .await
        .expect("recover by operation");
    match &recovered {
        NextClaimOperationOutcome::Claimed {
            task_id,
            record: recovered_record,
            operation: recovered_operation,
            draft: recovered_draft,
            recovered_existing,
            ..
        } => {
            assert_eq!(task_id, "HDB-1");
            assert!(*recovered_existing, "must adopt the existing operation");
            // Same confirmed reservation: scope, holder, generation
            // and lease. The recovered record also reflects the
            // journal quarantine of its own prepared operation,
            // which the pre-prepare record could not yet show.
            assert_eq!(recovered_record.scope, record.scope);
            assert_eq!(recovered_record.holder_subject, record.holder_subject);
            assert_eq!(recovered_record.generation, record.generation);
            assert_eq!(
                recovered_record.lease_expires_at_unix,
                record.lease_expires_at_unix
            );
            assert_eq!(*recovered_operation, operation);
            assert_eq!(*recovered_draft, draft);
        }
        other => panic!("expected recovered Claimed, got {other:?}"),
    }
    assert_eq!(flaky_store.prepare_count(), 1, "no duplicate emission");
    assert!(
        service
            .current_record(&scope(), "HDB-2", 1_010)
            .await
            .expect("current HDB-2")
            .is_none(),
        "recovery must not reserve another task"
    );

    // A changed draft under the same key fails closed and still
    // reserves nothing else.
    let changed = service
        .recover_claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            &operation_key,
            b"tampered-draft",
            3_600,
            60,
            1_020,
        )
        .await
        .expect_err("changed draft under same key must fail");
    assert!(
        matches!(
            changed,
            HostedClaimError::Claim(ClaimError::InvalidInput("operation identity"))
        ),
        "{changed:?}"
    );
    assert_eq!(flaky_store.prepare_count(), 1);

    // Bob can still take the second task afterwards, proving the
    // recovery above reserved nothing for alice beyond HDB-1.
    let bob_candidates = ranked_next(&service, &bob, &tasks).await;
    let bob_outcome = service
        .claim_next_operation(
            &bob,
            &scope(),
            &bob_candidates,
            "op-bob-next2",
            3_600,
            60,
            1_030,
        )
        .await
        .expect("bob next claim after recovery");
    match &bob_outcome {
        NextClaimOperationOutcome::Claimed {
            task_id, record, ..
        } => {
            assert_eq!(task_id, "HDB-2");
            assert_eq!(record.generation, 1);
        }
        other => panic!("expected bob Claimed HDB-2, got {other:?}"),
    }
}

/// HDB-171 characterization (before/after the hosted claims split):
/// the lost-response retry and post-release succession journeys
/// through the public API, with the exact observable results the
/// refactor must preserve. A prepare whose response is lost after
/// the journal committed is adopted by key (never re-emitted, the
/// lease is not renewed by adoption), a changed draft under the
/// same key fails as an identity mismatch, silence past expiry
/// never reassigns while the operation is unresolved, and only a
/// valid confirmation plus release admits the successor at the
/// next generation with the old token fenced.
#[tokio::test]
async fn hdb171_lost_response_retry_then_succession_after_release() {
    let inner: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let flaky_store = flaky(inner.clone());
    flaky_store
        .lose_prepare_response
        .store(true, Ordering::SeqCst);
    let alice_store: Arc<dyn OperationStore> = flaky_store.clone();
    let service = HostedClaimService::new(alice_store, authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;
    let bob_subject = claim_principal(&bob).expect("bob principal").subject;

    // Lost prepare response: the operation landed, so the call
    // adopts it by key instead of failing or re-emitting.
    let first = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-hdb171-1",
            b"hdb171-body",
            0,
            3_600,
            60,
            1_000,
            None,
            None,
        )
        .await
        .expect("lost prepare response adopts the landed operation");
    let (operation, record) = match first {
        ClaimOperationOutcome::AdoptedExisting {
            operation,
            record,
            draft,
        } => {
            assert_eq!(draft, b"hdb171-body".to_vec(), "conserved draft recovered");
            (operation, record.expect("adopted claim record"))
        }
        other => panic!("expected AdoptedExisting, got {other:?}"),
    };
    assert_eq!(operation.state, OperationState::Prepared);
    assert_eq!(operation.generation, 1);
    assert_eq!(operation.idempotency_key, "op-hdb171-1");
    assert_eq!(record.generation, 1);
    assert_eq!(record.lease_expires_at_unix, 4_600);
    assert_eq!(
        record.holder_subject.as_deref(),
        Some(alice_subject.as_str())
    );
    assert_eq!(flaky_store.prepare_count(), 1, "prepared exactly once");

    // Retry after the lost response: same key and draft adopt the
    // identical operation; no second prepare, no lease renewal.
    let retry = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-hdb171-1",
            b"hdb171-body",
            0,
            3_600,
            60,
            1_010,
            None,
            None,
        )
        .await
        .expect("retry adopts by key");
    match retry {
        ClaimOperationOutcome::AdoptedExisting {
            operation: adopted,
            record: adopted_record,
            draft,
        } => {
            assert_eq!(adopted, operation);
            assert_eq!(draft, b"hdb171-body".to_vec());
            let adopted_record = adopted_record.expect("adopted record on retry");
            assert_eq!(adopted_record.generation, 1);
            assert_eq!(
                adopted_record.lease_expires_at_unix, 4_600,
                "adoption must not renew or re-claim"
            );
        }
        other => panic!("expected AdoptedExisting, got {other:?}"),
    }
    assert_eq!(flaky_store.prepare_count(), 1, "no duplicate emission");

    // A semantic change under the same key needs a new identity.
    let changed = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-hdb171-1",
            b"other-body",
            0,
            3_600,
            60,
            1_010,
            None,
            None,
        )
        .await
        .expect_err("different draft under the same key must fail");
    assert!(
        matches!(
            changed,
            HostedClaimError::Claim(ClaimError::InvalidInput("operation identity"))
        ),
        "{changed:?}"
    );

    // Silence never reassigns: long after Alice's lease expiry the
    // unresolved operation still blocks Bob, and the authorized
    // loser sees the holder facts.
    let blocked = service
        .claim_operation(
            &bob,
            &scope(),
            "HDB-1",
            "op-hdb171-bob",
            b"bob-body",
            0,
            3_600,
            60,
            100_000,
            None,
            None,
        )
        .await
        .expect_err("unresolved operation blocks silent succession");
    assert!(
        matches!(
            &blocked,
            HostedClaimError::Claim(ClaimError::Contended {
                holder_subject,
                generation: 1,
                lease_expires_at_unix: 4_600,
            }) if holder_subject.as_deref() == Some(alice_subject.as_str())
        ),
        "authorized loser sees holder facts despite quarantine: {blocked:?}"
    );

    // Only a valid confirmation plus release admits the successor.
    let confirmed = service
        .confirm_claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-hdb171-1",
            "commit-1",
            "ref-1",
            1_020,
        )
        .await
        .expect("confirm claim operation");
    assert_eq!(confirmed.state, OperationState::Confirmed);
    let old_token = record.token().expect("alice token");
    let released = service
        .release(&alice, &scope(), "HDB-1", &old_token)
        .await
        .expect("valid release");
    assert_eq!(released.status, "released");
    assert_eq!(released.generation, 1);

    let succession = service
        .claim_operation(
            &bob,
            &scope(),
            "HDB-1",
            "op-hdb171-bob",
            b"bob-body",
            1,
            3_600,
            60,
            1_030,
            None,
            None,
        )
        .await
        .expect("successor after valid release");
    match succession {
        ClaimOperationOutcome::Claimed { record, operation } => {
            assert_eq!(record.generation, 2);
            assert_eq!(record.holder_subject.as_deref(), Some(bob_subject.as_str()));
            assert_eq!(operation.generation, 2);
            assert_eq!(operation.state, OperationState::Prepared);
            assert_eq!(operation.idempotency_key, "op-hdb171-bob");
        }
        other => panic!("expected Claimed, got {other:?}"),
    }
    assert_eq!(flaky_store.prepare_count(), 2, "successor prepares once");

    // The old generation stays fenced at confirmation and renewal.
    let fenced = service
        .assert_confirmation(&scope(), "HDB-1", &old_token, 1_040, None)
        .await
        .expect_err("old generation stays fenced after succession");
    assert!(
        matches!(
            fenced,
            HostedClaimError::Claim(ClaimError::StaleGeneration {
                current: 2,
                presented: 1
            })
        ),
        "{fenced:?}"
    );
    let stale_renew = service
        .renew(&alice, &scope(), "HDB-1", &old_token, 60, 1_040)
        .await
        .expect_err("old token cannot renew after succession");
    assert!(
        matches!(
            stale_renew,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{stale_renew:?}"
    );

    // The effective record is now Bob's generation 2.
    let current = service
        .current_record(&scope(), "HDB-1", 1_040)
        .await
        .expect("current record after succession")
        .expect("a live record stands");
    assert_eq!(current.generation, 2);
    assert_eq!(
        current.holder_subject.as_deref(),
        Some(bob_subject.as_str())
    );
}

/// AC1: releasing on node A and restarting (a fresh service
/// instance with an empty registry over the same journal) before
/// claiming on node B keeps the released generation fenced: the
/// same actor reclaiming receives the next generation, and the
/// old token confirms nothing at either point.
#[tokio::test]
async fn release_survives_restart_and_same_holder_reclaim_mints_next_generation() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = HostedClaimService::new(store.clone(), authorizer());
    let alice = context_for("alice").await;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 60, 1_000, None, None)
        .await
        .expect("alice claims");
    assert_eq!(first.generation, 1);
    let old_token = first.token().expect("old token");

    // Node B (a fresh instance) releases through the journal
    // while node A's registry still holds the claim active.
    let service_b = HostedClaimService::new(store.clone(), authorizer());
    let released = service_b
        .release(&alice, &scope(), "HDB-1", &old_token)
        .await
        .expect("alice releases on node B");
    assert_eq!(released.status, "released");
    assert_eq!(released.generation, 1);

    // Node A's stale active registry record reconciles against
    // the durable journal release: never again active.
    let stale_view = service_a
        .current_record(&scope(), "HDB-1", 2_000)
        .await
        .expect("node A current record")
        .expect("record stands on node A");
    assert_eq!(stale_view.status, "released");
    assert_eq!(stale_view.generation, 1);

    // Duplicating the release before any successor is refused
    // and leaves the tombstone untouched.
    let duplicate = service_a
        .release(&alice, &scope(), "HDB-1", &old_token)
        .await
        .expect_err("duplicate release before successor");
    assert!(
        matches!(duplicate, HostedClaimError::Claim(ClaimError::NotHeld)),
        "{duplicate:?}"
    );

    // Restart: a third fresh instance whose registry has never
    // seen the claim; the journal alone carries the tombstone.
    let service_c = HostedClaimService::new(store.clone(), authorizer());
    let current = service_c
        .current_record(&scope(), "HDB-1", 2_000)
        .await
        .expect("current record after restart")
        .expect("tombstone survives restart");
    assert_eq!(current.status, "released");
    assert_eq!(current.generation, 1);
    assert!(current.holder_matches(&claim_principal(&alice).expect("alice principal")));

    // The old generation confirms nothing against the tombstone.
    let confirm = service_b
        .assert_confirmation(&scope(), "HDB-1", &old_token, 2_000, None)
        .await
        .expect_err("old generation must not confirm");
    assert!(
        matches!(confirm, HostedClaimError::Claim(ClaimError::NotHeld)),
        "{confirm:?}"
    );

    // The same actor reclaiming on node B succeeds to the next
    // generation instead of resuming the released one.
    let reclaimed = service_b
        .claim(&alice, &scope(), "HDB-1", 60, 2_000, None, None)
        .await
        .expect("same actor reclaims after restart");
    assert_eq!(reclaimed.generation, 2);
    assert_eq!(reclaimed.status, "active");
    let new_token = reclaimed.token().expect("new token");

    // The old generation stays fenced after the reclaim, while
    // the new one confirms normally and the durable lease shows
    // generation 2 with the release stamp cleared.
    let stale = service_b
        .assert_confirmation(&scope(), "HDB-1", &old_token, 2_000, None)
        .await
        .expect_err("old generation fenced after reclaim");
    assert!(
        matches!(
            stale,
            HostedClaimError::Claim(ClaimError::StaleGeneration {
                current: 2,
                presented: 1
            })
        ),
        "{stale:?}"
    );
    service_b
        .assert_confirmation(&scope(), "HDB-1", &new_token, 2_000, None)
        .await
        .expect("new generation confirms");
    let lease = store
        .current_writer(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("read lease")
        .expect("lease exists");
    assert_eq!(lease.generation, 2);
    assert_eq!(lease.released_at_unix, 0);
}

/// AC2: an indeterminate operation blocks succession after a
/// release — for the releasing holder too — until explicit
/// reconciliation; afterwards a successor claims the next
/// generation and duplicating the old release does not disturb
/// the new reservation.
#[tokio::test]
async fn indeterminate_after_release_blocks_succession_until_reconciled() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = HostedClaimService::new(store.clone(), authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_principal = claim_principal(&alice).expect("alice principal");

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 60, 1_000, None, None)
        .await
        .expect("alice claims");
    let old_token = first.token().expect("old token");
    store
        .prepare_and_enqueue_audit(
            prepare("op-release-indeterminate", &alice_principal.subject, 1),
            None,
        )
        .await
        .expect("alice prepares");
    store
        .mark_indeterminate(
            "op-release-indeterminate",
            &alice_principal.subject,
            1,
            "crash window",
        )
        .await
        .expect("operation becomes indeterminate");

    // Releasing is valid and durable, but quarantine is retained:
    // the tombstone keeps blocking succession.
    let released = service_a
        .release(&alice, &scope(), "HDB-1", &old_token)
        .await
        .expect("alice releases");
    assert_eq!(released.status, "released");
    assert!(released.quarantined);
    assert_eq!(released.unresolved_operations, 1);

    // After a restart, neither Bob nor the releasing holder may
    // succeed while the operation is indeterminate.
    let service_b = HostedClaimService::new(store.clone(), authorizer());
    for (who, context) in [("bob", &bob), ("alice", &alice)] {
        let error = service_b
            .claim(context, &scope(), "HDB-1", 60, 2_000, None, None)
            .await
            .expect_err("succession blocked while indeterminate");
        assert!(
            matches!(
                error,
                HostedClaimError::Claim(ClaimError::Quarantined { .. })
            ),
            "{who}: {error:?}"
        );
    }

    // Explicit reconciliation (effect absent) unblocks succession.
    store
        .reconcile("op-release-indeterminate", ObservedOutcome::Absent)
        .await
        .expect("reconcile absent");
    let successor = service_b
        .claim(&bob, &scope(), "HDB-1", 60, 2_000, None, None)
        .await
        .expect("bob succeeds after reconciliation");
    assert_eq!(successor.generation, 2);
    assert_eq!(successor.status, "active");
    let successor_token = successor.token().expect("successor token");

    // Duplicating the old release against the new reservation
    // fails stale and leaves Bob's claim confirmation intact.
    let duplicate = service_b
        .release(&alice, &scope(), "HDB-1", &old_token)
        .await
        .expect_err("duplicate release after succession");
    assert!(
        matches!(
            duplicate,
            HostedClaimError::Claim(ClaimError::StaleGeneration {
                current: 2,
                presented: 1
            })
        ),
        "{duplicate:?}"
    );
    let current = service_b
        .current_record(&scope(), "HDB-1", 2_000)
        .await
        .expect("current record")
        .expect("successor record stands");
    assert_eq!(current.generation, 2);
    assert_eq!(current.status, "active");
    service_b
        .assert_confirmation(&scope(), "HDB-1", &successor_token, 2_000, None)
        .await
        .expect("successor still confirms after duplicate release");
}
