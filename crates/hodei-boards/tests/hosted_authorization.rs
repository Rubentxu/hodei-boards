//! HDB-27 (HST-03) adverse matrix: two tenants sharing task ids,
//! titles and queries across the hosted surfaces, revocation, cursors,
//! caches, exports and hidden dependencies.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cedar_policy::Entities;
use hodei_authz::cedar::CedarAuthorizer;
use hodei_authz::hrn_mapper::HrnCedarMapper;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::hosted::{
    authz_action_to_hrn, boards_action, hosted_export, hosted_readiness, hrn_action_to_authz,
    query_fingerprint, validate_cursor, BundleState, EffectiveBundle, HostedAuthorizer,
    HostedCorpus, HostedError, HostedQueryCache, HostedQueryService, InMemoryCorpusLoader,
    PolicyBundleDraft, BOARDS_SCHEMA,
};
use hodei_boards::interfaces::http::{router as http_router, HttpState};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall, HostedToolError};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::decisions::Decision;
use hodei_boards_backlog::documents::{Document, DocumentKind};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::search::{SearchTypes, TaskFilterOptions};
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_hrn::{ActionId as HrnActionId, Hrn};
use tower::ServiceExt;

struct TestAuthenticator;

fn claims(account: &str, kind: &str, name: &str) -> PrincipalClaims {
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
            "alice" => Ok(claims("acme", "User", "alice")),
            "bob" => Ok(claims("acme", "User", "bob")),
            "carol" => Ok(claims("other", "User", "carol")),
            "service-ingest" => Ok(claims("acme", "ServiceAccount", "ingest")),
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

const POLICY_REV1: &str = r#"
// SECRET-MARKER-REV1 must never appear in diagnostics or explanations.
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-spoof");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3") when { resource.project == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main" };
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:other:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:other:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/DOC-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDecision", resource == Boards::Decision::"hrn:hodei:boards:global:acme:Decision/DEC-1");
"#;

const POLICY_REV2: &str = r#"
// SECRET-MARKER-REV2: alice loses HDB-1 read access.
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#;

fn effective(revision: &str, policies: &str) -> EffectiveBundle {
    PolicyBundleDraft::new(revision, None, policies)
        .publish()
        .expect("valid bundle")
}

fn task(id: &str, title: &str, status: &str, body: &str) -> Task {
    Task {
        id: id.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        description: body.to_string(),
        raw_content: body.to_string(),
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

fn document(id: &str, title: &str, body: &str) -> Document {
    Document {
        kind: DocumentKind::Managed,
        id: id.to_string(),
        path: format!("{id} - {title}.md"),
        title: title.to_string(),
        doc_type: "other".to_string(),
        created_date: String::new(),
        updated_date: None,
        tags: Vec::new(),
        raw_content: body.to_string(),
        archived: false,
    }
}

fn decision(id: &str, title: &str, body: &str) -> Decision {
    Decision {
        id: id.to_string(),
        title: title.to_string(),
        date: String::new(),
        status: "accepted".to_string(),
        updated_date: None,
        superseded_by: None,
        context: body.to_string(),
        decision: body.to_string(),
        consequences: body.to_string(),
        alternatives: None,
        source_question: None,
        source_project: None,
        source_decision_id: None,
        promotion_id: None,
        raw_content: body.to_string(),
        archived: false,
        path: format!("{id} - {title}.md"),
    }
}

fn acme_corpus() -> HostedCorpus {
    let mut hdb1 = task("HDB-1", "Alpha shared title", "To Do", "acme alpha body");
    hdb1.dependencies = vec!["HDB-9".to_string()];
    hdb1.priority = Some("High".to_string());
    let mut hdb3 = task("HDB-3", "Gamma trusted project", "To Do", "gamma body");
    hdb3.project = Some("proj-main".to_string());
    let mut hdb4 = task("HDB-4", "Delta assignee spoof", "To Do", "delta body");
    hdb4.assignee = vec!["alice".to_string()];
    let mut hdb5 = task("HDB-5", "Epsilon child", "To Do", "epsilon body");
    hdb5.parent_task_id = Some("HDB-1".to_string());
    hdb5.dependencies = vec!["HDB-1".to_string()];
    HostedCorpus {
        config: config(),
        tasks: vec![
            hdb1,
            task("HDB-2", "Beta hidden title", "To Do", "beta hidden body"),
            hdb3,
            hdb4,
            hdb5,
            task(
                "HDB-9",
                "Hidden dependency title",
                "Done",
                "hidden dep body",
            ),
        ],
        documents: vec![
            document("DOC-1", "Alpha document", "alpha document body"),
            document("DOC-2", "Hidden document title", "hidden document body"),
        ],
        decisions: vec![
            decision("DEC-1", "Alpha decision", "alpha decision body"),
            decision("DEC-2", "Hidden decision title", "hidden decision body"),
        ],
    }
}

fn other_corpus() -> HostedCorpus {
    HostedCorpus {
        config: config(),
        tasks: vec![
            task("HDB-1", "Alpha shared title", "To Do", "other alpha body"),
            task("HDB-9", "Hidden dependency title", "Done", "other dep body"),
        ],
        documents: vec![document("DOC-1", "Alpha document", "other doc body")],
        decisions: vec![],
    }
}

fn source_hrn(account: &str, source: &str) -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        account,
        "BacklogSource",
        source,
    )
    .expect("hrn")
}

struct Fixture {
    registry: Arc<RegistryService>,
    service: Arc<HostedQueryService>,
}

async fn register(
    registry: &RegistryService,
    context: &VerifiedContext,
    source_path: &str,
    project_path: &str,
) {
    let source_id = SourceId::new(source_path).expect("source id");
    registry
        .register_source(
            context,
            RegisterSource {
                source_id: source_id.clone(),
                canonical_location: CanonicalLocation::new(format!(
                    "mem://{}/{}",
                    context.account(),
                    source_path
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
                project_path: project_path.to_string(),
                name: project_path.to_string(),
                owner_source: source_id,
                repositories: vec![],
            },
        )
        .expect("register project");
}

async fn fixture() -> Fixture {
    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::new(InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    let carol = context_for("carol").await;
    register(&registry, &alice, "src-main", "proj-main").await;
    register(&registry, &alice, "src-spoof", "proj-other").await;
    register(&registry, &carol, "src-main", "proj-main").await;

    let loader = Arc::new(InMemoryCorpusLoader::new());
    loader.insert(&source_hrn("acme", "src-main"), acme_corpus());
    let mut spoof = acme_corpus();
    spoof.tasks = vec![{
        let mut spoofed = task("HDB-3", "Gamma trusted project", "To Do", "gamma body");
        spoofed.project = Some("proj-main".to_string());
        spoofed
    }];
    loader.insert(&source_hrn("acme", "src-spoof"), spoof);
    loader.insert(&source_hrn("other", "src-main"), other_corpus());

    let authorizer = Arc::new(HostedAuthorizer::new(effective("rev1", POLICY_REV1)));
    let service = Arc::new(HostedQueryService::new(
        authorizer,
        registry.clone(),
        loader,
    ));
    Fixture { registry, service }
}

async fn acme_scope(
    fixture: &Fixture,
    token: &str,
) -> (VerifiedContext, hodei_boards::hosted::TrustedScope) {
    let context = context_for(token).await;
    let scope = fixture
        .service
        .scope_for_source(&context, &source_hrn("acme", "src-main"))
        .expect("acme scope");
    (context, scope)
}

#[tokio::test]
async fn ac1_two_tenants_same_id_title_query_search_counts_facets_isolated() {
    let fixture = fixture().await;
    let (alice, acme) = acme_scope(&fixture, "alice").await;
    let carol = context_for("carol").await;
    let other = fixture
        .service
        .scope_for_source(&carol, &source_hrn("other", "src-main"))
        .expect("other scope");

    let alice_hits = fixture
        .service
        .search(
            &alice,
            &acme,
            "Alpha",
            SearchTypes::default(),
            &TaskFilterOptions::default(),
            None,
        )
        .expect("alice search");
    let alice_text = format!("{alice_hits:?}");
    assert!(alice_text.contains("HDB-1"), "{alice_text}");
    assert!(alice_text.contains("acme alpha body"), "{alice_text}");
    assert!(!alice_text.contains("other alpha"), "{alice_text}");
    assert!(!alice_text.contains("Beta hidden"), "{alice_text}");
    assert!(!alice_text.contains("hidden document body"), "{alice_text}");

    let carol_hits = fixture
        .service
        .search(
            &carol,
            &other,
            "Alpha",
            SearchTypes::default(),
            &TaskFilterOptions::default(),
            None,
        )
        .expect("carol search");
    let carol_text = format!("{carol_hits:?}");
    assert!(carol_text.contains("other alpha body"), "{carol_text}");
    assert!(!carol_text.contains("acme alpha"), "{carol_text}");
    assert!(!carol_text.contains("Gamma"), "{carol_text}");

    let beta = fixture
        .service
        .search(
            &alice,
            &acme,
            "Beta",
            SearchTypes::default(),
            &TaskFilterOptions::default(),
            None,
        )
        .expect("beta search");
    assert!(beta.is_empty(), "withheld Beta must not surface: {beta:?}");

    let counts = fixture.service.counts(&alice, &acme).expect("counts");
    assert_eq!(counts.total_tasks, 2, "visible: HDB-1 and HDB-3");
    assert_eq!(counts.by_status.get("To Do"), Some(&2));
    assert_eq!(counts.by_priority.get("High"), Some(&1));
    assert_eq!(counts.withheld.tasks, 4);
    assert_eq!(counts.withheld.documents, 1);
    assert_eq!(counts.withheld.decisions, 1);
    assert!(!format!("{counts:?}").contains("Beta"));

    // Bob has source read but no task permits: zero tasks, facets unmoved.
    let (bob, bob_scope) = acme_scope(&fixture, "bob").await;
    let bob_counts = fixture
        .service
        .counts(&bob, &bob_scope)
        .expect("bob counts");
    assert_eq!(bob_counts.total_tasks, 0);
    assert_eq!(bob_counts.by_status.get("To Do"), None);
    assert_eq!(bob_counts.withheld.tasks, 6);
}

#[tokio::test]
async fn ac5_hidden_dependency_never_resolved_nor_leaked() {
    let fixture = fixture().await;
    let (alice, acme_scope) = acme_scope(&fixture, "alice").await;
    let visible = fixture
        .service
        .list_tasks(&alice, &acme_scope)
        .expect("visible tasks");
    let (hdb1, readiness) = visible
        .iter()
        .find(|(task, _)| task.id == "HDB-1")
        .expect("HDB-1 visible");
    assert!(
        !readiness.is_ready,
        "hidden dep must not resolve: {readiness:?}"
    );
    assert!(readiness.is_blocked);
    assert_eq!(readiness.hidden_or_missing_count, 1);
    assert!(readiness.visible_blocking.is_empty());
    assert!(
        !readiness.explanation.contains("HDB-9"),
        "{}",
        readiness.explanation
    );
    assert!(
        !readiness.explanation.contains("Hidden dependency"),
        "{}",
        readiness.explanation
    );

    // Control: with HDB-9 visible and Done, the same task is ready.
    let mut widened: Vec<Task> = visible.iter().map(|(task, _)| task.clone()).collect();
    widened.push(task("HDB-9", "Hidden dependency title", "Done", "dep body"));
    let control = hosted_readiness(hdb1, &widened, &config());
    assert!(control.is_ready, "{control:?}");
}

#[tokio::test]
async fn ac6_schema_trusted_attributes_and_negative_grants() {
    assert!(BOARDS_SCHEMA.entity_types.contains(&"Boards::Project"));
    assert!(BOARDS_SCHEMA
        .entity_types
        .contains(&"Boards::BacklogSource"));
    assert!(BOARDS_SCHEMA.entity_types.contains(&"Boards::WorkItem"));
    assert!(BOARDS_SCHEMA.actions.contains(&"ReadWorkItem"));
    assert!(BOARDS_SCHEMA.actions.contains(&"ReadSource"));
    assert!(BOARDS_SCHEMA.actions.contains(&"ReadProject"));
    assert_eq!(
        BOARDS_SCHEMA.principal_types,
        &["Iam::User", "Iam::ServiceAccount"]
    );

    let fixture = fixture().await;
    let (alice, acme) = acme_scope(&fixture, "alice").await;
    let authorizer = fixture.service.authorizer();

    // ServiceAccount principals decide like users (AC6).
    let (svc, svc_scope) = acme_scope(&fixture, "service-ingest").await;
    assert!(authorizer.can_read_task(&svc, &svc_scope, "HDB-1"));

    // Trusted project wins over task text: in src-spoof the trusted
    // project is proj-other, so the proj-main policy condition fails
    // even though the task text claims proj-main.
    let spoof_scope = fixture
        .service
        .scope_for_source(&alice, &source_hrn("acme", "src-spoof"))
        .expect("spoof scope");
    assert!(!authorizer.can_read_task(&alice, &spoof_scope, "HDB-3"));
    assert!(authorizer.can_read_task(&alice, &acme, "HDB-3"));

    // Assignee, parent and dependency relations grant nothing.
    assert!(!authorizer.can_read_task(&alice, &acme, "HDB-4"));
    assert!(!authorizer.can_read_task(&alice, &acme, "HDB-5"));

    // Cross-account scope use is denied before evaluation.
    let carol = context_for("carol").await;
    assert!(!authorizer.can_read_task(&carol, &acme, "HDB-1"));
}

#[tokio::test]
async fn ac7_bundle_diagnostic_no_policy_content_and_action_conversion() {
    let draft = PolicyBundleDraft::new("rev-marker", Some("acme".to_string()), POLICY_REV1);
    let draft_diag = draft.diagnostic();
    assert_eq!(draft_diag.state, BundleState::Draft);
    assert_eq!(draft_diag.revision, "rev-marker");

    let bundle = draft.publish().expect("publish");
    let diag = bundle.diagnostic();
    assert_eq!(diag.state, BundleState::Effective);
    assert_eq!(diag.policy_count, 13);
    let rendered = diag.to_json().to_string();
    assert!(rendered.contains("rev-marker"));
    assert!(rendered.contains("boards-authz-1"));
    assert!(!rendered.contains("SECRET-MARKER"), "{rendered}");
    assert!(!rendered.contains("permit("), "{rendered}");

    let bad =
        PolicyBundleDraft::with_schema_version("rev-x", "nope-1", None, POLICY_REV1).publish();
    assert_eq!(bad.err(), Some(HostedError::InvalidBundle));
    let empty_rev = PolicyBundleDraft::new("  ", None, POLICY_REV1).publish();
    assert_eq!(empty_rev.err(), Some(HostedError::InvalidBundle));

    let hrn_action = HrnActionId::new("boards", "ReadWorkItem").expect("hrn action");
    let authz_action = hrn_action_to_authz(&hrn_action).expect("conversion");
    assert_eq!(
        authz_action.to_cedar_uid(),
        "Boards::Action::\"ReadWorkItem\""
    );
    let back = authz_action_to_hrn(&authz_action).expect("roundtrip");
    assert_eq!(back.service(), "boards");
    assert_eq!(back.name(), "ReadWorkItem");
    assert_eq!(
        boards_action("ReadSource")
            .expect("boards action")
            .service(),
        "boards"
    );
    assert_eq!(
        boards_action("NoSuchActionAnywhere"),
        Err(HostedError::InvalidAction)
    );
}

#[tokio::test]
async fn ac3_revocation_cuts_subscription_cursor_and_cache() {
    let fixture = fixture().await;
    let (alice, acme) = acme_scope(&fixture, "alice").await;
    let log = fixture.service.events();
    log.append("task-updated", Some("HDB-1".to_string()));
    log.append("task-updated", Some("HDB-2".to_string()));
    log.append("source-changed", None);

    let (replayed, cursor) = fixture
        .service
        .replay(&alice, &acme, None)
        .expect("replay rev1");
    let kinds: Vec<String> = replayed.iter().map(|e| e.kind.clone()).collect();
    assert_eq!(kinds, vec!["task-updated", "source-changed"]);
    assert!(replayed
        .iter()
        .all(|e| e.task_id.as_deref() != Some("HDB-2")));

    let subscription = fixture.service.subscribe(&alice, &acme);
    assert!(subscription.allows(fixture.service.authorizer().as_ref(), &alice, &acme));

    let subject = "hrn:hodei:iam:global:acme:User/alice";
    let cache = fixture.service.cache();
    let key = HostedQueryCache::key(
        "acme",
        subject,
        "rev1",
        acme.source_hrn(),
        &query_fingerprint(&["Alpha"]),
    );
    let other_key = HostedQueryCache::key(
        "other",
        "hrn:hodei:iam:global:other:User/carol",
        "rev1",
        acme.source_hrn(),
        &query_fingerprint(&["Alpha"]),
    );
    assert_ne!(key, other_key, "cache keys must differ per principal");
    cache.put(&key, subject, "rev1", "cached-alpha".to_string());
    assert_eq!(
        cache.get(&key, subject, "rev1").as_deref(),
        Some("cached-alpha")
    );
    assert_eq!(cache.get(&key, subject, "rev2"), None);

    // Draft edit alone changes nothing (AC3): rev3 still draft.
    let draft = PolicyBundleDraft::new("rev3", None, POLICY_REV1);
    assert_eq!(draft.diagnostic().state, BundleState::Draft);
    assert_eq!(fixture.service.diagnostic().revision, "rev1");
    assert!(fixture
        .service
        .authorizer()
        .can_read_task(&alice, &acme, "HDB-1"));

    // Publishing rev2 (revocation) cuts subscription, cursor and cache.
    let diag = fixture.service.publish(effective("rev2", POLICY_REV2));
    assert_eq!(diag.revision, "rev2");
    assert!(!subscription.allows(fixture.service.authorizer().as_ref(), &alice, &acme));
    assert_eq!(
        fixture.service.replay(&alice, &acme, Some(&cursor)).err(),
        Some(HostedError::StaleRevision)
    );
    assert!(cache.is_empty(), "revision purge must drop rev1 entries");
    assert_eq!(cache.get(&key, subject, "rev1"), None);
    assert!(!fixture
        .service
        .authorizer()
        .can_read_task(&alice, &acme, "HDB-1"));

    // Publishing rev3 restores access under the new revision only.
    fixture.service.publish(effective("rev3", POLICY_REV1));
    assert!(fixture
        .service
        .authorizer()
        .can_read_task(&alice, &acme, "HDB-1"));
    assert_eq!(
        fixture.service.replay(&alice, &acme, Some(&cursor)).err(),
        Some(HostedError::StaleRevision),
        "old-revision cursor must never replay after later publications"
    );
}

#[tokio::test]
async fn ac3_cursor_tamper_and_principal_binding() {
    let fixture = fixture().await;
    let (alice, _) = acme_scope(&fixture, "alice").await;
    let bob = context_for("bob").await;
    let secret = "test-secret-not-for-production";
    let cursor = hodei_boards::hosted::issue_cursor(secret, &alice, "rev1", 7);
    assert_eq!(validate_cursor(secret, &alice, "rev1", &cursor), Ok(7));
    assert_eq!(
        validate_cursor(secret, &bob, "rev1", &cursor),
        Err(HostedError::InvalidCursor)
    );
    assert_eq!(
        validate_cursor(secret, &alice, "rev2", &cursor),
        Err(HostedError::StaleRevision)
    );
    let forged = format!("{}x", &cursor[..cursor.len() - 1]);
    assert_eq!(
        validate_cursor(secret, &alice, "rev1", &forged),
        Err(HostedError::InvalidCursor)
    );
    assert_eq!(
        validate_cursor(secret, &alice, "rev1", "garbage"),
        Err(HostedError::InvalidCursor)
    );
}

fn fixture_project() -> ProjectContext {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb16-populated");
    ProjectContext::open(&root).expect("fixture project")
}

#[tokio::test]
async fn ac4_export_only_authorized_with_anonymous_coverage() {
    let fixture = fixture().await;
    let (alice, acme) = acme_scope(&fixture, "alice").await;
    let corpus = acme_corpus();
    let export = hosted_export(
        fixture.service.authorizer().as_ref(),
        &alice,
        &acme,
        &fixture_project(),
        &corpus,
    );
    let rendered = export.snapshot.to_string();
    assert!(rendered.contains("HDB-1"), "{rendered}");
    assert!(rendered.contains("Alpha document"), "{rendered}");
    assert!(!rendered.contains("Beta hidden"), "{rendered}");
    assert!(!rendered.contains("HDB-2"), "{rendered}");
    assert!(!rendered.contains("HDB-9"), "{rendered}");
    assert!(!rendered.contains("Hidden dependency"), "{rendered}");
    assert!(!rendered.contains("Hidden document"), "{rendered}");
    assert!(!rendered.contains("Hidden decision"), "{rendered}");
    assert!(export.coverage.partial);
    assert_eq!(export.coverage.bundle_revision, "rev1");
    assert_eq!(export.coverage.withheld.tasks, 4);
    assert_eq!(export.coverage.withheld.documents, 1);
    assert_eq!(export.coverage.withheld.decisions, 1);
    assert_eq!(export.coverage.included.get("tasks"), Some(&2));

    // Bob reads the source but no record: empty sections, still partial.
    let (bob, bob_scope) = acme_scope(&fixture, "bob").await;
    let bob_export = hosted_export(
        fixture.service.authorizer().as_ref(),
        &bob,
        &bob_scope,
        &fixture_project(),
        &corpus,
    );
    let bob_rendered = bob_export.snapshot.to_string();
    assert!(!bob_rendered.contains("Alpha shared"), "{bob_rendered}");
    assert!(bob_export.coverage.partial);
    assert_eq!(bob_export.coverage.withheld.tasks, 6);
}

#[tokio::test]
async fn ac2_mcp_hosted_entry_shares_filter() {
    let fixture = fixture().await;
    let auth = TestAuthenticator;
    let call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "task_search".to_string(),
        arguments: serde_json::json!({"query": "Alpha"}),
    };
    let result = call_hosted_tool(&auth, &Credentials::bearer("alice"), &fixture.service, call)
        .await
        .expect("alice mcp search");
    let rendered = result.to_string();
    assert!(rendered.contains("HDB-1"), "{rendered}");
    assert!(!rendered.contains("HDB-2"), "{rendered}");

    // Cross-tenant source reference resolves to uniform NotFound.
    let carol_call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "task_search".to_string(),
        arguments: serde_json::json!({"query": "Alpha"}),
    };
    let denied = call_hosted_tool(
        &auth,
        &Credentials::bearer("carol"),
        &fixture.service,
        carol_call,
    )
    .await;
    assert_eq!(
        denied.err(),
        Some(HostedToolError::Hosted(HostedError::NotFound))
    );

    // Bob may not read the task through MCP either.
    let bob_call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "get_task".to_string(),
        arguments: serde_json::json!({"taskId": "HDB-1"}),
    };
    let bob_denied = call_hosted_tool(
        &auth,
        &Credentials::bearer("bob"),
        &fixture.service,
        bob_call,
    )
    .await;
    assert_eq!(
        bob_denied.err(),
        Some(HostedToolError::Hosted(HostedError::NotFound))
    );
}

fn http_app(fixture: &Fixture) -> axum::Router {
    let dummy =
        CedarAuthorizer::from_policies_unchecked("", Entities::empty(), Arc::new(HrnCedarMapper))
            .expect("dummy authorizer");
    let state = HttpState::new(
        Arc::new(TestAuthenticator),
        Arc::new(dummy),
        fixture.registry.clone(),
    )
    .with_hosted_service(fixture.service.clone())
    .with_hosted_project(fixture_project());
    http_router(state)
}

async fn http_call(app: axum::Router, token: Option<&str>, uri: &str) -> (StatusCode, String) {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn ac1_http_hosted_surfaces_never_cross_tenants() {
    let fixture = fixture().await;
    let app = http_app(&fixture);

    let (status, body) =
        http_call(app.clone(), Some("alice"), "/sources/acme/src-main/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("HDB-1"), "{body}");
    assert!(!body.contains("Beta hidden"), "{body}");
    assert!(!body.contains("other alpha"), "{body}");
    assert!(!body.contains("HDB-9"), "{body}");

    let (status, body) =
        http_call(app.clone(), Some("carol"), "/sources/other/src-main/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("other alpha"), "{body}");
    assert!(!body.contains("acme alpha"), "{body}");
    assert!(!body.contains("Gamma"), "{body}");

    // Cross-account collection access never reaches the handler.
    let (status, body) =
        http_call(app.clone(), Some("carol"), "/sources/acme/src-main/tasks").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!body.contains("Alpha"), "{body}");

    let (status, body) = http_call(
        app.clone(),
        Some("alice"),
        "/sources/acme/src-main/search?q=Alpha",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("acme alpha"), "{body}");
    assert!(!body.contains("other alpha"), "{body}");

    let (status, body) = http_call(
        app.clone(),
        Some("alice"),
        "/sources/acme/src-main/search?q=Beta",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    let (status, body) = http_call(app.clone(), Some("alice"), "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("acme alpha"), "{body}");

    let (status, _) = http_call(app.clone(), Some("bob"), "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) =
        http_call(app.clone(), Some("alice"), "/sources/acme/src-main/export").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("\"coverage\""), "{body}");
    assert!(!body.contains("Beta hidden"), "{body}");
    assert!(!body.contains("HDB-2"), "{body}");

    let (status, body) = http_call(
        app.clone(),
        Some("alice"),
        "/sources/acme/src-main/diagnostics",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("rev1"), "{body}");
    assert!(!body.contains("SECRET-MARKER"), "{body}");
    assert!(!body.contains("permit("), "{body}");

    let (status, body) =
        http_call(app.clone(), Some("alice"), "/sources/acme/src-main/events").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("nextCursor"), "{body}");

    let (status, _) = http_call(app, None, "/sources/acme/src-main/tasks").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

const LOCAL_GATE_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/doc-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDecision", resource == Boards::Decision::"hrn:hodei:boards:global:acme:Decision/decision-1");
"#;

fn copy_fixture(label: &str) -> PathBuf {
    let source =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb16-populated");
    let unique = format!(
        "hdb27-localapi-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let dest = std::env::temp_dir().join(unique);
    fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).expect("mkdir");
        for entry in std::fs::read_dir(from).expect("read_dir") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).expect("copy file");
            }
        }
    }
    copy_dir(&source, &dest);
    dest
}

async fn local_call(
    app: axum::Router,
    method: &str,
    token: Option<&str>,
    uri: &str,
) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn ac1_ac2_local_api_hosted_gate_filters_compat_routes() {
    use hodei_boards::hosted::{HostedGate, TrustedScope};
    use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
    use std::net::IpAddr;

    let root = copy_fixture("gate");
    let project = ProjectContext::open(&root).expect("fixture project copy");
    let scope =
        TrustedScope::new("acme", None, source_hrn("acme", "src-main")).expect("trusted scope");
    let authorizer = Arc::new(HostedAuthorizer::new(effective(
        "local-rev1",
        LOCAL_GATE_POLICY,
    )));
    let gate = Arc::new(HostedGate::new(
        Arc::new(TestAuthenticator),
        authorizer,
        scope,
    ));
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    let app = local_router(state);

    // No credentials: fail-closed before any handler.
    let (status, _) = local_call(app.clone(), "GET", None, "/api/tasks").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Alice sees only TASK-1; Beta and everything else stay hidden.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("TASK-1"), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // The route target denies every non-permitted id uniformly
    // (403), including absent ones, so existence is not revealed.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks/TASK-2").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // Middleware denies bob at the collection level only for write;
    // read of a specific withheld task is denied per-record (403 from
    // the route target) and never returns its content.
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/api/tasks/TASK-1").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.contains("Alpha"), "{body}");

    // Cross-account principal: uniform 404, no existence hint.
    let (status, body) = local_call(app.clone(), "GET", Some("carol"), "/api/tasks").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // Search runs over the filtered corpus: snippets only from visible.
    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/search?query=Beta").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/search?query=Alpha").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Alpha"), "{body}");

    // Statistics count only the visible subset.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/statistics").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stats: serde_json::Value = serde_json::from_str(&body).expect("stats json");
    assert_eq!(stats["totalTasks"], serde_json::json!(1), "{body}");

    // Documents and decisions filter per record as well.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/docs").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Architecture"), "{body}");
    assert!(!body.contains("Plain Note"), "{body}");

    let (status, _) = local_call(app.clone(), "GET", Some("alice"), "/api/docs/doc-5").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let _ = std::fs::remove_dir_all(&root);
}
