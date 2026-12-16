//! Hosted-interface tests: HTTP, MCP, remote CLI and background jobs.

use std::collections::BTreeMap;
use std::sync::Arc;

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
use hodei_boards::interfaces::http::{router, HttpState};
use hodei_boards::interfaces::jobs::{run_job, BackgroundJob};
use hodei_boards::interfaces::mcp::{call_tool, ToolCall};
use hodei_boards::interfaces::remote_cli::{run, RemoteInvocation};
use hodei_boards::interfaces::{InterfaceError, ScopeRequest, ScopeResolution};
use hodei_boards::registry::{
    RegisterProject, RegisterSource, RegisterView, RegistryService, RepositoryInput, ScopeError,
};
use hodei_boards_core::{
    AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId,
};
use hodei_boards_store::registry::InMemoryRegistryStore;
use tower::ServiceExt;

const POLICY: &str = include_str!("../../../deploy/example/policy.cedar");
const DEPLOY_CONFIG: &str = include_str!("../../../deploy/example/hodei-boards.example.toml");
const CARGO_LOCK: &str = include_str!("../../../Cargo.lock");

const PROJECT_HRN: &str = "hrn:hodei:boards:global:acme:Project/HDB";
const WORK_ITEM_HRN: &str = "hrn:hodei:boards:global:acme:WorkItem/HDB-1";

struct TestAuthenticator;

fn claims(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}"))
            .expect("subject"),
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
            "forged-acme-as-other" => Ok(PrincipalClaims::new(
                PrincipalId::new("hrn:hodei:iam:global:acme:User/alice").expect("subject"),
                AccountId::new("other").expect("account"),
            )),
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

struct Fixture {
    service: Arc<RegistryService>,
}

