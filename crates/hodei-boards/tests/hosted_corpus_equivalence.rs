//! HDB-157 (S13) characterization: the same trusted corpus filtered
//! for one principal yields equivalent visible sets in hosted search
//! and in hosted export (AC1), and repeating the recorrido over the
//! same corpus reproduces both answers exactly. This file pins the
//! behavior before `hosted.rs` is split into private modules; the
//! refactor must keep every assertion here green unchanged.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::hosted::{
    HostedAuthorizer, HostedCorpus, HostedQueryService, InMemoryCorpusLoader, PolicyBundleDraft,
    TrustedScope,
};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::decisions::Decision;
use hodei_boards_backlog::documents::{Document, DocumentKind};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::search::{SearchTypes, TaskFilterOptions};
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_hrn::Hrn;
use serde_json::Value;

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

/// Alice reads the source plus exactly HDB-1, HDB-3 (only inside the
/// trusted project), DOC-1 and DEC-1. Bob reads the source only.
const POLICY_REV1: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3") when { resource.project == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main" };
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/DOC-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDecision", resource == Boards::Decision::"hrn:hodei:boards:global:acme:Decision/DEC-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#;

fn config() -> BacklogConfig {
    BacklogConfig {
        statuses: vec!["To Do".to_string(), "Done".to_string()],
        task_prefix: Some("HDB".to_string()),
        ..BacklogConfig::default()
    }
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

/// One corpus shared by the search and export surfaces: two visible
/// tasks (HDB-1 depends on the hidden HDB-9), one hidden task, and one
/// visible plus one hidden document and decision. Hidden records carry
/// `ZZHIDDEN` markers so any leak names itself in either rendering.
fn corpus() -> HostedCorpus {
    let mut hdb1 = task("HDB-1", "Alpha visible one", "To Do", "alpha visible body");
    hdb1.dependencies = vec!["HDB-9".to_string()];
    let mut hdb3 = task("HDB-3", "Alpha visible two", "To Do", "alpha trusted body");
    hdb3.project = Some("proj-main".to_string());
    HostedCorpus {
        config: config(),
        tasks: vec![
            hdb1,
            task(
                "HDB-2",
                "Alpha ZZHIDDEN task",
                "To Do",
                "zzhidden task body",
            ),
            hdb3,
            task("HDB-9", "Alpha ZZHIDDEN dep", "Done", "zzhidden dep body"),
        ],
        documents: vec![
            document("DOC-1", "Alpha visible doc", "alpha visible doc body"),
            document("DOC-2", "Alpha ZZHIDDEN doc", "zzhidden doc body"),
        ],
        decisions: vec![
            decision(
                "DEC-1",
                "Alpha visible decision",
                "alpha visible decision body",
            ),
            decision("DEC-2", "Alpha ZZHIDDEN decision", "zzhidden decision body"),
        ],
    }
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
    .expect("hrn")
}

fn fixture_project() -> ProjectContext {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb16-populated");
    ProjectContext::open(&root).expect("fixture project")
}

async fn service() -> Arc<HostedQueryService> {
    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::new(InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    let source_id = SourceId::new("src-main").expect("source id");
    registry
        .register_source(
            &alice,
            RegisterSource {
                source_id: source_id.clone(),
                canonical_location: CanonicalLocation::new("mem://acme/src-main")
                    .expect("location"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("register source");
    registry
        .register_project(
            &alice,
            RegisterProject {
                project_path: "proj-main".to_string(),
                name: "proj-main".to_string(),
                owner_source: source_id,
                repositories: vec![],
            },
        )
        .expect("register project");

    let loader = Arc::new(InMemoryCorpusLoader::new());
    loader.insert(&source_hrn(), corpus());
    let effective = PolicyBundleDraft::new("rev1", None, POLICY_REV1)
        .publish()
        .expect("valid bundle");
    Arc::new(HostedQueryService::new(
        Arc::new(HostedAuthorizer::new(effective)),
        registry,
        loader,
    ))
}

async fn scope_for(service: &HostedQueryService, token: &str) -> (VerifiedContext, TrustedScope) {
    let context = context_for(token).await;
    let scope = service
        .scope_for_source(&context, &source_hrn())
        .expect("trusted scope");
    (context, scope)
}

fn snapshot_ids(snapshot: &Value, section: &str) -> Vec<String> {
    snapshot[section]
        .as_array()
        .expect("section array")
        .iter()
        .map(|entry| entry["id"].as_str().expect("entry id").to_string())
        .collect()
}

#[tokio::test]
async fn same_filtered_corpus_search_and_export_agree_and_repeat() {
    let service = service().await;
    let (alice, scope) = scope_for(&service, "alice").await;

    // One empty-query search and one export over the same loaded corpus.
    let hits = service
        .search(
            &alice,
            &scope,
            "",
            SearchTypes::default(),
            &TaskFilterOptions::default(),
            None,
        )
        .expect("alice search");
    let loaded = service.load_for_export(&scope).expect("loaded corpus");
    assert_eq!(loaded.tasks.len(), 4, "loader returns the full corpus");
    let export = service.export(&alice, &scope, &fixture_project(), &loaded);
    let counts = service.counts(&alice, &scope).expect("alice counts");

    // Equivalence per kind: search hit ids and export section ids are
    // the same visible sets, in the same order.
    let hit_ids = |kind: &str| -> Vec<String> {
        hits.iter()
            .filter(|hit| hit.kind == kind)
            .map(|hit| hit.id.clone())
            .collect()
    };
    assert_eq!(hit_ids("task"), snapshot_ids(&export.snapshot, "tasks"));
    assert_eq!(hit_ids("document"), snapshot_ids(&export.snapshot, "docs"));
    assert_eq!(
        hit_ids("decision"),
        snapshot_ids(&export.snapshot, "decisions")
    );
    assert_eq!(hit_ids("task"), ["HDB-1", "HDB-3"]);
    assert_eq!(hit_ids("document"), ["DOC-1"]);
    assert_eq!(hit_ids("decision"), ["DEC-1"]);

    // Withheld accounting agrees across counts and export coverage.
    assert_eq!(export.coverage.withheld, counts.withheld);
    assert_eq!(counts.withheld.tasks, 2);
    assert_eq!(counts.withheld.documents, 1);
    assert_eq!(counts.withheld.decisions, 1);
    assert!(export.coverage.partial);
    assert_eq!(export.coverage.bundle_revision, "rev1");
    assert_eq!(export.coverage.included.get("tasks"), Some(&2));
    assert_eq!(export.coverage.included.get("documents"), Some(&1));
    assert_eq!(export.coverage.included.get("decisions"), Some(&1));
    assert_eq!(counts.total_tasks, 2);

    // The hidden dependency is scrubbed from the visible task export,
    // and no hidden identifier or marker leaks through either surface.
    let hdb1_value = export.snapshot["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .find(|entry| entry["id"] == "HDB-1")
        .expect("exported HDB-1")
        .clone();
    assert_eq!(
        hdb1_value["dependencies"],
        Value::Array(Vec::new()),
        "withheld dependency HDB-9 must be scrubbed: {hdb1_value}"
    );
    let search_rendered = format!("{hits:?}");
    let export_rendered = export.snapshot.to_string();
    for surface in [&search_rendered, &export_rendered] {
        for forbidden in ["ZZHIDDEN", "zzhidden", "HDB-2", "HDB-9", "DOC-2", "DEC-2"] {
            assert!(
                !surface.contains(forbidden),
                "{forbidden} leaked into a hosted surface: {surface}"
            );
        }
        assert!(surface.contains("HDB-1") && surface.contains("HDB-3"));
    }

    // Repeating the recorrido over the same corpus reproduces both
    // answers exactly.
    let hits_again = service
        .search(
            &alice,
            &scope,
            "",
            SearchTypes::default(),
            &TaskFilterOptions::default(),
            None,
        )
        .expect("repeated search");
    assert_eq!(
        hits_again
            .iter()
            .map(|hit| (hit.kind, hit.id.clone()))
            .collect::<Vec<_>>(),
        hits.iter()
            .map(|hit| (hit.kind, hit.id.clone()))
            .collect::<Vec<_>>()
    );
    let loaded_again = service.load_for_export(&scope).expect("reloaded corpus");
    let export_again = service.export(&alice, &scope, &fixture_project(), &loaded_again);
    assert_eq!(export_again.snapshot, export.snapshot);
    assert_eq!(export_again.coverage, export.coverage);

    // Bob reads the source but no record: both surfaces are empty and
    // every corpus record counts as withheld, identically.
    let (bob, bob_scope) = scope_for(&service, "bob").await;
    let bob_hits = service
        .search(
            &bob,
            &bob_scope,
            "",
            SearchTypes::default(),
            &TaskFilterOptions::default(),
            None,
        )
        .expect("bob search");
    assert!(bob_hits.is_empty(), "bob search: {bob_hits:?}");
    let bob_loaded = service.load_for_export(&bob_scope).expect("bob corpus");
    let bob_export = service.export(&bob, &bob_scope, &fixture_project(), &bob_loaded);
    assert!(snapshot_ids(&bob_export.snapshot, "tasks").is_empty());
    assert!(snapshot_ids(&bob_export.snapshot, "docs").is_empty());
    assert!(snapshot_ids(&bob_export.snapshot, "decisions").is_empty());
    assert_eq!(bob_export.coverage.withheld.tasks, 4);
    assert_eq!(bob_export.coverage.withheld.documents, 2);
    assert_eq!(bob_export.coverage.withheld.decisions, 2);
    assert!(bob_export.coverage.partial);
    let bob_rendered = bob_export.snapshot.to_string();
    assert!(!bob_rendered.contains("Alpha visible"), "{bob_rendered}");
    assert!(!format!("{bob_hits:?}").contains("Alpha"));
}
