//! Authority tests: verified delegation never exceeding grant or
//! authorities, the gated API failing closed until composed, and
//! authority revocation detected at confirmation.

use super::*;

#[tokio::test]
async fn hosted_delegation_verifies_and_never_exceeds_grant_or_authorities() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store, authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let ingest = context_for("ingest").await;
    let ingest_principal = claim_principal(&ingest).expect("ingest principal");
    assert_eq!(ingest_principal.kind, PRINCIPAL_SERVICE_ACCOUNT);

    // Read-only agent: direct claim refused (claim grants nothing).
    let error = service
        .claim(&ingest, &scope(), "HDB-1", 60, 1_000, None, None)
        .await
        .expect_err("read-only service account cannot claim directly");
    assert!(
        matches!(error, HostedClaimError::NotAuthorized),
        "{error:?}"
    );

    // Verified delegation from Alice (who may write) works.
    let record = service
        .claim(
            &ingest,
            &scope(),
            "HDB-1",
            60,
            1_000,
            None,
            Some((grant_for(&["HDB-1"], 9_999), alice.clone())),
        )
        .await
        .expect("delegated claim verifies");
    assert_eq!(
        record.holder_subject.as_deref(),
        Some(ingest_principal.subject.as_str())
    );

    // Grant naming another resource: denied even with delegator alt.
    let service2 = HostedClaimService::new(
        Arc::new(SqliteOperationStore::in_memory().expect("store2")),
        authorizer(),
    );
    let error = service2
        .claim(
            &ingest,
            &scope(),
            "HDB-1",
            60,
            1_000,
            None,
            Some((grant_for(&["HDB-9"], 9_999), alice.clone())),
        )
        .await
        .expect_err("resource outside the grant");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::DelegationDenied { .. })
        ),
        "{error:?}"
    );

    // A different delegator context than the grant names: denied.
    let error = service2
        .claim(
            &ingest,
            &scope(),
            "HDB-1",
            60,
            1_000,
            None,
            Some((grant_for(&["HDB-1"], 9_999), bob.clone())),
        )
        .await
        .expect_err("delegator context mismatch");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::DelegationDenied { .. })
        ),
        "{error:?}"
    );

    // Expired grant: denied.
    let error = service2
        .claim(
            &ingest,
            &scope(),
            "HDB-1",
            60,
            1_000,
            None,
            Some((grant_for(&["HDB-1"], 1_000), alice)),
        )
        .await
        .expect_err("expired grant");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::DelegationDenied { .. })
        ),
        "{error:?}"
    );

    // Cross-account principal never claims inside this scope.
    let carol = context_for("carol").await;
    let error = service2
        .claim(&carol, &scope(), "HDB-1", 60, 1_000, None, None)
        .await
        .expect_err("foreign account principal");
    assert!(matches!(error, HostedClaimError::NotFound), "{error:?}");
}

