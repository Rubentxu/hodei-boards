//! HDB-27 (HST-03) adverse matrix: two tenants sharing task ids,
//! titles and queries across the hosted surfaces, revocation, cursors,
//! caches, exports and hidden dependencies.
//!
//! The cases are split by responsibility under
//! `hosted_authorization/`: corpus (hosted corpus/query and
//! policy schema, plus the MCP/HTTP hosted surfaces sharing the
//! same per-identity filter), events (revocation cuts
//! subscription, cursor and cache), export (authorized-only
//! export and documentation scrubbed in local MCP and export)
//! and local_api (the gated local API: compat routes filtered
//! per identity, per-record partial mutations and reference
//! validation without an existence oracle). The shared fixtures
//! stay in this root module.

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
    PolicyBundleDraft, BOARDS_SCHEMA, EVENT_LOG_MAX_RETAINED,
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
        resolution_reason: None,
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

fn fixture_project() -> ProjectContext {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb16-populated");
    ProjectContext::open(&root).expect("fixture project")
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

const LOCAL_GATE_POLICY_V3: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-10");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/doc-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDecision", resource == Boards::Decision::"hrn:hodei:boards:global:acme:Decision/decision-1");
"#;

#[path = "hosted_authorization/corpus.rs"]
mod corpus;
#[path = "hosted_authorization/events.rs"]
mod events;
#[path = "hosted_authorization/export.rs"]
mod export;
#[path = "hosted_authorization/local_api.rs"]
mod local_api;
