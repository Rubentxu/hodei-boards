//! Contention tests: competing actors, same-base races, successors
//! fencing old tokens, double-reservation guards and distinct
//! next claims for two clients.

use super::*;

#[tokio::test]
async fn hosted_race_succession_fences_old_token_at_journal_confirmation() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store.clone(), authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_principal = claim_principal(&alice).expect("alice principal");
    assert_eq!(alice_principal.kind, PRINCIPAL_USER);

    let first = service
        .claim(&alice, &scope(), "HDB-1", 60, 1_000, None, None)
        .await
        .expect("alice claims");
    assert_eq!(first.generation, 1);
    assert_eq!(first.provider, PROVIDER_HOSTED_SQL);
    let old_token = first.token().expect("token");

    // Competing actor contends while the lease is live.
    let error = service
        .claim(&bob, &scope(), "HDB-1", 60, 1_010, None, None)
        .await
        .expect_err("bob contends with the live lease");
    assert!(
        matches!(error, HostedClaimError::Claim(ClaimError::Contended { .. })),
        "{error:?}"
    );

    // Bob prepares/confirms a real journal operation as successor
    // after expiry; Alice's old generation is fenced at the store.
    let second = service
        .claim(&bob, &scope(), "HDB-1", 60, 5_000, None, None)
        .await
        .expect("bob succeeds after expiry without unresolved operations");
    assert_eq!(second.generation, 2);
    let bob_principal = claim_principal(&bob).expect("bob principal");
    let fenced = store
        .prepare_and_enqueue_audit(prepare("op-old", &alice_principal.subject, 1), None)
        .await
        .expect_err("old generation must not prepare after succession");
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
    let prepared = store
        .prepare_and_enqueue_audit(prepare("op-new", &bob_principal.subject, 2), None)
        .await
        .expect("successor prepares");
    assert_eq!(prepared.state, OperationState::Prepared);
    let confirmed = store
        .confirm_and_enqueue_audit(
            hodei_boards_store::ConfirmOperation {
                idempotency_key: "op-new".to_string(),
                writer_id: bob_principal.subject.clone(),
                generation: 2,
                confirmed_commit: "commit-2".to_string(),
                confirmed_ref_value: "ref-2".to_string(),
                expected_old_ref_value: None,
            },
            None,
        )
        .await
        .expect("successor confirms at the journal point");
    assert_eq!(confirmed.state, OperationState::Confirmed);

    // The claim-layer confirmation agrees: old token is stale.
    let error = service
        .assert_confirmation(&scope(), "HDB-1", &old_token, 5_010, None)
        .await
        .expect_err("old token fenced at claim layer too");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
    );

    // Alice renewing with the old token is fenced as well.
    let error = service
        .renew(&alice, &scope(), "HDB-1", &old_token, 60, 5_010)
        .await
        .expect_err("old token cannot renew");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn live_file_claim_blocks_hosted_claim_without_double_reservation() {
    let root = scratch_project();
    let project = ProjectContext::open(&root).expect("project");
    let file_store = FileClaimStore::for_project(&project);
    let now = now_unix();
    file_store
        .claim(ClaimRequest {
            scope: "TASK-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            principal: VerifiedPrincipal {
                subject: "alice".to_string(),
                kind: PRINCIPAL_LOCAL.to_string(),
                account: None,
            },
            lease_ttl_secs: 3_600,
            now_unix: now,
            observed_revision: None,
            delegation: None,
            delegator_may: false,
        })
        .expect("live file claim");

    // Hosted service over the same backlog, with TASK-1 write
    // authority: the live file reservation is the refusal reason, so
    // the SQL journal and the file lock never act as two holds.
    let gate_policy = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
"#;
    let gate_authorizer = Arc::new(HostedAuthorizer::new(
        PolicyBundleDraft::new("gate-rev1", None, gate_policy)
            .publish()
            .expect("gate bundle"),
    ));
    let service = HostedClaimService::new(
        Arc::new(SqliteOperationStore::in_memory().expect("store")),
        gate_authorizer,
    )
    .with_file_store(FileClaimStore::for_project(&project));
    let alice = context_for("alice").await;
    let error = service
        .claim(&alice, &scope(), "TASK-1", 3_600, now, None, None)
        .await
        .expect_err("hosted claim must not double-reserve a live file claim");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::ProviderMismatch { .. })
        ),
        "{error:?}"
    );
    assert!(matches!(
        error,
        HostedClaimError::Claim(ClaimError::ProviderMismatch { .. })
    ));
    let _ = Path::new(&root);
}

