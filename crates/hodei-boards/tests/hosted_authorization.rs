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

// ---- HDB-27 reopening criteria (independent verifier bypasses) ----

const LOCAL_GATE_POLICY_V2: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/doc-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDecision", resource == Boards::Decision::"hrn:hodei:boards:global:acme:Decision/decision-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#;

fn gated_local_app(root: &std::path::Path, policy: &str, revision: &str) -> axum::Router {
    use hodei_boards::hosted::{HostedGate, TrustedScope};
    use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
    use std::net::IpAddr;
    let project = ProjectContext::open(root).expect("project copy");
    let scope =
        TrustedScope::new("acme", None, source_hrn("acme", "src-main")).expect("trusted scope");
    let authorizer = Arc::new(HostedAuthorizer::new(effective(revision, policy)));
    let gate = Arc::new(HostedGate::new(
        Arc::new(TestAuthenticator),
        authorizer,
        scope,
    ));
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    local_router(state)
}

async fn local_call_body(
    app: axum::Router,
    method: &str,
    token: Option<&str>,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let payload = match body {
        Some(text) => {
            builder = builder.header("content-type", "application/json");
            Body::from(text.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

fn replace_in_file(path: &std::path::Path, from: &str, to: &str) {
    let text = std::fs::read_to_string(path).expect("read fixture file");
    assert!(text.contains(from), "fixture text lacks {from:?}");
    std::fs::write(path, text.replace(from, to)).expect("write fixture file");
}

#[tokio::test]
async fn local_api_cleanup_preview_filters_per_record_and_execute_is_partial() {
    let root = copy_fixture("cleanup-preview");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&beta, "status: In Progress", "status: Done");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "cleanup-v2");

    // Bob holds ReadSource only: the preview counts and shows nothing.
    let (status, body) =
        local_call(app.clone(), "GET", Some("bob"), "/api/tasks/cleanup?age=0").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let preview: serde_json::Value = serde_json::from_str(&body).expect("preview json");
    assert_eq!(preview["count"], serde_json::json!(0), "{body}");
    assert_eq!(preview["tasks"], serde_json::json!([]), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // Alice sees only her visible record: TASK-1 is not terminal in
    // this copy, so her count is also zero and TASK-2 stays hidden.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/tasks/cleanup?age=0",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    let _ = std::fs::remove_dir_all(&root);

    // Execute is partial: the authorized terminal task archives,
    // the withheld one neither moves nor appears in the response.
    let root = copy_fixture("cleanup-execute");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&alpha, "status: To Do", "status: Done");
    replace_in_file(&beta, "status: In Progress", "status: Done");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "cleanup-v2");
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/tasks/cleanup?age=0",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let preview: serde_json::Value = serde_json::from_str(&body).expect("preview json");
    assert_eq!(preview["count"], serde_json::json!(1), "{body}");
    assert_eq!(
        preview["tasks"][0]["id"],
        serde_json::json!("TASK-1"),
        "{body}"
    );

    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/cleanup/execute",
        Some(r#"{"taskIds":["TASK-1","TASK-2"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("execute json");
    assert_eq!(result["movedCount"], serde_json::json!(1), "{body}");
    assert_eq!(result["totalCount"], serde_json::json!(2), "{body}");
    assert_eq!(
        result["coverage"]["partial"],
        serde_json::json!(true),
        "{body}"
    );
    assert_eq!(
        result["coverage"]["withheld"]["tasks"],
        serde_json::json!(1),
        "{body}"
    );
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(!alpha.exists(), "authorized TASK-1 must archive");
    assert!(root
        .join("backlog/archive/tasks/task-1 - Alpha.md")
        .exists());
    assert!(beta.exists(), "withheld TASK-2 must not move");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_project_file_requires_owner_read_decision() {
    let root = copy_fixture("project-file");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "project-file-v2");

    // Visible task file: raw content served.
    let uri = "/api/project-file?path=backlog%2Ftasks%2Ftask-1%20-%20Alpha.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Handles login"), "{body}");

    // Withheld task file: uniform not-found, no content, no path echo.
    let uri = "/api/project-file?path=backlog%2Ftasks%2Ftask-2%20-%20Beta.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Beta endpoint"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(!body.contains("task-2"), "{body}");

    // Bob holds ReadSource only: even the visible file is denied.
    let uri = "/api/project-file?path=backlog%2Ftasks%2Ftask-1%20-%20Alpha.md";
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Handles login"), "{body}");

    // Visible document serves; the unpermitted plain file does not.
    let uri = "/api/project-file?path=backlog%2Fdocs%2Fdoc-1%20-%20Architecture.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("shared Fuse"), "{body}");
    let uri = "/api/project-file?path=backlog%2Fdocs%2FPlain%20Note.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Plain"), "{body}");

    // Visible decision serves.
    let uri = "/api/project-file?path=backlog%2Fdecisions%2Fdecision-1%20-%20Adopt%20Fuse.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Adopt"), "{body}");

    // Traversal and absolute escapes stay confined and uniform.
    for uri in [
        "/api/project-file?path=%2E%2E%2Foutside.txt",
        "/api/project-file?path=%2Fetc%2Fpasswd",
        "/api/project-file?path=backlog%2Ftasks%2F..%2F..%2F..%2Foutside.txt",
    ] {
        let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri} -> {body}");
        assert!(!body.contains("root:"), "{body}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_batch_move_reorder_partial_with_anonymous_coverage() {
    let root = copy_fixture("batch-move");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "batch-v2");

    // Move with only a withheld record: nothing mutates or returns.
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/move",
        Some(r#"{"taskIds":["TASK-2"],"targetStatus":"Done"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("move json");
    assert_eq!(result["success"], serde_json::json!(false), "{body}");
    assert_eq!(result["tasks"], serde_json::json!([]), "{body}");
    assert_eq!(result["failures"], serde_json::json!([]), "{body}");
    assert_eq!(
        result["coverage"]["withheld"]["tasks"],
        serde_json::json!(1),
        "{body}"
    );
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(
        std::fs::read_to_string(&beta)
            .expect("beta file")
            .contains("status: In Progress"),
        "withheld TASK-2 must not move"
    );

    // Move mixed: the authorized record moves, the withheld stays.
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/move",
        Some(r#"{"taskIds":["TASK-1","TASK-2"],"targetStatus":"Done"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("move json");
    assert_eq!(
        result["tasks"].as_array().expect("tasks").len(),
        1,
        "{body}"
    );
    assert_eq!(
        result["tasks"][0]["id"],
        serde_json::json!("TASK-1"),
        "{body}"
    );
    assert_eq!(
        result["coverage"]["partial"],
        serde_json::json!(true),
        "{body}"
    );
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(std::fs::read_to_string(&alpha)
        .expect("alpha file")
        .contains("status: Done"));
    assert!(std::fs::read_to_string(&beta)
        .expect("beta file")
        .contains("status: In Progress"));
    let _ = std::fs::remove_dir_all(&root);

    // Reorder with a withheld primary moves nothing; with a visible
    // primary and withheld neighbors only the primary is touched.
    let root = copy_fixture("batch-reorder");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    let gamma = root.join("backlog/tasks/task-10 - Gamma.md");
    let gamma_before = std::fs::read_to_string(&gamma).expect("gamma file");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "batch-v2");
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/reorder",
        Some(r#"{"taskId":"TASK-2","targetStatus":"To Do","orderedTaskIds":["TASK-2","TASK-1"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("reorder json");
    assert_eq!(result["success"], serde_json::json!(false), "{body}");
    assert_eq!(result["changedTasks"], serde_json::json!([]), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(std::fs::read_to_string(&beta)
        .expect("beta file")
        .contains("status: In Progress"));

    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/reorder",
        Some(
            r#"{"taskId":"TASK-1","targetStatus":"In Progress","orderedTaskIds":["TASK-10","TASK-1","TASK-2"]}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("reorder json");
    assert_eq!(result["task"]["id"], serde_json::json!("TASK-1"), "{body}");
    assert_eq!(
        result["coverage"]["withheld"]["tasks"],
        serde_json::json!(2),
        "{body}"
    );
    assert!(!body.contains("TASK-10"), "{body}");
    assert!(!body.contains("Gamma"), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(std::fs::read_to_string(&alpha)
        .expect("alpha file")
        .contains("status: In Progress"));
    assert_eq!(
        std::fs::read_to_string(&gamma).expect("gamma file"),
        gamma_before,
        "withheld neighbor must not be rewritten"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_duplicates_preview_and_repair_are_per_record_partial() {
    let root = copy_fixture("duplicates");
    let tasks_dir = root.join("backlog/tasks");
    let record = |id: &str, title: &str| {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\n---\n\n## Description\n\n{title} body.\n"
        )
    };
    let visible_copy = tasks_dir.join("task-01 - Alpha Copy.md");
    std::fs::write(&visible_copy, record("TASK-1", "Alpha Copy")).expect("visible copy");
    let hidden_one = tasks_dir.join("task-9 - Hidden One.md");
    let hidden_two = tasks_dir.join("task-09 - Hidden Two.md");
    std::fs::write(&hidden_one, record("TASK-9", "Hidden Secret One")).expect("hidden one");
    std::fs::write(&hidden_two, record("TASK-9", "Hidden Secret Two")).expect("hidden two");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "duplicates-v2");

    // Bob (ReadSource only) previews an empty diagnosis.
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/api/tasks/duplicates").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bob_plan: serde_json::Value = serde_json::from_str(&body).expect("bob plan");
    assert_eq!(bob_plan["groups"], serde_json::json!([]), "{body}");
    assert_eq!(bob_plan["changes"], serde_json::json!([]), "{body}");
    assert!(!body.contains("TASK-1"), "{body}");
    assert!(!body.contains("Alpha"), "{body}");

    // Alice previews only the TASK-1 group; the TASK-9 group and its
    // changes never appear.
    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/tasks/duplicates").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let plan: serde_json::Value = serde_json::from_str(&body).expect("alice plan");
    assert_eq!(
        plan["groups"].as_array().expect("groups").len(),
        1,
        "{body}"
    );
    assert_eq!(
        plan["groups"][0]["id"],
        serde_json::json!("TASK-1"),
        "{body}"
    );
    assert_eq!(
        plan["changes"].as_array().expect("changes").len(),
        1,
        "{body}"
    );
    assert!(!body.contains("TASK-9"), "{body}");
    assert!(!body.contains("Hidden Secret"), "{body}");
    let fingerprint = plan["fingerprint"]
        .as_str()
        .expect("fingerprint")
        .to_string();
    let target_path = plan["changes"][0]["targetPath"]
        .as_str()
        .expect("target path")
        .to_string();
    let source_path = plan["changes"][0]["sourcePath"]
        .as_str()
        .expect("source path")
        .to_string();

    // Repair applies only the authorized rename.
    let payload = format!(r#"{{"fingerprint":"{fingerprint}"}}"#);
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/duplicates",
        Some(&payload),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("repair json");
    assert_eq!(result["repairedFiles"], serde_json::json!(1), "{body}");
    assert_eq!(
        result["coverage"]["withheld"]["tasks"],
        serde_json::json!(1),
        "{body}"
    );
    assert!(!body.contains("TASK-9"), "{body}");
    assert!(!body.contains("Hidden Secret"), "{body}");
    let _ = &visible_copy;
    assert!(
        !root.join(&source_path).exists(),
        "authorized source must be renamed: {source_path}"
    );
    assert!(root.join(&target_path).exists(), "renamed copy must land");
    assert!(hidden_one.exists(), "withheld duplicate must stay");
    assert!(hidden_two.exists(), "withheld duplicate must stay");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_detail_list_search_overview_scrub_hidden_references_and_readiness() {
    use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
    use std::net::IpAddr;

    let root = copy_fixture("scrub-references");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&alpha, "dependencies: []", "dependencies:\n  - TASK-2");
    replace_in_file(&beta, "status: In Progress", "status: Done");
    let project = ProjectContext::open(&root).expect("project copy");
    let scope =
        hodei_boards::hosted::TrustedScope::new("acme", None, source_hrn("acme", "src-main"))
            .expect("trusted scope");
    let gate = Arc::new(hodei_boards::hosted::HostedGate::new(
        Arc::new(TestAuthenticator),
        Arc::new(HostedAuthorizer::new(effective(
            "scrub-v2",
            LOCAL_GATE_POLICY_V2,
        ))),
        scope,
    ));
    let mut state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    state.mark_workspace_project("alpha".to_string(), root.join("backlog-workspace.yml"));
    let app = local_router(state);

    // Detail: dependencies washed, readiness blocked but anonymous,
    // graph without the missing node or its edges.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks/TASK-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let detail: serde_json::Value = serde_json::from_str(&body).expect("detail json");
    assert_eq!(detail["dependencies"], serde_json::json!([]), "{body}");
    assert_eq!(
        detail["readiness"]["isBlocked"],
        serde_json::json!(true),
        "{body}"
    );
    assert_eq!(
        detail["readiness"]["isReady"],
        serde_json::json!(false),
        "{body}"
    );
    assert_eq!(
        detail["readiness"]["missingDependencies"],
        serde_json::json!([]),
        "{body}"
    );
    assert_eq!(
        detail["readiness"]["blockingDependencies"],
        serde_json::json!([]),
        "{body}"
    );
    let node_ids: Vec<&str> = detail["dependencyGraph"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .filter_map(|node| node["id"].as_str())
        .collect();
    assert!(!node_ids.contains(&"TASK-2"), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // List and search serialize the same washed dependencies.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    let list: serde_json::Value = serde_json::from_str(&body).expect("list json");
    let listed = list
        .as_array()
        .expect("list")
        .iter()
        .find(|task| task["id"] == "TASK-1")
        .expect("TASK-1 listed");
    assert_eq!(listed["dependencies"], serde_json::json!([]), "{body}");

    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/search?query=Alpha").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");

    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/statistics").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");

    // Workspace overview with records scrubs the same way.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/overview?records=true",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    let overview: serde_json::Value = serde_json::from_str(&body).expect("overview json");
    let overview_task = overview["tasks"]
        .as_array()
        .expect("overview tasks")
        .iter()
        .find(|task| task["id"] == "TASK-1")
        .expect("TASK-1 in overview");
    assert_eq!(
        overview_task["dependencies"],
        serde_json::json!([]),
        "{body}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn mcp_hosted_get_task_scrubs_hidden_dependencies() {
    let fixture = fixture().await;
    let auth = TestAuthenticator;
    let call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "get_task".to_string(),
        arguments: serde_json::json!({"taskId": "HDB-1"}),
    };
    let result = call_hosted_tool(&auth, &Credentials::bearer("alice"), &fixture.service, call)
        .await
        .expect("alice get_task");
    let rendered = result.to_string();
    assert!(rendered.contains("HDB-1"), "{rendered}");
    assert!(!rendered.contains("HDB-9"), "{rendered}");
    assert!(!rendered.contains("Hidden dependency"), "{rendered}");
    assert_eq!(result["dependencies"], serde_json::json!([]), "{rendered}");

    // task_search returns hits only, but they must stay filtered too.
    let call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "task_search".to_string(),
        arguments: serde_json::json!({"query": "Alpha"}),
    };
    let result = call_hosted_tool(&auth, &Credentials::bearer("alice"), &fixture.service, call)
        .await
        .expect("alice task_search");
    let rendered = result.to_string();
    assert!(!rendered.contains("HDB-9"), "{rendered}");
    assert!(!rendered.contains("dependencies"), "{rendered}");
}

#[tokio::test]
async fn workspace_router_gated_composition_filters_own_routes() {
    use hodei_boards::interfaces::local_api::{workspace_router, LocalApiState, WorkspaceApiState};
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::{
        ConfigLocation, ProjectContext as WorkspaceProjectContext,
    };
    use hodei_boards_backlog::workspace::WorkspaceProject;
    use std::collections::HashMap;
    use std::net::IpAddr;

    let alpha_root = copy_fixture("workspace-alpha");
    let alpha_file = alpha_root.join("backlog/tasks/task-1 - Alpha.md");
    replace_in_file(&alpha_file, "dependencies: []", "dependencies:\n  - TASK-2");

    let ws_root = copy_fixture("workspace-root");
    let records = ws_root.join("records");
    std::fs::create_dir_all(records.join("docs")).expect("records docs");
    std::fs::create_dir_all(records.join("decisions")).expect("records decisions");
    let fixture_docs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../compat/fixtures/hdb16-populated/backlog");
    for name in ["doc-1 - Architecture.md", "Plain Note.md"] {
        std::fs::copy(
            fixture_docs.join("docs").join(name),
            records.join("docs").join(name),
        )
        .expect("copy record doc");
    }
    for name in [
        "decision-1 - Adopt Fuse.md",
        "decision-2 - Pending Choice.md",
    ] {
        std::fs::copy(
            fixture_docs.join("decisions").join(name),
            records.join("decisions").join(name),
        )
        .expect("copy record decision");
    }
    let manifest = ws_root.join("backlog-workspace.yml");
    std::fs::write(&manifest, "projects:\n  alpha: {path: alpha}\n").expect("manifest");

    let scope =
        hodei_boards::hosted::TrustedScope::new("acme", None, source_hrn("acme", "src-main"))
            .expect("trusted scope");
    let gate = Arc::new(hodei_boards::hosted::HostedGate::new(
        Arc::new(TestAuthenticator),
        Arc::new(HostedAuthorizer::new(effective(
            "workspace-v2",
            LOCAL_GATE_POLICY_V2,
        ))),
        scope,
    ));
    let alpha_project = ProjectContext::open(&alpha_root).expect("alpha project");
    let mut alpha_state =
        LocalApiState::new(alpha_project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
            .with_hosted_gate(Arc::clone(&gate));
    alpha_state.mark_workspace_project("alpha".to_string(), manifest.clone());
    let records_context = WorkspaceProjectContext {
        root: ws_root.clone(),
        backlog_dir_name: "records".to_string(),
        backlog_path: records.clone(),
        config_path: manifest.clone(),
        config_source: ConfigLocation::Folder,
        config: BacklogConfig::default(),
        config_written: false,
        checkout: None,
    };
    // The records state is composed WITHOUT a gate on purpose: the
    // workspace composition must close over the alpha gate instead
    // of serving its own routes open (criterion 6).
    let records_state =
        LocalApiState::new(records_context, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let mut states: HashMap<String, LocalApiState> = HashMap::new();
    states.insert("alpha".to_string(), alpha_state);
    let ws_state = WorkspaceApiState::new(
        manifest,
        "records".to_string(),
        vec![WorkspaceProject {
            id: "alpha".to_string(),
            path: alpha_root.clone(),
            name: None,
            error: None,
        }],
        states,
        records_state,
        "127.0.0.1",
        IpAddr::from([127, 0, 0, 1]),
    );
    let app = workspace_router(ws_state);

    // Own routes refuse anonymous callers.
    let (status, body) = local_call(app.clone(), "GET", None, "/workspace/api/record-index").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(!body.contains("Architecture"), "{body}");
    let (status, _) = local_call(app.clone(), "GET", None, "/workspace/api/docs").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = local_call(app.clone(), "GET", None, "/api/workspace").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Alice sees only permitted records, raw content included.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/workspace/api/record-index",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Architecture"), "{body}");
    assert!(body.contains("shared Fuse"), "{body}");
    assert!(!body.contains("Plain Note"), "{body}");
    assert!(body.contains("Adopt Fuse"), "{body}");
    assert!(!body.contains("Pending Choice"), "{body}");

    // Bob (ReadSource only) gets an empty index.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("bob"),
        "/workspace/api/record-index",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let index: serde_json::Value = serde_json::from_str(&body).expect("index json");
    assert_eq!(index["docs"], serde_json::json!([]), "{body}");
    assert_eq!(index["decisions"], serde_json::json!([]), "{body}");

    // Records docs route filters per record as well.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/workspace/api/docs").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Architecture"), "{body}");
    assert!(!body.contains("Plain Note"), "{body}");

    // Listing requires the source decision, then names projects.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/workspace").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("alpha"), "{body}");

    // Nested project routes stay gated and scrubbed.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/alpha/api/tasks",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/alpha/api/overview?records=true",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    let _ = std::fs::remove_dir_all(&alpha_root);
    let _ = std::fs::remove_dir_all(&ws_root);
}

// ---- HDB-27 second adversarial hunt (N1-N5) ----

const LOCAL_GATE_POLICY_NOTES_WRITE: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/Notes.md");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/Notes.md");
"#;

#[tokio::test]
async fn local_api_document_files_put_and_open_require_write_decision() {
    let root = copy_fixture("docfiles-write");
    let plain = root.join("backlog/docs/Plain Note.md");
    let before = std::fs::read_to_string(&plain).expect("plain before");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "docfiles-v3");

    // WriteSource alone (alice and bob) must not overwrite an
    // ordinary document they hold no document permission for.
    for who in ["alice", "bob"] {
        let (status, body) = local_call_body(
            app.clone(),
            "PUT",
            Some(who),
            "/api/document-files?path=Plain%20Note.md",
            Some(r#"{"content":"PWNED_BY_WRITE_SOURCE"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{who}: {body}");
        assert_eq!(body, r#"{"error":"Document not found"}"#, "{who}");
        assert_eq!(
            std::fs::read_to_string(&plain).expect("plain after"),
            before,
            "{who} must not overwrite the withheld document"
        );
    }

    // Open-in-editor shares the uniform answer: withheld and
    // missing paths are indistinguishable (no existence oracle).
    let (status, withheld_body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/document-files/open-in-editor?path=Plain%20Note.md",
        None,
    )
    .await;
    let (missing_status, missing_body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/document-files/open-in-editor?path=Nope%20Missing.md",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{withheld_body}");
    assert_eq!(missing_status, StatusCode::NOT_FOUND, "{missing_body}");
    assert_eq!(
        withheld_body, missing_body,
        "open-in-editor must not be an oracle"
    );

    // Authorized control: a WriteDocument grant on the file lets
    // the same routes work, and the disk change lands.
    let notes = root.join("backlog/docs/Notes.md");
    std::fs::write(&notes, "# Notes\n\noriginal notes body\n").expect("notes fixture");
    let policy = format!("{LOCAL_GATE_POLICY_V2}{LOCAL_GATE_POLICY_NOTES_WRITE}");
    let app = gated_local_app(&root, &policy, "docfiles-notes-v3");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/document-files?path=Notes.md",
        Some(r#"{"content":"authorized notes update"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(std::fs::read_to_string(&notes)
        .expect("notes after")
        .contains("authorized notes update"));
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/document-files/open-in-editor?path=Notes.md",
        None,
    )
    .await;
    assert_ne!(status, StatusCode::NOT_FOUND, "{body}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn local_api_canonical_paths_decide_on_real_owner() {
    let root = copy_fixture("canonical-paths");
    let beta_target = "backlog/tasks/task-2 - Beta.md";
    std::os::unix::fs::symlink(beta_target, root.join("alias-beta.md")).expect("alias beta");
    std::os::unix::fs::symlink(
        "backlog/tasks/task-1 - Alpha.md",
        root.join("alias-alpha.md"),
    )
    .expect("alias alpha");
    std::os::unix::fs::symlink("tasks", root.join("backlog/linkdir")).expect("linkdir");
    std::os::unix::fs::symlink(
        "../tasks/task-2 - Beta.md",
        root.join("backlog/assets/evil.md"),
    )
    .expect("asset evil");
    std::os::unix::fs::symlink("logo.txt", root.join("backlog/assets/good.txt"))
        .expect("asset good");
    std::os::unix::fs::symlink(
        "../tasks/task-2 - Beta.md",
        root.join("backlog/docs/EvilNote.md"),
    )
    .expect("doc evil alias");
    let outside_name = format!(
        "{}-outside.txt",
        root.file_name().expect("root name").to_string_lossy()
    );
    let outside = root.parent().expect("temp parent").join(&outside_name);
    std::fs::write(&outside, "SECRET_OUTSIDE_CHECKOUT").expect("outside fixture");
    std::os::unix::fs::symlink(&outside, root.join("escape.txt")).expect("escape alias");

    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "canonical-v3");

    // Symlink alias and symlinked directory onto the withheld task:
    // canonical owner TASK-2 is not readable, so uniform 404.
    for uri in [
        "/api/project-file?path=alias-beta.md",
        "/api/project-file?path=backlog%2Flinkdir%2Ftask-2%20-%20Beta.md",
    ] {
        let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri} -> {body}");
        assert!(!body.contains("Beta endpoint"), "{uri} -> {body}");
        assert!(!body.contains("task-2"), "{uri} -> {body}");
    }

    // The same aliases onto the visible task keep working: the
    // canonical owner is readable.
    for uri in [
        "/api/project-file?path=alias-alpha.md",
        "/api/project-file?path=backlog%2Flinkdir%2Ftask-1%20-%20Alpha.md",
    ] {
        let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
        assert_eq!(status, StatusCode::OK, "{uri} -> {body}");
        assert!(body.contains("Handles login"), "{uri} -> {body}");
    }

    // A symlink escaping the checkout entirely is refused the same way.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/project-file?path=escape.txt",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("SECRET_OUTSIDE"), "{body}");

    // Open-in-editor through the alias decides on the canonical
    // owner too: bob (WriteSource only) gets the uniform 404, not
    // an editor launch on the withheld file.
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("bob"),
        "/api/project-file/open-in-editor",
        Some(r#"{"path":"alias-beta.md"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // Assets: an alias escaping the assets folder is 404 even
    // though ReadSource passes; an alias staying inside works.
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/assets/evil.md").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Beta endpoint"), "{body}");
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/assets/good.txt").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("asset-body"), "{body}");
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/assets/logo.txt").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Document-files through an alias onto a withheld task file:
    // canonical escape from the docs folder, uniform 404.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/document-files?path=EvilNote.md",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // Authorized document alias: canonical owner Notes.md carries
    // the grant, so reads through the alias work.
    let notes = root.join("backlog/docs/Notes.md");
    std::fs::write(&notes, "# Notes\n\nvisible notes body\n").expect("notes fixture");
    std::os::unix::fs::symlink("Notes.md", root.join("backlog/docs/AliasNotes.md"))
        .expect("notes alias");
    let policy = format!("{LOCAL_GATE_POLICY_V2}{LOCAL_GATE_POLICY_NOTES_WRITE}");
    let app = gated_local_app(&root, &policy, "canonical-notes-v3");
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/document-files?path=AliasNotes.md",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("visible notes body"), "{body}");

    // Alias onto a managed document: the canonical owner (doc-1)
    // carries Alice's read grant, so the read works through the
    // alias; without a write grant the PUT stays uniformly denied.
    let arch = root.join("backlog/docs/doc-1 - Architecture.md");
    let arch_before = std::fs::read_to_string(&arch).expect("arch before");
    std::os::unix::fs::symlink(
        "doc-1 - Architecture.md",
        root.join("backlog/docs/AliasArch.md"),
    )
    .expect("arch alias");
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/document-files?path=AliasArch.md",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("shared Fuse"), "{body}");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/document-files?path=AliasArch.md",
        Some(r#"{"content":"PWNED_VIA_MANAGED_ALIAS"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body, r#"{"error":"Document not found"}"#, "{body}");
    assert_eq!(
        std::fs::read_to_string(&arch).expect("arch after"),
        arch_before
    );

    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_documentation_scrubbed_in_local_mcp_and_export() {
    // Local compat API: detail, list and search all wash
    // documentation entries naming withheld documents.
    let root = copy_fixture("documentation-scrub");
    let doc2 = root.join("backlog/docs/doc-2 - SecretDoc.md");
    std::fs::write(
        &doc2,
        "---\nid: doc-2\ntitle: SecretDoc\ntype: architecture\ncreated_date: '2026-01-01'\n---\n\nSECRET_DOC2_TEXT hidden content.\n",
    )
    .expect("doc2 fixture");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    replace_in_file(
        &alpha,
        "  - docs/doc-1",
        "  - docs/doc-1\n  - docs/doc-2\n  - https://example.com/spec",
    );
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "documentation-v3");

    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks/TASK-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let detail: serde_json::Value = serde_json::from_str(&body).expect("detail json");
    assert_eq!(
        detail["documentation"],
        serde_json::json!(["docs/doc-1", "https://example.com/spec"]),
        "{body}"
    );
    assert!(!body.contains("doc-2"), "{body}");

    for uri in ["/api/tasks", "/api/search?query=Alpha"] {
        let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
        assert_eq!(status, StatusCode::OK, "{uri} -> {body}");
        assert!(!body.contains("doc-2"), "{uri} -> {body}");
        assert!(!body.contains("SECRET_DOC2"), "{uri} -> {body}");
    }

    // Mutation responses scrub the same fields (put and create).
    // Since fix3 a withheld dependency (TASK-12) is rejected as
    // missing rather than accepted and washed out (see
    // ac1_ac5_gated_reference_validation_has_no_existence_oracle),
    // so the successful-mutation scrub check uses the visible
    // TASK-10, readable under LOCAL_GATE_POLICY_V3, with its
    // back-edge to TASK-1 removed to avoid a visible-only cycle.
    replace_in_file(
        &root.join("backlog/tasks/task-10 - Gamma.md"),
        "dependencies:\n  - TASK-1",
        "dependencies: []",
    );
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V3, "documentation-v3-visible");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("TASK-10"), "{body}");
    assert!(!body.contains("TASK-12"), "{body}");
    assert!(!body.contains("doc-2"), "{body}");
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks",
        Some(r#"{"title":"Fresh Task","dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(!body.contains("TASK-12"), "{body}");
    let _ = std::fs::remove_dir_all(&root);

    // Hosted MCP and hosted export share the common scrub: the
    // same corpus task loses its withheld documentation entry on
    // both surfaces while the visible and external entries stay.
    let mut corpus = acme_corpus();
    corpus.tasks[0].documentation = vec![
        "docs/DOC-1".to_string(),
        "docs/DOC-2".to_string(),
        "https://example.com/spec".to_string(),
    ];
    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::new(InMemoryAuditSink::new()),
    ));
    let alice_ctx = context_for("alice").await;
    register(&registry, &alice_ctx, "src-main", "proj-main").await;
    let loader = Arc::new(InMemoryCorpusLoader::new());
    loader.insert(&source_hrn("acme", "src-main"), corpus.clone());
    let service = Arc::new(HostedQueryService::new(
        Arc::new(HostedAuthorizer::new(effective(
            "documentation-v3",
            POLICY_REV1,
        ))),
        registry,
        loader,
    ));
    let call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "get_task".to_string(),
        arguments: serde_json::json!({"taskId": "HDB-1"}),
    };
    let result = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call,
    )
    .await
    .expect("mcp get_task");
    assert_eq!(
        result["documentation"],
        serde_json::json!(["docs/DOC-1", "https://example.com/spec"]),
        "{result}"
    );
    assert!(!result.to_string().contains("DOC-2"), "{result}");

    let scope = service
        .scope_for_source(&alice_ctx, &source_hrn("acme", "src-main"))
        .expect("scope");
    let export = hosted_export(
        service.authorizer().as_ref(),
        &alice_ctx,
        &scope,
        &fixture_project(),
        &corpus,
    );
    let rendered = export.snapshot.to_string();
    assert!(!rendered.contains("DOC-2"), "{rendered}");
    assert!(rendered.contains("docs/DOC-1"), "{rendered}");
    assert!(rendered.contains("https://example.com/spec"), "{rendered}");
}

