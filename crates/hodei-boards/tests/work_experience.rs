//! HDB-39 (UX-01) integration: shell scope purging without leaks,
//! deep links authorized at open, My Work with assignee / claim
//! holder / agent execution kept apart, saved queries that grant
//! no access, hosted visibility without oracle, panels embedding
//! the same capsule and semantic sections agents receive, and
//! source administration visible only as Authz permits.

use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::federation::{
    FederationError, FederationService, FederationSourceAdapter, SourceMutationRequest,
    SourceMutationResult, SourceSnapshot,
};
use hodei_boards::hosted::{HostedAuthorizer, HostedGate, PolicyBundleDraft, TrustedScope};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards::work_experience;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task;
use hodei_boards_core::{
    AuthorityMode, BacklogSource, CanonicalLocation, ClaimRecord, ExternalReference,
    ProviderFailure, SavedQuery, SourceCapabilities, SourceId, SourceRevision, WorkFilter,
    PRINCIPAL_SERVICE_ACCOUNT, PROVIDER_COMPATIBLE_FILE,
};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_hrn::Hrn;
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb39-{tag}-{}-{nanos}-{counter}",
        std::process::id()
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
        format!(
            "\"project_name\": \"Work Tests {tag}\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n"
        ),
    )
    .expect("write config");
    root
}

fn write_task(
    root: &Path,
    id: &str,
    title: &str,
    assignees: &[&str],
    criteria: &[&str],
) -> PathBuf {
    let slug = id.to_lowercase();
    let assignee_lines: String = assignees
        .iter()
        .map(|assignee| format!("  - {assignee}\n"))
        .collect();
    let assignee_block = if assignees.is_empty() {
        "assignee: []\n".to_string()
    } else {
        format!("assignee:\n{assignee_lines}")
    };
    let crit: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let ac = if criteria.is_empty() {
        String::new()
    } else {
        format!(
            "\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
            crit.join("\n")
        )
    };
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\n{assignee_block}created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n{ac}"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(output.status.success(), "{} {:?}", stderr(&output), args);
    serde_json::from_str(&stdout(&output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(&output)))
}

fn state_for(root: &Path) -> LocalApiState {
    let project = ProjectContext::open(root).expect("project");
    LocalApiState::new(project, "127.0.0.1", IpAddr::V4(Ipv4Addr::LOCALHOST))
}

