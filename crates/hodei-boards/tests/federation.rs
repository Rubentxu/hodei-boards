//! HDB-32 (HST-04) federation integration: two sources with the same
//! visible id, partial coverage, external invalidation, owner ref
//! conflicts, index rebuild, navigation and per-source revisions.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::federation::{
    FederatedEditRequest, FederationError, FederationService, FederationSourceAdapter, IndexState,
    LocalGitSourceAdapter, SourceMutationRequest, SourceMutationResult, SourceSnapshot,
};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft};
use hodei_boards::interfaces::http::{router, HttpState};
use hodei_boards::registry::{
    RegisterProject, RegisterSource, RegisterView, RegistryService, RepositoryInput,
};
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    sha256_hex, AuthorityMode, BacklogSource, CanonicalLocation, CoverageStatus, ExternalReference,
    ProviderFailure, SourceCapabilities, SourceId, SourceRevision,
};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_hrn::Hrn;
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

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

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-b");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-b");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/JIRA-1");
"#;

const POLICY_NO_SRC_B: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;

const POLICY_READ_ONLY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-b");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/JIRA-1");
"#;

const POLICY_SOURCE_WITHOUT_ITEM: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-b");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;

const POLICY_WRITE_SOURCE_NO_TASK: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
"#;

fn authorizer(policy: &str) -> Arc<HostedAuthorizer> {
    let bundle: EffectiveBundle = PolicyBundleDraft::new("rev1", None, policy)
        .publish()
        .expect("valid bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-hdb32-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch");
    dir
}

fn project_config(name: &str, prefix: &str) -> String {
    format!(
        "project_name: \"{name}\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/bin/true\"\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: false\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"{prefix}\"\n"
    )
}

fn task_markdown(id: &str, title: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nreferences: []\n---\n\n## Description\n\n{title}.\n"
    )
}

fn run_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

struct GitFixture {
    root: PathBuf,
    task_path: PathBuf,
}

fn git_project(root: &Path, name: &str, prefix: &str, tasks: &[(&str, &str)]) -> GitFixture {
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
        "backlog/docs",
        "backlog/archive/docs",
        "backlog/decisions",
        "backlog/archive/decisions",
        "backlog/milestones",
    ] {
        fs::create_dir_all(root.join(dir)).expect("project dirs");
    }
    fs::write(
        root.join("backlog/config.yml"),
        project_config(name, prefix),
    )
    .expect("config");
    let mut first_path = root.join("backlog/tasks/placeholder.md");
    for (id, title) in tasks {
        let path = root.join(format!(
            "backlog/tasks/{} - {}.md",
            id.to_lowercase(),
            title.replace(' ', "-")
        ));
        fs::write(&path, task_markdown(id, title)).expect("task file");
        if id == &tasks[0].0 {
            first_path = path;
        }
    }
    run_git(root, &["init", "-q", "-b", "main"]);
    run_git(root, &["config", "user.name", "Hodei Test"]);
    run_git(root, &["config", "user.email", "test@example.invalid"]);
    run_git(root, &["add", "-A"]);
    run_git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    GitFixture {
        root: root.to_path_buf(),
        task_path: first_path,
    }
}

fn git_head(root: &Path) -> String {
    run_git(root, &["rev-parse", "HEAD"])
}

fn find_task_file(root: &Path, id: &str) -> PathBuf {
    let prefix = id.to_lowercase();
    let mut matches: Vec<PathBuf> = fs::read_dir(root.join("backlog/tasks"))
        .expect("tasks dir")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().to_lowercase().starts_with(&prefix))
                .unwrap_or(false)
        })
        .collect();
    matches.sort();
    matches.into_iter().next().expect("task file")
}

