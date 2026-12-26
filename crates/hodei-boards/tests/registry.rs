//! Use-case tests for the tenant-scoped registry and scope selection.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::registry::{
    RegisterProject, RegisterSource, RegisterView, RegistryService, RepositoryInput, ScopeError,
};
use hodei_boards_core::{
    AttachOutcome, AuthorityMode, CanonicalLocation, ObservedCheckout, PreviewClassification,
    RepositoryBinding, SourceCapabilities, SourceId, WorkItemRef,
};
use hodei_boards_store::registry::{InMemoryRegistryStore, RegistryStore};
use hodei_hrn::Hrn;

struct TestAuthenticator;

fn claims(account: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:User/{name}")).expect("subject"),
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
            "alice" => Ok(claims("acme", "alice")),
            "bob" => Ok(claims("acme", "bob")),
            "carol" => Ok(claims("other", "carol")),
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

struct Harness {
    store: Arc<InMemoryRegistryStore>,
    audit: Arc<InMemoryAuditSink>,
    service: RegistryService,
}

fn harness() -> Harness {
    let store = Arc::new(InMemoryRegistryStore::new());
    let audit = Arc::new(InMemoryAuditSink::new());
    let service = RegistryService::new(store.clone(), audit.clone());
    Harness {
        store,
        audit,
        service,
    }
}

fn owner_source(id: &str, location: &str) -> RegisterSource {
    RegisterSource {
        source_id: SourceId::new(id).expect("source id"),
        canonical_location: CanonicalLocation::new(location).expect("location"),
        authority_mode: AuthorityMode::Owner,
        capabilities: SourceCapabilities::read_write(),
    }
}

fn federated_source(id: &str, location: &str) -> RegisterSource {
    RegisterSource {
        source_id: SourceId::new(id).expect("source id"),
        canonical_location: CanonicalLocation::new(location).expect("location"),
        authority_mode: AuthorityMode::Federated,
        capabilities: SourceCapabilities::read_only(),
    }
}

fn project_input(
    project_path: &str,
    name: &str,
    owner_source: &str,
    repositories: &[(&str, &str)],
) -> RegisterProject {
    RegisterProject {
        project_path: project_path.to_string(),
        name: name.to_string(),
        owner_source: SourceId::new(owner_source).expect("source id"),
        repositories: repositories
            .iter()
            .map(|(path, url)| RepositoryInput {
                repository_path: (*path).to_string(),
                canonical_url: CanonicalLocation::new(*url).expect("url"),
            })
            .collect(),
    }
}

const HOME_SOURCE: &str = "git+https://github.com/Rubentxu/hodei-boards-home.git#backlog";

#[tokio::test]
async fn project_with_home_repo_and_two_code_repos_is_registered_and_selected_without_duplication()
{
    let h = harness();
    let alice = context_for("alice").await;
    let source = h
        .service
        .register_source(&alice, owner_source("home-repo-hdb", HOME_SOURCE))
        .expect("source");
    assert_eq!(source.account(), "acme");
    assert_eq!(
        source.hrn().canonical(),
        "hrn:hodei:boards:global:acme:BacklogSource/home-repo-hdb"
    );

    let project = h
        .service
        .register_project(
            &alice,
            project_input(
                "HDB",
                "Hodei Boards",
                "home-repo-hdb",
                &[
                    (
                        "hodei-boards",
                        "https://github.com/Rubentxu/hodei-boards.git",
                    ),
                    (
                        "hodei-boards-home",
                        "https://github.com/Rubentxu/hodei-boards-home.git",
                    ),
                ],
            ),
        )
        .expect("project");
    assert_eq!(project.repositories().len(), 2);

    let selection = h
        .service
        .select_project(&alice, project.hrn())
        .expect("select");
    assert_eq!(selection.account(), "acme");
    assert_eq!(selection.source().source_id().as_str(), "home-repo-hdb");
    assert_eq!(selection.repositories().len(), 2);
    assert!(selection.views().is_empty());
    // Linking repositories never creates extra task sources or projects.
    assert_eq!(h.store.list_sources("acme").expect("sources").len(), 1);
    assert_eq!(h.store.list_projects("acme").expect("projects").len(), 1);

    // Selecting again returns the same single-source scope without duplication.
    assert_eq!(
        selection,
        h.service
            .select_project(&alice, project.hrn())
            .expect("select")
    );
    let item = WorkItemRef::new("hodei", "global", "acme", "HDB-1").expect("item");
    let first = h.service.resolve_work_item(&alice, &item).expect("item");
    let second = h.service.resolve_work_item(&alice, &item).expect("item");
    assert_eq!(first, second);
    assert_eq!(
        first.to_string(),
        "hrn:hodei:boards:global:acme:WorkItem/HDB-1"
    );
}

#[tokio::test]
async fn registering_a_view_never_turns_it_into_an_editable_source() {
    let h = harness();
    let alice = context_for("alice").await;
    h.service
        .register_source(&alice, owner_source("home-repo-hdb", HOME_SOURCE))
        .expect("source");
    let project = h
        .service
        .register_project(
            &alice,
            project_input("HDB", "Hodei Boards", "home-repo-hdb", &[]),
        )
        .expect("project");
    let view = h
        .service
        .register_view(
            &alice,
            RegisterView {
                view_path: "main-board".to_string(),
                name: "Main Board".to_string(),
                project_path: "HDB".to_string(),
                source_id: SourceId::new("home-repo-hdb").expect("source id"),
            },
        )
        .expect("view");

    assert!(!view.is_editable());
    assert!(view.capabilities().can_read());
    assert!(!view.capabilities().can_write());
    assert_eq!(h.store.list_sources("acme").expect("sources").len(), 1);
    assert!(h
        .store
        .source("acme", &SourceId::new("main-board").expect("id"))
        .expect("lookup")
        .is_none());
    let view_as_source = h
        .service
        .select_source(&alice, &SourceId::new("main-board").expect("id"))
        .unwrap_err();
    assert_eq!(view_as_source, ScopeError::NotFound);
    let selection = h
        .service
        .select_project(&alice, project.hrn())
        .expect("select");
    assert_eq!(selection.views().len(), 1);
    assert_eq!(selection.views()[0].hrn(), view.hrn());
}

#[tokio::test]
async fn registry_preserves_source_location_authority_and_capabilities() {
    let h = harness();
    let alice = context_for("alice").await;
    let source = h
        .service
        .register_source(&alice, owner_source("home-repo-hdb", HOME_SOURCE))
        .expect("source");
    // Re-registering identical content is idempotent.
    let again = h
        .service
        .register_source(&alice, owner_source("home-repo-hdb", HOME_SOURCE))
        .expect("idempotent");
    assert_eq!(source, again);
    // Rewriting the same stable sourceId with another location conflicts.
    let conflict = h
        .service
        .register_source(
            &alice,
            owner_source(
                "home-repo-hdb",
                "git+https://evil.example/other.git#backlog",
            ),
        )
        .unwrap_err();
    assert!(matches!(conflict, ScopeError::Conflict(_)));

    let selected = h
        .service
        .select_source(&alice, source.source_id())
        .expect("select source");
    assert_eq!(selected.source_id().as_str(), "home-repo-hdb");
    assert_eq!(selected.canonical_location().as_str(), HOME_SOURCE);
    assert_eq!(selected.authority_mode(), AuthorityMode::Owner);
    assert_eq!(selected.capabilities(), SourceCapabilities::read_write());
    assert!(selected.is_editable());
    let by_hrn = h
        .service
        .select_source_hrn(&alice, source.hrn())
        .expect("select by hrn");
    assert_eq!(by_hrn, source);

    let federated = h
        .service
        .register_source(
            &alice,
            federated_source("upstream-jira", "https://jira.example/projects/HDB"),
        )
        .expect("federated");
    assert_eq!(federated.authority_mode(), AuthorityMode::Federated);
    assert_eq!(federated.capabilities(), SourceCapabilities::read_only());
    assert!(!federated.is_editable());
}

#[tokio::test]
async fn cross_account_access_is_denied_without_revealing_existence() {
    let h = harness();
    let alice = context_for("alice").await;
    let carol = context_for("carol").await;
    let source = h
        .service
        .register_source(&alice, owner_source("home-repo-hdb", HOME_SOURCE))
        .expect("source");
    let project = h
        .service
        .register_project(
            &alice,
            project_input(
                "HDB",
                "Hodei Boards",
                "home-repo-hdb",
                &[("hodei-boards", "https://example.invalid/boards.git")],
            ),
        )
        .expect("project");
    let work_item = WorkItemRef::new("hodei", "global", "acme", "HDB-1").expect("item");

    // Same account continues to work.
    assert!(h.service.select_project(&alice, project.hrn()).is_ok());
    assert!(h.service.select_source(&alice, source.source_id()).is_ok());
    assert!(h.service.resolve_work_item(&alice, &work_item).is_ok());

    let foreign_project = h.service.select_project(&carol, project.hrn()).unwrap_err();
    let absent_project = h
        .service
        .select_project(
            &carol,
            &Hrn::new("hodei", "boards", "global", "other", "Project", "MISSING").expect("hrn"),
        )
        .unwrap_err();
    assert_eq!(foreign_project, ScopeError::NotFound);
    assert_eq!(foreign_project, absent_project);

    let foreign_source = h
        .service
        .select_source(&carol, source.source_id())
        .unwrap_err();
    let absent_source = h
        .service
        .select_source(&carol, &SourceId::new("missing-source").expect("id"))
        .unwrap_err();
    assert_eq!(foreign_source, ScopeError::NotFound);
    assert_eq!(foreign_source, absent_source);

    let foreign_source_hrn = h
        .service
        .select_source_hrn(&carol, source.hrn())
        .unwrap_err();
    let absent_source_hrn = h
        .service
        .select_source_hrn(
            &carol,
            &Hrn::new(
                "hodei",
                "boards",
                "global",
                "other",
                "BacklogSource",
                "missing-source",
            )
            .expect("hrn"),
        )
        .unwrap_err();
    assert_eq!(foreign_source_hrn, ScopeError::NotFound);
    assert_eq!(foreign_source_hrn, absent_source_hrn);

    let foreign_item = h.service.resolve_work_item(&carol, &work_item).unwrap_err();
    let absent_item = h
        .service
        .resolve_work_item(
            &carol,
            &WorkItemRef::new("hodei", "global", "acme", "HDB-999").expect("item"),
        )
        .unwrap_err();
    assert_eq!(foreign_item, ScopeError::NotFound);
    assert_eq!(foreign_item, absent_item);

    // A foreign principal cannot reference another account's project or source in a view.
    let attach = h
        .service
        .register_view(
            &carol,
            RegisterView {
                view_path: "steal".to_string(),
                name: "Steal".to_string(),
                project_path: "HDB".to_string(),
                source_id: source.source_id().clone(),
            },
        )
        .unwrap_err();
    assert_eq!(attach, ScopeError::NotFound);

    // A different principal of the same account is not blocked by the tenant boundary.
    let bob = context_for("bob").await;
    assert!(h.service.select_project(&bob, project.hrn()).is_ok());
}

#[tokio::test]
async fn audit_records_actor_tenant_source_and_outcome() {
    let h = harness();
    let alice = context_for("alice").await;
    let carol = context_for("carol").await;
    h.service
        .register_source(&alice, owner_source("home-repo-hdb", HOME_SOURCE))
        .expect("source");
    let project = h
        .service
        .register_project(
            &alice,
            project_input("HDB", "Hodei Boards", "home-repo-hdb", &[]),
        )
        .expect("project");
    h.service
        .select_project(&alice, project.hrn())
        .expect("select");
    let _ = h
        .service
        .select_source(&carol, &SourceId::new("home-repo-hdb").expect("id"))
        .unwrap_err();

    let records = h.audit.records();
    let registered = records
        .iter()
        .find(|record| record.action == "register_source" && record.tenant == "acme")
        .expect("register_source audit");
    assert_eq!(registered.actor, "hrn:hodei:iam:global:acme:User/alice");
    assert_eq!(
        registered.source.as_ref().expect("source").as_str(),
        "home-repo-hdb"
    );
    assert_eq!(registered.outcome, "allowed");

    let selected = records
        .iter()
        .find(|record| record.action == "select_project" && record.outcome == "allowed")
        .expect("select_project audit");
    assert_eq!(selected.actor, "hrn:hodei:iam:global:acme:User/alice");
    assert_eq!(selected.tenant, "acme");
    assert_eq!(
        selected.source.as_ref().expect("source").as_str(),
        "home-repo-hdb"
    );

    let denied = records
        .iter()
        .find(|record| record.action == "select_source" && record.tenant == "other")
        .expect("denied audit");
    assert_eq!(denied.actor, "hrn:hodei:iam:global:other:User/carol");
    assert_eq!(
        denied.source.as_ref().expect("source").as_str(),
        "home-repo-hdb"
    );
    assert_eq!(denied.outcome, "not_found");
}

#[tokio::test]
async fn verify_principal_accepts_real_principal_and_rejects_forged_claims() {
    let real = verify_principal(&TestAuthenticator, &Credentials::bearer("alice"))
        .await
        .expect("real principal");
    assert_eq!(real.account().as_str(), "acme");
    assert_eq!(
        real.subject().as_str(),
        "hrn:hodei:iam:global:acme:User/alice"
    );

    let forged = verify_principal(
        &TestAuthenticator,
        &Credentials::bearer("forged-acme-as-other"),
    )
    .await;
    assert!(forged.is_err());
}

fn binding_input(path: &str, url: &str) -> RepositoryBinding {
    RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        path,
        CanonicalLocation::new(url).expect("url"),
    )
    .expect("binding")
}