/// Same succession + quarantine journey over the PostgreSQL journal
/// (feature `hosted-postgres`, env `HDB29_TEST_DATABASE_URL` on an
/// empty database). Without the env var this test is a no-op and the
/// evidence runner records it as NOT_RUN rather than PASS.
#[tokio::test]
async fn hosted_claims_on_postgres_journal() {
    let Ok(url) = std::env::var("HDB29_TEST_DATABASE_URL") else {
        eprintln!("NOT_RUN hosted_claims_on_postgres_journal: HDB29_TEST_DATABASE_URL unset");
        return;
    };
    #[cfg(feature = "hosted-postgres")]
    {
        use hodei_boards_store::PgOperationStore;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let task_id = format!("HDBPG{nanos}");
        let policy = format!(
            r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/{task_id}");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/{task_id}");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/{task_id}");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/{task_id}");
"#
        );
        let pg_authorizer = Arc::new(HostedAuthorizer::new(
            PolicyBundleDraft::new("pg-rev1", None, &policy)
                .publish()
                .expect("pg bundle"),
        ));
        let store: Arc<dyn OperationStore> =
            Arc::new(PgOperationStore::connect(&url).await.expect("pg store"));
        let service = HostedClaimService::new(store.clone(), pg_authorizer);
        let alice = context_for("alice").await;
        let bob = context_for("bob").await;
        let alice_principal = claim_principal(&alice).expect("alice principal");
        let bob_principal = claim_principal(&bob).expect("bob principal");

        let first = service
            .claim(&alice, &scope(), &task_id, 60, 1_000, None, None)
            .await
            .expect("alice claims on postgres");
        assert_eq!(first.generation, 1);
        let error = service
            .claim(&bob, &scope(), &task_id, 60, 1_010, None, None)
            .await
            .expect_err("bob contends on postgres");
        assert!(
            matches!(error, HostedClaimError::Claim(ClaimError::Contended { .. })),
            "{error:?}"
        );

        // Indeterminate operation fences succession even after expiry.
        store
            .prepare_and_enqueue_audit(
                prepare_for(&task_id, "pg-op-1", &alice_principal.subject, 1),
                None,
            )
            .await
            .expect("alice prepares on pg");
        store
            .mark_indeterminate("pg-op-1", &alice_principal.subject, 1, "crash window")
            .await
            .expect("indeterminate on pg");
        let error = service
            .claim(&bob, &scope(), &task_id, 60, 1_000_000, None, None)
            .await
            .expect_err("quarantined on pg despite expired lease");
        assert!(
            matches!(
                error,
                HostedClaimError::Claim(ClaimError::Quarantined { .. })
            ),
            "{error:?}"
        );
        store
            .reconcile("pg-op-1", ObservedOutcome::Absent)
            .await
            .expect("reconcile on pg");
        let second = service
            .claim(&bob, &scope(), &task_id, 60, 1_000_000, None, None)
            .await
            .expect("bob succeeds on pg after reconcile");
        assert_eq!(second.generation, 2);

        // Old generation is fenced at the PostgreSQL confirmation point.
        let fenced = store
            .prepare_and_enqueue_audit(
                prepare_for(&task_id, "pg-op-old", &alice_principal.subject, 1),
                None,
            )
            .await
            .expect_err("old generation fenced on pg");
        assert!(
            matches!(fenced, OpStoreError::StaleGeneration { .. }),
            "{fenced:?}"
        );
        store
            .prepare_and_enqueue_audit(
                prepare_for(&task_id, "pg-op-2", &bob_principal.subject, 2),
                None,
            )
            .await
            .expect("successor prepares on pg");
    }
    #[cfg(not(feature = "hosted-postgres"))]
    {
        panic!("HDB29_TEST_DATABASE_URL set but hosted-postgres feature is disabled");
    }
}