#[tokio::test]
async fn gated_api_eligibility_and_claims_fail_closed_until_composed() {
    let root = scratch_project();
    let project = ProjectContext::open(&root).expect("project");
    let gate = Arc::new(HostedGate::new(
        Arc::new(TestAuthenticator),
        authorizer(),
        scope(),
    ));
    // GATE_POLICY uses work item TASK-1 ids; adapt scope policy by
    // using the hosted policy above on HDB-1 ids is impossible here,
    // so this gate uses its own bundle for TASK-1.
    let _ = gate;
    let gate_policy = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
"#;
    let gate_authorizer = Arc::new(HostedAuthorizer::new(
        PolicyBundleDraft::new("gate-rev1", None, gate_policy)
            .publish()
            .expect("gate bundle"),
    ));
    let gate = Arc::new(HostedGate::new(
        Arc::new(TestAuthenticator),
        gate_authorizer.clone(),
        scope(),
    ));
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    let app = local_router(state);

    // Eligibility without a composed claim service: unknown, refused.
    let (status, explained) = gated_call(
        app.clone(),
        "GET",
        "/api/tasks/TASK-1/eligibility",
        "alice",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{explained}");
    assert_eq!(explained["provider"], json!(PROVIDER_HOSTED_SQL));
    assert_eq!(explained["claimState"], json!("unknown"), "{explained}");
    assert_eq!(explained["eligible"], json!(false), "{explained}");

    // Claim without composition: fail-closed 503, no file fallback.
    let (status, body) = gated_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/claim",
        "alice",
        Some(json!({"leaseTtlSeconds": 3600})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

    // With the journal-backed service attached, the same routes work.
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let claims = Arc::new(HostedClaimService::new(store, gate_authorizer.clone()));
    let gate = Arc::new(
        HostedGate::new(Arc::new(TestAuthenticator), gate_authorizer, scope()).with_claims(claims),
    );
    let project = ProjectContext::open(&root).expect("project again");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    let app = local_router(state);
    let (status, claimed) = gated_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/claim",
        "alice",
        Some(json!({"leaseTtlSeconds": 3600})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["provider"], json!(PROVIDER_HOSTED_SQL));
    assert_eq!(claimed["generation"], json!(1));
    let (status, explained) = gated_call(
        app.clone(),
        "GET",
        "/api/tasks/TASK-1/eligibility",
        "alice",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{explained}");
    assert_eq!(explained["claimState"], json!("held-by-you"), "{explained}");
    assert_eq!(explained["eligible"], json!(true), "{explained}");
}

/// Review minor (a): authority revocation between prepare and
/// confirm is detected at confirmation. Publishing a bundle
/// without Alice's write permit on the same authorizer instance
/// makes `confirm_claim_operation` fail `NotAuthorized` and leave
/// the operation prepared; restoring the bundle lets it confirm.
#[tokio::test]
async fn confirm_claim_operation_detects_authority_revocation() {
    let inner: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let shared_authorizer = authorizer();
    let service = HostedClaimService::new(inner.clone(), shared_authorizer.clone());
    let alice = context_for("alice").await;

    let claimed = service
        .claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-revoke-1",
            b"revoke-body",
            0,
            3_600,
            60,
            1_000,
            None,
            None,
        )
        .await
        .expect("alice claims before revocation");
    match claimed {
        ClaimOperationOutcome::Claimed { operation, .. } => {
            assert_eq!(operation.state, OperationState::Prepared);
        }
        other => panic!("expected Claimed, got {other:?}"),
    }

    // Revocation: same authorizer instance, new bundle where only
    // Bob may write HDB-1 (Alice keeps read permits only).
    let revoked_policy = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;
    shared_authorizer.publish(
        PolicyBundleDraft::new("rev2-revoked", None, revoked_policy)
            .publish()
            .expect("revoked bundle"),
    );
    let refused = service
        .confirm_claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-revoke-1",
            "commit-1",
            "ref-1",
            1_010,
        )
        .await
        .expect_err("revoked authority must not confirm");
    assert!(
        matches!(refused, HostedClaimError::NotAuthorized),
        "{refused:?}"
    );
    let still = inner
        .get("op-revoke-1")
        .await
        .expect("read operation")
        .expect("operation exists");
    assert_eq!(
        still.state,
        OperationState::Prepared,
        "refused confirmation leaves the operation untouched"
    );

    // Restoring Alice's authority lets the same confirmation land.
    shared_authorizer.publish(effective());
    let confirmed = service
        .confirm_claim_operation(
            &alice,
            &scope(),
            "HDB-1",
            "op-revoke-1",
            "commit-1",
            "ref-1",
            1_020,
        )
        .await
        .expect("restored authority confirms");
    assert_eq!(confirmed.state, OperationState::Confirmed);
}

/// HDB-324 goldfish correction (2): the hosted branch of
/// `GET /api/work/next` had no focal (`hosted_claims` never called
/// it and `work_next_http` is local-only). The selection must be
/// the authenticated principal's, never the `?actor=` parameter:
/// Alice may write TASK-1 only, Bob TASK-2 only, both may read
/// both, so each principal's next differs and a foreign `?actor=`
/// cannot move it. A principal of another account (no permission
/// over the corpus) gets the same uniform 404 as every other
/// gated route instead of a selection.
#[tokio::test]
async fn work_next_hosted_principal_rules_over_actor_param() {
    let root = scratch_project();
    fs::write(
        root.join("backlog/tasks/task-2 - Beta.md"),
        "---\nid: TASK-2\ntitle: Beta\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBeta body.\n",
    )
    .expect("task-2");
    // Policy v2 for this focal: per-principal write split over the
    // two visible tasks (read of both for each), so the principal
    // — not any query parameter — decides each selection.
    let policy_v2 = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-2");
"#;
    let authorizer_v2 = Arc::new(HostedAuthorizer::new(
        PolicyBundleDraft::new("work-next-rev2", None, policy_v2)
            .publish()
            .expect("policy v2 bundle"),
    ));
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let claims = Arc::new(HostedClaimService::new(store, authorizer_v2.clone()));
    let gate = Arc::new(
        HostedGate::new(Arc::new(TestAuthenticator), authorizer_v2, scope()).with_claims(claims),
    );
    let project = ProjectContext::open(&root).expect("project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    let app = local_router(state);

    // The principal rules without any actor parameter.
    let (status, alice_next) = gated_call(app.clone(), "GET", "/api/work/next", "alice", None).await;
    assert_eq!(status, StatusCode::OK, "{alice_next}");
    assert_eq!(
        alice_next["actor"],
        json!("hrn:hodei:iam:global:acme:User/alice"),
        "{alice_next}"
    );
    assert_eq!(alice_next["reserved"], json!(false), "{alice_next}");
    assert_eq!(
        alice_next["selected"]["taskId"],
        json!("TASK-1"),
        "alice writes TASK-1 only: {alice_next}"
    );

    // A foreign ?actor= is ignored: same principal, same selection.
    let (status, forged) = gated_call(
        app.clone(),
        "GET",
        "/api/work/next?actor=bob",
        "alice",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{forged}");
    assert_eq!(forged["actor"], alice_next["actor"], "{forged}");
    assert_eq!(forged["selected"]["taskId"], json!("TASK-1"), "{forged}");

    // Bob's own selection is his write set, proving the split above
    // is the principal's and not a fixed corpus answer.
    let (status, bob_next) = gated_call(app.clone(), "GET", "/api/work/next", "bob", None).await;
    assert_eq!(status, StatusCode::OK, "{bob_next}");
    assert_eq!(
        bob_next["actor"],
        json!("hrn:hodei:iam:global:acme:User/bob"),
        "{bob_next}"
    );
    assert_eq!(bob_next["selected"]["taskId"], json!("TASK-2"), "{bob_next}");

    // No permission over the corpus (foreign account): uniform 404,
    // the same absence every other gated route answers here.
    let (status, _) = gated_call(app.clone(), "GET", "/api/work/next", "carol", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "foreign principal work/next");
    let (status, _) = gated_call(
        app.clone(),
        "GET",
        "/api/tasks/TASK-1/eligibility",
        "carol",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "foreign principal eligibility (same uniform 404)"
    );

    let _ = fs::remove_dir_all(&root);
}
