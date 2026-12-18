//! HDB-31 (AG-03) hosted gate for criterion evidence: a principal
//! sees the evidence of tasks visible to them through the shared
//! hosted query service, and a withheld task answers exactly like a
//! missing one (no existence oracle, HDB-27 discipline). Writes are
//! not composed on the hosted MCP entry point.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{
    EffectiveBundle, FilesystemCorpusLoader, HostedAuthorizer, HostedQueryService,
    PolicyBundleDraft, TrustedScope,
};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::load_all_tasks;
use hodei_hrn::Hrn;
use serde_json::json;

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

// Alice reads HDB-1; bob reads the source but not HDB-1 itself.
const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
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

fn scratch_project() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("hdb31-hosted-{}-{nanos}", std::process::id()));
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
        "\"project_name\": \"Hosted Evidence\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"HDB\"\n",
    )
    .expect("write config");
    fs::write(
        root.join("backlog/tasks/hdb-1 - Hosted Work.md"),
        "---\nid: HDB-1\ntitle: Hosted Work\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Hosted criterion holds\n<!-- AC:END -->\n",
    )
    .expect("write task");
    root
}

#[tokio::test]
async fn hosted_evidence_list_follows_visibility_without_existence_oracle() {
    let root = scratch_project();
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    let task = tasks
        .iter()
        .find(|candidate| candidate.id == "HDB-1")
        .expect("seeded task")
        .clone();
    // Real executed support, recorded through the shared use case.
    let record = hodei_boards::task_evidence::add_support(
        &project,
        &task,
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
    assert_eq!(
        record.result,
        Some(hodei_boards_core::ExecutionResult::Pass)
    );

    let authorizer = Arc::new(HostedAuthorizer::new(effective()));
    // The evidence store derives from the configured project root,
    // so the hosted composition binds the filesystem loader to it.
    let loader = Arc::new(FilesystemCorpusLoader::new());
    loader.insert(&source_hrn(), root.clone());
    let registry = Arc::new(hodei_boards::registry::RegistryService::new(
        Arc::new(hodei_boards_store::registry::InMemoryRegistryStore::new()),
        Arc::new(hodei_boards::audit::InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    register_source(&registry, &alice);
    let _scope = TrustedScope::new("acme", None, source_hrn()).expect("trusted scope");
    let service = HostedQueryService::new(authorizer, registry, loader);

    let call = |name: &str, arguments: serde_json::Value| HostedToolCall {
        source_hrn: source_hrn().canonical(),
        name: name.to_string(),
        arguments,
    };

    // Alice owns visibility of HDB-1 and sees its verified support.
    let visible = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call("task_evidence_list", json!({"taskId": "HDB-1"})),
    )
    .await
    .expect("alice reads evidence");
    assert_eq!(visible["taskId"], json!("HDB-1"));
    assert_eq!(
        visible["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    assert_eq!(
        visible["criteria"][0]["supports"][0]["derivedState"],
        json!("verified")
    );

    // Bob cannot read HDB-1: the error is the generic not-found and
    // is identical to asking Alice for a task that does not exist.
    let bob_error = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("bob"),
        &service,
        call("task_evidence_list", json!({"taskId": "HDB-1"})),
    )
    .await
    .expect_err("bob must not read withheld evidence");
    let missing_error = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call("task_evidence_list", json!({"taskId": "HDB-99"})),
    )
    .await
    .expect_err("missing task must fail the same way");
    assert_eq!(bob_error.to_string(), missing_error.to_string());
    assert!(
        !bob_error.to_string().contains(record.id.as_str()),
        "withheld record id leaked: {bob_error}"
    );

    // Writes are not composed on the hosted MCP entry point.
    let write_error = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call(
            "task_evidence_add",
            json!({"taskId": "HDB-1", "criterionIndex": 1}),
        ),
    )
    .await
    .expect_err("hosted evidence writes are unsupported");
    assert!(
        write_error.to_string().contains("unsupported"),
        "{write_error}"
    );
}
