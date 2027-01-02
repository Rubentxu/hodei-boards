//! Two-account authorization isolation matrix.
//!
//! Two accounts (`acme` and `other`) register the same source
//! alias (`src-main`) and project alias (`proj-main`) and carry
//! tasks with the same ids and titles but different sentinel
//! bodies. The matrix proves, per surface, that results,
//! counters and notifications never cross accounts, that a
//! foreign or tampered cursor fails closed, that revoking one
//! account's access cuts its future reads without touching the
//! other account, and that writes land only in the writer's own
//! scope:
//!
//! - hosted HTTP (`interfaces::http`): listing, search, counts,
//!   export, events and cursors.
//! - hosted service events: notifications are scoped to the
//!   producing source, so the same task id in two accounts does
//!   not deliver the other account's event.
//! - gated local API: document writes in two account scopes over
//!   copies of the same fixture.
//! - hosted MCP entry (`call_hosted_tool`): cross-account source
//!   references resolve to the uniform `NotFound`.
//! - team transport: the remote CLI client and the remote MCP
//!   endpoint over the composed team server. The digest
//!   identities carry no expiry field, so an expired credential
//!   is exercised as a hot-revoked digest (and, at the hosted
//!   layer, as a policy revision that withdraws the grant).
//!
//! Limits that no test here can remove: revocation cuts future
//! reads only. Data a client already downloaded stays with that
//! client; the server purges its own caches and cursors on the
//! new revision but cannot retract copies already handed out.
//! All tokens and sentinels are synthetic.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hodei_boards::interfaces::remote_cli::{
    load_profiles, login, resolve_client, CredentialRef, LoginRequest,
};
use hodei_boards::team_server::{compose, TeamComposition, TeamConfig};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::{CredentialError, CredentialStore, CREDENTIAL_SERVICE};
use serde_json::{json, Value};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use cedar_policy::Entities;
use hodei_authz::cedar::CedarAuthorizer;
use hodei_authz::hrn_mapper::HrnCedarMapper;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::hosted::{
    query_fingerprint, HostedAuthorizer, HostedCorpus, HostedError, HostedQueryCache,
    HostedQueryService, InMemoryCorpusLoader, PolicyBundleDraft, TrustedScope,
};
use hodei_boards::interfaces::http::{router as http_router, HttpState};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall, HostedToolError};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_hrn::Hrn;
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

const POLICY_REV1: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:other:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:other:WorkItem/HDB-1");
"#;

/// Rev2 withdraws alice's work-item reads only; carol unchanged.
const POLICY_REV2: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:other:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:other:WorkItem/HDB-1");
"#;