fn commit_external_edit(root: &Path, task_path: &Path, title: &str) {
    let content = fs::read_to_string(task_path).expect("read task");
    let updated = content
        .lines()
        .map(|line| {
            if line.starts_with("title: ") {
                format!("title: {title}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(task_path, updated).expect("write external edit");
    let relative = task_path
        .strip_prefix(root)
        .expect("relative task path")
        .to_string_lossy()
        .to_string();
    run_git(root, &["add", "--", &relative]);
    run_git(
        root,
        &["commit", "-q", "--no-verify", "-m", "feat: external edit"],
    );
}

fn source(
    id: &str,
    location: &str,
    mode: AuthorityMode,
    caps: SourceCapabilities,
) -> RegisterSource {
    RegisterSource {
        source_id: SourceId::new(id).expect("source id"),
        canonical_location: CanonicalLocation::new(location).expect("location"),
        authority_mode: mode,
        capabilities: caps,
    }
}

fn source_hrn(id: &str) -> Hrn {
    Hrn::new("hodei", "boards", "global", "acme", "BacklogSource", id).expect("source hrn")
}

fn project_hrn() -> Hrn {
    Hrn::new("hodei", "boards", "global", "acme", "Project", "proj").expect("project hrn")
}

struct RegistryFixture {
    service: Arc<RegistryService>,
}

async fn registry_with_two_git_sources(a: &GitFixture, b: &GitFixture) -> RegistryFixture {
    let store = Arc::new(InMemoryRegistryStore::new());
    let audit = Arc::new(InMemoryAuditSink::new());
    let service = Arc::new(RegistryService::new(store, audit));
    let alice = context_for("alice").await;
    service
        .register_source(
            &alice,
            source(
                "src-a",
                &format!("git+file://{}#backlog", a.root.display()),
                AuthorityMode::Owner,
                SourceCapabilities::read_write(),
            ),
        )
        .expect("register src-a");
    service
        .register_source(
            &alice,
            source(
                "src-b",
                &format!("git+file://{}#backlog", b.root.display()),
                AuthorityMode::Owner,
                SourceCapabilities::read_write(),
            ),
        )
        .expect("register src-b");
    let source_a = SourceId::new("src-a").expect("id");
    service
        .register_project(
            &alice,
            RegisterProject {
                project_path: "proj".to_string(),
                name: "Federated Project".to_string(),
                owner_source: source_a.clone(),
                repositories: vec![
                    RepositoryInput {
                        repository_path: "boards".to_string(),
                        canonical_url: CanonicalLocation::new(
                            "https://example.invalid/acme/boards.git",
                        )
                        .expect("url"),
                    },
                    RepositoryInput {
                        repository_path: "home".to_string(),
                        canonical_url: CanonicalLocation::new(
                            "https://example.invalid/acme/home.git",
                        )
                        .expect("url"),
                    },
                ],
            },
        )
        .expect("register project");
    service
        .register_view(
            &alice,
            RegisterView {
                view_path: "main-board".to_string(),
                name: "Main Board".to_string(),
                project_path: "proj".to_string(),
                source_id: source_a,
            },
        )
        .expect("register view");
    RegistryFixture { service }
}

fn app(registry: Arc<RegistryService>, federation: Arc<FederationService>) -> Router {
    let state = HttpState::new(
        Arc::new(TestAuthenticator),
        federation.authorizer(),
        registry,
    )
    .with_federation_service(federation);
    router(state)
}

async fn http_json(
    app: Router,
    method: &str,
    token: Option<&str>,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let request_body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .oneshot(builder.body(request_body).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("invalid JSON: {error}: {text}"))
}

fn provider_revision<'a>(body: &'a Value, source_id: &str) -> &'a Value {
    body["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["sourceId"] == json!(source_id))
        .unwrap_or_else(|| panic!("provider {source_id} missing in {body}"))
        .get("revision")
        .expect("provider revision")
}

#[tokio::test]
async fn ac1_two_sources_same_visible_id_have_distinct_global_ids_and_owner_edit_only_touches_owner(
) {
    let root = scratch("ac1");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "Alpha one")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation.clone());

    let (status, text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "{body}");
    let global_ids: Vec<&str> = items
        .iter()
        .map(|item| item["globalId"].as_str().expect("globalId"))
        .collect();
    assert_ne!(global_ids[0], global_ids[1]);
    assert!(global_ids.iter().all(|id| id.contains("HDB-1")));
    let source_ids: Vec<&str> = items
        .iter()
        .map(|item| item["sourceId"].as_str().expect("sourceId"))
        .collect();
    assert!(source_ids.contains(&"src-a"));
    assert!(source_ids.contains(&"src-b"));
    assert_eq!(body["atomicSnapshot"], json!(false));

    let expected_a = provider_revision(&body, "src-a").clone();
    let b_bytes = fs::read(&fixture_b.task_path).expect("b bytes");
    let b_head = git_head(&fixture_b.root);
    let a_head = git_head(&fixture_a.root);
    assert_eq!(expected_a["value"], json!(a_head));

    let (status, text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Alpha edited",
            "expectedRevision": expected_a,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let mutation = parse(&text);
    assert_eq!(mutation["sourceId"], json!("src-a"));
    assert_ne!(mutation["revision"]["value"], json!(a_head));

    let a_content =
        fs::read_to_string(find_task_file(&fixture_a.root, "HDB-1")).expect("a content");
    assert!(a_content.contains("title: Alpha edited"), "{a_content}");
    assert_eq!(
        fs::read(&fixture_b.task_path).expect("b bytes after"),
        b_bytes,
        "editing src-a must not touch src-b file"
    );
    assert_eq!(git_head(&fixture_b.root), b_head, "src-b ref must not move");
    assert_eq!(
        git_head(&fixture_a.root),
        mutation["revision"]["value"].as_str().expect("new sha")
    );

    let (status, text) = http_json(
        app,
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    let titles: Vec<&str> = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["title"].as_str().expect("title"))
        .collect();
    assert!(titles.contains(&"Alpha edited"), "{body}");
    assert!(titles.contains(&"Beta one"), "{body}");
    let _ = fs::remove_dir_all(&root);
}

struct TestAdapter {
    snapshots: Mutex<BTreeMap<String, Result<SourceSnapshot, ProviderFailure>>>,
    reads: AtomicUsize,
    writes: AtomicUsize,
}

impl TestAdapter {
    fn new() -> Self {
        Self {
            snapshots: Mutex::new(BTreeMap::new()),
            reads: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
        }
    }

    fn insert(&self, source: &Hrn, snapshot: SourceSnapshot) {
        self.snapshots
            .lock()
            .expect("snapshot lock")
            .insert(source.canonical(), Ok(snapshot));
    }

    fn fail(&self, source: &Hrn, failure: Option<ProviderFailure>) {
        let mut guard = self.snapshots.lock().expect("snapshot lock");
        match failure {
            Some(failure) => {
                guard.insert(source.canonical(), Err(failure));
            }
            None => {
                if let Some(Ok(snapshot)) = guard.get(&source.canonical()).cloned() {
                    guard.insert(source.canonical(), Ok(snapshot));
                }
            }
        }
    }
}

impl FederationSourceAdapter for TestAdapter {
    fn read_source(&self, source: &BacklogSource) -> Result<SourceSnapshot, ProviderFailure> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.snapshots
            .lock()
            .expect("snapshot lock")
            .get(&source.hrn().canonical())
            .cloned()
            .unwrap_or(Err(ProviderFailure::Unavailable))
    }

    fn apply_edit(
        &self,
        _source: &BacklogSource,
        _request: &SourceMutationRequest,
    ) -> Result<SourceMutationResult, FederationError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Err(FederationError::NotEditable("test-source".to_string()))
    }
}

