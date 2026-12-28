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

#[path = "federation/edit.rs"]
mod edit;
#[path = "federation/read.rs"]
mod read;
