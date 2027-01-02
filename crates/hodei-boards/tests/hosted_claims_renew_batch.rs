//! HDB-415 batch renewal over the hosted claim service.
//!
//! Acceptance mapping:
//!
//! - AC1: `server_clock_is_the_only_authority_for_expiry` decides
//!   expiry solely at the supplied server instant — a lease the
//!   server considers expired refuses renewal (and then admits a
//!   successor), and a lease the server considers live renews to
//!   exactly `server_now + ttl` regardless of any skewed local
//!   clock value a client might hold. No presence or heartbeat
//!   input takes part in the batch: after a refused batch the
//!   current holders still confirm, so a presence drop releases
//!   nothing.
//! - AC2: `batch_renews_valid_and_reports_revoked_without_rollback`
//!   renews the valid reservations around a revoked one (stale
//!   generation after release and re-claim by another holder),
//!   persists those renewals, reports the failed item with its
//!   typed error and current snapshot, and leaves the successor
//!   record untouched. Refused items carry no renewed record:
//!   no fictional activity is emitted for them.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft, TrustedScope};
use hodei_boards::hosted_claims::{
    claim_principal, BatchRenewalRequest, HostedClaimError, HostedClaimService,
};
use hodei_boards_core::{ClaimError, ClaimToken, PROVIDER_HOSTED_SQL};
use hodei_boards_store::{OperationStore, SqliteOperationStore};
use hodei_hrn::Hrn;

fn claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

struct TestAuthenticator;

#[async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        match credentials {
            Credentials::Bearer(token) if token == "alice" => {
                Ok(claims_for("acme", "User", "alice"))
            }
            Credentials::Bearer(token) if token == "bob" => Ok(claims_for("acme", "User", "bob")),
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

async fn context_for(token: &str) -> VerifiedContext {
    let principal = verify_principal(&TestAuthenticator, &Credentials::bearer(token))
        .await
        .expect("verified principal");
    VerifiedContext::from_principal(principal)
}

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
"#;

fn source_hrn() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-main",
    )
    .expect("source hrn")
}

fn scope() -> TrustedScope {
    TrustedScope::new("acme", None, source_hrn()).expect("trusted scope")
}

async fn world() -> (HostedClaimService, VerifiedContext, VerifiedContext) {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let effective: EffectiveBundle = PolicyBundleDraft::new("rev1", None, POLICY)
        .publish()
        .expect("valid bundle");
    let service = HostedClaimService::new(store, Arc::new(HostedAuthorizer::new(effective)));
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    (service, alice, bob)
}

/// AC2: a batch holding a revoked reservation still persists the
/// valid renewals around it, reports the failed item with typed
/// error plus current snapshot, and releases nothing.
#[tokio::test]
async fn batch_renews_valid_and_reports_revoked_without_rollback() {
    let (service, alice, bob) = world().await;
    let scope = scope();

    let first = service
        .claim(&alice, &scope, "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims HDB-1");
    let revoked = service
        .claim(&alice, &scope, "HDB-2", 3_600, 1_000, None, None)
        .await
        .expect("alice claims HDB-2");
    let third = service
        .claim(&alice, &scope, "HDB-3", 3_600, 1_000, None, None)
        .await
        .expect("alice claims HDB-3");
    let first_token = first.token().expect("generation 1 token");
    let revoked_token = revoked.token().expect("generation 1 token");
    let third_token = third.token().expect("generation 1 token");

    // HDB-2 is revoked from alice: she releases it and bob takes
    // generation 2, so her presented token is now stale.
    service
        .release(&alice, &scope, "HDB-2", &revoked_token)
        .await
        .expect("alice releases HDB-2");
    let successor = service
        .claim(&bob, &scope, "HDB-2", 3_600, 1_100, None, None)
        .await
        .expect("bob succeeds on HDB-2");
    assert_eq!(successor.generation, 2);
    let successor_token = successor.token().expect("generation 2 token");

    let report = service
        .renew_batch(
            &alice,
            &scope,
            &[
                BatchRenewalRequest::new("HDB-1", first_token.clone()),
                BatchRenewalRequest::new("HDB-2", revoked_token),
                BatchRenewalRequest::new("HDB-3", third_token.clone()),
            ],
            600,
            1_200,
        )
        .await;

    assert_eq!(report.server_now_unix, 1_200);
    assert_eq!(report.renewed_count(), 2, "valid items renew: {report:?}");
    assert_eq!(
        report.refused_count(),
        1,
        "revoked item refuses: {report:?}"
    );
    let ids: Vec<&str> = report
        .outcomes
        .iter()
        .map(|outcome| outcome.task_id.as_str())
        .collect();
    assert_eq!(ids, ["HDB-1", "HDB-2", "HDB-3"], "request order kept");

    let renewed_first = report.outcomes[0].renewed.as_ref().expect("HDB-1 renewed");
    assert_eq!(
        renewed_first.generation, 1,
        "renew never changes generation"
    );
    assert_eq!(renewed_first.lease_expires_at_unix, 1_800);
    assert_eq!(report.outcomes[0].expiry_offset_from(1_200), Some(600));

    let refused = &report.outcomes[1];
    assert!(
        !refused.is_renewed(),
        "no fictional renewal for the revoked item"
    );
    assert_eq!(
        refused.error,
        Some(HostedClaimError::Claim(ClaimError::StaleGeneration {
            current: 2,
            presented: 1,
        }))
    );
    let current = refused
        .current
        .as_ref()
        .expect("current snapshot read back");
    assert_eq!(current.generation, 2, "successor record is the current one");
    assert_eq!(
        refused.lease_expires_at_unix(),
        Some(4_700),
        "expiry stays visible regardless of state"
    );
    assert_eq!(refused.expiry_offset_from(1_200), Some(3_500));

    let renewed_third = report.outcomes[2].renewed.as_ref().expect("HDB-3 renewed");
    assert_eq!(renewed_third.lease_expires_at_unix, 1_800);

    // Persisted, not just reported: both valid renewals stand and
    // the successor record is byte-identical in its lease facts.
    for task_id in ["HDB-1", "HDB-3"] {
        let stored = service
            .current_record(&scope, task_id, 1_200)
            .await
            .expect("current record reads")
            .expect("record present");
        assert_eq!(
            stored.lease_expires_at_unix, 1_800,
            "{task_id} renewal persisted"
        );
    }
    let stored_successor = service
        .current_record(&scope, "HDB-2", 1_200)
        .await
        .expect("current record reads")
        .expect("record present");
    assert_eq!(stored_successor.generation, 2);
    assert_eq!(stored_successor.lease_expires_at_unix, 4_700);

    // Neither side released anything: alice still confirms her
    // renewed claim and bob still confirms his successor claim.
    service
        .assert_confirmation(&scope, "HDB-1", &first_token, 1_200, None)
        .await
        .expect("alice confirmation stands after batch");
    service
        .assert_confirmation(&scope, "HDB-2", &successor_token, 1_200, None)
        .await
        .expect("bob confirmation stands after refused batch item");
}

