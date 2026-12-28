//! HDB-29 (AG-01) hosted-profile integration: journal-backed claims
//! with real succession fencing at the confirmation point, quarantine
//! from indeterminate operations, verified delegation bounded by both
//! authorities and the grant, washed hidden dependencies, and the
//! gated compat API eligibility/claim routes.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{
    EffectiveBundle, HostedAuthorizer, HostedCorpus, HostedGate, HostedQueryService,
    InMemoryCorpusLoader, PolicyBundleDraft, TrustedScope,
};
use hodei_boards::hosted_claims::{
    claim_principal, ClaimOperationOutcome, HostedClaimError, HostedClaimService,
    NextClaimOperationOutcome, ProvisionalOutcome,
};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall};
use hodei_boards::task_claims::{
    build_next_candidates, build_why_reports, rank_next_candidates, NextCandidate,
};
use hodei_boards_backlog::claims::{now_unix, FileClaimStore};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    ClaimError, ClaimRequest, DelegationGrant, VerifiedPrincipal, PRINCIPAL_LOCAL,
    PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_COMPATIBLE_FILE, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{
    AuditOutboxEvent, AuditOutboxRecord, ConfirmOperation, ObservedOutcome, OpStoreError,
    OperationRecord, OperationState, OperationStore, OperationalReceipt, OperationalReceiptInput,
    PrepareOperation, ProjectionHead, QueuedOperation, RebuildProjection, SourceProfile,
    SqliteOperationStore, WriterLease,
};
use hodei_hrn::Hrn;
use serde_json::{json, Value};
use tower::ServiceExt;

struct TestAuthenticator;

fn claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

#[async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        match token {
            "alice" => Ok(claims_for("acme", "User", "alice")),
            "bob" => Ok(claims_for("acme", "User", "bob")),
            "carol" => Ok(claims_for("other", "User", "carol")),
            "ingest" => Ok(claims_for("acme", "ServiceAccount", "ingest")),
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
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;

fn effective() -> EffectiveBundle {
    PolicyBundleDraft::new("rev1", None, POLICY)
        .publish()
        .expect("valid bundle")
}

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

fn authorizer() -> Arc<HostedAuthorizer> {
    Arc::new(HostedAuthorizer::new(effective()))
}

fn task(id: &str, title: &str, status: &str, deps: &[&str]) -> Task {
    Task {
        id: id.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        dependencies: deps.iter().map(|dep| dep.to_string()).collect(),
        ..Task::default()
    }
}

fn config() -> BacklogConfig {
    BacklogConfig {
        statuses: vec!["To Do".to_string(), "Done".to_string()],
        task_prefix: Some("HDB".to_string()),
        ..BacklogConfig::default()
    }
}

fn claim_ref(task_id: &str) -> String {
    format!("claim:{}", sha256_hex(task_id.as_bytes()))
}

fn prepare(key: &str, writer: &str, generation: i64) -> PrepareOperation {
    prepare_for("HDB-1", key, writer, generation)
}

fn prepare_for(task_id: &str, key: &str, writer: &str, generation: i64) -> PrepareOperation {
    PrepareOperation {
        idempotency_key: key.to_string(),
        source_key: source_hrn().canonical(),
        ref_name: claim_ref(task_id),
        payload: format!("payload-{key}").into_bytes(),
        profile: SourceProfile::ServiceManaged,
        expected_old_ref_value: None,
        writer_id: writer.to_string(),
        generation,
    }
}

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