#[tokio::test]
async fn local_api_milestone_mutations_skip_withheld_tasks() {
    // Rename: only write-authorized tasks are touched or named.
    let root = copy_fixture("milestone-rename");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&beta, "ordinal: 2000", "ordinal: 2000\nmilestone: m-0");
    let beta_before = std::fs::read_to_string(&beta).expect("beta before");
    let delta = root.join("backlog/tasks/task-12 - Delta.md");
    let delta_before = std::fs::read_to_string(&delta).expect("delta before");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "milestone-v3");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/milestones/m-0",
        Some(r#"{"title":"Release Two","updateTasks":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("TASK-12"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(!body.contains("Delta"), "{body}");
    let renamed: serde_json::Value = serde_json::from_str(&body).expect("rename json");
    assert_eq!(
        renamed["coverage"]["partial"],
        serde_json::json!(true),
        "{body}"
    );
    assert_eq!(
        renamed["coverage"]["withheld"]["tasks"],
        serde_json::json!(2),
        "{body}"
    );
    assert_eq!(
        std::fs::read_to_string(&beta).expect("beta after"),
        beta_before,
        "withheld Beta must stay byte-identical"
    );
    assert_eq!(
        std::fs::read_to_string(&delta).expect("delta after"),
        delta_before,
        "withheld Delta must stay byte-identical"
    );
    let _ = std::fs::remove_dir_all(&root);

    // Delete with clear: same rule on a fresh copy.
    let root = copy_fixture("milestone-delete");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&beta, "ordinal: 2000", "ordinal: 2000\nmilestone: m-0");
    let beta_before = std::fs::read_to_string(&beta).expect("beta before");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "milestone-del-v3");
    let (status, body) = local_call_body(
        app.clone(),
        "DELETE",
        Some("alice"),
        "/api/milestones/m-0",
        Some(r#"{"taskHandling":"clear"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("TASK-12"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    let removed: serde_json::Value = serde_json::from_str(&body).expect("remove json");
    assert_eq!(
        removed["coverage"]["withheld"]["tasks"],
        serde_json::json!(2),
        "{body}"
    );
    assert!(
        !std::fs::read_to_string(&alpha)
            .expect("alpha after")
            .contains("milestone: m-0"),
        "authorized Alpha must be cleared"
    );
    assert_eq!(
        std::fs::read_to_string(&beta).expect("beta after"),
        beta_before,
        "withheld Beta must stay byte-identical and keep its milestone"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_demote_cleans_only_authorized_references() {
    let root = copy_fixture("demote-cleanup");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    let beta_before = std::fs::read_to_string(&beta).expect("beta before");
    assert!(
        beta_before.contains("TASK-1"),
        "fixture Beta references TASK-1"
    );
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "demote-v3");
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/TASK-1/demote",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let demoted: serde_json::Value = serde_json::from_str(&body).expect("demote json");
    assert_eq!(demoted["cleanedTaskIds"], serde_json::json!([]), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert_eq!(
        demoted["coverage"]["partial"],
        serde_json::json!(true),
        "{body}"
    );
    assert_eq!(
        std::fs::read_to_string(&beta).expect("beta after"),
        beta_before,
        "withheld dependent must stay byte-identical"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_duplicates_references_text_scrubs_withheld_ids() {
    let root = copy_fixture("duplicates-text");
    let tasks_dir = root.join("backlog/tasks");
    let alpha_src = std::fs::read_to_string(tasks_dir.join("task-1 - Alpha.md")).expect("alpha");
    let alpha_named = alpha_src.replace("dependencies: []", "dependencies:\n  - TASK-2");
    std::fs::write(tasks_dir.join("task-1 - Alpha.md"), &alpha_named).expect("alpha named");
    std::fs::copy(
        tasks_dir.join("task-1 - Alpha.md"),
        tasks_dir.join("task-1 - AlphaCopy.md"),
    )
    .expect("alpha copy");
    std::fs::copy(
        tasks_dir.join("task-2 - Beta.md"),
        tasks_dir.join("task-2 - BetaCopy.md"),
    )
    .expect("beta copy");
    let beta_before = std::fs::read_to_string(tasks_dir.join("task-2 - Beta.md")).expect("beta");
    let beta_copy_before =
        std::fs::read_to_string(tasks_dir.join("task-2 - BetaCopy.md")).expect("beta copy");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "dup-text-v3");

    // Preview: ids are filtered and the line text no longer names
    // the withheld record either.
    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/tasks/duplicates").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body.contains("TASK-2"),
        "preview leaks withheld id: {body}"
    );
    assert!(!body.contains("- TASK-2"), "preview text leaks: {body}");
    let plan: serde_json::Value = serde_json::from_str(&body).expect("plan json");
    let fingerprint = plan["fingerprint"]
        .as_str()
        .expect("fingerprint")
        .to_string();

    // Repair: same washing, withheld pair untouched on disk.
    let payload = format!(r#"{{"fingerprint":"{fingerprint}"}}"#);
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/duplicates",
        Some(&payload),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "repair leaks withheld id: {body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("repair json");
    for reference in result["references"].as_array().expect("references") {
        assert!(
            !reference["text"].as_str().expect("text").contains("TASK-2"),
            "repair reference text leaks: {reference}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(tasks_dir.join("task-2 - Beta.md")).expect("beta after"),
        beta_before
    );
    assert_eq!(
        std::fs::read_to_string(tasks_dir.join("task-2 - BetaCopy.md")).expect("beta copy after"),
        beta_copy_before
    );
    let _ = std::fs::remove_dir_all(&root);
}

// ---- HDB-27 fix3: existence/relation oracle in reference validation ----
//
// With the gate active, a reference to a withheld task must be
// indistinguishable from a reference to a missing one in create_task
// and put_task validation: same status, same generic error text
// (naming only the caller-supplied id), no cycle path through
// withheld nodes. Visible references validate exactly as before.
// Chosen form: validation runs over the caller-visible corpus only,
// so retained = nonexistent for parent/dependency/self/cycle
// checks; a cycle whose path needs withheld nodes is not detected
// (observable identical to the no-cycle case) and no withheld edge
// is ever revealed. Without a gate the local messages are intact
// (covered by the api_local suite).

const LOCAL_GATE_POLICY_V3: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-10");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/doc-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDecision", resource == Boards::Decision::"hrn:hodei:boards:global:acme:Decision/decision-1");
"#;

#[tokio::test]
async fn ac1_ac5_gated_reference_validation_has_no_existence_oracle() {
    let root = copy_fixture("oracle");
    let tasks_dir = root.join("backlog/tasks");
    let task1 = tasks_dir.join("task-1 - Alpha.md");
    let task2 = tasks_dir.join("task-2 - Beta.md");
    let task10 = tasks_dir.join("task-10 - Gamma.md");
    // Fixture graph: TASK-2 -> TASK-1 and TASK-10 -> TASK-1 on disk;
    // TASK-1 has no dependencies. Under LOCAL_GATE_POLICY_V2 alice
    // reads/writes only TASK-1, so TASK-2/TASK-12 are withheld.
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "oracle-rev1");

    // Missing dependency baseline (put_task).
    let (status, missing_body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-999"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_body}");
    assert!(
        missing_body.contains("do not exist: TASK-999"),
        "{missing_body}"
    );

    // Withheld dependency that would close a cycle: identical to
    // the missing case modulo the caller-supplied id; no edge or
    // cycle path is revealed.
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-2"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body.replace("TASK-2", "TASK-999"), missing_body, "{body}");
    assert!(!body.contains("cycle") && !body.contains("->"), "{body}");

    // Withheld dependency without any cycle: same missing shape
    // (pre-fix this returned 200 and enumerated existing ids).
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-12"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body.replace("TASK-12", "TASK-999"), missing_body, "{body}");
    assert!(!std::fs::read_to_string(&task1)
        .expect("alpha")
        .contains("- TASK-2"));

    // create_task analogues: missing, cyclic-withheld, acyclic-withheld.
    for (title, dep) in [
        ("OracleCreateMissing", "TASK-999"),
        ("OracleCreateCycle", "TASK-2"),
        ("OracleCreateHidden", "TASK-12"),
    ] {
        let payload = format!(r#"{{"title":"{title}","dependencies":["{dep}"]}}"#);
        let (status, body) = local_call_body(
            app.clone(),
            "POST",
            Some("alice"),
            "/api/tasks",
            Some(&payload),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{title}: {body}");
        assert_eq!(
            body.replace(dep, "TASK-999"),
            missing_body,
            "{title}: {body}"
        );
        assert!(!body.contains("cycle") && !body.contains("->"), "{body}");
    }

    // Parent references: missing baseline and withheld parents are
    // indistinguishable (retained parent was accepted pre-fix).
    let (status, parent_missing) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks",
        Some(r#"{"title":"ChildMissing","parentTaskId":"TASK-999"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{parent_missing}");
    assert!(
        parent_missing.contains("Parent task TASK-999 not found"),
        "{parent_missing}"
    );
    for withheld in ["TASK-2", "TASK-12"] {
        let payload = format!(r#"{{"title":"ChildWithheld","parentTaskId":"{withheld}"}}"#);
        let (status, body) = local_call_body(
            app.clone(),
            "POST",
            Some("alice"),
            "/api/tasks",
            Some(&payload),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{withheld}: {body}");
        assert_eq!(body.replace(withheld, "TASK-999"), parent_missing, "{body}");
    }

    // Non-cycle withheld dependency stays rejected after the
    // TASK-2 -> TASK-1 edge is removed from disk.
    replace_in_file(&task2, "dependencies:\n  - TASK-1", "dependencies: []");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-2"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body.replace("TASK-2", "TASK-999"), missing_body, "{body}");

    // Legitimate visible parent still creates (201).
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks",
        Some(r#"{"title":"ChildVisible","parentTaskId":"TASK-1"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Visible dependency (TASK-10 readable under V3):
    // a cycle over visible nodes only keeps the exact local path
    // message; a cycle routed through the withheld TASK-2 is
    // invisible to validation and reveals nothing.
    let app3 = gated_local_app(&root, LOCAL_GATE_POLICY_V3, "oracle-rev3");
    let (status, body) = local_call_body(
        app3.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.contains("These dependencies would create a cycle: TASK-1 -> TASK-10 -> TASK-1"),
        "{body}"
    );

    // TASK-10 -> TASK-2 (withheld) -> TASK-1: transitive hidden cycle.
    replace_in_file(
        &task10,
        "dependencies:\n  - TASK-1",
        "dependencies:\n  - TASK-2",
    );
    let (status, body) = local_call_body(
        app3.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body.contains("TASK-2") && !body.contains("cycle"),
        "{body}"
    );
    assert!(
        std::fs::read_to_string(&task1)
            .expect("alpha after visible dep")
            .contains("- TASK-10"),
        "visible dependency must persist"
    );

    // Clearing dependencies and creating with a visible dependency
    // both work exactly as before the gate existed.
    let (status, body) = local_call_body(
        app3.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = local_call_body(
        app3.clone(),
        "POST",
        Some("alice"),
        "/api/tasks",
        Some(r#"{"title":"LegitCreate","dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(body.contains("TASK-10"), "{body}");

    // Documentation audit: neither create nor put validates document
    // existence, so missing and withheld references are accepted
    // identically and scrubbed from responses; no oracle exists.
    for (title, doc) in [
        ("DocMissing", "docs/doc-999"),
        ("DocWithheld", "docs/doc-2"),
    ] {
        let payload = format!(r#"{{"title":"{title}","documentation":["{doc}"]}}"#);
        let (status, body) = local_call_body(
            app3.clone(),
            "POST",
            Some("alice"),
            "/api/tasks",
            Some(&payload),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{title}: {body}");
        assert!(
            !body.contains("doc-2") && !body.contains("doc-999"),
            "{body}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}