/// Criterion 1 (HDB-78): two machines (two service instances over
/// two handles to the same durable file store) compete from the
/// same base concurrently; exactly one confirms, and the loser
/// sees the authorized holder, generation and expiry. The direct
/// lease CAS on the same empty base mints exactly one generation.
#[tokio::test]
async fn two_clients_same_base_only_one_confirms() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("hdb78-race-{}-{nanos}", std::process::id()));
    let db_path = root.join("ops.db");
    let store_a: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::open_local(&db_path).expect("store a"));
    let store_b: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::open_local(&db_path).expect("store b"));
    let service_a = HostedClaimService::new(store_a.clone(), authorizer());
    let service_b = HostedClaimService::new(store_b.clone(), authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;
    let bob_subject = claim_principal(&bob).expect("bob principal").subject;

    // Direct same-base CAS: both observed no lease for HDB-2.
    let source_key = source_hrn().canonical();
    let ref_hdb2 = claim_ref("HDB-2");
    let (cas_a, cas_b) = tokio::join!(
        store_a.acquire_writer(&source_key, &ref_hdb2, &alice_subject, None, 9_999),
        store_b.acquire_writer(&source_key, &ref_hdb2, &bob_subject, None, 9_999),
    );
    let cas_results = [(alice_subject.clone(), cas_a), (bob_subject.clone(), cas_b)];
    let cas_winners: Vec<_> = cas_results
        .iter()
        .filter_map(|(subject, result)| match result {
            Ok(lease) => Some((subject.clone(), lease.clone())),
            Err(_) => None,
        })
        .collect();
    assert_eq!(cas_winners.len(), 1, "same-base CAS mints one lease");
    let (cas_winner, cas_lease) = &cas_winners[0];
    assert_eq!(cas_lease.generation, 1);
    assert_eq!(cas_lease.lease_expires_at_unix, 9_999);
    let cas_loser = cas_results
        .iter()
        .find(|(_, result)| result.is_err())
        .expect("one CAS loser");
    assert!(
        matches!(
            &cas_loser.1,
            Err(OpStoreError::LeaseContended { holder_subject, generation: 1, lease_expires_at_unix: 9_999 })
            if holder_subject.as_deref() == Some(cas_winner.as_str())
        ),
        "{:?}",
        cas_loser.1
    );

    // Service-level race on HDB-1 from the same empty base.
    let scope_a = scope();
    let scope_b = scope();
    let (result_a, result_b) = tokio::join!(
        service_a.claim(&alice, &scope_a, "HDB-1", 60, 1_000, None, None),
        service_b.claim(&bob, &scope_b, "HDB-1", 60, 1_000, None, None),
    );
    let results = [
        (alice_subject.clone(), result_a),
        (bob_subject.clone(), result_b),
    ];
    let winners: Vec<_> = results
        .iter()
        .filter_map(|(subject, result)| match result {
            Ok(record) => Some((subject.clone(), record.clone())),
            Err(_) => None,
        })
        .collect();
    assert_eq!(winners.len(), 1, "exactly one client confirms");
    let (winner_subject, winner_record) = &winners[0];
    assert_eq!(winner_record.generation, 1);
    assert_eq!(winner_record.lease_expires_at_unix, 1_060);
    assert_eq!(
        winner_record.holder_subject.as_deref(),
        Some(winner_subject.as_str())
    );
    let loser = results
        .iter()
        .find(|(_, result)| result.is_err())
        .expect("one loser");
    assert!(
        matches!(
            &loser.1,
            Err(HostedClaimError::Claim(ClaimError::Contended {
                holder_subject,
                generation: 1,
                lease_expires_at_unix: 1_060,
            })) if holder_subject.as_deref() == Some(winner_subject.as_str())
        ),
        "loser sees holder/generation/expiry: {:?}",
        loser.1
    );

    // The winner confirms at the service point; a foreign-account
    // principal learns nothing (NotFound, no holder facts).
    let winner_service = if winner_subject == &alice_subject {
        &service_a
    } else {
        &service_b
    };
    let winner_token = winner_record.token().expect("winner token");
    winner_service
        .assert_confirmation(&scope(), "HDB-1", &winner_token, 1_010, None)
        .await
        .expect("winner confirms");
    let carol = context_for("carol").await;
    let foreign = service_a
        .claim(&carol, &scope(), "HDB-1", 60, 1_010, None, None)
        .await
        .expect_err("foreign account must not claim or learn the holder");
    assert!(matches!(foreign, HostedClaimError::NotFound), "{foreign:?}");

    let _ = fs::remove_dir_all(&root);
}

