//! Per-operation delegation verification (HDB-411): the delegated
//! agent journey (claim bound to its verified session, renew,
//! confirm) re-intersects current permissions at every operation;
//! revocation or expiry mid-session refuses without effect, false
//! principals/resources write nothing, and the audit record
//! registers delegator and executor without secrets.

use super::*;
use hodei_boards_core::{WorkSession, PROVIDER_HOSTED_SQL};

fn delegation_grant(actions: &[&str], resources: &[&str], expires: i64) -> DelegationGrant {
    DelegationGrant {
        grant_id: "grant-hdb411-1".to_string(),
        executor_subject: "hrn:hodei:iam:global:acme:ServiceAccount/ingest".to_string(),
        executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        executor_account: Some("acme".to_string()),
        delegator_subject: "hrn:hodei:iam:global:acme:User/alice".to_string(),
        delegator_kind: PRINCIPAL_USER.to_string(),
        delegator_account: Some("acme".to_string()),
        account: "acme".to_string(),
        actions: actions.iter().map(|value| value.to_string()).collect(),
        resources: resources.iter().map(|value| value.to_string()).collect(),
        expires_at_unix: expires,
    }
}

fn ingest_session(context: &VerifiedContext) -> WorkSession {
    let principal = claim_principal(context).expect("ingest principal");
    WorkSession::new(
        "sess-ingest-1",
        "HDB-1",
        principal,
        None,
        1_000,
        9_000,
        PROVIDER_HOSTED_SQL,
    )
    .expect("ingest session")
}

#[tokio::test]
async fn delegated_journey_renews_and_confirms_until_revocation() {
    // P437 journey + AC1/AC2/AC4: bound claim, authorized renewal
    // and confirmation register delegator/executor; revoking the
    // grant mid-session refuses both from that moment on, leaves
    // the stored record untouched and demands fresh authorization.
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store, authorizer());
    let alice = context_for("alice").await;
    let ingest = context_for("ingest").await;
    let session = ingest_session(&ingest);
    let grant = delegation_grant(&["claim", "write"], &["HDB-1"], 99_999);

    let record = service
        .claim_with_session(
            &ingest,
            &scope(),
            "HDB-1",
            3_600,
            1_000,
            None,
            Some((grant.clone(), alice.clone())),
            Some(&session),
        )
        .await
        .expect("delegated bound claim");
    assert_eq!(record.session_id.as_deref(), Some("sess-ingest-1"));
    let token = record.token().expect("bound token");
    assert_eq!(token.session_id.as_deref(), Some("sess-ingest-1"));

    let (renewed, audit) = service
        .renew_authorized(
            &ingest,
            &scope(),
            "HDB-1",
            &token,
            Some(&session),
            Some((grant.clone(), alice.clone())),
            3_600,
            1_100,
        )
        .await
        .expect("renewal while grant current");
    assert_eq!(renewed.lease_expires_at_unix, 4_700);
    assert_eq!(audit.grant_id.as_deref(), Some("grant-hdb411-1"));
    assert_eq!(
        audit.delegator_subject,
        "hrn:hodei:iam:global:acme:User/alice"
    );
    assert_eq!(
        audit.executor_subject,
        "hrn:hodei:iam:global:acme:ServiceAccount/ingest"
    );
    assert_eq!(audit.session_id.as_deref(), Some("sess-ingest-1"));

    let audit = service
        .assert_confirmation_authorized(
            &ingest,
            &scope(),
            "HDB-1",
            &token,
            Some(&session),
            Some((grant.clone(), alice.clone())),
            1_200,
            None,
        )
        .await
        .expect("confirmation while grant current");
    assert_eq!(audit.action, "write");

    // Legacy confirmation over a bound record refuses (fail-closed).
    let legacy = service
        .assert_confirmation(&scope(), "HDB-1", &token, 1_200, None)
        .await
        .expect_err("bound record refuses session-less confirmation");
    assert!(
        matches!(
            legacy,
            HostedClaimError::Claim(ClaimError::InvalidInput("session binding"))
        ),
        "{legacy:?}"
    );

    service.revoke_delegation("grant-hdb411-1").await;
    assert!(service.is_delegation_revoked("grant-hdb411-1").await);

    let error = service
        .renew_authorized(
            &ingest,
            &scope(),
            "HDB-1",
            &token,
            Some(&session),
            Some((grant.clone(), alice.clone())),
            3_600,
            1_300,
        )
        .await
        .expect_err("revoked grant cannot renew");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::DelegationDenied { .. })
        ),
        "{error:?}"
    );
    let error = service
        .assert_confirmation_authorized(
            &ingest,
            &scope(),
            "HDB-1",
            &token,
            Some(&session),
            Some((grant.clone(), alice)),
            1_300,
            None,
        )
        .await
        .expect_err("revoked grant cannot confirm");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::DelegationDenied { .. })
        ),
        "{error:?}"
    );
    // Direct legacy renewal also demands fresh authorization: the
    // read-only agent holds no direct write authority.
    let error = service
        .renew(&ingest, &scope(), "HDB-1", &token, 3_600, 1_300)
        .await
        .expect_err("no direct authority after revocation");
    assert!(
        matches!(error, HostedClaimError::NotAuthorized),
        "{error:?}"
    );

    // The refusals wrote nothing: record, generation, lease and
    // binding stand exactly as the last authorized renewal left them.
    let current = service
        .current_record(&scope(), "HDB-1", 1_300)
        .await
        .expect("current record")
        .expect("claim still recorded");
    assert_eq!(current.generation, renewed.generation);
    assert_eq!(current.lease_expires_at_unix, 4_700);
    assert_eq!(current.session_id.as_deref(), Some("sess-ingest-1"));
}

