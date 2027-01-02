//! Quota tests (HDB-410): two service instances over one store
//! share one joint per-user/per-agent limit, renewing a held
//! scope needs no new slot, and releasing returns capacity
//! exactly once.

use super::*;
use hodei_boards_core::{ClaimQuotaPolicy, QuotaBucket};

const QUOTA_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
"#;

fn quota_authorizer() -> Arc<HostedAuthorizer> {
    let bundle = PolicyBundleDraft::new("rev-quota", None, QUOTA_POLICY)
        .publish()
        .expect("valid quota bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

fn quota_service(store: Arc<dyn OperationStore>, policy: ClaimQuotaPolicy) -> HostedClaimService {
    HostedClaimService::new(store, quota_authorizer()).with_quota_policy(policy)
}

fn quota_policy() -> ClaimQuotaPolicy {
    ClaimQuotaPolicy::new(Some(1), Some(1))
}

#[tokio::test]
async fn two_instances_share_one_joint_limit_and_release_returns_it_once() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = quota_service(store.clone(), quota_policy());
    let service_b = quota_service(store.clone(), quota_policy());
    let alice = context_for("alice").await;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims HDB-1 through instance A");
    assert_eq!(first.generation, 1);

    // The joint limit holds across instances: instance B must
    // refuse a second live user claim even though B granted none.
    let error = service_b
        .claim(&alice, &scope(), "HDB-2", 3_600, 1_010, None, None)
        .await
        .expect_err("instance B exceeds the joint user limit");
    assert_eq!(
        error,
        HostedClaimError::Claim(ClaimError::QuotaExceeded {
            bucket: QuotaBucket::User,
            limit: 1,
            current: 1,
        })
    );

    // Re-claiming the held scope renews the same slot at the limit.
    let renewed = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_020, None, None)
        .await
        .expect("renewal of the held scope needs no new slot");
    assert_eq!(renewed.generation, 1);

    // Release returns the slot exactly once: a duplicate release
    // refuses and frees nothing extra.
    let token = first.token().expect("token");
    service_a
        .release(&alice, &scope(), "HDB-1", &token)
        .await
        .expect("release returns the slot");
    let duplicate = service_a
        .release(&alice, &scope(), "HDB-1", &token)
        .await
        .expect_err("duplicate release refuses");
    assert!(
        matches!(duplicate, HostedClaimError::Claim(_)),
        "{duplicate:?}"
    );
    service_b
        .claim(&alice, &scope(), "HDB-2", 3_600, 1_030, None, None)
        .await
        .expect("the returned slot admits one new claim");
    let error = service_b
        .claim(&alice, &scope(), "HDB-3", 3_600, 1_040, None, None)
        .await
        .expect_err("no extra capacity was created by the duplicate release");
    assert!(matches!(
        error,
        HostedClaimError::Claim(ClaimError::QuotaExceeded { .. })
    ));
}

#[tokio::test]
async fn agent_bucket_is_independent_from_the_user_bucket() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = quota_service(store, quota_policy());
    let alice = context_for("alice").await;
    let ingest = context_for("ingest").await;
    assert_eq!(
        claim_principal(&ingest).expect("ingest principal").kind,
        PRINCIPAL_SERVICE_ACCOUNT
    );

    service
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims HDB-1");
    service
        .claim(&ingest, &scope(), "HDB-2", 3_600, 1_000, None, None)
        .await
        .expect("the agent has its own bucket");

    let error = service
        .claim(&ingest, &scope(), "HDB-3", 3_600, 1_010, None, None)
        .await
        .expect_err("second live agent claim exceeds the agent quota");
    assert_eq!(
        error,
        HostedClaimError::Claim(ClaimError::QuotaExceeded {
            bucket: QuotaBucket::Agent,
            limit: 1,
            current: 1,
        })
    );
    let error = service
        .claim(&alice, &scope(), "HDB-3", 3_600, 1_010, None, None)
        .await
        .expect_err("alice is still at her own user limit");
    assert!(matches!(
        error,
        HostedClaimError::Claim(ClaimError::QuotaExceeded {
            bucket: QuotaBucket::User,
            ..
        })
    ));
}

#[tokio::test]
async fn default_unlimited_policy_keeps_historical_behavior() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store, quota_authorizer());
    let alice = context_for("alice").await;
    for task_id in ["HDB-1", "HDB-2", "HDB-3"] {
        service
            .claim(&alice, &scope(), task_id, 3_600, 1_000, None, None)
            .await
            .expect("unlimited policy admits every claim");
    }
}
