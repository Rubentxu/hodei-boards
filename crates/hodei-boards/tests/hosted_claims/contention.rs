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

/// Builds an authorizer permitting `users` over the source and
/// every listed work item (HDB-407 race fixtures).
fn generated_next_authorizer(users: &[&str], task_ids: &[&str]) -> Arc<HostedAuthorizer> {
    let mut policy = String::new();
    for user in users {
        policy.push_str(&format!(
            r#"permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/{user}", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/{user}", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#
        ));
        for task_id in task_ids {
            policy.push_str(&format!(
                r#"permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/{user}", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/{task_id}");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/{user}", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/{task_id}");
"#
            ));
        }
    }
    let bundle = PolicyBundleDraft::new("rev-next-407", None, &policy)
        .publish()
        .expect("valid generated next bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

/// Criterion 1 (HDB-407): twenty simultaneous authoritative
/// next-reserve requests against ten tasks produce exactly ten
/// holders (one per task) and typed skip answers for the rest;
/// a retry with the same operation base returns the same result
/// and mints nothing new.
#[tokio::test]
async fn authoritative_next_twenty_racing_actors_ten_tasks_ten_holders() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let users: Vec<String> = (0..20).map(|index| format!("user{index:02}")).collect();
    let user_refs: Vec<&str> = users.iter().map(String::as_str).collect();
    let expected_ids: Vec<String> = (1..=10).map(|index| format!("HDB-{index}")).collect();
    let expected_refs: Vec<&str> = expected_ids.iter().map(String::as_str).collect();
    let authorizer = generated_next_authorizer(&user_refs, &expected_refs);
    // Deliberately reversed: selection must rank inside the
    // authority, never trust caller order.
    let tasks: Vec<Task> = expected_ids
        .iter()
        .rev()
        .map(|id| next_task(id, "high", &[]))
        .collect();
    let config = config();

    let mut handles = Vec::new();
    for (index, user) in users.iter().enumerate() {
        let store = store.clone();
        let authorizer = authorizer.clone();
        let tasks = tasks.clone();
        let config = config.clone();
        let token = user.clone();
        handles.push(tokio::spawn(async move {
            let context = context_for(&token).await;
            let service = HostedClaimService::new(store, authorizer);
            service
                .claim_next_authoritative(
                    &context,
                    &scope(),
                    &tasks,
                    &config,
                    &format!("op-race-{index}"),
                    3_600,
                    60,
                    1_000,
                )
                .await
                .expect("authoritative next claim")
        }));
    }
    let mut outcomes = Vec::new();
    for handle in handles {
        outcomes.push(handle.await.expect("race task"));
    }

    let expected_set: std::collections::BTreeSet<&str> =
        expected_ids.iter().map(String::as_str).collect();
    let mut claimed_tasks = std::collections::BTreeSet::new();
    let mut winners: Vec<(String, String, String, u64)> = Vec::new();
    let mut losers: Vec<String> = Vec::new();
    for (index, outcome) in outcomes.iter().enumerate() {
        match outcome {
            NextClaimOperationOutcome::Claimed {
                task_id,
                operation_key,
                record,
                recovered_existing,
                ..
            } => {
                assert!(!recovered_existing, "first race pass mints anew");
                assert_eq!(record.generation, 1);
                assert!(claimed_tasks.insert(task_id.clone()), "duplicate holder");
                winners.push((
                    users[index].clone(),
                    format!("op-race-{index}"),
                    task_id.clone(),
                    record.generation,
                ));
                assert_eq!(
                    operation_key.as_str(),
                    format!("op-race-{index}:next:{task_id}").as_str()
                );
            }
            NextClaimOperationOutcome::NoWork { skipped } => {
                losers.push(users[index].clone());
                assert!(!skipped.is_empty(), "typed answer required");
                for skip in skipped {
                    assert!(expected_set.contains(skip.task_id.as_str()));
                    assert!(!skip.reason.trim().is_empty(), "typed skip reason");
                }
            }
            other => panic!("expected Claimed or NoWork, got {other:?}"),
        }
    }
    assert_eq!(winners.len(), 10, "ten holders: {winners:?}");
    let expected_claimed: std::collections::BTreeSet<String> =
        expected_ids.iter().cloned().collect();
    assert_eq!(claimed_tasks, expected_claimed);
    assert_eq!(losers.len(), 10, "ten typed refusals: {losers:?}");

    // Retry: winners recover the identical reservation under
    // the same operation base; a loser still receives NoWork
    // and no generation moves.
    let probe = HostedClaimService::new(store.clone(), authorizer.clone());
    for (user, base, task_id, generation) in &winners {
        let context = context_for(user).await;
        let retry = probe
            .claim_next_authoritative(&context, &scope(), &tasks, &config, base, 3_600, 60, 1_000)
            .await
            .expect("winner retry");
        match retry {
            NextClaimOperationOutcome::Claimed {
                task_id: retried_task,
                operation_key,
                record,
                recovered_existing,
                ..
            } => {
                assert_eq!(&retried_task, task_id);
                assert!(recovered_existing, "retry recovers, never re-mints");
                assert_eq!(record.generation, *generation);
                assert_eq!(operation_key, format!("{base}:next:{task_id}"));
            }
            other => panic!("expected recovered Claimed, got {other:?}"),
        }
    }
    if let Some(loser) = losers.first() {
        let loser_index = users.iter().position(|user| user == loser).expect("loser");
        let context = context_for(loser).await;
        let retry = probe
            .claim_next_authoritative(
                &context,
                &scope(),
                &tasks,
                &config,
                &format!("op-race-{loser_index}"),
                3_600,
                60,
                1_000,
            )
            .await
            .expect("loser retry");
        assert!(
            matches!(retry, NextClaimOperationOutcome::NoWork { .. }),
            "loser retry stays NoWork: {retry:?}"
        );
    }
    for task_id in &expected_ids {
        let record = probe
            .current_record(&scope(), task_id, 1_000)
            .await
            .expect("current record");
        assert_eq!(
            record.map(|record| record.generation),
            Some(1),
            "exactly one generation stands for {task_id}"
        );
    }
}

/// Criterion 2 (HDB-407): a dependency that became blocked after
/// ranking prevents the reservation when the authority confirms
/// against the fresh corpus; the compact skip names the blocking
/// dependency and the valid action, with or without an
/// alternative eligible task.
#[tokio::test]
async fn authoritative_next_refuses_when_dependency_recently_blocked() {
    let authorizer = generated_next_authorizer(&["alice"], &["HDB-1", "HDB-2", "HDB-3"]);
    let alice = context_for("alice").await;

    let mut dependency_done = next_task("HDB-2", "high", &[]);
    dependency_done.status = "Done".to_string();
    let candidate = next_task("HDB-1", "high", &["HDB-2"]);
    // Fresh corpus at confirmation time: the dependency that
    // was Done at ranking time is back in progress.
    let mut dependency_blocked = next_task("HDB-2", "high", &[]);
    dependency_blocked.status = "In Progress".to_string();
    let fresh_blocked = vec![candidate.clone(), dependency_blocked.clone()];
    assert!(
        ranked_next(
            &HostedClaimService::new(
                Arc::new(SqliteOperationStore::in_memory().expect("store")),
                authorizer.clone()
            ),
            &alice,
            &[candidate.clone(), dependency_done],
        )
        .await
        .iter()
        .any(|ranked| ranked.task_id == "HDB-1"),
        "the dependency was resolved when first ranked"
    );

    // No alternative: no reservation, compact typed refusal.
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store, authorizer.clone());
    let outcome = service
        .claim_next_authoritative(
            &alice,
            &scope(),
            &fresh_blocked,
            &config(),
            "op-blocked",
            3_600,
            60,
            1_000,
        )
        .await
        .expect("authoritative next with blocked dependency");
    match &outcome {
        NextClaimOperationOutcome::NoWork { skipped } => {
            assert!(
                skipped.iter().any(|skip| {
                    skip.task_id == "HDB-1"
                        && skip.reason.contains("HDB-2")
                        && skip.reason.contains("finish blocking dependencies first")
                }),
                "compact explanation required: {skipped:?}"
            );
        }
        other => panic!("expected NoWork, got {other:?}"),
    }
    assert!(
        service
            .current_record(&scope(), "HDB-1", 1_000)
            .await
            .expect("current record")
            .is_none(),
        "newly blocked dependency must prevent the reservation"
    );

    // With an alternative, the authority chooses it and the
    // skip explains why the blocked candidate was passed over.
    let alternative = next_task("HDB-3", "low", &[]);
    let fresh_with_alternative = vec![candidate, dependency_blocked, alternative];
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store, authorizer);
    let outcome = service
        .claim_next_authoritative(
            &alice,
            &scope(),
            &fresh_with_alternative,
            &config(),
            "op-blocked-alt",
            3_600,
            60,
            1_000,
        )
        .await
        .expect("authoritative next with alternative");
    match &outcome {
        NextClaimOperationOutcome::Claimed {
            task_id, skipped, ..
        } => {
            assert_eq!(task_id, "HDB-3");
            assert!(
                skipped
                    .iter()
                    .any(|skip| { skip.task_id == "HDB-1" && skip.reason.contains("HDB-2") }),
                "skip must explain the passed-over choice: {skipped:?}"
            );
        }
        other => panic!("expected Claimed alternative, got {other:?}"),
    }
    assert!(
        service
            .current_record(&scope(), "HDB-1", 1_000)
            .await
            .expect("current record")
            .is_none(),
        "blocked candidate stays unreserved"
    );
}

