//! Visibility tests: the hosted gate follows visibility
//! without an oracle -- hidden dependencies are counted, never
//! named, and withheld tasks are indistinguishable from
//! missing ones.

use super::*;

// --- Hosted gate (same fixture pattern as evidence_hosted) ---

use std::collections::BTreeMap as StdBTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{
    HostedAuthorizer, HostedCorpus, HostedQueryService, InMemoryCorpusLoader, PolicyBundleDraft,
};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall};
use hodei_boards_backlog::task::load_all_tasks;
use hodei_hrn::Hrn;

struct TestAuthenticator;

fn claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(StdBTreeMap::new())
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

// Alice reads HDB-1 (not HDB-2, not any write); bob reads the source only.
const HOSTED_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#;

fn hosted_source_hrn() -> Hrn {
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

#[tokio::test]
async fn hosted_semantic_explain_follows_visibility_without_oracle() {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb37-hosted-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Hosted Semantic\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"HDB\"\n",
    )
    .expect("write config");
    fs::write(
        root.join("backlog/tasks/hdb-2 - Secret Dependency Title.md"),
        "---\nid: HDB-2\ntitle: Secret Dependency Title\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nWithheld body.\n",
    )
    .expect("write withheld task");
    fs::write(
        root.join("backlog/tasks/hdb-1 - Hosted Work.md"),
        "---\nid: HDB-1\ntitle: Hosted Work\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies:\n  - HDB-2\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Hosted criterion holds\n<!-- AC:END -->\n",
    )
    .expect("write task");

    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    let task1 = tasks
        .iter()
        .find(|candidate| candidate.id == "HDB-1")
        .expect("seeded task")
        .clone();
    let record = hodei_boards::task_evidence::add_support(
        &project,
        &task1,
        hodei_boards::task_evidence::AddSupportInput {
            criterion: hodei_boards::task_evidence::CriterionSelector::Index(1),
            producer: "runner".to_string(),
            method: "cmd:true".to_string(),
            knowledge_class: hodei_boards_core::KnowledgeClass::Declared,
            result: None,
            run_command: Some("true".to_string()),
            code_revision: None,
            artifacts: Vec::new(),
            note: None,
            recorded_at: 1_700_000_000,
        },
    )
    .expect("record support");

    let effective = PolicyBundleDraft::new("rev1", None, HOSTED_POLICY)
        .publish()
        .expect("valid bundle");
    let authorizer = Arc::new(HostedAuthorizer::new(effective));
    let loader = Arc::new(InMemoryCorpusLoader::new());
    let mut corpus = HostedCorpus::default();
    corpus.config = project.config.clone();
    corpus.tasks = tasks.clone();
    loader.insert(&hosted_source_hrn(), corpus);
    let registry = Arc::new(hodei_boards::registry::RegistryService::new(
        Arc::new(hodei_boards_store::registry::InMemoryRegistryStore::new()),
        Arc::new(hodei_boards::audit::InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    {
        use hodei_boards::registry::{RegisterProject, RegisterSource};
        use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
        let source_id = SourceId::new("src-main").expect("source id");
        registry
            .register_source(
                &alice,
                RegisterSource {
                    source_id: source_id.clone(),
                    canonical_location: CanonicalLocation::new(format!(
                        "mem://{}/{}",
                        alice.account(),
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
                &alice,
                RegisterProject {
                    project_path: "proj-main".to_string(),
                    name: "proj-main".to_string(),
                    owner_source: source_id,
                    repositories: vec![],
                },
            )
            .expect("register project");
    }
    let service = HostedQueryService::new(authorizer, registry, loader);
    let call = |name: &str, arguments: Value| HostedToolCall {
        source_hrn: hosted_source_hrn().canonical(),
        name: name.to_string(),
        arguments,
    };

    // Alice sees HDB-1: evidence verified; HDB-2 withheld so the
    // dependency is counted, never named; without a claim service
    // the reservation is unknown, and without a write permit the
    // authorization cause is explicit.
    let dto = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call("task_semantic_explain", json!({"taskId": "HDB-1"})),
    )
    .await
    .expect("alice reads semantic explanation");
    assert_eq!(dto["taskId"], json!("HDB-1"));
    assert_eq!(
        dto["eligibility"]["section"]["source"],
        json!("hosted-claims")
    );
    assert_eq!(dto["eligibility"]["claimState"], json!("unknown"));
    assert_eq!(dto["eligibility"]["hiddenOrMissingDependencies"], json!(1));
    assert_eq!(dto["evidence"]["criteria"][0]["status"], json!("verified"));
    assert_eq!(
        dto["evidence"]["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    let codes: Vec<&str> = dto["eligibility"]["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .filter_map(|item| item["code"].as_str())
        .collect();
    assert!(codes.contains(&"not-authorized"), "{codes:?}");
    assert!(codes.contains(&"reservation-unknown"), "{codes:?}");
    let rendered = serde_json::to_string(&dto).expect("render");
    assert!(
        !rendered.contains("\"HDB-2\""),
        "withheld id leaked: {rendered}"
    );
    assert!(
        !rendered.contains("Secret Dependency Title"),
        "withheld title leaked: {rendered}"
    );
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );

    // Bob cannot read HDB-1: identical to a missing task, no oracle.
    let bob_error = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("bob"),
        &service,
        call("task_semantic_explain", json!({"taskId": "HDB-1"})),
    )
    .await
    .expect_err("bob must not read withheld task");
    let missing_error = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call("task_semantic_explain", json!({"taskId": "HDB-99"})),
    )
    .await
    .expect_err("missing task must fail the same way");
    assert_eq!(bob_error.to_string(), missing_error.to_string());
    assert!(
        !bob_error.to_string().contains(record.id.as_str()),
        "withheld record id leaked: {bob_error}"
    );
}
