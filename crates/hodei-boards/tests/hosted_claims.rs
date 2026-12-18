//! HDB-29 (AG-01) hosted-profile integration: journal-backed claims
//! with real succession fencing at the confirmation point, quarantine
//! from indeterminate operations, verified delegation bounded by both
//! authorities and the grant, washed hidden dependencies, and the
//! gated compat API eligibility/claim routes.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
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
use hodei_boards::hosted_claims::{claim_principal, HostedClaimError, HostedClaimService};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall};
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
    ObservedOutcome, OpStoreError, OperationState, OperationStore, PrepareOperation, SourceProfile,
    SqliteOperationStore,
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