/// Review fix B1 (criterion 1, via `claim_operation`): the winner
/// already prepared its operation, so the pure decision answers
/// `Quarantined` before `Contended`. The authorized loser through
/// `claim_operation` must still see holder, generation and expiry;
/// a read-only principal and a foreign-account principal must see
/// none of those facts (`NotAuthorized` / `NotFound` unchanged).
#[tokio::test]
async fn claim_operation_race_loser_sees_holder_facts_unauthorized_sees_none() {
    let inner: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = HostedClaimService::new(inner.clone(), authorizer());
    let service_b = HostedClaimService::new(inner.clone(), authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;

    // Winner on machine A: claim confirmed and operation prepared
    // (unresolved), which is exactly the reviewer's probe shape.
    let claimed = service_a
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-race-a",
            b"alice-body",
            0,
            60,
            60,
            1_000,
            None,
            None,
        )
        .await
        .expect("alice claims via operation");
    match claimed {
        ClaimOperationOutcome::Claimed { record, operation } => {
            assert_eq!(record.generation, 1);
            assert_eq!(record.lease_expires_at_unix, 1_060);
            assert_eq!(operation.state, OperationState::Prepared);
        }
        other => panic!("expected Claimed, got {other:?}"),
    }

    // Authorized loser on machine B: holder facts visible.
    let loser = service_b
        .claim_operation(
            &bob,
            &scope(),
            "HDB-1",
            "op-race-b",
            b"bob-body",
            0,
            60,
            60,
            1_010,
            None,
            None,
        )
        .await
        .expect_err("bob must lose the race");
    assert!(
        matches!(
            &loser,
            HostedClaimError::Claim(ClaimError::Contended {
                holder_subject,
                generation: 1,
                lease_expires_at_unix: 1_060,
            }) if holder_subject.as_deref() == Some(alice_subject.as_str())
        ),
        "authorized loser sees holder/generation/expiry: {loser:?}"
    );
    assert!(
        format!("{loser}").contains("generation 1"),
        "rendered error shows generation: {loser}"
    );

    // Read-only principal: no authority, no holder facts at all.
    let ingest = context_for("ingest").await;
    let denied = service_b
        .claim_operation(
            &ingest,
            &scope(),
            "HDB-1",
            "op-race-ingest",
            b"ingest-body",
            0,
            60,
            60,
            1_010,
            None,
            None,
        )
        .await
        .expect_err("read-only principal must not claim");
    assert!(
        matches!(denied, HostedClaimError::NotAuthorized),
        "{denied:?}"
    );
    assert!(
        !format!("{denied:?}").contains(alice_subject.as_str()),
        "unauthorized caller must not learn the holder: {denied:?}"
    );

    // Foreign account: invisible scope, no holder facts.
    let carol = context_for("carol").await;
    let foreign = service_b
        .claim_operation(
            &carol,
            &scope(),
            "HDB-1",
            "op-race-carol",
            b"carol-body",
            0,
            60,
            60,
            1_010,
            None,
            None,
        )
        .await
        .expect_err("foreign principal must not claim");
    assert!(matches!(foreign, HostedClaimError::NotFound), "{foreign:?}");
    assert!(
        !format!("{foreign:?}").contains(alice_subject.as_str()),
        "foreign caller must not learn the holder: {foreign:?}"
    );
}

/// Criterion 1 (hosted): both clients rank the same base before
/// anyone claims; previewing reserves nothing, then the two
/// next-claim journeys receive distinct tasks and the loser
/// records the contended top candidate in its skips.
#[tokio::test]
async fn hosted_two_clients_next_claim_receive_distinct_tasks() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = HostedClaimService::new(store.clone(), next_authorizer());
    let service_b = HostedClaimService::new(store.clone(), next_authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    // Deliberately unordered input: ranking must put high-priority
    // HDB-1 first for both clients from the same base.
    let tasks = vec![
        next_task("HDB-2", "low", &[]),
        next_task("HDB-1", "high", &[]),
    ];
    let alice_candidates = ranked_next(&service_a, &alice, &tasks).await;
    let bob_candidates = ranked_next(&service_b, &bob, &tasks).await;
    assert_eq!(alice_candidates[0].task_id, "HDB-1");
    assert_eq!(bob_candidates[0].task_id, "HDB-1");
    assert!(
        service_a
            .current_record(&scope(), "HDB-1", 1_000)
            .await
            .expect("current record")
            .is_none(),
        "ranking/preview must reserve nothing"
    );

    let alice_outcome = service_a
        .claim_next_operation(
            &alice,
            &scope(),
            &alice_candidates,
            "op-alice-next",
            3_600,
            60,
            1_000,
        )
        .await
        .expect("alice next claim");
    match &alice_outcome {
        NextClaimOperationOutcome::Claimed {
            task_id,
            operation_key,
            record,
            skipped,
            recovered_existing,
            ..
        } => {
            assert_eq!(task_id, "HDB-1");
            assert_eq!(operation_key, "op-alice-next:next:HDB-1");
            assert_eq!(record.generation, 1);
            assert!(skipped.is_empty());
            assert!(!recovered_existing);
        }
        other => panic!("expected alice Claimed, got {other:?}"),
    }

    let bob_outcome = service_b
        .claim_next_operation(
            &bob,
            &scope(),
            &bob_candidates,
            "op-bob-next",
            3_600,
            60,
            1_010,
        )
        .await
        .expect("bob next claim");
    match &bob_outcome {
        NextClaimOperationOutcome::Claimed {
            task_id,
            record,
            skipped,
            ..
        } => {
            assert_eq!(task_id, "HDB-2", "bob receives the distinct task");
            assert_eq!(record.generation, 1);
            assert_eq!(skipped.len(), 1);
            assert_eq!(skipped[0].task_id, "HDB-1");
            assert!(
                skipped[0].reason.contains("held by another actor"),
                "skip reason: {}",
                skipped[0].reason
            );
        }
        other => panic!("expected bob Claimed HDB-2, got {other:?}"),
    }
}