/// Regression (HDB-407 goldfish Media): the caller's own
/// prepared operation must not be adopted once a dependency has
/// become blocked after the prepare. Recovery by identity
/// (`recover::adopt_existing_operation`) never re-checks
/// dependencies, so the fresh confirmation pass is the only
/// gate: whitening the quarantined claim dimension may never
/// override a now-blocked dependency.
#[tokio::test]
async fn authoritative_next_keeps_own_prepared_unadopted_when_dependency_blocks_after_prepare() {
    let authorizer = generated_next_authorizer(&["alice"], &["HDB-1", "HDB-2"]);
    let alice = context_for("alice").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store.clone(), authorizer);

    // Prepare under the exact derived key while the dependency
    // is resolved: the first pass mints lease generation 1 and
    // a prepared (not yet confirmed) operation.
    let mut dependency_done = next_task("HDB-2", "high", &[]);
    dependency_done.status = "Done".to_string();
    let candidate = next_task("HDB-1", "high", &["HDB-2"]);
    let ready_corpus = vec![candidate.clone(), dependency_done];
    let first = service
        .claim_next_authoritative(
            &alice,
            &scope(),
            &ready_corpus,
            &config(),
            "op-corner",
            3_600,
            60,
            1_000,
        )
        .await
        .expect("first authoritative claim prepares");
    let (operation_key, generation, lease_expires_at_unix) = match &first {
        NextClaimOperationOutcome::Claimed {
            task_id,
            operation_key,
            record,
            recovered_existing,
            ..
        } => {
            assert_eq!(task_id, "HDB-1");
            assert!(!recovered_existing, "first pass mints anew");
            (
                operation_key.clone(),
                record.generation,
                record.lease_expires_at_unix,
            )
        }
        other => panic!("expected Claimed, got {other:?}"),
    };
    assert_eq!(operation_key, "op-corner:next:HDB-1");

    // The dependency flips back to blocking after the prepare.
    // The fresh explanation must mount the corner: own prepared
    // operation quarantines the report while the task is no
    // longer ready.
    let mut dependency_blocked = next_task("HDB-2", "high", &[]);
    dependency_blocked.status = "In Progress".to_string();
    let blocked_corpus = vec![candidate, dependency_blocked];
    let report = service
        .explain_eligibility(
            &alice,
            &scope(),
            &blocked_corpus[0],
            &blocked_corpus,
            &config(),
            1_000,
            None,
        )
        .await
        .expect("explain blocked candidate");
    assert_eq!(report.claim_state, "quarantined", "{report:?}");
    assert_eq!(
        report.claim_holder_subject.as_deref(),
        Some(alice_subject.as_str()),
        "{report:?}"
    );
    assert!(!report.is_ready, "dependency blocks: {report:?}");
    assert!(!report.eligible, "{report:?}");

    // Re-explaining through the authoritative next path must
    // refuse adoption: a typed blocked-dependency skip, no
    // Claimed result.
    let outcome = service
        .claim_next_authoritative(
            &alice,
            &scope(),
            &blocked_corpus,
            &config(),
            "op-corner",
            3_600,
            60,
            1_000,
        )
        .await
        .expect("authoritative next after dependency blocked");
    match &outcome {
        NextClaimOperationOutcome::NoWork { skipped } => {
            assert!(
                skipped.iter().any(|skip| {
                    skip.task_id == "HDB-1"
                        && skip.reason.contains("blocked-by-dependencies")
                        && skip.reason.contains("HDB-2")
                }),
                "typed blocked-dependency skip required: {skipped:?}"
            );
        }
        other => panic!("expected NoWork without adoption, got {other:?}"),
    }

    // Nothing moved: the lease generation and expiry stand and
    // the prepared operation was neither adopted nor confirmed.
    let record = service
        .current_record(&scope(), "HDB-1", 1_000)
        .await
        .expect("current record")
        .expect("lease stands");
    assert_eq!(record.generation, generation);
    assert_eq!(record.lease_expires_at_unix, lease_expires_at_unix);
    let operation = store
        .get(&operation_key)
        .await
        .expect("read operation")
        .expect("prepared operation stands");
    assert_eq!(operation.state, OperationState::Prepared);
}