fn grant_for(resources: &[&str], expires: i64) -> DelegationGrant {
    DelegationGrant {
        grant_id: "grant-hdb29-1".to_string(),
        executor_subject: "hrn:hodei:iam:global:acme:ServiceAccount/ingest".to_string(),
        executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        executor_account: Some("acme".to_string()),
        delegator_subject: "hrn:hodei:iam:global:acme:User/alice".to_string(),
        delegator_kind: PRINCIPAL_USER.to_string(),
        delegator_account: Some("acme".to_string()),
        account: "acme".to_string(),
        actions: vec!["claim".to_string()],
        resources: resources.iter().map(|value| value.to_string()).collect(),
        expires_at_unix: expires,
    }
}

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
async fn hosted_eligibility_washes_hidden_dependencies_and_declares_provider() {
    let loader = Arc::new(InMemoryCorpusLoader::new());
    let mut corpus = HostedCorpus::default();
    corpus.config = config();
    corpus.tasks = vec![
        task("HDB-1", "Visible Work", "To Do", &["HDB-9"]),
        task("HDB-9", "Secret Dependency Title", "To Do", &[]),
    ];
    loader.insert(&source_hrn(), corpus);
    let registry = Arc::new(hodei_boards::registry::RegistryService::new(
        Arc::new(hodei_boards_store::registry::InMemoryRegistryStore::new()),
        Arc::new(hodei_boards::audit::InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    // Registry binding lets scope_for_source resolve the same source.
    register_source(&registry, &alice);
    let service = HostedQueryService::new(authorizer(), registry, loader);
    let scope = service
        .scope_for_source(&alice, &source_hrn())
        .expect("scope");

    // Uncomposed claim service: claim dimension unknown, fail-closed.
    let report = service
        .explain_task_eligibility(&alice, &scope, "HDB-1", 1_000, None)
        .await
        .expect("explains without claims service");
    assert_eq!(report.provider, PROVIDER_HOSTED_SQL);
    assert_eq!(report.claim_state, "unknown");
    assert!(!report.eligible, "uncomposed provider must not guess free");
    assert_eq!(report.hidden_or_missing_dependencies, 1);
    assert!(
        report.delegation_supported,
        "hosted provider offers verified delegation"
    );
    let rendered = format!("{:?}", report);
    assert!(
        !rendered.contains("HDB-9"),
        "hidden dependency id leaked: {rendered}"
    );
    assert!(
        !rendered.contains("Secret Dependency"),
        "hidden title leaked: {rendered}"
    );

    // Withheld task itself is NotFound, exactly like get_task.
    let error = service
        .explain_task_eligibility(&alice, &scope, "HDB-9", 1_000, None)
        .await
        .expect_err("withheld task must be invisible");
    assert!(matches!(error, HostedClaimError::NotFound), "{error:?}");
}

fn register_source(
    registry: &Arc<hodei_boards::registry::RegistryService>,
    context: &VerifiedContext,
) {
    use hodei_boards::registry::{RegisterProject, RegisterSource};
    use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
    let source_id = SourceId::new("src-main").expect("source id");
    registry
        .register_source(
            context,
            RegisterSource {
                source_id: source_id.clone(),
                canonical_location: CanonicalLocation::new(format!(
                    "mem://{}/{}",
                    context.account(),
                    "src-main"
                ))
                .expect("location"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("register source");
    registry
        .register_project(
            context,
            RegisterProject {
                project_path: "proj-main".to_string(),
                name: "proj-main".to_string(),
                owner_source: source_id,
                repositories: vec![],
            },
        )
        .expect("register project");
}

#[tokio::test]
async fn hosted_mcp_tools_share_the_claim_use_cases() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let claims = Arc::new(HostedClaimService::new(store, authorizer()));
    let loader = Arc::new(InMemoryCorpusLoader::new());
    let mut corpus = HostedCorpus::default();
    corpus.config = config();
    corpus.tasks = vec![task("HDB-1", "Visible Work", "To Do", &[])];
    loader.insert(&source_hrn(), corpus);
    let registry = Arc::new(hodei_boards::registry::RegistryService::new(
        Arc::new(hodei_boards_store::registry::InMemoryRegistryStore::new()),
        Arc::new(hodei_boards::audit::InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    register_source(&registry, &alice);
    let service = HostedQueryService::new(authorizer(), registry, loader).with_claims(claims);

    let credentials = Credentials::bearer("alice");
    let explained = call_hosted_tool(
        &TestAuthenticator,
        &credentials,
        &service,
        HostedToolCall {
            source_hrn: source_hrn().canonical(),
            name: "task_explain_eligibility".to_string(),
            arguments: json!({"taskId": "HDB-1"}),
        },
    )
    .await
    .expect("hosted MCP explains");
    assert_eq!(
        explained["provider"],
        json!(PROVIDER_HOSTED_SQL),
        "{explained}"
    );
    assert_eq!(explained["eligible"], json!(true), "{explained}");

    let claimed = call_hosted_tool(
        &TestAuthenticator,
        &credentials,
        &service,
        HostedToolCall {
            source_hrn: source_hrn().canonical(),
            name: "task_claim".to_string(),
            arguments: json!({"taskId": "HDB-1", "leaseTtlSeconds": 3600}),
        },
    )
    .await
    .expect("hosted MCP claims");
    assert_eq!(claimed["generation"], json!(1), "{claimed}");

    let bob_credentials = Credentials::bearer("bob");
    let contended = call_hosted_tool(
        &TestAuthenticator,
        &bob_credentials,
        &service,
        HostedToolCall {
            source_hrn: source_hrn().canonical(),
            name: "task_claim".to_string(),
            arguments: json!({"taskId": "HDB-1", "leaseTtlSeconds": 3600}),
        },
    )
    .await
    .expect_err("bob contends through hosted MCP");
    assert!(
        contended.to_string().contains("held by another actor"),
        "{contended}"
    );
}

fn scratch_project() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("hdb29-gate-{}-{nanos}", std::process::id()));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("dirs");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"Gate Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("config");
    fs::write(
        root.join("backlog/tasks/task-1 - Alpha.md"),
        "---\nid: TASK-1\ntitle: Alpha\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nAlpha body.\n",
    )
    .expect("task");
    root
}

async fn gated_call(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    let payload = body
        .map(|value| Body::from(value.to_string()))
        .unwrap_or_else(Body::empty);
    let response = app
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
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

/// Deterministic network-edge fake (HDB-78): delegates to a real
/// inner store, but can simulate a provider that does not respond
/// (`down`) and a prepare whose response is lost after the journal
/// committed (`lose_prepare_response`). Counts real prepare calls
/// so tests can prove recovery never re-emits.
struct FlakyStore {
    inner: Arc<dyn OperationStore>,
    down: AtomicBool,
    lose_prepare_response: AtomicBool,
    prepare_calls: AtomicUsize,
}

impl FlakyStore {
    fn gate(&self) -> Result<(), OpStoreError> {
        if self.down.load(Ordering::SeqCst) {
            Err(OpStoreError::Backend("service not responding".to_string()))
        } else {
            Ok(())
        }
    }

    fn prepare_count(&self) -> usize {
        self.prepare_calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl OperationStore for FlakyStore {
    async fn prepare_and_enqueue_audit(
        &self,
        request: PrepareOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.prepare_calls.fetch_add(1, Ordering::SeqCst);
        let result = self.inner.prepare_and_enqueue_audit(request, audit).await;
        if result.is_ok() && self.lose_prepare_response.swap(false, Ordering::SeqCst) {
            return Err(OpStoreError::Backend(
                "response lost after journal commit".to_string(),
            ));
        }
        result
    }

    async fn get(&self, idempotency_key: &str) -> Result<Option<OperationRecord>, OpStoreError> {
        self.gate()?;
        self.inner.get(idempotency_key).await
    }

    async fn receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<hodei_boards_store::Receipt, OpStoreError> {
        self.gate()?;
        self.inner.receipt(idempotency_key).await
    }

    async fn confirm_and_enqueue_audit(
        &self,
        confirmation: ConfirmOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner
            .confirm_and_enqueue_audit(confirmation, audit)
            .await
    }

    async fn fail(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner
            .fail(idempotency_key, writer_id, generation, reason)
            .await
    }

    async fn mark_indeterminate(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner
            .mark_indeterminate(idempotency_key, writer_id, generation, reason)
            .await
    }

    async fn reconcile(
        &self,
        idempotency_key: &str,
        observed: ObservedOutcome,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner.reconcile(idempotency_key, observed).await
    }

    async fn acquire_writer(
        &self,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        expected: Option<WriterLease>,
        lease_expires_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError> {
        self.gate()?;
        self.inner
            .acquire_writer(
                source_key,
                ref_name,
                writer_id,
                expected,
                lease_expires_at_unix,
            )
            .await
    }

    async fn current_writer(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<WriterLease>, OpStoreError> {
        self.gate()?;
        self.inner.current_writer(source_key, ref_name).await
    }

    async fn unresolved(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<OperationRecord>, OpStoreError> {
        self.gate()?;
        self.inner.unresolved(source_key, ref_name).await
    }

    async fn queued(&self, idempotency_key: &str) -> Result<Option<QueuedOperation>, OpStoreError> {
        self.gate()?;
        self.inner.queued(idempotency_key).await
    }

    async fn pending_queue(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<QueuedOperation>, OpStoreError> {
        self.gate()?;
        self.inner.pending_queue(source_key, ref_name).await
    }

    async fn confirmed_head(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<String>, OpStoreError> {
        self.gate()?;
        self.inner.confirmed_head(source_key, ref_name).await
    }

    async fn mark_published(&self, idempotency_key: &str) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner.mark_published(idempotency_key).await
    }

    async fn record_operational_receipt(
        &self,
        input: OperationalReceiptInput,
    ) -> Result<OperationalReceipt, OpStoreError> {
        self.gate()?;
        self.inner.record_operational_receipt(input).await
    }

    async fn operational_receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<OperationalReceipt>, OpStoreError> {
        self.gate()?;
        self.inner.operational_receipt(idempotency_key).await
    }

    async fn rebuild_projection(
        &self,
        rebuild: RebuildProjection,
    ) -> Result<ProjectionHead, OpStoreError> {
        self.gate()?;
        self.inner.rebuild_projection(rebuild).await
    }

    async fn projection(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<ProjectionHead>, OpStoreError> {
        self.gate()?;
        self.inner.projection(source_key, ref_name).await
    }

    async fn clear_projection(&self, source_key: &str, ref_name: &str) -> Result<(), OpStoreError> {
        self.gate()?;
        self.inner.clear_projection(source_key, ref_name).await
    }

    async fn enqueue_audit(
        &self,
        event: AuditOutboxEvent,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        self.gate()?;
        self.inner.enqueue_audit(event).await
    }

    async fn pending_audit(&self) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
        self.gate()?;
        self.inner.pending_audit().await
    }

    async fn audit_event(&self, event_id: &str) -> Result<Option<AuditOutboxRecord>, OpStoreError> {
        self.gate()?;
        self.inner.audit_event(event_id).await
    }

    async fn mark_audit_delivered(
        &self,
        event_id: &str,
        delivery_ref: &str,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        self.gate()?;
        self.inner
            .mark_audit_delivered(event_id, delivery_ref)
            .await
    }
}

fn flaky(inner: Arc<dyn OperationStore>) -> Arc<FlakyStore> {
    Arc::new(FlakyStore {
        inner,
        down: AtomicBool::new(false),
        lose_prepare_response: AtomicBool::new(false),
        prepare_calls: AtomicUsize::new(0),
    })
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

// --- HDB-85 (DIST-AG1): coordinated next claim over the journal ---

const NEXT_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
"#;

fn next_authorizer() -> Arc<HostedAuthorizer> {
    let bundle = PolicyBundleDraft::new("rev-next", None, NEXT_POLICY)
        .publish()
        .expect("valid next bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

fn next_task(id: &str, priority: &str, deps: &[&str]) -> Task {
    let mut task = task(id, &format!("Title {id}"), "To Do", deps);
    task.priority = Some(priority.to_string());
    task
}

async fn ranked_next(
    service: &HostedClaimService,
    context: &VerifiedContext,
    tasks: &[Task],
) -> Vec<NextCandidate> {
    let mut reports = Vec::new();
    for candidate in tasks {
        reports.push(
            service
                .explain_eligibility(context, &scope(), candidate, tasks, &config(), 1_000, None)
                .await
                .expect("explain candidate"),
        );
    }
    rank_next_candidates(build_next_candidates(tasks, &reports, &config()))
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

/// Criterion 2 (hosted why): an authorized visible blocker is
/// named with its rank and tie-break keys, while a blocker outside
/// the caller's visible corpus is counted, never named.
#[tokio::test]
async fn hosted_why_names_authorized_blockers_and_hides_unauthorized_ones() {
    let service = HostedClaimService::new(
        Arc::new(SqliteOperationStore::in_memory().expect("store")),
        next_authorizer(),
    );
    let alice = context_for("alice").await;
    let tasks = vec![
        next_task("HDB-1", "low", &[]),
        next_task("HDB-2", "high", &["HDB-1"]),
    ];

    let mut reports = Vec::new();
    for candidate in &tasks {
        reports.push(
            service
                .explain_eligibility(&alice, &scope(), candidate, &tasks, &config(), 1_000, None)
                .await
                .expect("explain candidate"),
        );
    }
    let why = build_why_reports(build_next_candidates(&tasks, &reports, &config()));
    let blocked = why
        .iter()
        .find(|entry| entry.task_id == "HDB-2")
        .expect("HDB-2 why");
    assert!(!blocked.eligible);
    assert_eq!(blocked.rank, None);
    assert_eq!(blocked.selected_next_task_id.as_deref(), Some("HDB-1"));
    assert_eq!(blocked.eligibility.visible_blocking_dependencies, ["HDB-1"]);
    assert_eq!(blocked.tie_break_keys[0], "eligible=false");
    assert_eq!(blocked.tie_break_keys[1], "priority-rank=3");

    // Same task explained against a corpus that hides the blocker:
    // counted, never named anywhere in the rendering.
    let hidden_report = service
        .explain_eligibility(
            &alice,
            &scope(),
            &tasks[1],
            &tasks[1..],
            &config(),
            1_000,
            None,
        )
        .await
        .expect("explain with hidden blocker");
    assert_eq!(hidden_report.hidden_or_missing_dependencies, 1);
    let hidden_why = build_why_reports(build_next_candidates(
        &tasks[1..],
        &[hidden_report],
        &config(),
    ));
    let rendered = hodei_boards::task_claims::render_why_plain(&hidden_why[0]);
    assert!(
        !rendered.contains("HDB-1"),
        "hidden blocker must never be named: {rendered}"
    );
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
