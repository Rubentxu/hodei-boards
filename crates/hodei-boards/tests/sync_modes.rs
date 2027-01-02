//! HDB-77 (DIST-SYN5) journeys: the four sync modes over the
//! SYN1 staging, SYN3 merge and publication primitives. Offline
//! and unordered manual never open the network (the fake adapter
//! counts zero calls), assisted publishes exclusively its
//! allow-list, automatic respects the source policy, retains
//! conflicts and gates accept/delete/change-criteria behind
//! specific grants, dry runs write nothing at all, and batch
//! `--all` returns one isolated result per project.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::federation::{FetchSourceAdapter, SyncService};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards::task_changes::{
    local_binding, preview_changes, sync_changes, sync_projects, ChangeEdit, PreloadedClaims,
    PreviewItemRequest, SyncProjectJob,
};
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    sha256_hex, AuthorityMode, BacklogSource, CanonicalLocation, DecisionAuthority, FetchPage,
    ProviderFailure, RemoteEvent, SourceCapabilities, SourceId, SourceRevision, SourceSyncPolicy,
    SyncCursorKey, SyncInvocation, SyncMode, SyncPolicy,
};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_boards_store::sqlite::SqliteOperationStore;
use hodei_boards_store::SyncStore;
use hodei_hrn::Hrn;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const NOW: i64 = 1_800_000_000;

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb77-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Sync Mode Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n\n## Acceptance Criteria\n\n- [ ] criterion one\n- [ ] criterion two\n\n## Comments\n\n<!-- COMMENTS:BEGIN -->\nauthor: alice\ncreated: 2026-01-02 10:00\n---\nbase note\n---\n<!-- COMMENTS:END -->\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn project(root: &Path) -> ProjectContext {
    ProjectContext::open(root).expect("project")
}

fn binding(root: &Path) -> hodei_boards_core::ProposalBinding {
    local_binding(&project(root), "alice")
}

fn load(root: &Path, id: &str) -> Task {
    task::load_tasks(&project(root))
        .expect("load tasks")
        .into_iter()
        .find(|candidate| candidate.id == id)
        .expect("task present")
}

fn preview(root: &Path, items: Vec<(String, ChangeEdit)>) -> String {
    let requests: Vec<PreviewItemRequest> = items
        .into_iter()
        .map(|(task_id, edit)| PreviewItemRequest { task_id, edit })
        .collect();
    let value = preview_changes(
        &project(root),
        &binding(root),
        &requests,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("preview");
    value["token"].as_str().expect("token").to_string()
}

fn remote_edit(root: &Path, id: &str, input: EditTaskInput) {
    edit_task(&project(root), id, input).expect("remote edit");
}

fn item<'a>(value: &'a Value, task_id: &str) -> &'a Value {
    value["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|entry| entry["taskId"] == task_id)
        .unwrap_or_else(|| panic!("no item for {task_id}: {value}"))
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, prefix: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).expect("read dir").flatten() {
            let path = entry.path();
            let relative = path
                .strip_prefix(prefix)
                .expect("relative")
                .display()
                .to_string();
            if path.is_dir() {
                walk(&path, prefix, out);
            } else {
                let bytes = fs::read(&path).expect("read file");
                out.insert(relative, sha256_hex(&bytes));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn run_sync(root: &Path, token: &str, staged: &[RemoteEvent], policy: &SyncPolicy) -> Value {
    sync_changes(
        &project(root),
        token,
        &binding(root),
        staged,
        &PreloadedClaims::new(),
        NOW,
        policy,
        None,
    )
    .expect("sync")
}

// --- Federation fetch gates: the adapter call count is the proof. ---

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
        match credentials {
            Credentials::Bearer(token) if token.as_str() == "alice" => {
                Ok(claims("acme", "User", "alice"))
            }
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

const POLICY_READ: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;

fn source_hrn() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-a",
    )
    .expect("source hrn")
}

const REF: &str = "refs/heads/main";

fn rev(n: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
}

#[derive(Default)]
struct FakeRemote {
    pages: Mutex<BTreeMap<u64, FetchPage>>,
    calls: Mutex<Vec<u64>>,
}

impl FakeRemote {
    fn set_page(&self, after: u64, page: FetchPage) {
        self.pages.lock().expect("pages").insert(after, page);
    }

    fn calls(&self) -> Vec<u64> {
        self.calls.lock().expect("calls").clone()
    }
}

#[async_trait]
impl FetchSourceAdapter for FakeRemote {
    async fn fetch_events(
        &self,
        _source: &BacklogSource,
        _ref_name: &str,
        after_sequence: u64,
    ) -> Result<FetchPage, ProviderFailure> {
        self.calls.lock().expect("calls").push(after_sequence);
        self.pages
            .lock()
            .expect("pages")
            .get(&after_sequence)
            .cloned()
            .ok_or(ProviderFailure::Unavailable)
    }
}

fn page(revision: u64, earliest: u64, events: Vec<RemoteEvent>, observed_at: i64) -> FetchPage {
    FetchPage::new(rev(revision), None, earliest, events, true, observed_at).expect("page")
}

async fn registry_with_source() -> Arc<RegistryService> {
    let store = Arc::new(InMemoryRegistryStore::new());
    let audit = Arc::new(InMemoryAuditSink::new());
    let service = Arc::new(RegistryService::new(store, audit));
    let alice = context_for("alice").await;
    service
        .register_source(
            &alice,
            RegisterSource {
                source_id: SourceId::new("src-a").expect("source id"),
                canonical_location: CanonicalLocation::new("git+file:///srv/src-a#backlog")
                    .expect("location"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("register source");
    service
        .register_project(
            &alice,
            RegisterProject {
                project_path: "proj".to_string(),
                name: "Sync Project".to_string(),
                owner_source: SourceId::new("src-a").expect("owner id"),
                repositories: vec![],
            },
        )
        .expect("register project");
    service
}

// --- CLI journeys through the real binary. ---

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command.env_remove("BACKLOG_CWD");
    command.env_remove("HODEI_BOARDS_WORKSPACE_FILE");
    command.env_remove("HODEI_BOARDS_ASSOCIATION_FILE");
    command
}

fn run_cli(cwd: &Path, args: &[&str]) -> (bool, String, String) {
    let output = binary()
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run binary");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[path = "sync_modes/failures.rs"]
mod failures;
#[path = "sync_modes/modes.rs"]
mod modes;
#[path = "sync_modes/selection.rs"]
mod selection;