#[tokio::test]
async fn attach_detach_and_preview_links_repositories_without_duplication() {
    let h = harness();
    let alice = context_for("alice").await;
    let carol = context_for("carol").await;
    h.service
        .register_source(&alice, owner_source("home-repo-hdb", HOME_SOURCE))
        .expect("source");
    let project = h
        .service
        .register_project(
            &alice,
            project_input("HDB", "Hodei Boards", "home-repo-hdb", &[]),
        )
        .expect("project");
    let boards = binding_input("hodei-boards", "https://github.com/acme/boards.git");
    let home = binding_input("hodei-boards-home", "https://github.com/acme/home.git");

    // Attach is idempotent: the second call, even with another
    // spelling of the same remote, keeps exactly one binding.
    let (attached, outcome) = h
        .service
        .attach_repository(&alice, project.hrn(), boards.clone())
        .expect("attach boards");
    assert_eq!(outcome, AttachOutcome::Attached);
    assert_eq!(attached.repositories().len(), 1);
    let (again, outcome) = h
        .service
        .attach_repository(
            &alice,
            project.hrn(),
            binding_input("hodei-boards", "https://github.com/acme/boards"),
        )
        .expect("attach boards again");
    assert_eq!(outcome, AttachOutcome::AlreadyAttached);
    assert_eq!(again, attached);

    // A second repository joins the same project scope: selecting the
    // project still opens the same single owning source and the same
    // work item, now with both repositories linked.
    let (both, outcome) = h
        .service
        .attach_repository(&alice, project.hrn(), home.clone())
        .expect("attach home");
    assert_eq!(outcome, AttachOutcome::Attached);
    assert_eq!(both.repositories().len(), 2);
    let selection = h
        .service
        .select_project(&alice, project.hrn())
        .expect("select after attach");
    assert_eq!(selection.source().source_id().as_str(), "home-repo-hdb");
    assert_eq!(selection.repositories().len(), 2);
    assert_eq!(
        h.store.list_sources("acme").expect("sources").len(),
        1,
        "linking repositories never creates a second task source"
    );
    let item = WorkItemRef::new("hodei", "global", "acme", "HDB-71").expect("item");
    assert_eq!(
        h.service.resolve_work_item(&alice, &item).expect("resolve"),
        item
    );

    // Preview identifies present repos by stable identity and names
    // the ambiguity between two locals competing for one binding.
    let preview = h
        .service
        .preview_discoveries(
            &alice,
            project.hrn(),
            &[
                ObservedCheckout::new(
                    "/work/boards-a",
                    vec!["git@github.com:acme/boards.git".to_string()],
                    None,
                ),
                ObservedCheckout::new(
                    "/work/boards-b",
                    vec!["https://github.com/acme/boards.git".to_string()],
                    None,
                ),
                ObservedCheckout::new(
                    "/work/home",
                    vec!["https://github.com/acme/home.git".to_string()],
                    None,
                ),
                ObservedCheckout::new(
                    "/work/other",
                    vec!["https://github.com/acme/other.git".to_string()],
                    None,
                ),
            ],
        )
        .expect("preview");
    assert!(preview.has_ambiguity());
    assert_eq!(preview.ambiguous().count(), 2);
    assert_eq!(preview.already_present().count(), 1);
    assert!(matches!(
        preview.entries[2].classification,
        PreviewClassification::AlreadyPresent { .. }
    ));
    assert_eq!(
        preview.entries[3].classification,
        PreviewClassification::Unmatched
    );
    // Previewing attaches nothing.
    assert_eq!(
        h.service
            .select_project(&alice, project.hrn())
            .expect("select after preview")
            .repositories()
            .len(),
        2
    );

    // Cross-account attach/detach/preview are denied as not found.
    assert_eq!(
        h.service
            .attach_repository(&carol, project.hrn(), boards.clone())
            .unwrap_err(),
        ScopeError::NotFound
    );
    assert_eq!(
        h.service
            .detach_repository(&carol, project.hrn(), boards.hrn())
            .unwrap_err(),
        ScopeError::NotFound
    );
    assert_eq!(
        h.service
            .preview_discoveries(&carol, project.hrn(), &[])
            .unwrap_err(),
        ScopeError::NotFound
    );

    // Detach removes only the named binding; a repeat detach is
    // reported instead of silently succeeding.
    let detached = h
        .service
        .detach_repository(&alice, project.hrn(), boards.hrn())
        .expect("detach boards");
    assert_eq!(detached.repositories().len(), 1);
    assert_eq!(detached.repositories()[0].hrn(), home.hrn());
    assert_eq!(
        h.service
            .detach_repository(&alice, project.hrn(), boards.hrn())
            .unwrap_err(),
        ScopeError::NotFound
    );

    let records = h.audit.records();
    assert!(records.iter().any(|record| {
        record.action == "attach_repository"
            && record.tenant == "acme"
            && record.outcome == "allowed"
    }));
}