async fn fixture() -> Fixture {
    let store = Arc::new(InMemoryRegistryStore::new());
    let audit = Arc::new(InMemoryAuditSink::new());
    let service = Arc::new(RegistryService::new(store.clone(), audit.clone()));

    let alice = context_for("alice").await;
    let source = SourceId::new("home-repo-hdb").expect("source id");
    service
        .register_source(
            &alice,
            RegisterSource {
                source_id: source.clone(),
                canonical_location: CanonicalLocation::new(
                    "git+https://github.com/Rubentxu/hodei-boards-home.git#backlog",
                )
                .expect("location"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("source");
    service
        .register_project(
            &alice,
            RegisterProject {
                project_path: "HDB".to_string(),
                name: "Hodei Boards".to_string(),
                owner_source: source.clone(),
                repositories: vec![
                    RepositoryInput {
                        repository_path: "hodei-boards".to_string(),
                        canonical_url: CanonicalLocation::new(
                            "https://github.com/Rubentxu/hodei-boards.git",
                        )
                        .expect("url"),
                    },
                    RepositoryInput {
                        repository_path: "hodei-boards-home".to_string(),
                        canonical_url: CanonicalLocation::new(
                            "https://github.com/Rubentxu/hodei-boards-home.git",
                        )
                        .expect("url"),
                    },
                ],
            },
        )
        .expect("project");
    service
        .register_view(
            &alice,
            RegisterView {
                view_path: "main-board".to_string(),
                name: "Main Board".to_string(),
                project_path: "HDB".to_string(),
                source_id: source,
            },
        )
        .expect("view");

    let carol = context_for("carol").await;
    service
        .register_source(
            &carol,
            RegisterSource {
                source_id: SourceId::new("carol-home").expect("source id"),
                canonical_location: CanonicalLocation::new(
                    "git+https://github.com/other/home.git#backlog",
                )
                .expect("location"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("carol source");

    Fixture { service }
}

fn app(fixture: &Fixture, policy: &str) -> Router {
    let authorizer = CedarAuthorizer::from_policies_unchecked(
        policy,
        Entities::empty(),
        Arc::new(HrnCedarMapper),
    )
    .expect("valid policy");
    let state = HttpState::new(
        Arc::new(TestAuthenticator),
        Arc::new(authorizer),
        fixture.service.clone(),
    );
    router(state)
}

async fn http_call(
    app: Router,
    method: &str,
    token: Option<&str>,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = app
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&body).to_string())
}

const CLIENT_HINTS: &[(&str, &str)] = &[
    ("x-tenant-id", "other"),
    ("x-account", "other"),
    ("x-assignee", "carol"),
    ("x-claim", "acme:admin"),
];

#[tokio::test]
async fn http_route_consumes_verified_context_and_ignores_tenant_headers() {
    let f = fixture().await;

    let (status, body) = http_call(
        app(&f, POLICY),
        "GET",
        Some("alice"),
        "/projects/acme/HDB",
        CLIENT_HINTS,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("project=hrn:hodei:boards:global:acme:Project/HDB"));
    assert!(body.contains("source=home-repo-hdb"));
    assert!(body.contains("repositories=2"));
    assert!(body.contains("views=1"));

    let (status, body) = http_call(
        app(&f, POLICY),
        "GET",
        Some("alice"),
        "/sources/acme/home-repo-hdb",
        CLIENT_HINTS,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("source=home-repo-hdb"));
    assert!(body.contains("authority=owner"));
    assert!(body.contains("canWrite=true"));

    let (status, body) = http_call(
        app(&f, POLICY),
        "GET",
        Some("alice"),
        "/work-items/acme/HDB-1",
        CLIENT_HINTS,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.trim(), WORK_ITEM_HRN);
}

#[tokio::test]
async fn http_rejects_missing_invalid_and_forged_credentials() {
    let f = fixture().await;
    let (status, _) = http_call(
        app(&f, POLICY),
        "GET",
        None,
        "/projects/acme/HDB",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = http_call(
        app(&f, POLICY),
        "GET",
        Some("mallory"),
        "/projects/acme/HDB",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = http_call(
        app(&f, POLICY),
        "GET",
        Some("forged-acme-as-other"),
        "/projects/acme/HDB",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn http_denies_cross_account_without_revealing_existence() {
    let f = fixture().await;
    let existing_project = http_call(
        app(&f, POLICY),
        "GET",
        Some("carol"),
        "/projects/acme/HDB",
        CLIENT_HINTS,
    )
    .await;
    let absent_project = http_call(
        app(&f, POLICY),
        "GET",
        Some("carol"),
        "/projects/acme/MISSING",
        CLIENT_HINTS,
    )
    .await;
    assert_eq!(existing_project.0, StatusCode::FORBIDDEN);
    assert_eq!(existing_project, absent_project);

    let existing_source = http_call(
        app(&f, POLICY),
        "GET",
        Some("carol"),
        "/sources/acme/home-repo-hdb",
        CLIENT_HINTS,
    )
    .await;
    let absent_source = http_call(
        app(&f, POLICY),
        "GET",
        Some("carol"),
        "/sources/acme/missing",
        CLIENT_HINTS,
    )
    .await;
    assert_eq!(existing_source.0, StatusCode::FORBIDDEN);
    assert_eq!(existing_source, absent_source);
}

#[tokio::test]
async fn http_denies_cross_account_even_when_policy_permits_it() {
    let f = fixture().await;
    let cross_account_policy = r#"
permit(
    principal == Iam::User::"hrn:hodei:iam:global:other:User/carol",
    action == Boards::Action::"ReadProject",
    resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/HDB"
);
"#;
    let (status, body) = http_call(
        app(&f, cross_account_policy),
        "GET",
        Some("carol"),
        "/projects/acme/HDB",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, "forbidden");
}

fn select_source(source_id: &str) -> ScopeRequest {
    ScopeRequest::SelectSource {
        source_id: source_id.to_string(),
    }
}

fn select_project(project_hrn: &str) -> ScopeRequest {
    ScopeRequest::SelectProject {
        project_hrn: project_hrn.to_string(),
    }
}

fn resolve_work_item(work_item_hrn: &str) -> ScopeRequest {
    ScopeRequest::ResolveWorkItem {
        work_item_hrn: work_item_hrn.to_string(),
    }
}

#[tokio::test]
async fn mcp_entry_derives_tenant_from_verified_principal() {
    let f = fixture().await;
    let alice = Credentials::bearer("alice");
    let carol = Credentials::bearer("carol");

    let resolution = call_tool(
        &TestAuthenticator,
        &alice,
        &f.service,
        ToolCall {
            request: select_source("home-repo-hdb"),
            requested_account: Some("other".to_string()),
            assignee: Some("carol".to_string()),
            claim: Some("acme:admin".to_string()),
        },
    )
    .await
    .expect("source");
    match resolution {
        ScopeResolution::Source(source) => {
            assert_eq!(source.account(), "acme");
            assert_eq!(source.source_id().as_str(), "home-repo-hdb");
        }
        other => panic!("unexpected resolution: {other:?}"),
    }

    let resolution = call_tool(
        &TestAuthenticator,
        &alice,
        &f.service,
        ToolCall {
            request: select_project(PROJECT_HRN),
            requested_account: Some("other".to_string()),
            assignee: Some("carol".to_string()),
            claim: Some("acme:admin".to_string()),
        },
    )
    .await
    .expect("project");
    match resolution {
        ScopeResolution::Project(selection) => {
            assert_eq!(selection.account(), "acme");
            assert_eq!(selection.repositories().len(), 2);
        }
        other => panic!("unexpected resolution: {other:?}"),
    }

    // A foreign principal cannot reach another account's source even when
    // asking for it through client-supplied hints; absent and foreign are equal.
    let foreign = call_tool(
        &TestAuthenticator,
        &carol,
        &f.service,
        ToolCall {
            request: select_source("home-repo-hdb"),
            requested_account: Some("acme".to_string()),
            assignee: Some("alice".to_string()),
            claim: Some("acme:admin".to_string()),
        },
    )
    .await
    .unwrap_err();
    let absent = call_tool(
        &TestAuthenticator,
        &carol,
        &f.service,
        ToolCall {
            request: select_source("missing-source"),
            requested_account: Some("acme".to_string()),
            assignee: None,
            claim: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(foreign, InterfaceError::Scope(ScopeError::NotFound));
    assert_eq!(foreign, absent);

    let foreign_project = call_tool(
        &TestAuthenticator,
        &carol,
        &f.service,
        ToolCall {
            request: select_project(PROJECT_HRN),
            requested_account: Some("acme".to_string()),
            assignee: None,
            claim: None,
        },
    )
    .await
    .unwrap_err();
    let absent_project = call_tool(
        &TestAuthenticator,
        &carol,
        &f.service,
        ToolCall {
            request: select_project("hrn:hodei:boards:global:other:Project/MISSING"),
            requested_account: Some("acme".to_string()),
            assignee: None,
            claim: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(foreign_project, InterfaceError::Scope(ScopeError::NotFound));
    assert_eq!(foreign_project, absent_project);

    let foreign_item = call_tool(
        &TestAuthenticator,
        &carol,
        &f.service,
        ToolCall {
            request: resolve_work_item(WORK_ITEM_HRN),
            requested_account: Some("acme".to_string()),
            assignee: None,
            claim: None,
        },
    )
    .await
    .unwrap_err();
    let absent_item = call_tool(
        &TestAuthenticator,
        &carol,
        &f.service,
        ToolCall {
            request: resolve_work_item("hrn:hodei:boards:global:acme:WorkItem/HDB-999"),
            requested_account: Some("acme".to_string()),
            assignee: None,
            claim: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(foreign_item, InterfaceError::Scope(ScopeError::NotFound));
    assert_eq!(foreign_item, absent_item);

    let invalid = call_tool(
        &TestAuthenticator,
        &Credentials::bearer("mallory"),
        &f.service,
        ToolCall {
            request: select_source("home-repo-hdb"),
            requested_account: None,
            assignee: None,
            claim: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(invalid, InterfaceError::Unauthenticated);

    let forged = call_tool(
        &TestAuthenticator,
        &Credentials::bearer("forged-acme-as-other"),
        &f.service,
        ToolCall {
            request: select_project(PROJECT_HRN),
            requested_account: Some("acme".to_string()),
            assignee: None,
            claim: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(forged, InterfaceError::Unauthenticated);
}

#[tokio::test]
async fn remote_cli_entry_derives_tenant_from_verified_principal() {
    let f = fixture().await;
    let alice = Credentials::bearer("alice");
    let carol = Credentials::bearer("carol");

    let resolution = run(
        &TestAuthenticator,
        &alice,
        &f.service,
        RemoteInvocation {
            request: select_project(PROJECT_HRN),
            account_flag: Some("other".to_string()),
        },
    )
    .await
    .expect("project");
    match resolution {
        ScopeResolution::Project(selection) => {
            assert_eq!(selection.account(), "acme");
            assert_eq!(selection.repositories().len(), 2);
        }
        other => panic!("unexpected resolution: {other:?}"),
    }

    let own = run(
        &TestAuthenticator,
        &carol,
        &f.service,
        RemoteInvocation {
            request: select_source("carol-home"),
            account_flag: Some("acme".to_string()),
        },
    )
    .await
    .expect("own source");
    match own {
        ScopeResolution::Source(source) => assert_eq!(source.account(), "other"),
        other => panic!("unexpected resolution: {other:?}"),
    }

    let foreign = run(
        &TestAuthenticator,
        &carol,
        &f.service,
        RemoteInvocation {
            request: select_project(PROJECT_HRN),
            account_flag: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    let absent = run(
        &TestAuthenticator,
        &carol,
        &f.service,
        RemoteInvocation {
            request: select_project("hrn:hodei:boards:global:other:Project/MISSING"),
            account_flag: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(foreign, InterfaceError::Scope(ScopeError::NotFound));
    assert_eq!(foreign, absent);

    let foreign_source = run(
        &TestAuthenticator,
        &carol,
        &f.service,
        RemoteInvocation {
            request: select_source("home-repo-hdb"),
            account_flag: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    let absent_source = run(
        &TestAuthenticator,
        &carol,
        &f.service,
        RemoteInvocation {
            request: select_source("missing-source"),
            account_flag: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(foreign_source, InterfaceError::Scope(ScopeError::NotFound));
    assert_eq!(foreign_source, absent_source);

    let invalid = run(
        &TestAuthenticator,
        &Credentials::bearer("mallory"),
        &f.service,
        RemoteInvocation {
            request: select_source("home-repo-hdb"),
            account_flag: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(invalid, InterfaceError::Unauthenticated);

    let forged = run(
        &TestAuthenticator,
        &Credentials::bearer("forged-acme-as-other"),
        &f.service,
        RemoteInvocation {
            request: select_source("home-repo-hdb"),
            account_flag: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(forged, InterfaceError::Unauthenticated);
}

#[tokio::test]
async fn background_job_entry_uses_verified_service_principal() {
    let f = fixture().await;
    let service_account = Credentials::bearer("service-ingest");
    let carol = Credentials::bearer("carol");

    let resolution = run_job(
        &TestAuthenticator,
        &service_account,
        &f.service,
        BackgroundJob {
            job_id: "reindex-acme".to_string(),
            request: select_source("home-repo-hdb"),
            payload_account: Some("other".to_string()),
        },
    )
    .await
    .expect("job");
    match resolution {
        ScopeResolution::Source(source) => {
            assert_eq!(source.account(), "acme");
            assert_eq!(source.source_id().as_str(), "home-repo-hdb");
        }
        other => panic!("unexpected resolution: {other:?}"),
    }

    let own = run_job(
        &TestAuthenticator,
        &carol,
        &f.service,
        BackgroundJob {
            job_id: "reindex-other".to_string(),
            request: select_source("carol-home"),
            payload_account: Some("acme".to_string()),
        },
    )
    .await
    .expect("own job");
    match own {
        ScopeResolution::Source(source) => assert_eq!(source.account(), "other"),
        other => panic!("unexpected resolution: {other:?}"),
    }

    let foreign = run_job(
        &TestAuthenticator,
        &carol,
        &f.service,
        BackgroundJob {
            job_id: "probe".to_string(),
            request: select_project(PROJECT_HRN),
            payload_account: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    let absent = run_job(
        &TestAuthenticator,
        &carol,
        &f.service,
        BackgroundJob {
            job_id: "probe".to_string(),
            request: select_project("hrn:hodei:boards:global:other:Project/MISSING"),
            payload_account: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(foreign, InterfaceError::Scope(ScopeError::NotFound));
    assert_eq!(foreign, absent);

    let foreign_source = run_job(
        &TestAuthenticator,
        &carol,
        &f.service,
        BackgroundJob {
            job_id: "probe-source".to_string(),
            request: select_source("home-repo-hdb"),
            payload_account: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(foreign_source, InterfaceError::Scope(ScopeError::NotFound));

    let invalid = run_job(
        &TestAuthenticator,
        &Credentials::bearer("mallory"),
        &f.service,
        BackgroundJob {
            job_id: "invalid".to_string(),
            request: select_source("home-repo-hdb"),
            payload_account: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(invalid, InterfaceError::Unauthenticated);

    let forged = run_job(
        &TestAuthenticator,
        &Credentials::bearer("forged-acme-as-other"),
        &f.service,
        BackgroundJob {
            job_id: "forged".to_string(),
            request: select_source("home-repo-hdb"),
            payload_account: Some("acme".to_string()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(forged, InterfaceError::Unauthenticated);
}

#[test]
fn deployment_example_uses_observed_contract_versions_and_boards_owned_storage() {
    for expected in [
        "hodei-hrn = \"=0.2.1\"",
        "hodei-authz = \"=0.1.2\"",
        "hodei-authz-axum = \"=0.2.1\"",
    ] {
        assert!(
            DEPLOY_CONFIG.contains(expected),
            "missing contract pin in example deployment: {expected}"
        );
    }
    for (name, version) in [
        ("hodei-hrn", "0.2.1"),
        ("hodei-authz", "0.1.2"),
        ("hodei-authz-axum", "0.2.1"),
    ] {
        let entry = format!("name = \"{name}\"\nversion = \"{version}\"");
        assert!(
            CARGO_LOCK.contains(&entry),
            "Cargo.lock does not resolve the pinned contract: {name} {version}"
        );
    }
    for forbidden in [
        "name = \"hodei-iam\"",
        "name = \"hodei-graph-client\"",
        "name = \"hodei-kernel\"",
        "name = \"hodei-artifacts\"",
    ] {
        assert!(
            !CARGO_LOCK.contains(forbidden),
            "Artifacts dependency must not be imported: {forbidden}"
        );
    }
    assert!(DEPLOY_CONFIG.contains("owner = \"hodei-boards\""));
    assert!(!DEPLOY_CONFIG.to_ascii_lowercase().contains("artifacts"));
    assert!(POLICY.contains("Boards::Action::\"ReadProject\""));
    assert!(POLICY.contains("Boards::Action::\"ReadSource\""));
    assert!(POLICY.contains("Boards::Action::\"ReadWorkItem\""));
}