fn effective(revision: &str, policies: &str) -> hodei_boards::hosted::EffectiveBundle {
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

fn acme_corpus() -> HostedCorpus {
    HostedCorpus {
        config: config(),
        tasks: vec![
            task(
                "HDB-1",
                "Alpha shared title",
                "To Do",
                "ACME-ALPHA-SENTINEL-418",
            ),
            task(
                "HDB-2",
                "Beta hidden title",
                "To Do",
                "ACME-BETA-HIDDEN-418",
            ),
            task(
                "HDB-3",
                "Gamma visible title",
                "To Do",
                "ACME-GAMMA-SENTINEL-418",
            ),
            task(
                "HDB-9",
                "Hidden dependency title",
                "Done",
                "ACME-HIDDEN-DEP-418",
            ),
        ],
        documents: vec![],
        decisions: vec![],
    }
}

fn other_corpus() -> HostedCorpus {
    HostedCorpus {
        config: config(),
        tasks: vec![
            task(
                "HDB-1",
                "Alpha shared title",
                "To Do",
                "OTHER-ALPHA-SENTINEL-418",
            ),
            task(
                "HDB-9",
                "Hidden dependency title",
                "Done",
                "OTHER-HIDDEN-DEP-418",
            ),
        ],
        documents: vec![],
        decisions: vec![],
    }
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
    register(&registry, &carol, "src-main", "proj-main").await;

    let loader = Arc::new(InMemoryCorpusLoader::new());
    loader.insert(&source_hrn("acme", "src-main"), acme_corpus());
    loader.insert(&source_hrn("other", "src-main"), other_corpus());

    let authorizer = Arc::new(HostedAuthorizer::new(effective("rev1", POLICY_REV1)));
    let service = Arc::new(HostedQueryService::new(
        authorizer,
        registry.clone(),
        loader,
    ));
    Fixture { registry, service }
}

async fn scope_for(
    fixture: &Fixture,
    token: &str,
    account: &str,
) -> (VerifiedContext, TrustedScope) {
    let context = context_for(token).await;
    let scope = fixture
        .service
        .scope_for_source(&context, &source_hrn(account, "src-main"))
        .expect("scope");
    (context, scope)
}

fn fixture_project() -> ProjectContext {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb16-populated");
    ProjectContext::open(&root).expect("fixture project")
}

fn http_app(fixture: &Fixture) -> Router {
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

async fn http_call(app: Router, token: Option<&str>, uri: &str) -> (StatusCode, String) {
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

/// AC1 over HTTP: same alias and task ids in two accounts never
/// cross results, counters or exports.
#[tokio::test]
async fn http_two_accounts_same_alias_results_counts_export_isolated() {
    let fixture = fixture().await;
    let app = http_app(&fixture);

    let (status, body) =
        http_call(app.clone(), Some("alice"), "/sources/acme/src-main/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("ACME-ALPHA-SENTINEL-418"), "{body}");
    assert!(body.contains("ACME-GAMMA-SENTINEL-418"), "{body}");
    assert!(!body.contains("OTHER-ALPHA-SENTINEL-418"), "{body}");
    assert!(!body.contains("ACME-BETA-HIDDEN-418"), "{body}");
    assert!(!body.contains("Beta hidden"), "{body}");

    let (status, body) =
        http_call(app.clone(), Some("carol"), "/sources/other/src-main/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("OTHER-ALPHA-SENTINEL-418"), "{body}");
    assert!(!body.contains("ACME-ALPHA-SENTINEL-418"), "{body}");
    assert!(!body.contains("ACME-GAMMA-SENTINEL-418"), "{body}");

    // Cross-account collection access is denied both ways.
    for (token, uri) in [
        ("carol", "/sources/acme/src-main/tasks"),
        ("alice", "/sources/other/src-main/tasks"),
    ] {
        let (status, body) = http_call(app.clone(), Some(token), uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token} {uri}: {body}");
        assert!(!body.contains("SENTINEL-418"), "{token} {uri}: {body}");
    }

    // Search with the same query returns each account its sentinel.
    let (status, body) = http_call(
        app.clone(),
        Some("alice"),
        "/sources/acme/src-main/search?q=Alpha",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("ACME-ALPHA-SENTINEL-418"), "{body}");
    assert!(!body.contains("OTHER-ALPHA-SENTINEL-418"), "{body}");

    let (status, body) = http_call(
        app.clone(),
        Some("carol"),
        "/sources/other/src-main/search?q=Alpha",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("OTHER-ALPHA-SENTINEL-418"), "{body}");
    assert!(!body.contains("ACME-ALPHA-SENTINEL-418"), "{body}");

    // Counters: each account counts only its own corpus.
    let (alice, acme_scope) = scope_for(&fixture, "alice", "acme").await;
    let alice_counts = fixture
        .service
        .counts(&alice, &acme_scope)
        .expect("alice counts");
    assert_eq!(alice_counts.total_tasks, 2, "visible HDB-1 and HDB-3");
    assert_eq!(alice_counts.by_status.get("To Do"), Some(&2));
    assert_eq!(alice_counts.withheld.tasks, 2, "HDB-2 and HDB-9 withheld");

    let (carol, other_scope) = scope_for(&fixture, "carol", "other").await;
    let carol_counts = fixture
        .service
        .counts(&carol, &other_scope)
        .expect("carol counts");
    assert_eq!(carol_counts.total_tasks, 1, "only her own HDB-1");
    assert_eq!(carol_counts.by_status.get("To Do"), Some(&1));
    assert_eq!(carol_counts.withheld.tasks, 1, "her HDB-9 withheld");

    let (bob, bob_scope) = scope_for(&fixture, "bob", "acme").await;
    let bob_counts = fixture
        .service
        .counts(&bob, &bob_scope)
        .expect("bob counts");
    assert_eq!(bob_counts.total_tasks, 0);
    assert_eq!(bob_counts.withheld.tasks, 4);

    // Export carries only the caller's authorized records.
    let (status, body) =
        http_call(app.clone(), Some("alice"), "/sources/acme/src-main/export").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("ACME-ALPHA-SENTINEL-418"), "{body}");
    assert!(!body.contains("OTHER-ALPHA-SENTINEL-418"), "{body}");
    assert!(!body.contains("ACME-BETA-HIDDEN-418"), "{body}");
    assert!(!body.contains("Beta hidden"), "{body}");

    let (status, body) = http_call(app, Some("carol"), "/sources/other/src-main/export").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("OTHER-ALPHA-SENTINEL-418"), "{body}");
    assert!(!body.contains("ACME-ALPHA-SENTINEL-418"), "{body}");
}

/// AC2 over HTTP: a cursor minted for one account is foreign in
/// the other account, and a tampered cursor fails closed; the
/// owner's own cursor keeps working.
#[tokio::test]
async fn http_foreign_and_tampered_cursors_fail_closed() {
    let fixture = fixture().await;
    let app = http_app(&fixture);
    let log = fixture.service.events();
    log.append(
        source_hrn("acme", "src-main"),
        "task-updated",
        Some("HDB-1".to_string()),
    );

    let (status, body) =
        http_call(app.clone(), Some("alice"), "/sources/acme/src-main/events").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("\"taskId\":\"HDB-1\""), "{body}");
    let issued: serde_json::Value = serde_json::from_str(&body).expect("events json");
    let alice_cursor = issued["nextCursor"]
        .as_str()
        .expect("nextCursor present")
        .to_string();

    // Foreign cursor: carol presenting alice's cursor on her own
    // source gets the uniform bad-request answer, no events.
    let (status, body) = http_call(
        app.clone(),
        Some("carol"),
        &format!("/sources/other/src-main/events?cursor={alice_cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "foreign cursor: {body}");
    assert!(
        !body.contains("task-updated"),
        "foreign cursor leaked: {body}"
    );

    // Tampered cursor for the owner herself also fails closed.
    let mut tampered = alice_cursor.clone();
    let last = tampered.pop().expect("cursor tail");
    tampered.push(if last == 'a' { 'b' } else { 'a' });
    let (status, body) = http_call(
        app.clone(),
        Some("alice"),
        &format!("/sources/acme/src-main/events?cursor={tampered}"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "tampered cursor: {body}");
    assert!(
        !body.contains("task-updated"),
        "tampered cursor leaked: {body}"
    );

    // The owner's untampered cursor still replays what came after.
    log.append(
        source_hrn("acme", "src-main"),
        "task-updated",
        Some("HDB-3".to_string()),
    );
    let (status, body) = http_call(
        app,
        Some("alice"),
        &format!("/sources/acme/src-main/events?cursor={alice_cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("\"taskId\":\"HDB-3\""), "{body}");
    assert!(
        !body.contains("\"taskId\":\"HDB-1\""),
        "replay past head: {body}"
    );
}

/// AC1 notifications: events are scoped to their producing
/// source. The same task id exists in both accounts, so a
/// kind-sentinel per account proves which events each replay
/// received; a withheld task's event never surfaces either.
#[tokio::test]
async fn scoped_notifications_never_cross_accounts() {
    let fixture = fixture().await;
    let log = fixture.service.events();
    log.append(
        source_hrn("acme", "src-main"),
        "acme-only-kind-418",
        Some("HDB-1".to_string()),
    );
    log.append(
        source_hrn("other", "src-main"),
        "other-only-kind-418",
        Some("HDB-1".to_string()),
    );
    log.append(
        source_hrn("acme", "src-main"),
        "acme-hidden-kind-418",
        Some("HDB-9".to_string()),
    );
    log.append(
        source_hrn("other", "src-main"),
        "other-source-kind-418",
        None,
    );

    let (alice, acme_scope) = scope_for(&fixture, "alice", "acme").await;
    let (replayed, _) = fixture
        .service
        .replay(&alice, &acme_scope, None)
        .expect("alice replay");
    let kinds: Vec<&str> = replayed.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["acme-only-kind-418"],
        "alice notifications: {kinds:?}"
    );

    let (carol, other_scope) = scope_for(&fixture, "carol", "other").await;
    let (replayed, _) = fixture
        .service
        .replay(&carol, &other_scope, None)
        .expect("carol replay");
    let kinds: Vec<&str> = replayed.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["other-only-kind-418", "other-source-kind-418"],
        "carol notifications: {kinds:?}"
    );
}

/// AC1 revocation: publishing rev2 withdraws alice's task reads;
/// her lists, counts, subscription, cursor and cached entries
/// are cut while carol keeps reading her own corpus untouched.
#[tokio::test]
async fn revocation_cuts_one_account_reads_cursor_and_cache_only() {
    let fixture = fixture().await;
    let (alice, acme_scope) = scope_for(&fixture, "alice", "acme").await;
    let (carol, other_scope) = scope_for(&fixture, "carol", "other").await;
    let log = fixture.service.events();
    log.append(
        source_hrn("acme", "src-main"),
        "task-updated",
        Some("HDB-1".to_string()),
    );
    let (_, alice_cursor) = fixture
        .service
        .replay(&alice, &acme_scope, None)
        .expect("alice replay rev1");
    let subscription = fixture.service.subscribe(&alice, &acme_scope);
    assert!(subscription.allows(fixture.service.authorizer().as_ref(), &alice, &acme_scope));

    let cache = fixture.service.cache();
    let subject = "hrn:hodei:iam:global:acme:User/alice";
    let key = HostedQueryCache::key(
        "acme",
        subject,
        "rev1",
        acme_scope.source_hrn(),
        &query_fingerprint(&["Alpha"]),
    );
    cache.put(&key, subject, "rev1", "cached-alpha-418".to_string());
    assert_eq!(
        cache.get(&key, subject, "rev1").as_deref(),
        Some("cached-alpha-418")
    );

    // Publishing rev2 is the revocation act.
    let diag = fixture.service.publish(effective("rev2", POLICY_REV2));
    assert_eq!(diag.revision, "rev2");

    // Alice: no task reads, zeroed counters, cut subscription,
    // stale cursor, purged cache.
    let visible = fixture
        .service
        .list_tasks(&alice, &acme_scope)
        .expect("alice list rev2");
    assert!(
        visible.is_empty(),
        "revoked alice must see no tasks: {visible:?}"
    );
    let counts = fixture
        .service
        .counts(&alice, &acme_scope)
        .expect("alice counts rev2");
    assert_eq!(counts.total_tasks, 0);
    assert_eq!(counts.withheld.tasks, 4);
    assert!(!subscription.allows(fixture.service.authorizer().as_ref(), &alice, &acme_scope));
    assert_eq!(
        fixture
            .service
            .replay(&alice, &acme_scope, Some(&alice_cursor))
            .err(),
        Some(HostedError::StaleRevision),
        "pre-revocation cursor must not replay"
    );
    assert_eq!(cache.get(&key, subject, "rev1"), None, "rev1 cache purged");

    // Carol is untouched by alice's revocation.
    let carol_visible = fixture
        .service
        .list_tasks(&carol, &other_scope)
        .expect("carol list rev2");
    assert_eq!(carol_visible.len(), 1);
    assert_eq!(carol_visible[0].0.id, "HDB-1");
    assert_eq!(carol_visible[0].0.description, "OTHER-ALPHA-SENTINEL-418");
    let carol_counts = fixture
        .service
        .counts(&carol, &other_scope)
        .expect("carol counts rev2");
    assert_eq!(carol_counts.total_tasks, 1);
    assert_eq!(carol_counts.withheld.tasks, 1);
}

/// AC2 over the MCP hosted entry: cross-account source
/// references (same alias, same task id) resolve to the uniform
/// NotFound, while each account reads its own sentinel.
#[tokio::test]
async fn mcp_hosted_entry_second_account_same_alias() {
    let fixture = fixture().await;
    let auth = TestAuthenticator;

    // Carol reads her own HDB-1 through MCP.
    let own = call_hosted_tool(
        &auth,
        &Credentials::bearer("carol"),
        &fixture.service,
        HostedToolCall {
            source_hrn: "hrn:hodei:boards:global:other:BacklogSource/src-main".to_string(),
            name: "get_task".to_string(),
            arguments: serde_json::json!({"taskId": "HDB-1"}),
        },
    )
    .await
    .expect("carol get_task own source");
    let rendered = own.to_string();
    assert!(rendered.contains("OTHER-ALPHA-SENTINEL-418"), "{rendered}");
    assert!(!rendered.contains("ACME-ALPHA-SENTINEL-418"), "{rendered}");

    // Alice asking MCP for the other account's source (same
    // alias, same task id) gets the uniform NotFound, and so
    // does carol asking for acme's source.
    for (token, source) in [
        (
            "alice",
            "hrn:hodei:boards:global:other:BacklogSource/src-main",
        ),
        (
            "carol",
            "hrn:hodei:boards:global:acme:BacklogSource/src-main",
        ),
    ] {
        let denied = call_hosted_tool(
            &auth,
            &Credentials::bearer(token),
            &fixture.service,
            HostedToolCall {
                source_hrn: source.to_string(),
                name: "get_task".to_string(),
                arguments: serde_json::json!({"taskId": "HDB-1"}),
            },
        )
        .await;
        assert_eq!(
            denied.err(),
            Some(HostedToolError::Hosted(HostedError::NotFound)),
            "{token} on {source} must be uniform NotFound"
        );
    }
}

fn copy_fixture_418(label: &str) -> PathBuf {
    let source =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb16-populated");
    let unique = format!(
        "hdb418-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let dest = std::env::temp_dir().join(unique);
    fn copy_dir(from: &Path, to: &Path) {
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

fn gated_app_418(root: &Path, account: &str, policy: &str, revision: &str) -> Router {
    use hodei_boards::hosted::HostedGate;
    use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};

    let project = ProjectContext::open(root).expect("project copy");
    let scope =
        TrustedScope::new(account, None, source_hrn(account, "src-main")).expect("trusted scope");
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
    app: Router,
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

const GATE_POLICY_ACME: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/Notes.md");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/Notes.md");
"#;

const GATE_POLICY_OTHER: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:other:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:other:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:other:Document/Notes.md");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"WriteDocument", resource == Boards::Document::"hrn:hodei:boards:global:other:Document/Notes.md");
"#;

/// AC1 writing: two gated scopes over two copies of the same
/// fixture write the same document path with their own sentinel;
/// each write lands only in its own copy, and cross-account
/// tokens cannot write into the other account's scope at all.
#[tokio::test]
async fn gated_writes_land_only_in_their_own_account_scope() {
    let root_a = copy_fixture_418("write-acme");
    let root_b = copy_fixture_418("write-other");
    let notes_a = root_a.join("backlog/docs/Notes.md");
    let notes_b = root_b.join("backlog/docs/Notes.md");
    std::fs::write(&notes_a, "# Notes\n\nacme original 418\n").expect("notes A seed");
    std::fs::write(&notes_b, "# Notes\n\nother original 418\n").expect("notes B seed");
    let original_b = std::fs::read(&notes_b).expect("original B bytes");

    let app_a = gated_app_418(&root_a, "acme", GATE_POLICY_ACME, "gate-acme-rev1");
    let app_b = gated_app_418(&root_b, "other", GATE_POLICY_OTHER, "gate-other-rev1");

    // Cross-account writes are refused before any handler runs.
    let (status, body) = local_call_body(
        app_a.clone(),
        "PUT",
        Some("carol"),
        "/api/document-files?path=Notes.md",
        Some(r#"{"content":"CAROL-INTO-ACME-418"}"#),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::OK,
        "carol into acme scope: {status} {body}"
    );
    assert!(!body.contains("CAROL-INTO-ACME-418"), "{body}");
    let (status, body) = local_call_body(
        app_b.clone(),
        "PUT",
        Some("alice"),
        "/api/document-files?path=Notes.md",
        Some(r#"{"content":"ALICE-INTO-OTHER-418"}"#),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::OK,
        "alice into other scope: {status} {body}"
    );
    assert_eq!(
        std::fs::read(&notes_b).expect("B after cross writes"),
        original_b,
        "cross-account attempts must not touch the other copy"
    );

    // Each account writes its own sentinel into its own copy.
    let (status, body) = local_call_body(
        app_a.clone(),
        "PUT",
        Some("alice"),
        "/api/document-files?path=Notes.md",
        Some(r#"{"content":"ACME-WRITE-SENTINEL-418"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "alice write: {body}");
    let (status, body) = local_call_body(
        app_b.clone(),
        "PUT",
        Some("carol"),
        "/api/document-files?path=Notes.md",
        Some(r#"{"content":"OTHER-WRITE-SENTINEL-418"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "carol write: {body}");

    let after_a = std::fs::read_to_string(&notes_a).expect("notes A after");
    let after_b = std::fs::read_to_string(&notes_b).expect("notes B after");
    assert!(after_a.contains("ACME-WRITE-SENTINEL-418"), "{after_a}");
    assert!(!after_a.contains("OTHER-WRITE-SENTINEL-418"), "{after_a}");
    assert!(after_b.contains("OTHER-WRITE-SENTINEL-418"), "{after_b}");
    assert!(!after_b.contains("ACME-WRITE-SENTINEL-418"), "{after_b}");

    let _ = std::fs::remove_dir_all(&root_a);
    let _ = std::fs::remove_dir_all(&root_b);
}

// ---- Team transport (composed server): CLI client and MCP ----

const TEAM_ALICE_TOKEN: &str = "alice-team-418-synthetic";
const TEAM_EVE_TOKEN: &str = "eve-team-418-synthetic";
const TEAM_CAROL_TOKEN: &str = "carol-other-team-418-synthetic";
const TEAM_ADMIN_TOKEN: &str = "admin-team-418-synthetic";
const TEAM_AUDIENCE: &str = "hrn:hodei:boards:global:acme:Project/proj-main";
const TEAM_MCP_PATH: &str = "/mcp/acme/proj-main";

const TEAM_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/eve", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/eve", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/eve", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:other:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:other:WorkItem/TASK-1");
"#;

fn team_unique_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hdb418-team-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

fn write_team_identities(path: &Path) {
    let row = |subject: &str, account: &str, token: &str| {
        format!(
            "{subject}\t{account}\tuser\t{}\t{TEAM_AUDIENCE}\tproj-main\n",
            sha256_hex(token.as_bytes())
        )
    };
    let admin = format!(
        "hrn:hodei:iam:global:acme:ServiceAccount/admin\tacme\tadmin\t{}\n",
        sha256_hex(TEAM_ADMIN_TOKEN.as_bytes())
    );
    let mut text = row(
        "hrn:hodei:iam:global:acme:User/alice",
        "acme",
        TEAM_ALICE_TOKEN,
    );
    text.push_str(&row(
        "hrn:hodei:iam:global:acme:User/eve",
        "acme",
        TEAM_EVE_TOKEN,
    ));
    text.push_str(&row(
        "hrn:hodei:iam:global:other:User/carol",
        "other",
        TEAM_CAROL_TOKEN,
    ));
    text.push_str(&admin);
    std::fs::write(path, text).expect("write identities");
}

fn self_signed_pems_418(dir: &Path) -> (PathBuf, PathBuf) {
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let output = std::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-keyout",
            &key_path.to_string_lossy(),
            "-out",
            &cert_path.to_string_lossy(),
            "-days",
            "3650",
            "-nodes",
            "-subj",
            "/CN=127.0.0.1",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "keyUsage=critical,digitalSignature,keyEncipherment",
            "-addext",
            "extendedKeyUsage=serverAuth",
        ])
        .output()
        .expect("openssl available for the loopback TLS tests");
    assert!(
        output.status.success(),
        "openssl cert generation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (cert_path, key_path)
}

struct TeamSetup {
    composition: TeamComposition,
    root: PathBuf,
    cert: PathBuf,
    _project: PathBuf,
}

async fn team_setup(label: &str) -> TeamSetup {
    let root = team_unique_dir(label);
    std::fs::create_dir_all(&root).expect("root");
    let project = copy_fixture_418(&format!("{label}-project"));
    let policy_path = root.join("policy.cedar");
    std::fs::write(&policy_path, TEAM_POLICY).expect("write policy");
    let identities_path = root.join("identities.tsv");
    write_team_identities(&identities_path);
    let (cert_path, key_path) = self_signed_pems_418(&root);
    let config = TeamConfig {
        host: IpAddr::from([127, 0, 0, 1]),
        port: 6420,
        public_host: "127.0.0.1".to_string(),
        admin_host: IpAddr::from([127, 0, 0, 1]),
        admin_port: 6421,
        project: project.clone(),
        account: "acme".to_string(),
        source: "src-main".to_string(),
        project_id: "proj-main".to_string(),
        policy: policy_path,
        policy_revision: "test-rev1".to_string(),
        identities: identities_path,
        tls_cert: cert_path.clone(),
        tls_key: key_path,
        audit_file: None,
        code_mode: false,
        mcp_audience: String::new(),
        mcp_allowed_origins: Vec::new(),
        initial_identity: None,
    };
    let composition = compose(&config, Arc::new(InMemoryAuditSink::new()))
        .await
        .expect("compose");
    TeamSetup {
        composition,
        root,
        cert: cert_path,
        _project: project,
    }
}

fn free_port_418() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind probe")
        .local_addr()
        .expect("probe addr")
        .port()
}

async fn serve_tls_418(
    setup: &TeamSetup,
    router: Router,
) -> (
    String,
    axum_server::Handle,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let port = free_port_418();
    let addr = std::net::SocketAddr::new(IpAddr::from([127, 0, 0, 1]), port);
    let tls_config = axum_server::tls_rustls::RustlsConfig::from_config(
        hodei_boards::tls_config::server_config_from_pem_files(
            &setup.cert,
            &setup.root.join("key.pem"),
        )
        .expect("server TLS config"),
    );
    let handle = axum_server::Handle::new();
    let bound = axum_server::bind_rustls(addr, tls_config).handle(handle.clone());
    let task = tokio::spawn(async move { bound.serve(router.into_make_service()).await });
    // The listener binds inside the spawned task; wait (bounded,
    // loopback only) until it accepts before returning the URL.
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    (format!("https://127.0.0.1:{port}"), handle, task)
}

async fn revoke_subject_418(setup: &TeamSetup, subject: &str) -> StatusCode {
    let body = json!({"subject": subject}).to_string();
    let response = setup
        .composition
        .admin_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/revoke")
                .header("host", "127.0.0.1:6421")
                .header("authorization", format!("Bearer {TEAM_ADMIN_TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("revoke response");
    response.status()
}

#[derive(Default)]
struct MemoryStore418 {
    entries: Mutex<HashMap<(String, String), String>>,
}

impl MemoryStore418 {
    fn get_entry(&self, account: &str) -> Option<String> {
        self.entries
            .lock()
            .expect("store lock")
            .get(&(CREDENTIAL_SERVICE.to_string(), account.to_string()))
            .cloned()
    }
}

impl CredentialStore for MemoryStore418 {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, CredentialError> {
        Ok(self
            .entries
            .lock()
            .expect("store lock")
            .get(&(service.to_string(), account.to_string()))
            .cloned())
    }

    fn store(
        &self,
        service: &str,
        account: &str,
        _label: &str,
        secret: &str,
    ) -> Result<(), CredentialError> {
        self.entries.lock().expect("store lock").insert(
            (service.to_string(), account.to_string()),
            secret.to_string(),
        );
        Ok(())
    }

    fn forget(&self, service: &str, account: &str) -> Result<(), CredentialError> {
        self.entries
            .lock()
            .expect("store lock")
            .remove(&(service.to_string(), account.to_string()));
        Ok(())
    }
}

fn login_request_418(
    name: &str,
    server: String,
    cert: &Path,
    account: &str,
    token: &str,
) -> LoginRequest {
    LoginRequest {
        name: name.to_string(),
        server,
        account: account.to_string(),
        source: "src-main".to_string(),
        project_id: "proj-main".to_string(),
        ca_cert: Some(cert.to_string_lossy().into_owned()),
        credential: CredentialRef::Store,
        token: token.to_string(),
        allow_origin_change: false,
    }
}

/// AC2 from the CLI: on the composed team server (account acme),
/// alice logs in and reads TASK-1; a login asking for the other
/// account at the same server fails typed and persists nothing;
/// hot-revoking alice's token (the expired-credential case for
/// digest identities) cuts her next read redacted while eve's
/// login keeps working.
#[tokio::test]
async fn cli_other_account_login_and_revoked_token_fail_closed() {
    let setup = team_setup("cli").await;
    let (server_url, handle, task) =
        serve_tls_418(&setup, setup.composition.public_router.clone()).await;
    let store = MemoryStore418::default();
    let profiles_path = setup.root.join("remote-profiles.json");

    let profile = login(
        &store,
        &profiles_path,
        login_request_418(
            "team-a",
            server_url.clone(),
            &setup.cert,
            "acme",
            TEAM_ALICE_TOKEN,
        ),
    )
    .await
    .expect("alice login");
    assert_eq!(profile.name, "team-a");
    assert_eq!(
        store.get_entry("remote/team-a").as_deref(),
        Some(TEAM_ALICE_TOKEN)
    );
    let file = load_profiles(&profiles_path).expect("load profiles");
    assert!(!std::fs::read_to_string(&profiles_path)
        .expect("profiles text")
        .contains(TEAM_ALICE_TOKEN));
    let client = resolve_client(&store, &file, None).expect("alice client");
    let viewed = client.view_task("TASK-1").await.expect("alice view TASK-1");
    assert_eq!(viewed["id"], "TASK-1");
    assert_eq!(viewed["title"], "Alpha");

    // The other account at the same server: typed refusal, the
    // credential is never stored and no profile is persisted.
    let carol_error = login(
        &store,
        &profiles_path,
        login_request_418(
            "team-other",
            server_url.clone(),
            &setup.cert,
            "other",
            TEAM_CAROL_TOKEN,
        ),
    )
    .await
    .expect_err("carol login at acme server must fail");
    // The refusal lands at the project probe: the composed
    // server does not authorize carol's credential there.
    assert_eq!(
        carol_error.code(),
        "REMOTE_FORBIDDEN",
        "carol login error: {carol_error}"
    );
    assert!(
        carol_error.to_string().contains("forbidden"),
        "redacted probe refusal: {carol_error}"
    );
    assert!(!carol_error.to_string().contains(TEAM_CAROL_TOKEN));
    assert_eq!(store.get_entry("remote/team-other"), None);
    let profiles_text = std::fs::read_to_string(&profiles_path).expect("profiles text");
    assert!(!profiles_text.contains("team-other"), "{profiles_text}");
    assert!(!profiles_text.contains(TEAM_CAROL_TOKEN));

    // Hot revocation: alice's next read fails closed, redacted.
    let status = revoke_subject_418(&setup, "hrn:hodei:iam:global:acme:User/alice").await;
    assert_eq!(status, StatusCode::OK);
    let revoked_error = client
        .view_task("TASK-1")
        .await
        .expect_err("revoked alice read must fail");
    assert_eq!(revoked_error.code(), "REMOTE_UNAUTHENTICATED");
    assert!(!revoked_error.to_string().contains(TEAM_ALICE_TOKEN));
    assert!(!revoked_error.to_string().contains("Alpha"));

    // Eve, same account, still logs in and reads.
    let eve_profile = login(
        &store,
        &profiles_path,
        login_request_418("team-eve", server_url, &setup.cert, "acme", TEAM_EVE_TOKEN),
    )
    .await
    .expect("eve login after alice revocation");
    assert_eq!(eve_profile.name, "team-eve");
    let file = load_profiles(&profiles_path).expect("load profiles again");
    let eve_client = resolve_client(&store, &file, Some("team-eve")).expect("eve client");
    let eve_viewed = eve_client
        .view_task("TASK-1")
        .await
        .expect("eve view TASK-1");
    assert_eq!(eve_viewed["title"], "Alpha");

    handle.shutdown();
    let _ = task.await;
}

struct McpReply {
    status: StatusCode,
    session_id: Option<String>,
    body: Value,
}

async fn mcp_post(
    app: Router,
    token: Option<&str>,
    session_id: Option<&str>,
    body: Value,
) -> McpReply {
    let mut builder = Request::builder()
        .method("POST")
        .uri(TEAM_MCP_PATH)
        .header("host", "127.0.0.1:6420")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(session_id) = session_id {
        builder = builder.header("mcp-session-id", session_id);
    }
    let response = app
        .oneshot(builder.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let session_id = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body bytes");
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    McpReply {
        status,
        session_id,
        body,
    }
}

fn mcp_rpc(id: Value, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

async fn mcp_initialize(app: Router, token: &str) -> (String, Value) {
    let reply = mcp_post(
        app,
        Some(token),
        None,
        mcp_rpc(
            json!(1),
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb418-synthetic-client", "version": "0.1.0"},
            }),
        ),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "initialize failed: {}",
        reply.body
    );
    let session_id = reply.session_id.expect("Mcp-Session-Id header");
    assert!(!session_id.is_empty());
    (session_id, reply.body)
}

/// AC2 from MCP: on the composed team server, a token of the
/// second account (same aliases, other tenant) is rejected at
/// initialize (403 account mismatch, redacted; a forged token
/// answers 401), a foreign session id is rejected, and
/// hot-revoking alice's token (the expired case) cuts her
/// session while eve keeps working.
#[tokio::test]
async fn mcp_remote_other_account_foreign_session_and_revoked_token() {
    let setup = team_setup("mcp").await;
    let app = setup.composition.public_router.clone();
    let (alice_session, _) = mcp_initialize(app.clone(), TEAM_ALICE_TOKEN).await;
    let (eve_session, _) = mcp_initialize(app.clone(), TEAM_EVE_TOKEN).await;

    // Second account at this server: 401, shaped like a forged
    // token's answer and leaking neither credential.
    let carol_reply = mcp_post(
        app.clone(),
        Some(TEAM_CAROL_TOKEN),
        None,
        mcp_rpc(
            json!(1),
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb418-carol", "version": "0.1.0"},
            }),
        ),
    )
    .await;
    // A credential of the wrong account is refused with 403 and
    // an account-mismatch message: fail-closed and redacted,
    // but distinguishable from a forged token's 401. Pinning
    // that distinction here; uniformizing it belongs with the
    // remote MCP surface, not with this matrix.
    assert_eq!(
        carol_reply.status,
        StatusCode::FORBIDDEN,
        "{}",
        carol_reply.body
    );
    assert_eq!(
        carol_reply.body["error"]["message"],
        "credential account does not match the requested scope"
    );
    let forged_reply = mcp_post(
        app.clone(),
        Some("mallory-forged-418"),
        None,
        mcp_rpc(
            json!(1),
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb418-carol", "version": "0.1.0"},
            }),
        ),
    )
    .await;
    assert_eq!(forged_reply.status, StatusCode::UNAUTHORIZED);
    let rendered = carol_reply.body.to_string();
    assert!(!rendered.contains(TEAM_CAROL_TOKEN));
    assert!(!rendered.contains("TASK-1"));

    // Foreign session: eve's credential with alice's session id.
    let foreign = mcp_post(
        app.clone(),
        Some(TEAM_EVE_TOKEN),
        Some(&alice_session),
        mcp_rpc(json!(2), "tools/list", json!({})),
    )
    .await;
    assert_eq!(
        foreign.status,
        StatusCode::FORBIDDEN,
        "foreign session: {}",
        foreign.body
    );
    assert_eq!(
        foreign.body["error"]["message"],
        "session belongs to another credential"
    );

    // Alice herself works until revocation.
    let ok = mcp_post(
        app.clone(),
        Some(TEAM_ALICE_TOKEN),
        Some(&alice_session),
        mcp_rpc(json!(3), "tools/list", json!({})),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK, "alice tools/list: {}", ok.body);

    let status = revoke_subject_418(&setup, "hrn:hodei:iam:global:acme:User/alice").await;
    assert_eq!(status, StatusCode::OK);
    let after = mcp_post(
        app.clone(),
        Some(TEAM_ALICE_TOKEN),
        Some(&alice_session),
        mcp_rpc(json!(4), "tools/list", json!({})),
    )
    .await;
    assert_eq!(
        after.status,
        StatusCode::UNAUTHORIZED,
        "revoked: {}",
        after.body
    );
    assert!(!after.body.to_string().contains(TEAM_ALICE_TOKEN));

    // Eve keeps working on her own session.
    let eve_ok = mcp_post(
        app,
        Some(TEAM_EVE_TOKEN),
        Some(&eve_session),
        mcp_rpc(json!(5), "tools/list", json!({})),
    )
    .await;
    assert_eq!(
        eve_ok.status,
        StatusCode::OK,
        "eve tools/list: {}",
        eve_ok.body
    );
}