#[tokio::test]
async fn expired_grant_denies_renew_and_confirm_without_effect() {
    // AC3: a grant that lapses mid-session refuses renewal and
    // confirmation; the stored lease is untouched.
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store, authorizer());
    let alice = context_for("alice").await;
    let ingest = context_for("ingest").await;
    let session = ingest_session(&ingest);
    let grant = delegation_grant(&["claim", "write"], &["HDB-1"], 1_500);

    let record = service
        .claim_with_session(
            &ingest,
            &scope(),
            "HDB-1",
            3_600,
            1_000,
            None,
            Some((grant.clone(), alice.clone())),
            Some(&session),
        )
        .await
        .expect("claim inside grant validity");
    let token = record.token().expect("token");

    let error = service
        .renew_authorized(
            &ingest,
            &scope(),
            "HDB-1",
            &token,
            Some(&session),
            Some((grant.clone(), alice.clone())),
            3_600,
            2_000,
        )
        .await
        .expect_err("expired grant cannot renew");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::DelegationDenied { .. })
        ),
        "{error:?}"
    );
    let error = service
        .assert_confirmation_authorized(
            &ingest,
            &scope(),
            "HDB-1",
            &token,
            Some(&session),
            Some((grant, alice)),
            2_000,
            None,
        )
        .await
        .expect_err("expired grant cannot confirm");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::DelegationDenied { .. })
        ),
        "{error:?}"
    );
    let current = service
        .current_record(&scope(), "HDB-1", 2_000)
        .await
        .expect("current")
        .expect("record");
    assert_eq!(
        current.lease_expires_at_unix, 4_600,
        "refusals wrote nothing"
    );
}