async fn api_call(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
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
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn scope_switch_over_api_purges_derived_views_without_leaking() {
    let root = unique_project("scope");
    write_task(&root, "TASK-1", "Alpha", &["alice"], &["It works"]);
    let app = local_router(state_for(&root));

    let (status, shell) = api_call(
        app.clone(),
        "GET",
        "/api/work/shell?actor=alice",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{shell}");
    let local_scope = shell["scope"].clone();
    assert_eq!(shell["myWorkCount"], json!(1));

    let (status, mine) = api_call(
        app.clone(),
        "GET",
        "/api/work/my-work?actor=alice",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["items"].as_array().expect("items").len(), 1);

    let (status, shell) = api_call(
        app.clone(),
        "GET",
        "/api/work/shell?actor=alice",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{shell}");
    assert_eq!(shell["cachedViews"], json!(1), "{shell}");

    // Switching tenant/project/source purges every derived view.
    let (status, switched) = api_call(
        app.clone(),
        "POST",
        "/api/work/scope",
        None,
        Some(json!({
            "account": "other-tenant",
            "projectId": "proj-b",
            "sourceId": "src-b",
            "actor": "alice",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{switched}");
    assert_eq!(switched["purged"], json!(1), "{switched}");
    assert_eq!(switched["cachedViews"], json!(0));

    let (status, mine) = api_call(
        app.clone(),
        "GET",
        "/api/work/my-work?actor=alice",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(
        mine["scope"]["account"], "other-tenant",
        "foreign scope leaked previous items: {mine}"
    );
    assert!(
        mine["items"].as_array().expect("items").is_empty(),
        "{mine}"
    );

    let (status, shell) = api_call(
        app.clone(),
        "GET",
        "/api/work/shell?actor=alice",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{shell}");
    assert_eq!(shell["myWorkCount"], json!(0));
    assert_eq!(shell["cachedViews"], json!(0));
    assert!(shell["sources"].as_array().expect("sources").is_empty());
    assert!(shell["savedQueries"]
        .as_array()
        .expect("queries")
        .is_empty());

    let (status, panels) = api_call(
        app.clone(),
        "GET",
        "/api/work/tasks/TASK-1/panels?actor=alice",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{panels}");

    // Switching back serves the project scope again.
    let (status, _) = api_call(
        app.clone(),
        "POST",
        "/api/work/scope",
        None,
        Some(json!({
            "account": local_scope["account"],
            "projectId": local_scope["projectId"],
            "sourceId": local_scope["sourceId"],
            "actor": "alice",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, mine) = api_call(
        app.clone(),
        "GET",
        "/api/work/my-work?actor=alice",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["items"].as_array().expect("items").len(), 1);
}

#[test]
fn deep_link_from_other_scope_answers_like_missing_task() {
    let root_a = unique_project("link-a");
    let root_b = unique_project("link-b");
    write_task(&root_a, "TASK-1", "Alpha", &["alice"], &[]);
    write_task(&root_b, "TASK-1", "Beta", &["alice"], &[]);

    let mine = run_json(&root_a, &["work", "my-work", "--actor", "alice", "--json"]);
    let link = mine["items"][0]["deepLink"]
        .as_str()
        .expect("deep link")
        .to_string();
    assert!(link.starts_with("boards://local/"), "{link}");

    // The same link opens in its own scope…
    let opened = run_json(
        &root_a,
        &["work", "open", &link, "--actor", "alice", "--json"],
    );
    assert_eq!(opened["item"]["taskId"], json!("TASK-1"));

    // …and in another project it answers exactly like a missing task.
    let foreign = run(
        &root_b,
        &["work", "open", &link, "--actor", "alice", "--json"],
    );
    assert!(!foreign.status.success());
    assert!(
        stderr(&foreign).contains("task not found"),
        "{}",
        stderr(&foreign)
    );
    assert!(
        !stdout(&foreign).contains("Beta"),
        "foreign link leaked B content"
    );

    let local_scope = work_experience::local_scope(&ProjectContext::open(&root_b).expect("open b"));
    let missing_link = format!(
        "boards://{}/{}/TASK-99",
        local_scope.account, local_scope.source_id
    );
    let missing = run(
        &root_b,
        &["work", "open", &missing_link, "--actor", "alice"],
    );
    assert!(!missing.status.success());
    assert_eq!(stderr(&foreign).trim(), stderr(&missing).trim());
}

#[test]
fn my_work_cli_distinguishes_assignee_and_claim_holder() {
    let root = unique_project("roles");
    write_task(&root, "TASK-1", "Alpha", &["alice"], &[]);
    write_task(&root, "TASK-2", "Beta", &["bob"], &[]);
    write_task(&root, "TASK-3", "Gamma", &["bob"], &[]);
    run_json(
        &root,
        &[
            "task", "claim", "TASK-2", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );

    let mine = run_json(&root, &["work", "my-work", "--actor", "alice", "--json"]);
    let items = mine["items"].as_array().expect("items");
    let ids: Vec<&str> = items
        .iter()
        .map(|item| item["taskId"].as_str().expect("taskId"))
        .collect();
    assert_eq!(ids, ["TASK-1", "TASK-2"], "{mine}");
    let alpha = &items[0];
    assert_eq!(alpha["isAssignee"], json!(true));
    assert_eq!(alpha["roles"], json!(["assignee"]));
    assert_eq!(alpha["claimRole"]["state"], json!("none"));
    let beta = &items[1];
    assert_eq!(beta["isAssignee"], json!(false));
    assert_eq!(beta["roles"], json!(["claim-holder"]));
    assert_eq!(beta["claimRole"]["state"], json!("held-by-principal"));
    assert_eq!(beta["claimRole"]["holderSubject"], json!("alice"));
    assert!(beta.get("agentExecution").is_none(), "{beta}");
    assert!(mine["items"][0]["deepLink"]
        .as_str()
        .is_some_and(|link| link.contains("TASK-1")));
}

#[test]
fn my_work_agent_execution_is_reference_never_role() {
    let root = unique_project("agent");
    write_task(&root, "TASK-3", "Gamma", &["bob"], &[]);
    let project = ProjectContext::open(&root).expect("open");
    let tasks = task::load_tasks(&project).expect("load tasks");
    let scope = work_experience::local_scope(&project);
    let inputs = work_experience::work_inputs(&tasks, &scope);
    let mut claims: BTreeMap<String, Option<ClaimRecord>> = BTreeMap::new();
    claims.insert(
        "TASK-3".to_string(),
        Some(ClaimRecord {
            scope: "TASK-3".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            status: "active".to_string(),
            holder_subject: Some("agent-1".to_string()),
            holder_kind: Some(PRINCIPAL_SERVICE_ACCOUNT.to_string()),
            holder_account: None,
            generation: 7,
            lease_expires_at_unix: 9_999_999_999,
            observed_revision: None,
            quarantined: false,
            unresolved_operations: 0,
            session_id: None,
        }),
    );
    let agent_view = hodei_boards_core::project_work_item(
        &inputs[0],
        claims["TASK-3"].as_ref(),
        true,
        "alice",
        100,
    );
    assert_eq!(agent_view.roles, ["agent-execution"]);
    assert!(!agent_view.is_assignee);
    assert_eq!(agent_view.claim_role.state, "held-by-other");
    let agent = agent_view.agent_execution.expect("agent reference");
    assert_eq!(agent.reference, "agent:agent-1");
    assert_eq!(agent.generation, 7);

    // The agent-held task is not Alice's work by itself.
    let report = work_experience::my_work_authorized(
        &tasks,
        &claims,
        true,
        &scope,
        "alice",
        &WorkFilter::default(),
        100,
    );
    assert!(report.items.is_empty(), "{report:?}");
}

#[test]
fn saved_query_saved_in_other_scope_returns_no_items_here() {
    let root_a = unique_project("sq-a");
    let root_b = unique_project("sq-b");
    write_task(&root_b, "TASK-1", "Beta work", &["alice"], &[]);
    let project_a = ProjectContext::open(&root_a).expect("open a");
    let project_b = ProjectContext::open(&root_b).expect("open b");
    let foreign_scope = work_experience::local_scope(&project_a);
    let query = SavedQuery {
        id: "open-mine".to_string(),
        title: "Open mine".to_string(),
        owner: "alice".to_string(),
        scope: foreign_scope,
        filter: WorkFilter::default(),
    };
    work_experience::SavedQueryStore::for_project(&project_b)
        .save(&query)
        .expect("save foreign query");

    // The definition is conserved and visible, but executing it
    // here grants nothing: scope mismatch, zero hits.
    let execution = work_experience::execute_saved_query_local(&project_b, "open-mine", "alice")
        .expect("execute");
    assert!(!execution.scope_matches);
    assert!(execution.items.is_empty(), "{execution:?}");
    assert_eq!(execution.query.id, "open-mine");

    // Saving against the current scope and executing works, and
    // executing as somebody else projects roles for the executor.
    let saved = work_experience::save_query_local(
        &project_b,
        "mine-here",
        "Mine here",
        "alice",
        WorkFilter::default(),
    )
    .expect("save local query");
    assert_eq!(saved.scope, work_experience::local_scope(&project_b));
    let as_bob = work_experience::execute_saved_query_local(&project_b, "mine-here", "bob")
        .expect("execute as bob");
    assert!(as_bob.scope_matches);
    assert_eq!(as_bob.items.len(), 1);
    assert_eq!(as_bob.items[0].item.is_assignee, false);
}

#[test]
fn panels_embed_same_capsule_and_semantic_sections_as_agents() {
    let root = unique_project("panels");
    write_task(&root, "TASK-1", "Alpha", &["alice"], &["It works"]);
    let capsule = run_json(&root, &["context", "TASK-1", "--json"]);
    let semantic = run_json(
        &root,
        &[
            "task",
            "semantic-explain",
            "TASK-1",
            "--actor",
            "alice",
            "--json",
        ],
    );
    let panels = run_json(
        &root,
        &["work", "panels", "TASK-1", "--actor", "alice", "--json"],
    );
    assert_eq!(
        panels["context"]["capsule"]["identity"],
        capsule["identity"]
    );
    assert_eq!(panels["context"]["capsule"]["data"], capsule["data"]);
    assert_eq!(
        panels["context"]["meta"]["source"],
        json!("context-capsule")
    );
    assert_eq!(panels["context"]["meta"]["status"], json!("complete"));
    assert!(panels["context"]["meta"]["revision"]
        .as_str()
        .is_some_and(|revision| !revision.is_empty()));
    assert_eq!(panels["eligibility"]["section"], semantic["eligibility"]);
    assert_eq!(panels["evidence"]["section"], semantic["evidence"]);
    assert_eq!(
        panels["eligibility"]["meta"]["source"],
        json!("local-file-claims")
    );
    assert_eq!(
        panels["evidence"]["meta"]["source"],
        json!("local-evidence-store")
    );
    let rendered = panels.to_string();
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );
}

#[test]
fn panels_without_full_coverage_keep_unknown_sections_verbatim() {
    let root = unique_project("panels-partial");
    write_task(&root, "TASK-1", "Alpha", &["alice"], &["It works"]);
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = task::load_all_tasks(&project).expect("load tasks");
    let focus = tasks
        .iter()
        .find(|task| task.id == "TASK-1")
        .expect("focus task");
    let request = hodei_boards::task_context::ContextRequestParams::new("TASK-1", 1_700_000_000);
    let capsule =
        hodei_boards::task_context::build_local(&project, &request).expect("build capsule");
    let explanation = hodei_boards::semantic_query::build_semantic_explanation(
        hodei_boards::semantic_query::SemanticParts {
            task: focus,
            visible_tasks: &tasks,
            config: &project.config,
            task_revision: None,
            eligibility: Err("claim-store-unavailable".to_string()),
            evidence: Err("evidence-store-unavailable".to_string()),
            eligibility_source: "local-file-claims".to_string(),
            evidence_source: "local-evidence-store".to_string(),
            budget: hodei_boards::semantic_query::SemanticBudgetRequest {
                max_depth: None,
                max_nodes: None,
                max_time_ms: None,
                page_size: None,
                page_offset: None,
            },
        },
    );
    assert!(explanation.partial, "both sections unknown must be partial");

    let panels = work_experience::build_panels(
        work_experience::local_scope(&project),
        capsule.clone(),
        explanation.clone(),
    );

    assert_eq!(panels.task_id, "TASK-1");
    assert_eq!(
        panels.schema_version,
        hodei_boards_core::EXPERIENCE_SCHEMA_VERSION
    );
    // Eligibility without full coverage: the panel meta is the
    // section declaration verbatim, never upgraded to complete.
    assert_eq!(
        panels.eligibility.meta.source,
        explanation.eligibility.section.source
    );
    assert_eq!(panels.eligibility.meta.status, "unknown");
    assert_eq!(
        panels.eligibility.meta.coverage,
        explanation.eligibility.section.coverage
    );
    assert_eq!(
        panels.eligibility.meta.revision,
        explanation.eligibility.section.revision
    );
    assert!(panels
        .eligibility
        .meta
        .coverage
        .contains("claim-store-unavailable"));
    assert_eq!(panels.eligibility.section, explanation.eligibility);
    assert_eq!(panels.eligibility.section.verdict, "unknown");
    assert!(!panels.eligibility.section.eligible);
    // Evidence without full coverage: same verbatim rule.
    assert_eq!(
        panels.evidence.meta.source,
        explanation.evidence.section.source
    );
    assert_eq!(panels.evidence.meta.status, "unknown");
    assert_eq!(
        panels.evidence.meta.coverage,
        explanation.evidence.section.coverage
    );
    assert_eq!(
        panels.evidence.meta.revision,
        explanation.evidence.section.revision
    );
    assert!(panels
        .evidence
        .meta
        .coverage
        .contains("evidence-store-unavailable"));
    assert_eq!(panels.evidence.section, explanation.evidence);
    // Context panel: capsule verbatim plus its manifest digest.
    assert_eq!(panels.context.meta.source, "context-capsule");
    assert_eq!(panels.context.meta.status, "complete");
    assert_eq!(
        panels.context.meta.revision.as_deref(),
        Some(capsule.manifest.digest().as_str())
    );
    assert!(panels.context.meta.coverage.contains(&format!(
        "context capsule over {} source(s)",
        capsule.manifest.sources.len()
    )));
    assert_eq!(panels.context.capsule, capsule);
    let rendered = serde_json::to_string(&panels).expect("serialize panels");
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );
}

#[test]
fn shell_cli_reports_scope_saved_queries_and_source_sync() {
    let root = unique_project("shell-cli");
    write_task(&root, "TASK-1", "Alpha", &["alice"], &[]);
    run_json(
        &root,
        &[
            "work",
            "saved-queries",
            "save",
            "open-mine",
            "--actor",
            "alice",
            "--title",
            "Open mine",
            "--json",
        ],
    );
    let shell = run_json(&root, &["work", "shell", "--actor", "alice", "--json"]);
    assert_eq!(shell["scope"]["account"], json!("local"));
    assert_eq!(shell["principal"], json!("alice"));
    assert_eq!(shell["myWorkCount"], json!(1));
    assert_eq!(shell["savedQueries"][0]["id"], json!("open-mine"));
    assert_eq!(shell["sources"][0]["sync"]["status"], json!("complete"));
    assert_eq!(shell["sources"][0]["visible"], json!(true));

    let sources = run_json(&root, &["work", "sources", "--json"]);
    assert_eq!(sources["sources"][0]["sync"]["status"], json!("complete"));
}

// --- Hosted profile: visibility without oracle -------------------------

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

const ALICE_SUBJECT: &str = "hrn:hodei:iam:global:acme:User/alice";

// Alice reads only TASK-1 of src-main; TASK-2 stays withheld.
const HOSTED_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#;

fn hosted_authorizer(policy: &str) -> Arc<HostedAuthorizer> {
    let bundle: hodei_boards::hosted::EffectiveBundle =
        PolicyBundleDraft::new("rev1", None, policy)
            .publish()
            .expect("valid bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

fn hosted_scope_hrns() -> (Hrn, Hrn) {
    (
        Hrn::new("hodei", "boards", "global", "acme", "Project", "proj-main").expect("project hrn"),
        Hrn::new(
            "hodei",
            "boards",
            "global",
            "acme",
            "BacklogSource",
            "src-main",
        )
        .expect("source hrn"),
    )
}

#[tokio::test]
async fn hosted_work_surfaces_follow_visibility_without_oracle() {
    let root = unique_project("hosted");
    write_task(
        &root,
        "TASK-1",
        "Visible Work",
        &[ALICE_SUBJECT],
        &["It works"],
    );
    write_task(&root, "TASK-2", "Secret Work", &[ALICE_SUBJECT], &[]);
    let project = ProjectContext::open(&root).expect("open");
    let gate_scope = {
        let (project_hrn, source_hrn) = hosted_scope_hrns();
        TrustedScope::new("acme", Some(project_hrn), source_hrn).expect("trusted scope")
    };
    let gate = Arc::new(HostedGate::new(
        Arc::new(TestAuthenticator),
        hosted_authorizer(HOSTED_POLICY),
        gate_scope.clone(),
    ));
    let state = LocalApiState::new(
        project.clone(),
        "127.0.0.1",
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    )
    .with_hosted_gate(gate);
    let app = local_router(state);

    // My Work: only the visible assigned task, never the withheld one.
    let (status, mine) =
        api_call(app.clone(), "GET", "/api/work/my-work", Some("alice"), None).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    let ids: Vec<&str> = mine["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["taskId"].as_str().expect("taskId"))
        .collect();
    assert_eq!(ids, ["TASK-1"], "{mine}");
    assert_eq!(mine["scope"]["account"], json!("acme"));
    assert_eq!(mine["scope"]["sourceId"], json!("src-main"));

    // Panels of the visible task carry no withheld identity.
    let (status, panels) = api_call(
        app.clone(),
        "GET",
        "/api/work/tasks/TASK-1/panels",
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{panels}");
    assert_eq!(panels["taskId"], json!("TASK-1"));
    let rendered = panels.to_string();
    assert!(
        !rendered.contains("TASK-2"),
        "withheld id leaked: {rendered}"
    );
    assert!(
        !rendered.contains("Secret Work"),
        "withheld title leaked: {rendered}"
    );

    // Panels of the withheld task answer like a missing task.
    let (status, withheld) = api_call(
        app.clone(),
        "GET",
        "/api/work/tasks/TASK-2/panels",
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{withheld}");
    let (status, missing) = api_call(
        app.clone(),
        "GET",
        "/api/work/tasks/TASK-9/panels",
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(withheld, missing);

    // Deep link to the withheld task also answers absent, like a
    // link to a task that does not exist.
    let (status, opened) = api_call(
        app.clone(),
        "GET",
        "/api/work/open?link=boards://acme/src-main/TASK-2",
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{opened}");
    let (status, opened_visible) = api_call(
        app.clone(),
        "GET",
        "/api/work/open?link=boards://acme/src-main/TASK-1",
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened_visible}");
    assert_eq!(opened_visible["item"]["taskId"], json!("TASK-1"));

    // A saved query executes over the executor's visible slice
    // only: its visibility grants nothing.
    let hosted_scope = hodei_boards_core::ExperienceScope {
        account: "acme".to_string(),
        project_id: Some("proj-main".to_string()),
        source_id: "src-main".to_string(),
    };
    work_experience::SavedQueryStore::for_project(&project)
        .save(&SavedQuery {
            id: "alice-open".to_string(),
            title: "Alice open".to_string(),
            owner: "alice".to_string(),
            scope: hosted_scope,
            filter: WorkFilter::default(),
        })
        .expect("save hosted query");
    let (status, execution) = api_call(
        app.clone(),
        "GET",
        "/api/work/saved-queries/alice-open/execute",
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{execution}");
    assert_eq!(execution["scopeMatches"], json!(true));
    let hit_ids: Vec<&str> = execution["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["taskId"].as_str().expect("taskId"))
        .collect();
    assert_eq!(hit_ids, ["TASK-1"], "{execution}");

    // Writes of saved queries stay closed in the hosted profile.
    let (status, refused) = api_call(
        app.clone(),
        "POST",
        "/api/work/saved-queries",
        Some("alice"),
        Some(json!({ "id": "x", "actor": "alice" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");

    // Bob (source read, no work item) sees an empty My Work.
    let (status, bob_mine) =
        api_call(app.clone(), "GET", "/api/work/my-work", Some("bob"), None).await;
    assert_eq!(status, StatusCode::OK, "{bob_mine}");
    assert!(bob_mine["items"].as_array().expect("items").is_empty());
}

// --- Federation source administration ----------------------------------

struct FakeAdapter {
    revisions: BTreeMap<String, String>,
}

#[async_trait]
impl FederationSourceAdapter for FakeAdapter {
    fn read_source(&self, source: &BacklogSource) -> Result<SourceSnapshot, ProviderFailure> {
        let revision = SourceRevision::provider_generation(
            "fake-provider",
            self.revisions
                .get(source.source_id().as_str())
                .map(String::as_str)
                .unwrap_or("gen-1"),
        )
        .map_err(|_| ProviderFailure::Unavailable)?;
        Ok(SourceSnapshot {
            revision,
            content_digest: None,
            tasks: Vec::new(),
            external_references: BTreeMap::<String, Vec<ExternalReference>>::new(),
        })
    }

    fn apply_edit(
        &self,
        _source: &BacklogSource,
        _request: &SourceMutationRequest,
    ) -> Result<SourceMutationResult, FederationError> {
        Err(FederationError::Storage)
    }
}

const FED_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
"#;

#[tokio::test]
async fn visible_sources_hosted_hides_unreadable_source() {
    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::new(InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    for id in ["src-a", "src-b"] {
        registry
            .register_source(
                &alice,
                RegisterSource {
                    source_id: SourceId::new(id).expect("source id"),
                    canonical_location: CanonicalLocation::new(format!("mem://acme/{id}"))
                        .expect("location"),
                    authority_mode: AuthorityMode::Owner,
                    capabilities: SourceCapabilities::read_write(),
                },
            )
            .expect("register source");
    }
    registry
        .register_project(
            &alice,
            RegisterProject {
                project_path: "proj".to_string(),
                name: "proj".to_string(),
                owner_source: SourceId::new("src-a").expect("id"),
                repositories: vec![],
            },
        )
        .expect("register project");

    let adapter = Arc::new(FakeAdapter {
        revisions: BTreeMap::from([
            ("src-a".to_string(), "gen-a-1".to_string()),
            ("src-b".to_string(), "gen-b-1".to_string()),
        ]),
    });
    let authorizer = hosted_authorizer(FED_POLICY);
    let federation = FederationService::new(authorizer.clone(), registry.clone(), adapter);
    let (views, withheld) =
        work_experience::visible_sources_hosted(&federation, &registry, &authorizer, &alice, 100)
            .expect("visible sources");
    assert_eq!(withheld, 1, "{views:?}");
    assert_eq!(views.len(), 1);
    let view = &views[0];
    assert_eq!(view.source_id, "src-a");
    assert!(view.visible);
    assert!(view.manageable);
    assert!(view.editable);
    assert_eq!(view.sync.status, "ok");
    assert_eq!(view.sync.revision.as_deref(), Some("gen-a-1"));
    let rendered = serde_json::to_string(&views).expect("render");
    assert!(
        !rendered.contains("src-b"),
        "unreadable source id leaked: {rendered}"
    );
}

// ---------------------------------------------------------------------------
// HDB-246: saved views per actor, CLI search parity, explicit batch and sort guard.
// ---------------------------------------------------------------------------

#[test]
fn saved_views_are_isolated_and_reopenable_per_actor() {
    let root = unique_project("hdb246-actor-views");
    write_task(&root, "TASK-1", "Alice item", &["alice"], &[]);
    write_task(&root, "TASK-2", "Bob item", &["bob"], &[]);
    let project = ProjectContext::open(&root).expect("open");

    let alice_filter = WorkFilter {
        assignee: Some("alice".to_string()),
        ..WorkFilter::default()
    };
    let bob_filter = WorkFilter {
        assignee: Some("bob".to_string()),
        ..WorkFilter::default()
    };

    // Both actors save a view with the same identifier; neither overwrites the other.
    let saved_alice = work_experience::save_query_for_actor_local(
        &project,
        "my-focus",
        "Alice Focus",
        "@Alice",
        alice_filter,
    )
    .expect("save alice view");
    assert_eq!(saved_alice.owner, "alice");

    let saved_bob = work_experience::save_query_for_actor_local(
        &project,
        "my-focus",
        "Bob Focus",
        "bob",
        bob_filter,
    )
    .expect("save bob view");
    assert_eq!(saved_bob.owner, "bob");

    let alice_list =
        work_experience::list_saved_queries_for_actor_local(&project, "alice").expect("alice list");
    assert_eq!(alice_list.len(), 1);
    assert_eq!(alice_list[0].title, "Alice Focus");

    let bob_list =
        work_experience::list_saved_queries_for_actor_local(&project, "@BOB").expect("bob list");
    assert_eq!(bob_list.len(), 1);
    assert_eq!(bob_list[0].title, "Bob Focus");

    // Reopening returns each actor's own view and matching slice.
    let alice_exec =
        work_experience::reopen_saved_query_for_actor_local(&project, "my-focus", "alice")
            .expect("reopen alice");
    assert!(alice_exec.scope_matches);
    assert_eq!(
        alice_exec
            .items
            .iter()
            .map(|entry| entry.item.task_id.as_str())
            .collect::<Vec<_>>(),
        vec!["TASK-1"]
    );

    let bob_exec =
        work_experience::reopen_saved_query_for_actor_local(&project, "my-focus", "bob")
            .expect("reopen bob");
    assert!(bob_exec.scope_matches);
    assert_eq!(
        bob_exec
            .items
            .iter()
            .map(|entry| entry.item.task_id.as_str())
            .collect::<Vec<_>>(),
        vec!["TASK-2"]
    );

    // An actor cannot reopen a view owned exclusively by another actor.
    work_experience::save_query_for_actor_local(
        &project,
        "alice-only",
        "Private",
        "alice",
        WorkFilter::default(),
    )
    .expect("save alice-only");
    let err = work_experience::reopen_saved_query_for_actor_local(&project, "alice-only", "bob")
        .expect_err("bob must not reopen alice-only view");
    assert_eq!(err, work_experience::WorkError::NotFound);

    // Empty actor is rejected.
    let invalid = work_experience::save_query_for_actor_local(
        &project,
        "bad",
        "Bad",
        "   ",
        WorkFilter::default(),
    );
    assert!(matches!(invalid, Err(work_experience::WorkError::Invalid(_))));
}

#[test]
fn saved_view_matches_cli_search_ids_and_order() {
    let root = unique_project("hdb246-cli-parity");
    write_task(&root, "TASK-1", "Unrelated documentation", &["alice"], &[]);
    write_task(&root, "TASK-2", "Auth token refresh flow", &["alice"], &[]);
    write_task(&root, "TASK-3", "Auth", &["alice"], &[]);
    let project = ProjectContext::open(&root).expect("open");

    let filter = WorkFilter {
        text: Some("auth".to_string()),
        ..WorkFilter::default()
    };
    work_experience::save_query_for_actor_local(&project, "auth-view", "Auth", "alice", filter)
        .expect("save auth view");

    let view_exec = work_experience::execute_saved_query_for_actor_with_sort_local(
        &project,
        "auth-view",
        "alice",
        work_experience::BoardSortMode::SearchRelevance,
    )
    .expect("execute sorted view");
    let view_ids: Vec<String> = view_exec
        .items
        .iter()
        .map(|entry| entry.item.task_id.clone())
        .collect();

    let cli_json = run_json(&root, &["search", "auth", "--type", "task", "--json"]);
    let cli_ids: Vec<String> = cli_json["results"]
        .as_array()
        .expect("results array")
        .iter()
        .filter_map(|row| row["data"]["id"].as_str().map(str::to_string))
        .collect();

    let parity = work_experience::compare_with_cli_search(&view_ids, &cli_ids);
    assert!(parity.matches_ids, "IDs diverged: {parity:?}");
    assert!(parity.matches_order, "order diverged: {parity:?}");
    assert_eq!(view_ids.len(), 2, "{parity:?}");
}

#[test]
fn confirmed_batch_touches_only_visible_confirmed_tasks_and_keeps_partial_rejections() {
    let root = unique_project("hdb246-batch");
    write_task(&root, "TASK-1", "Visible applied", &["alice"], &[]);
    write_task(&root, "TASK-2", "Visible rejected", &["alice"], &[]);
    write_task(&root, "TASK-3", "Visible unconfirmed", &["alice"], &[]);
    write_task(&root, "TASK-4", "Hidden selected", &["bob"], &[]);
    let project = ProjectContext::open(&root).expect("open");

    let request = work_experience::BatchSelectionRequest {
        selected_ids: vec![
            "TASK-1".to_string(),
            "TASK-2".to_string(),
            "TASK-3".to_string(),
            "TASK-4".to_string(),
        ],
        visible_ids: vec![
            "TASK-1".to_string(),
            "TASK-2".to_string(),
            "TASK-3".to_string(),
        ],
        // Confirmation explicitly includes TASK-1, TASK-2 and (mistakenly) hidden TASK-4.
        // TASK-3 is visible but omitted from confirmation.
        confirmed_ids: vec![
            "TASK-1".to_string(),
            "TASK-2".to_string(),
            "TASK-4".to_string(),
        ],
    };

    let mut touched = Vec::new();
    let report = work_experience::apply_confirmed_batch_local(&project, &request, |_proj, id| {
        touched.push(id.to_string());
        if id == "TASK-2" {
            Err(work_experience::WorkError::Invalid(
                "blocked by active lock".to_string(),
            ))
        } else {
            Ok(true)
        }
    });

    assert_eq!(
        report.visible_selected,
        vec!["TASK-1", "TASK-2", "TASK-3"]
    );
    assert_eq!(report.hidden_selected, vec!["TASK-4"]);
    assert_eq!(report.unconfirmed_visible, vec!["TASK-3"]);
    assert_eq!(report.targeted_ids, vec!["TASK-1", "TASK-2"]);
    // Hidden TASK-4 and unconfirmed TASK-3 were never touched.
    assert_eq!(touched, vec!["TASK-1", "TASK-2"]);

    // Partial rejection keeps failed selection and exact failure reason.
    assert_eq!(report.retained_selection, vec!["TASK-2"]);
    assert_eq!(report.entries[0].task_id, "TASK-1");
    assert_eq!(report.entries[0].status, "applied");
    assert_eq!(report.entries[0].reason, None);
    assert_eq!(report.entries[1].task_id, "TASK-2");
    assert_eq!(report.entries[1].status, "rejected");
    assert_eq!(
        report.entries[1].reason.as_deref(),
        Some("blocked by active lock")
    );
}

#[test]
fn automatic_board_sort_rejects_manual_reorder_without_modifying_tasks() {
    let root = unique_project("hdb246-sort-guard");
    write_task(&root, "TASK-1", "First", &["alice"], &[]);
    write_task(&root, "TASK-2", "Second", &["alice"], &[]);
    let project = ProjectContext::open(&root).expect("open");

    let task1_path = root.join("backlog/tasks/task-1 - First.md");
    let before = fs::read_to_string(&task1_path).expect("read task-1 before");
    let ordered = vec!["TASK-2".to_string(), "TASK-1".to_string()];

    for auto_mode in [
        work_experience::BoardSortMode::IdAsc,
        work_experience::BoardSortMode::StatusThenId,
        work_experience::BoardSortMode::PriorityThenId,
        work_experience::BoardSortMode::SearchRelevance,
    ] {
        let error = work_experience::reorder_task_guarded_local(
            &project,
            auto_mode,
            "TASK-2",
            "To Do",
            &ordered,
            None,
        )
        .expect_err("automatic sort must reject manual reorder");
        match error {
            work_experience::WorkError::Invalid(message) => {
                assert!(
                    message.contains(auto_mode.as_str()),
                    "missing sort name in error: {message}"
                );
            }
            other => panic!("expected Invalid error, got {other:?}"),
        }
        let after = fs::read_to_string(&task1_path).expect("read task-1 after");
        assert_eq!(after, before, "task file mutated under {auto_mode:?}");
    }

    // Manual mode allows explicit reordering.
    let outcome = work_experience::reorder_task_guarded_local(
        &project,
        work_experience::BoardSortMode::Manual,
        "TASK-2",
        "To Do",
        &ordered,
        None,
    )
    .expect("manual reorder succeeds");
    assert_eq!(outcome.updated_task.id, "TASK-2");
}