fn snapshot(source_id: &str, revision: SourceRevision, tasks: &[(&str, &str)]) -> SourceSnapshot {
    let tasks = tasks
        .iter()
        .map(|(id, title)| Task {
            id: (*id).to_string(),
            title: (*title).to_string(),
            status: "To Do".to_string(),
            ..Task::default()
        })
        .collect();
    let mut external_references = BTreeMap::new();
    if source_id == "src-b" {
        external_references.insert(
            "HDB-1".to_string(),
            vec![
                ExternalReference::new("artifacts", "artifacts.reference@1", "artifact://abc")
                    .expect("reference"),
            ],
        );
    }
    SourceSnapshot {
        revision,
        content_digest: None,
        tasks,
        external_references,
    }
}

async fn registry_with_sources_ab_and_project() -> RegistryFixture {
    let store = Arc::new(InMemoryRegistryStore::new());
    let audit = Arc::new(InMemoryAuditSink::new());
    let service = Arc::new(RegistryService::new(store, audit));
    let alice = context_for("alice").await;
    for (id, mode, caps, location) in [
        (
            "src-a",
            AuthorityMode::Owner,
            SourceCapabilities::read_write(),
            "git+file:///tmp/a#backlog",
        ),
        (
            "src-b",
            AuthorityMode::Federated,
            SourceCapabilities::read_only(),
            "https://provider.invalid/b",
        ),
    ] {
        service
            .register_source(&alice, source(id, location, mode, caps))
            .expect("register source");
    }
    let source_a = SourceId::new("src-a").expect("id");
    service
        .register_project(
            &alice,
            RegisterProject {
                project_path: "proj".to_string(),
                name: "Federated Project".to_string(),
                owner_source: source_a.clone(),
                repositories: vec![RepositoryInput {
                    repository_path: "boards".to_string(),
                    canonical_url: CanonicalLocation::new(
                        "https://example.invalid/acme/boards.git",
                    )
                    .expect("url"),
                }],
            },
        )
        .expect("register project");
    service
        .register_view(
            &alice,
            RegisterView {
                view_path: "main-board".to_string(),
                name: "Main Board".to_string(),
                project_path: "proj".to_string(),
                source_id: source_a,
            },
        )
        .expect("register view");
    RegistryFixture { service }
}