#[tokio::test]
async fn false_identity_and_resource_fail_without_effect() {
    // AC1/AC3: a grant for another resource acquires nothing; a
    // foreign presenter (other user or foreign account) holding
    // someone else's token renews and confirms nothing.
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store, authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let carol = context_for("carol").await;
    let ingest = context_for("ingest").await;
    let session = ingest_session(&ingest);

    let wrong_resource = delegation_grant(&["claim", "write"], &["HDB-9"], 99_999);
    let error = service
        .claim_with_session(
            &ingest,
            &scope(),
            "HDB-1",
            3_600,
            1_000,
            None,
            Some((wrong_resource, alice.clone())),
            Some(&session),
        )
        .await
        .expect_err("grant for another resource refused");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::DelegationDenied { .. })
        ),
        "{error:?}"
    );
    assert!(
        service
            .current_record(&scope(), "HDB-1", 1_000)
            .await
            .expect("current")
            .is_none(),
        "refused acquisition wrote no lease"
    );

    let grant = delegation_grant(&["claim", "write"], &["HDB-1"], 99_999);
    let record = service
        .claim_with_session(
            &ingest,
            &scope(),
            "HDB-1",
            3_600,
            1_000,
            None,
            Some((grant.clone(), alice.clone())),
            Some(&session),
        )
        .await
        .expect("delegated claim");
    let token = record.token().expect("token");

    for foreign in [&bob, &carol, &alice] {
        let error = service
            .renew_authorized(
                foreign,
                &scope(),
                "HDB-1",
                &token,
                Some(&session),
                Some((grant.clone(), alice.clone())),
                3_600,
                1_100,
            )
            .await
            .expect_err("foreign principal cannot renew another's token");
        assert!(
            matches!(error, HostedClaimError::Claim(ClaimError::WrongHolder)),
            "{error:?}"
        );
        let error = service
            .assert_confirmation_authorized(
                foreign,
                &scope(),
                "HDB-1",
                &token,
                Some(&session),
                Some((grant.clone(), alice.clone())),
                1_100,
                None,
            )
            .await
            .expect_err("foreign principal cannot confirm another's token");
        assert!(
            matches!(error, HostedClaimError::Claim(ClaimError::WrongHolder)),
            "{error:?}"
        );
    }
    let current = service
        .current_record(&scope(), "HDB-1", 1_100)
        .await
        .expect("current")
        .expect("record");
    assert_eq!(current.lease_expires_at_unix, 4_600, "nothing was written");
}

#[tokio::test]
async fn session_executor_mismatch_refuses_binding_without_lease() {
    // AC1 (session plane): a session whose executor is not the
    // presenting principal, or whose scope is another task, binds
    // nothing and acquires nothing.
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store, authorizer());
    let alice = context_for("alice").await;
    let ingest = context_for("ingest").await;
    let grant = delegation_grant(&["claim", "write"], &["HDB-1"], 99_999);

    let alice_session = WorkSession::new(
        "sess-alice",
        "HDB-1",
        claim_principal(&alice).expect("alice principal"),
        None,
        1_000,
        9_000,
        PROVIDER_HOSTED_SQL,
    )
    .expect("alice session");
    let error = service
        .claim_with_session(
            &ingest,
            &scope(),
            "HDB-1",
            3_600,
            1_000,
            None,
            Some((grant.clone(), alice.clone())),
            Some(&alice_session),
        )
        .await
        .expect_err("session executor must be the presenter");
    assert!(
        matches!(error, HostedClaimError::Claim(ClaimError::WrongHolder)),
        "{error:?}"
    );

    let other_scope = WorkSession::new(
        "sess-ingest-2",
        "HDB-2",
        claim_principal(&ingest).expect("ingest principal"),
        None,
        1_000,
        9_000,
        PROVIDER_HOSTED_SQL,
    )
    .expect("other-scope session");
    let error = service
        .claim_with_session(
            &ingest,
            &scope(),
            "HDB-1",
            3_600,
            1_000,
            None,
            Some((grant, alice)),
            Some(&other_scope),
        )
        .await
        .expect_err("session scope must be the claimed task");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::InvalidInput("session scope"))
        ),
        "{error:?}"
    );
    assert!(
        service
            .current_record(&scope(), "HDB-1", 1_000)
            .await
            .expect("current")
            .is_none(),
        "refused bindings acquired no lease"
    );
}

#[tokio::test]
async fn delegated_agent_reads_own_task_not_others() {
    // AC3 (read plane): the delegated read-only agent may read its
    // granted task and is refused on any other resource of the
    // source; the delegator keeps her own read.
    let ingest = context_for("ingest").await;
    let alice = context_for("alice").await;
    let scopes_authorizer = authorizer();
    assert!(scopes_authorizer.can_read_task(&ingest, &scope(), "HDB-1"));
    assert!(!scopes_authorizer.can_read_task(&ingest, &scope(), "HDB-2"));
    assert!(scopes_authorizer.can_read_task(&alice, &scope(), "HDB-1"));
    assert!(!scopes_authorizer.can_write_task(&ingest, &scope(), "HDB-1"));
}