/// AC1: only the supplied server instant decides expiry. A
/// skewed local clock that still sees the lease live cannot
/// renew past server expiry, and a skewed local clock far in
/// the future cannot pull the new expiry away from
/// `server_now + ttl`.
#[tokio::test]
async fn server_clock_is_the_only_authority_for_expiry() {
    // Server says expired (a local clock at 1030 would say live).
    let (service, alice, bob) = world().await;
    let scope = scope();
    let short = service
        .claim(&alice, &scope, "HDB-1", 60, 1_000, None, None)
        .await
        .expect("alice claims short lease");
    let short_token = short.token().expect("generation 1 token");
    assert_eq!(short.lease_expires_at_unix, 1_060);

    let report = service
        .renew_batch(
            &alice,
            &scope,
            &[BatchRenewalRequest::new("HDB-1", short_token)],
            60,
            5_000,
        )
        .await;
    assert_eq!(
        report.refused_count(),
        1,
        "server-expired lease refuses: {report:?}"
    );
    let outcome = &report.outcomes[0];
    assert_eq!(
        outcome.error,
        Some(HostedClaimError::Claim(ClaimError::Expired {
            generation: 1
        }))
    );
    assert_eq!(outcome.lease_expires_at_unix(), Some(1_060));
    assert_eq!(
        outcome.expiry_offset_from(5_000),
        Some(-3_940),
        "age past expiry under server time, regardless of state"
    );
    // The refusal rewrote nothing: the record still names alice
    // at generation 1 until a successor claim under server time.
    let stored = service
        .current_record(&scope, "HDB-1", 5_000)
        .await
        .expect("current record reads")
        .expect("record present");
    assert_eq!(stored.generation, 1);
    assert_eq!(stored.lease_expires_at_unix, 1_060);
    let successor = service
        .claim(&bob, &scope, "HDB-1", 60, 5_010, None, None)
        .await
        .expect("bob succeeds under server expiry");
    assert_eq!(successor.generation, 2);

    // Server says live (a local clock at 9999 would pull the
    // expiry to 9999 + ttl if it were consulted).
    let (service, alice, _bob) = world().await;
    let live = service
        .claim(&alice, &scope, "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims live lease");
    let live_token = live.token().expect("generation 1 token");
    let report = service
        .renew_batch(
            &alice,
            &scope,
            &[BatchRenewalRequest::new("HDB-1", live_token)],
            600,
            1_200,
        )
        .await;
    let renewed = report.outcomes[0]
        .renewed
        .as_ref()
        .expect("live lease renews");
    assert_eq!(
        renewed.lease_expires_at_unix, 1_800,
        "expiry is server_now + ttl, never local clock + ttl"
    );
}

/// An empty batch renews and reports nothing; an unheld item
/// refuses without creating any reservation or activity.
#[tokio::test]
async fn empty_batch_and_unheld_item_write_nothing() {
    let (service, alice, _bob) = world().await;
    let scope = scope();

    let empty = service.renew_batch(&alice, &scope, &[], 60, 1_000).await;
    assert_eq!(empty.server_now_unix, 1_000);
    assert!(empty.outcomes.is_empty());
    assert_eq!(empty.renewed_count(), 0);
    assert_eq!(empty.refused_count(), 0);

    let principal = claim_principal(&alice).expect("alice principal");
    let fabricated = ClaimToken::new("HDB-1", PROVIDER_HOSTED_SQL, &principal, 1);
    let report = service
        .renew_batch(
            &alice,
            &scope,
            &[BatchRenewalRequest::new("HDB-1", fabricated)],
            60,
            1_000,
        )
        .await;
    assert_eq!(report.refused_count(), 1, "{report:?}");
    assert!(report.outcomes[0].renewed.is_none(), "no fictional renewal");
    assert_eq!(report.outcomes[0].lease_expires_at_unix(), None);
    let stored = service
        .current_record(&scope, "HDB-1", 1_000)
        .await
        .expect("current record reads");
    assert!(stored.is_none(), "refusal created no reservation");
}