#[tokio::test]
async fn ac2_failures_permission_and_limits_report_partial_or_unknown_coverage_without_false_absence(
) {
    let registry = registry_with_sources_ab_and_project().await;
    let adapter = Arc::new(TestAdapter::new());
    let git_rev = SourceRevision::git_sha("0123456789abcdef0123456789abcdef01234567", "HEAD")
        .expect("git rev");
    let provider_rev = SourceRevision::provider_generation("jira", "gen-1").expect("provider rev");
    adapter.insert(
        &source_hrn("src-a"),
        snapshot("src-a", git_rev.clone(), &[("HDB-1", "Alpha available")]),
    );
    adapter.insert(
        &source_hrn("src-b"),
        snapshot(
            "src-b",
            provider_rev.clone(),
            &[("JIRA-1", "Beta secret title")],
        ),
    );
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter.clone(),
    ));
    let router_app = app(registry.service.clone(), federation.clone());
    let alice = context_for("alice").await;

    let first = federation
        .query_json(&alice, Some(&project_hrn()), 1_000)
        .expect("initial query");
    assert_eq!(first["coverage"]["status"], json!("complete"));
    assert_eq!(first["providers"].as_array().expect("providers").len(), 2);

    for failure in [
        ProviderFailure::Unavailable,
        ProviderFailure::PermissionDenied,
        ProviderFailure::LimitExhausted,
    ] {
        adapter.fail(&source_hrn("src-b"), Some(failure));
        let (status, text) = http_json(
            router_app.clone(),
            "GET",
            Some("alice"),
            "/projects/acme/proj/federation",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let body = parse(&text);
        assert_eq!(body["coverage"]["status"], json!("partial"), "{body}");
        assert_eq!(body["coverage"]["partial"], json!(true));
        assert_eq!(body["coverage"]["failedSources"], json!(1));
        let items = body["items"].as_array().expect("items");
        assert_eq!(
            items.len(),
            1,
            "available provider result must remain: {body}"
        );
        assert_eq!(items[0]["title"], json!("Alpha available"));
        let failed = body["providers"]
            .as_array()
            .expect("providers")
            .iter()
            .find(|provider| provider["sourceId"] == json!("src-b"))
            .expect("failed provider");
        assert_eq!(failed["status"], json!(failure.as_str()));
        assert_eq!(failed["error"], json!(failure.as_str()));
        assert_eq!(
            failed["revision"]["value"],
            json!(provider_rev.value()),
            "last known provider revision is preserved on failure"
        );
        assert!(failed["freshness"]["ageSeconds"].as_u64().is_some());
        // Never report the failed provider as an empty complete source.
        assert_ne!(failed["indexState"], json!("rebuilt"));
    }

    // Source-level permission denial must not reveal the source identity or
    // its withheld titles, yet coverage must stay partial rather than absent.
    adapter.fail(&source_hrn("src-b"), None);
    let denied = Arc::new(FederationService::new(
        authorizer(POLICY_NO_SRC_B),
        registry.service.clone(),
        adapter.clone(),
    ));
    let (status, text) = http_json(
        app(registry.service.clone(), denied),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    assert_eq!(body["coverage"]["status"], json!("partial"), "{body}");
    assert_eq!(body["coverage"]["withheldSources"], json!(1));
    assert_eq!(body["items"].as_array().expect("items").len(), 1);
    assert!(
        !text.contains("src-b"),
        "denied source must stay unnamed: {text}"
    );
    assert!(
        !text.contains("Beta secret title"),
        "denied content must stay withheld: {text}"
    );
    let denied_provider = body["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["status"] == json!("permission-denied"))
        .expect("permission-denied provider");
    assert_eq!(denied_provider["sourceId"], Value::Null);
    assert_eq!(denied_provider["sourceHrn"], Value::Null);

    // When no provider can be observed, coverage is unknown, never a false
    // absence of work.
    adapter.fail(&source_hrn("src-a"), Some(ProviderFailure::Unavailable));
    adapter.fail(&source_hrn("src-b"), Some(ProviderFailure::LimitExhausted));
    let unknown = federation
        .query_json(&alice, Some(&project_hrn()), 1_500)
        .expect("unknown query");
    assert_eq!(unknown["coverage"]["status"], json!("unknown"), "{unknown}");
    assert_eq!(unknown["items"].as_array().expect("items").len(), 0);
}

#[tokio::test]
async fn ac2_withheld_item_within_readable_source_reports_partial_without_leaking_title() {
    let registry = registry_with_sources_ab_and_project().await;
    let adapter = Arc::new(TestAdapter::new());
    let git_rev = SourceRevision::git_sha("0123456789abcdef0123456789abcdef01234567", "HEAD")
        .expect("git rev");
    let provider_rev = SourceRevision::provider_generation("jira", "gen-1").expect("provider rev");
    adapter.insert(
        &source_hrn("src-a"),
        snapshot("src-a", git_rev, &[("HDB-1", "Owner task")]),
    );
    adapter.insert(
        &source_hrn("src-b"),
        snapshot("src-b", provider_rev, &[("JIRA-1", "Beta secret title")]),
    );
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY_SOURCE_WITHOUT_ITEM),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation);

    let (status, text) = http_json(
        app,
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    assert_eq!(body["coverage"]["status"], json!("partial"), "{body}");
    assert_eq!(body["coverage"]["failedSources"], json!(0));
    assert_eq!(body["coverage"]["withheldSources"], json!(0));
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["title"], json!("Owner task"));
    assert!(
        !text.contains("Beta secret title"),
        "withheld item title must not leak: {text}"
    );
    let src_b = body["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["sourceId"] == json!("src-b"))
        .expect("src-b provider");
    assert_eq!(src_b["status"], json!("ok"));
    assert_eq!(src_b["withheldItems"], json!(1));
}

#[tokio::test]
async fn ac3_external_change_invalidates_index_and_advanced_ref_conflicts_before_overwrite() {
    let root = scratch("ac3");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "Original")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Stable")]);
    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation.clone());

    let (status, first_text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_text}");
    let first = parse(&first_text);
    let old_revision = provider_revision(&first, "src-a").clone();

    let (status, second_text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second_text}");
    let second = parse(&second_text);
    let provider_a = second["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["sourceId"] == json!("src-a"))
        .expect("provider a");
    assert_eq!(provider_a["indexState"], json!("cached"));

    // External human commit invalidates the index and is incorporated.
    commit_external_edit(&fixture_a.root, &fixture_a.task_path, "Human edit");
    let (status, third_text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{third_text}");
    let third = parse(&third_text);
    let item_a = third["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["sourceId"] == json!("src-a"))
        .expect("item a");
    assert_eq!(item_a["title"], json!("Human edit"), "{third}");
    let provider_a = third["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["sourceId"] == json!("src-a"))
        .expect("provider a");
    assert_eq!(provider_a["indexState"], json!("rebuilt"));
    let human_head = git_head(&fixture_a.root);
    assert_ne!(old_revision["value"], json!(human_head));

    // A stale expected revision is a recoverable conflict before overwrite.
    let (status, conflict_text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Would overwrite",
            "expectedRevision": old_revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict_text}");
    let conflict = parse(&conflict_text);
    assert_eq!(conflict["error"], json!("ref_conflict"));
    assert_eq!(conflict["recoverable"], json!(true));
    let after_conflict =
        fs::read_to_string(find_task_file(&fixture_a.root, "HDB-1")).expect("content");
    assert!(
        after_conflict.contains("title: Human edit"),
        "{after_conflict}"
    );
    assert_eq!(git_head(&fixture_a.root), human_head);

    // Retrying with the refreshed revision advances the owner ref.
    let current_revision = provider_revision(&third, "src-a").clone();
    let (status, retry_text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Human edit plus",
            "expectedRevision": current_revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retry_text}");
    let retry = parse(&retry_text);
    assert_ne!(retry["revision"]["value"], json!(human_head));
    let retry_revision = retry["revision"].clone();
    let retry_file_revision = retry["fileRevision"].clone();
    assert!(retry_file_revision.is_string(), "{retry}");
    let final_path = find_task_file(&fixture_a.root, "HDB-1");
    let final_content = fs::read_to_string(&final_path).expect("content");
    assert!(
        final_content.contains("title: Human edit plus"),
        "{final_content}"
    );

    // An uncommitted external edit also invalidates the derived index.
    let uncommitted = fs::read_to_string(&final_path)
        .expect("content")
        .replace("title: Human edit plus", "title: Uncommitted human");
    fs::write(&final_path, uncommitted).expect("uncommitted edit");
    let (status, text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    let item_a = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["sourceId"] == json!("src-a"))
        .expect("item a");
    assert_eq!(item_a["title"], json!("Uncommitted human"));
    let fresh_file_revision = item_a["fileRevision"]
        .as_str()
        .expect("fresh file revision")
        .to_string();
    assert_ne!(
        item_a["fileRevision"], retry_file_revision,
        "uncommitted human edit must change the observed file revision"
    );

    // A caller holding the pre-edit file revision gets a recoverable conflict
    // before overwriting the uncommitted human edit.
    let retry_head = git_head(&fixture_a.root);
    let (status, stale_text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Would overwrite human",
            "expectedRevision": retry_revision,
            "expectedFileRevision": retry_file_revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_text}");
    let stale = parse(&stale_text);
    assert_eq!(stale["error"], json!("stale_file_revision"));
    assert_eq!(stale["recoverable"], json!(true));
    let preserved_path = find_task_file(&fixture_a.root, "HDB-1");
    let preserved = fs::read_to_string(&preserved_path).expect("content after stale conflict");
    assert!(
        preserved.contains("title: Uncommitted human"),
        "{preserved}"
    );
    assert_eq!(git_head(&fixture_a.root), retry_head);

    // Retrying with the refreshed file revision commits the human content
    // together with the requested change.
    let (status, retry_ok_text) = http_json(
        app,
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Uncommitted human plus",
            "expectedRevision": retry_revision,
            "expectedFileRevision": fresh_file_revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retry_ok_text}");
    let retry_ok = parse(&retry_ok_text);
    assert!(retry_ok["fileRevision"].is_string(), "{retry_ok}");
    let committed = fs::read_to_string(find_task_file(&fixture_a.root, "HDB-1"))
        .expect("content after refreshed edit");
    assert!(
        committed.contains("title: Uncommitted human plus"),
        "{committed}"
    );
    assert!(committed.contains("## Description"), "{committed}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac4_clear_and_rebuild_index_recovers_same_authorized_view_without_side_effects() {
    let root = scratch("ac4");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "Alpha one")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let web_app = app(registry.service.clone(), federation.clone());
    let alice = context_for("alice").await;

    let before = federation
        .query_json(&alice, Some(&project_hrn()), 2_000)
        .expect("initial query");
    let bytes_a = fs::read(&fixture_a.task_path).expect("a bytes");
    let bytes_b = fs::read(&fixture_b.task_path).expect("b bytes");
    let head_a = git_head(&fixture_a.root);
    let head_b = git_head(&fixture_b.root);

    federation.clear_index(&alice);
    let after = federation
        .rebuild_json(&alice, Some(&project_hrn()), 2_000)
        .expect("rebuilt query");

    assert_eq!(
        before, after,
        "rebuild must recover the same authorized view"
    );
    assert_eq!(
        fs::read(&fixture_a.task_path).expect("a bytes after"),
        bytes_a,
        "rebuild must not write task files"
    );
    assert_eq!(
        fs::read(&fixture_b.task_path).expect("b bytes after"),
        bytes_b,
        "rebuild must not write task files"
    );
    assert_eq!(
        git_head(&fixture_a.root),
        head_a,
        "rebuild must not move refs"
    );
    assert_eq!(
        git_head(&fixture_b.root),
        head_b,
        "rebuild must not move refs"
    );

    // The rebuild is also consumable through the hosted HTTP interface.
    let (status, text) = http_json(
        web_app,
        "POST",
        Some("alice"),
        "/projects/acme/proj/federation/rebuild",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let rebuilt = parse(&text);
    assert_eq!(rebuilt["atomicSnapshot"], json!(false));
    assert_eq!(rebuilt["items"].as_array().expect("items").len(), 2);
    assert_eq!(git_head(&fixture_a.root), head_a);
    assert_eq!(git_head(&fixture_b.root), head_b);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac5_navigation_distinguishes_planning_repository_code_repositories_and_views() {
    let root = scratch("ac5");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "Alpha one")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation.clone());

    let (status, text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    let navigation = body["navigation"].as_array().expect("navigation");
    let planning: Vec<&Value> = navigation
        .iter()
        .filter(|entry| entry["kind"] == json!("planning-repository"))
        .collect();
    let code: Vec<&Value> = navigation
        .iter()
        .filter(|entry| entry["kind"] == json!("code-repository"))
        .collect();
    let views: Vec<&Value> = navigation
        .iter()
        .filter(|entry| entry["kind"] == json!("board-view"))
        .collect();
    assert_eq!(planning.len(), 1, "{body}");
    assert_eq!(planning[0]["editable"], json!(true));
    assert_eq!(planning[0]["sourceId"], json!("src-a"));
    assert_eq!(code.len(), 2);
    assert!(code.iter().all(|entry| entry["editable"] == json!(false)));
    assert_eq!(views.len(), 1);
    assert_eq!(views[0]["editable"], json!(false));
    // Only planning sources appear as providers; views/code repos never do.
    assert_eq!(body["providers"].as_array().expect("providers").len(), 2);
    assert!(!text.contains("second-truth"));

    let a_bytes = fs::read(&fixture_a.task_path).expect("a bytes");
    let b_bytes = fs::read(&fixture_b.task_path).expect("b bytes");
    for target in ["main-board", "boards", "home"] {
        let (status, _) = http_json(
            app.clone(),
            "PATCH",
            Some("alice"),
            &format!("/sources/acme/{target}/items/HDB-1"),
            Some(json!({
                "title": "Should not edit a view",
                "expectedRevision": {
                    "kind": "git-sha",
                    "value": "0123456789abcdef0123456789abcdef01234567",
                    "gitRef": "HEAD"
                }
            })),
        )
        .await;
        assert!(
            status == StatusCode::NOT_FOUND || status == StatusCode::FORBIDDEN,
            "target {target} must not be editable: {status}"
        );
    }
    assert_eq!(
        fs::read(&fixture_a.task_path).expect("a bytes after"),
        a_bytes
    );
    assert_eq!(
        fs::read(&fixture_b.task_path).expect("b bytes after"),
        b_bytes
    );
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac6_response_preserves_per_source_revision_kinds_and_no_atomic_snapshot() {
    let registry = registry_with_sources_ab_and_project().await;
    let adapter = Arc::new(TestAdapter::new());
    let git_rev = SourceRevision::git_sha("0123456789abcdef0123456789abcdef01234567", "HEAD")
        .expect("git rev");
    let provider_rev = SourceRevision::provider_generation("jira", "gen-9").expect("provider rev");
    adapter.insert(
        &source_hrn("src-a"),
        snapshot("src-a", git_rev.clone(), &[("HDB-1", "Owner task")]),
    );
    adapter.insert(
        &source_hrn("src-b"),
        snapshot("src-b", provider_rev.clone(), &[("HDB-1", "Provider task")]),
    );
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter.clone(),
    ));
    let app = app(registry.service.clone(), federation.clone());

    let (status, text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    assert_eq!(body["atomicSnapshot"], json!(false));
    assert!(body.get("snapshot").is_none(), "{body}");
    assert!(body.get("revision").is_none(), "{body}");
    let git_revision = provider_revision(&body, "src-a");
    let provider_generation = provider_revision(&body, "src-b");
    assert_eq!(git_revision["kind"], json!("git-sha"));
    assert_eq!(git_revision["value"], json!(git_rev.value()));
    assert_eq!(git_revision["gitRef"], json!("HEAD"));
    assert_eq!(provider_generation["kind"], json!("provider-generation"));
    assert_eq!(provider_generation["provider"], json!("jira"));
    assert_eq!(provider_generation["value"], json!("gen-9"));
    assert!(provider_generation.get("gitRef").is_none());
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 2);
    let git_item = items
        .iter()
        .find(|item| item["sourceId"] == json!("src-a"))
        .expect("git item");
    let provider_item = items
        .iter()
        .find(|item| item["sourceId"] == json!("src-b"))
        .expect("provider item");
    assert_eq!(git_item["revision"]["kind"], json!("git-sha"));
    assert_eq!(
        provider_item["revision"]["kind"],
        json!("provider-generation")
    );
    assert_ne!(git_item["globalId"], provider_item["globalId"]);
    assert_eq!(
        provider_item["externalReferences"][0]["ownerProduct"],
        json!("artifacts")
    );
    assert_eq!(
        provider_item["externalReferences"][0]["contract"],
        json!("artifacts.reference@1")
    );

    // Provider-backed federated source never accepts edits.
    let (status, text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-b/items/HDB-1",
        Some(json!({
            "title": "No write to federated source",
            "expectedRevision": {
                "kind": "provider-generation",
                "provider": "jira",
                "value": "gen-9"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert_eq!(parse(&text)["error"], json!("not_editable"));
    assert_eq!(adapter.writes.load(Ordering::SeqCst), 0);

    assert!(adapter.reads.load(Ordering::SeqCst) >= 2);
    assert_eq!(adapter.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn federation_routes_enforce_path_authorization_and_fail_closed() {
    let registry = registry_with_sources_ab_and_project().await;
    let adapter = Arc::new(TestAdapter::new());
    let git_rev = SourceRevision::git_sha("0123456789abcdef0123456789abcdef01234567", "HEAD")
        .expect("git rev");
    let provider_rev = SourceRevision::provider_generation("jira", "gen-1").expect("provider rev");
    adapter.insert(
        &source_hrn("src-a"),
        snapshot("src-a", git_rev, &[("HDB-1", "Owner task")]),
    );
    adapter.insert(
        &source_hrn("src-b"),
        snapshot("src-b", provider_rev, &[("JIRA-1", "Beta task")]),
    );
    let read_only = app(
        registry.service.clone(),
        Arc::new(FederationService::new(
            authorizer(POLICY_READ_ONLY),
            registry.service.clone(),
            adapter.clone(),
        )),
    );

    // Missing or foreign principals fail closed on every federation route.
    let (status, _) = http_json(
        read_only.clone(),
        "GET",
        None,
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = http_json(
        read_only.clone(),
        "POST",
        None,
        "/projects/acme/proj/federation/rebuild",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = http_json(read_only.clone(), "PATCH", None, "/sources/acme/src-a/items/HDB-1", Some(json!({"title": "x", "expectedRevision": {"kind": "git-sha", "value": "0123456789abcdef0123456789abcdef01234567", "gitRef": "HEAD"}}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = http_json(
        read_only.clone(),
        "GET",
        Some("carol"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = http_json(
        read_only.clone(),
        "GET",
        Some("alice"),
        "/projects/other/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A read-only principal can query but cannot rebuild or edit.
    let (status, text) = http_json(
        read_only.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let (status, _) = http_json(
        read_only.clone(),
        "POST",
        Some("alice"),
        "/projects/acme/proj/federation/rebuild",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = http_json(read_only, "PATCH", Some("alice"), "/sources/acme/src-a/items/HDB-1", Some(json!({"title": "x", "expectedRevision": {"kind": "git-sha", "value": "0123456789abcdef0123456789abcdef01234567", "gitRef": "HEAD"}}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // WriteSource without WriteWorkItem reaches the use case, which denies
    // without revealing whether the item exists and without any effect.
    let no_task = app(
        registry.service.clone(),
        Arc::new(FederationService::new(
            authorizer(POLICY_WRITE_SOURCE_NO_TASK),
            registry.service,
            adapter.clone(),
        )),
    );
    let (status, text) = http_json(no_task, "PATCH", Some("alice"), "/sources/acme/src-a/items/HDB-1", Some(json!({"title": "x", "expectedRevision": {"kind": "git-sha", "value": "0123456789abcdef0123456789abcdef01234567", "gitRef": "HEAD"}}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
    assert_eq!(parse(&text)["error"], json!("not_found"));
    assert_eq!(adapter.writes.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn ac1_federation_read_excludes_symlinked_tasks_dir_outside_root() {
    let root = scratch("conf-read");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "InsideProbe")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    // An in-root archived item must stay useful when the active
    // tasks directory escapes the source root.
    fs::write(
        fixture_a
            .root
            .join("backlog/archive/tasks/hdb-2 - ArchivedInsideProbe.md"),
        task_markdown("HDB-2", "ArchivedInsideProbe"),
    )
    .expect("archived task");
    let outside = scratch("conf-read-out");
    fs::write(
        outside.join("hdb-1 - OutsideMarkerProbe.md"),
        task_markdown("HDB-1", "OutsideMarkerProbe"),
    )
    .expect("outside task");
    fs::remove_dir_all(fixture_a.root.join("backlog/tasks")).expect("remove tasks dir");
    std::os::unix::fs::symlink(&outside, fixture_a.root.join("backlog/tasks"))
        .expect("symlink tasks dir outside");

    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation);

    for (method, uri) in [
        ("GET", "/projects/acme/proj/federation"),
        ("POST", "/projects/acme/proj/federation/rebuild"),
    ] {
        let (status, text) = http_json(app.clone(), method, Some("alice"), uri, None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(
            !text.contains("OutsideMarkerProbe"),
            "unconfined outside task must not be served: {text}"
        );
        let body = parse(&text);
        let items = body["items"].as_array().expect("items");
        let src_a: Vec<&Value> = items
            .iter()
            .filter(|item| item["sourceId"] == json!("src-a"))
            .collect();
        assert!(
            src_a
                .iter()
                .any(|item| item["title"] == json!("ArchivedInsideProbe")),
            "in-root archived item must stay served: {body}"
        );
        assert!(
            !src_a.iter().any(|item| item["visibleId"] == json!("HDB-1")),
            "outside HDB-1 must be absent for src-a: {body}"
        );
    }
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[tokio::test]
async fn ac1_federation_edit_refuses_symlinked_task_file_outside_root_without_writing() {
    let root = scratch("conf-write");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "InsideProbe")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    let outside_file = root.join("outside-target.md");
    let outside_bytes = fs::read(&fixture_a.task_path).expect("task bytes");
    fs::write(&outside_file, &outside_bytes).expect("outside file");
    let outside_hash = sha256_hex(&outside_bytes);
    fs::remove_file(&fixture_a.task_path).expect("remove task file");
    std::os::unix::fs::symlink(&outside_file, &fixture_a.task_path)
        .expect("symlink task file outside");

    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation);

    let head = git_head(&fixture_a.root);
    let (status, text) = http_json(
        app,
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "PwnedOutsideProbe",
            "expectedRevision": {"kind": "git-sha", "value": head, "gitRef": "HEAD"},
            "expectedFileRevision": outside_hash,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
    assert_eq!(parse(&text)["error"], json!("not_found"));
    assert!(
        !text.contains(&outside_file.display().to_string()),
        "response must not leak server paths: {text}"
    );
    assert!(
        !text.contains(&fixture_a.root.display().to_string()),
        "response must not leak server paths: {text}"
    );
    let after_bytes = fs::read(&outside_file).expect("outside bytes after");
    assert_eq!(
        sha256_hex(&after_bytes),
        outside_hash,
        "outside file must be untouched"
    );
    assert!(
        !String::from_utf8_lossy(&after_bytes).contains("PwnedOutsideProbe"),
        "outside file must not be rewritten"
    );
    assert_eq!(
        git_head(&fixture_a.root),
        head,
        "refused edit must not move the owner ref"
    );
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn ac1_federation_read_serves_valid_task_through_in_root_symlinked_tasks_dir() {
    let root = scratch("conf-inside-link");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "InsideProbe")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    // Legitimate case: the tasks directory is a symlink whose
    // target stays inside the source root, and it holds a real
    // subdir symlink to another in-root subdir. The canonical
    // criterion accepts the in-root task; the flat task loader
    // ignores the subdir entry itself.
    let real_tasks = fixture_a.root.join("backlog/real-tasks");
    fs::create_dir_all(real_tasks.join("sub")).expect("real subdir");
    fs::write(
        real_tasks.join("hdb-1 - ValidInsideLinkTitle.md"),
        task_markdown("HDB-1", "ValidInsideLinkTitle"),
    )
    .expect("valid task in linked dir");
    std::os::unix::fs::symlink(real_tasks.join("sub"), real_tasks.join("linked-sub"))
        .expect("in-root subdir link");
    fs::remove_dir_all(fixture_a.root.join("backlog/tasks")).expect("remove tasks dir");
    std::os::unix::fs::symlink(&real_tasks, fixture_a.root.join("backlog/tasks"))
        .expect("symlink tasks dir inside root");

    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation);

    let (status, text) = http_json(
        app,
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    let items = body["items"].as_array().expect("items");
    assert!(
        items.iter().any(|item| {
            item["sourceId"] == json!("src-a")
                && item["visibleId"] == json!("HDB-1")
                && item["title"] == json!("ValidInsideLinkTitle")
        }),
        "valid in-root task through linked tasks dir must be served: {body}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn incomplete_index_then_owner_edit_keeps_partial_coverage_and_rebuilds_owner() {
    let root = scratch("hdb170");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "Alpha one")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    // src-b is deliberately not authorized: the index stays incomplete
    // (partial coverage, redacted provider) while src-a stays editable.
    let policy = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;
    let federation = Arc::new(FederationService::new(
        authorizer(policy),
        registry.service.clone(),
        adapter,
    ));
    let alice = context_for("alice").await;
    let a_head = git_head(&fixture_a.root);
    let b_head = git_head(&fixture_b.root);
    let b_bytes = fs::read(&fixture_b.task_path).expect("b bytes");

    let first = federation.query(&alice, None, 1_000).expect("first query");
    assert!(!first.atomic_snapshot);
    assert_eq!(first.coverage_status, CoverageStatus::Partial);
    assert_eq!(first.failed_sources, 0);
    assert_eq!(first.withheld_sources, 1);
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].source_id, "src-a");
    assert_eq!(first.items[0].visible_id, "HDB-1");
    assert_eq!(first.items[0].title, "Alpha one");
    assert_eq!(first.items[0].revision.value(), a_head.as_str());
    let observed_revision = first.items[0].revision.clone();
    let observed_file = first.items[0]
        .file_revision
        .clone()
        .expect("observed file revision");
    let provider_a = first
        .providers
        .iter()
        .find(|provider| provider.source_id.as_deref() == Some("src-a"))
        .expect("src-a provider");
    assert_eq!(provider_a.status.as_str(), "ok");
    assert_eq!(provider_a.index_state, IndexState::Rebuilt);
    let denied = first
        .providers
        .iter()
        .find(|provider| provider.source_id.is_none())
        .expect("redacted provider");
    assert_eq!(denied.status.as_str(), "permission-denied");
    assert_eq!(denied.index_state, IndexState::Unavailable);

    // The readable slice is cached even though coverage stays partial.
    let second = federation.query(&alice, None, 1_001).expect("cached query");
    assert_eq!(second.coverage_status, CoverageStatus::Partial);
    assert_eq!(second.items[0].title, "Alpha one");
    let provider_a = second
        .providers
        .iter()
        .find(|provider| provider.source_id.as_deref() == Some("src-a"))
        .expect("src-a provider");
    assert_eq!(provider_a.index_state, IndexState::Cached);

    // A stale owner revision conflicts before anything is overwritten.
    let stale = SourceRevision::git_sha("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "HEAD")
        .expect("stale revision");
    let stale_edit = federation.edit_item(
        &alice,
        FederatedEditRequest {
            source_hrn: source_hrn("src-a"),
            item_id: "HDB-1".to_string(),
            title: Some("Would overwrite".to_string()),
            status: None,
            expected_revision: stale,
            expected_file_revision: None,
        },
    );
    assert!(
        matches!(
            stale_edit,
            Err(FederationError::RefConflict {
                recoverable: true,
                ..
            })
        ),
        "{stale_edit:?}"
    );
    assert_eq!(git_head(&fixture_a.root), a_head);
    assert_eq!(git_head(&fixture_b.root), b_head);

    // An edit addressed to the withheld source is routed nowhere.
    let withheld_edit = federation.edit_item(
        &alice,
        FederatedEditRequest {
            source_hrn: source_hrn("src-b"),
            item_id: "HDB-1".to_string(),
            title: Some("Would touch beta".to_string()),
            status: None,
            expected_revision: observed_revision.clone(),
            expected_file_revision: None,
        },
    );
    assert!(
        matches!(withheld_edit, Err(FederationError::NotFound)),
        "{withheld_edit:?}"
    );
    assert_eq!(fs::read(&fixture_b.task_path).expect("b bytes"), b_bytes);
    assert_eq!(git_head(&fixture_b.root), b_head);

    // The owner edit succeeds and touches only the owner source.
    let mutation = federation
        .edit_item(
            &alice,
            FederatedEditRequest {
                source_hrn: source_hrn("src-a"),
                item_id: "HDB-1".to_string(),
                title: Some("Alpha edited".to_string()),
                status: None,
                expected_revision: observed_revision.clone(),
                expected_file_revision: Some(observed_file.clone()),
            },
        )
        .expect("owner edit");
    assert_eq!(mutation.source_id, "src-a");
    assert_eq!(mutation.global_id.visible_id(), "HDB-1");
    assert_ne!(mutation.revision, observed_revision);
    assert_eq!(
        mutation.commit.as_deref(),
        Some(mutation.revision.value()),
        "commit receipt is the new owner revision"
    );
    let new_file = mutation
        .file_revision
        .clone()
        .expect("edited file revision");
    assert_ne!(new_file, observed_file);
    assert_eq!(git_head(&fixture_a.root), mutation.revision.value());
    let a_content =
        fs::read_to_string(find_task_file(&fixture_a.root, "HDB-1")).expect("a content");
    assert!(a_content.contains("title: Alpha edited"), "{a_content}");
    assert_eq!(fs::read(&fixture_b.task_path).expect("b bytes"), b_bytes);
    assert_eq!(git_head(&fixture_b.root), b_head);

    // The owner entry was invalidated by the edit: the next query rebuilds
    // it with the new title and revision, still under partial coverage,
    // and the following one serves it from the cache again.
    let third = federation
        .query(&alice, None, 1_002)
        .expect("rebuilt query");
    assert_eq!(third.coverage_status, CoverageStatus::Partial);
    assert_eq!(third.withheld_sources, 1);
    assert_eq!(third.items.len(), 1);
    assert_eq!(third.items[0].title, "Alpha edited");
    assert_eq!(third.items[0].revision, mutation.revision);
    assert_eq!(
        third.items[0].file_revision.as_deref(),
        Some(new_file.as_str())
    );
    let provider_a = third
        .providers
        .iter()
        .find(|provider| provider.source_id.as_deref() == Some("src-a"))
        .expect("src-a provider");
    assert_eq!(provider_a.index_state, IndexState::Rebuilt);
    let fourth = federation
        .query(&alice, None, 1_003)
        .expect("recached query");
    assert_eq!(fourth.items[0].title, "Alpha edited");
    let provider_a = fourth
        .providers
        .iter()
        .find(|provider| provider.source_id.as_deref() == Some("src-a"))
        .expect("src-a provider");
    assert_eq!(provider_a.index_state, IndexState::Cached);
    let _ = fs::remove_dir_all(&root);
}
