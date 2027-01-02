//! HDB-73 (DIST-SYN1) sync journeys: double fetch without changes,
//! tombstones and cursor-after-persist, cursor jump / stale rebuild
//! without deleting local work, permission-loss purge, offline
//! status, and fetch never moving a Git HEAD or the federated index.
//! The remote is a deterministic fake at the adapter edge; local
//! projects and Git repositories live in real temporary directories.

use std::collections::{BTreeMap, BTreeSet};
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
use hodei_boards::federation::{
    FederationError, FederationService, FetchSourceAdapter, LocalGitSourceAdapter, SyncService,
};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_core::{
    AuthorityMode, BacklogSource, CanonicalLocation, CoverageStatus, FetchPage, ProviderFailure,
    RemoteEvent, SourceCapabilities, SourceId, SourceRevision, SyncCursorKey, SyncState,
};
use hodei_boards_store::local_project::{LocalProject, LocalProjectParams, NewTask};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_boards_store::sqlite::SqliteOperationStore;
use hodei_boards_store::{OperationStore, SourceProfile, SyncStore};
use hodei_hrn::Hrn;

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

const POLICY_NO_READ: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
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
        "hodei-boards-hdb73-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch");
    dir
}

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

fn sync_key(ref_name: &str) -> SyncCursorKey {
    SyncCursorKey::new("acme", source_hrn(), ref_name).expect("sync key")
}

fn rev(n: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
}

/// Deterministic fake remote: pages keyed by the `after` sequence the
/// service asks with, plus a failure switch for offline scenarios.
#[derive(Default)]
struct FakeRemote {
    pages: Mutex<BTreeMap<u64, FetchPage>>,
    calls: Mutex<Vec<u64>>,
    fail: Mutex<bool>,
}

impl FakeRemote {
    fn set_page(&self, after: u64, page: FetchPage) {
        self.pages.lock().expect("pages").insert(after, page);
    }

    fn set_fail(&self, fail: bool) {
        *self.fail.lock().expect("fail") = fail;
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
        if *self.fail.lock().expect("fail") {
            return Err(ProviderFailure::Unavailable);
        }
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

async fn registry() -> Arc<RegistryService> {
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

fn sync_store(root: &Path) -> Arc<SqliteOperationStore> {
    Arc::new(
        SqliteOperationStore::open_local(&root.join("sync").join("boards.db")).expect("sync store"),
    )
}

fn sync_service(
    policy: &str,
    registry: Arc<RegistryService>,
    remote: Arc<FakeRemote>,
    store: Arc<SqliteOperationStore>,
) -> Arc<SyncService> {
    Arc::new(SyncService::new(
        authorizer(policy),
        registry,
        remote,
        store,
    ))
}

async fn local_project(root: &Path, slug: &str, profile: SourceProfile) -> LocalProject {
    let params = LocalProjectParams {
        slug: slug.to_string(),
        source_key: source_hrn().canonical(),
        profile,
        ref_name: None,
        task_prefix: None,
        writer_id: "tester".to_string(),
    };
    LocalProject::create(root, params).expect("local project")
}

#[tokio::test]
async fn double_fetch_reapplies_nothing_tombstones_travel_and_fetch_does_not_integrate() {
    let root = scratch("double");
    let registry = registry().await;
    let remote = Arc::new(FakeRemote::default());
    let store = sync_store(&root);
    let sync = sync_service(POLICY_READ, registry.clone(), remote.clone(), store.clone());
    let alice = context_for("alice").await;

    // Local work in flight: one confirmed task under the journal.
    let project_root = root.join("data").join("projects").join("demo");
    let project = local_project(&project_root, "demo", SourceProfile::ServiceManaged).await;
    project
        .create_task(NewTask {
            title: "Local task".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("create local task");
    assert_eq!(
        project.confirmed_head().await.expect("head"),
        Some("boards:1".to_string())
    );
    let task_path = project_root.join("tasks").join("task-1.md");
    let task_bytes_before = fs::read(&task_path).expect("task bytes");

    let first_page = page(
        1,
        1,
        vec![
            RemoteEvent::upsert(1, "HDB-1", "remote-doc-1").expect("e1"),
            RemoteEvent::upsert(2, "HDB-2", "remote-doc-2").expect("e2"),
        ],
        1_000,
    );
    remote.set_page(0, first_page.clone());

    let report = sync
        .fetch(&alice, &source_hrn(), REF, 1_000)
        .await
        .expect("first fetch");
    assert_eq!(report.applied, 2);
    assert_eq!(report.cursor_before, 0);
    assert_eq!(report.cursor_after, 2);
    assert!(!report.already_up_to_date);
    assert_eq!(report.revision, Some(rev(1)));
    assert_eq!(remote.calls(), vec![0]);

    // Fetch staged but did not integrate: journal head, stored bytes
    // and local listing are exactly as before the download.
    assert_eq!(
        project.confirmed_head().await.expect("head after fetch"),
        Some("boards:1".to_string())
    );
    assert_eq!(
        fs::read(&task_path).expect("task bytes after"),
        task_bytes_before
    );
    assert_eq!(project.list_tasks().expect("list").len(), 1);

    // The cursor persisted after the events: both effects are durable.
    let key = sync_key(REF);
    let cursor = store
        .load_cursor(&key)
        .await
        .expect("cursor")
        .expect("cursor");
    assert_eq!(cursor.sequence(), 2);
    assert_eq!(cursor.revision(), Some(&rev(1)));
    assert_eq!(store.staged_events(&key).await.expect("staged").len(), 2);

    // Second download without changes (adapter replays from the base):
    // nothing is reapplied and the cursor does not move.
    remote.set_page(2, first_page);
    let replay = sync
        .fetch(&alice, &source_hrn(), REF, 1_010)
        .await
        .expect("second fetch");
    assert!(replay.already_up_to_date);
    assert_eq!(replay.applied, 0);
    assert_eq!(replay.duplicates_skipped, 2);
    assert_eq!(replay.cursor_after, 2);
    assert_eq!(store.staged_events(&key).await.expect("staged").len(), 2);

    // A deletion travels as an explicit tombstone, not as absence.
    remote.set_page(
        2,
        page(
            2,
            1,
            vec![RemoteEvent::tombstone(3, "HDB-2").expect("e3")],
            1_020,
        ),
    );
    let deletion = sync
        .fetch(&alice, &source_hrn(), REF, 1_020)
        .await
        .expect("tombstone fetch");
    assert_eq!(deletion.applied, 1);
    assert_eq!(deletion.tombstones_applied, 1);
    assert_eq!(deletion.cursor_after, 3);
    let staged = store.staged_events(&key).await.expect("staged");
    assert_eq!(staged.len(), 3);
    assert!(staged[2].kind().is_tombstone());
    assert_eq!(staged[2].item_id(), "HDB-2");

    // Status distinguishes base, observed remote, age and pending.
    let status = sync
        .status(
            &alice,
            &source_hrn(),
            REF,
            Some("boards:1".to_string()),
            0,
            1_030,
            3_600,
        )
        .await
        .expect("status");
    assert_eq!(status.base_label(), Some("boards:1"));
    assert_eq!(status.remote_observed(), Some(&rev(2)));
    assert_eq!(status.cursor_sequence(), 3);
    assert_eq!(status.age_seconds(), Some(10));
    assert_eq!(status.staged_upserts(), 2);
    assert_eq!(status.staged_tombstones(), 1);
    assert_eq!(status.state(), SyncState::Behind);
    assert_eq!(status.coverage(), CoverageStatus::Complete);
}

#[tokio::test]
async fn cursor_jump_and_stale_force_rebuild_without_deleting_local_work() {
    let root = scratch("jump");
    let registry = registry().await;
    let remote = Arc::new(FakeRemote::default());
    let store = sync_store(&root);
    let sync = sync_service(POLICY_READ, registry.clone(), remote.clone(), store.clone());
    let alice = context_for("alice").await;

    let project_root = root.join("data").join("projects").join("demo");
    let project = local_project(&project_root, "demo", SourceProfile::ServiceManaged).await;
    project
        .create_task(NewTask {
            title: "Local work".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("create local task");
    let task_path = project_root.join("tasks").join("task-1.md");
    let task_bytes_before = fs::read(&task_path).expect("task bytes");

    remote.set_page(
        0,
        page(
            1,
            1,
            vec![
                RemoteEvent::upsert(1, "HDB-1", "remote-1").expect("e1"),
                RemoteEvent::upsert(2, "HDB-2", "remote-2").expect("e2"),
            ],
            1_000,
        ),
    );
    sync.fetch(&alice, &source_hrn(), REF, 1_000)
        .await
        .expect("initial fetch");

    // A stale observation is reported as stale, never as complete.
    let stale = sync
        .status(
            &alice,
            &source_hrn(),
            REF,
            Some("boards:1".into()),
            0,
            1_000 + 7_200,
            3_600,
        )
        .await
        .expect("stale status");
    assert_eq!(stale.state(), SyncState::Stale);
    assert_eq!(stale.coverage(), CoverageStatus::Partial);

    // History jump: the retained window now starts at sequence 10.
    remote.set_page(
        2,
        page(
            9,
            10,
            vec![
                RemoteEvent::upsert(10, "HDB-9", "remote-10").expect("e10"),
                RemoteEvent::upsert(11, "HDB-10", "remote-11").expect("e11"),
            ],
            2_000,
        ),
    );
    let jumped = sync
        .fetch(&alice, &source_hrn(), REF, 2_000)
        .await
        .expect("jumped fetch");
    assert!(jumped.needs_rebuild);
    assert_eq!(jumped.applied, 0);
    assert_eq!(jumped.cursor_before, 2);
    assert_eq!(jumped.cursor_after, 2);
    assert_eq!(jumped.coverage, CoverageStatus::Partial);

    // The pre-jump staged replica survives; local work is untouched.
    let key = sync_key(REF);
    let staged = store.staged_events(&key).await.expect("staged after jump");
    assert_eq!(staged.len(), 2);
    assert_eq!(staged[0].sequence(), 1);
    assert_eq!(
        project.confirmed_head().await.expect("head after jump"),
        Some("boards:1".to_string())
    );
    assert_eq!(
        fs::read(&task_path).expect("task bytes after jump"),
        task_bytes_before
    );

    let gap_status = sync
        .status(
            &alice,
            &source_hrn(),
            REF,
            Some("boards:1".into()),
            0,
            2_010,
            3_600,
        )
        .await
        .expect("gap status");
    assert_eq!(gap_status.state(), SyncState::NeedsRebuild);
    assert_eq!(gap_status.coverage(), CoverageStatus::Partial);

    // Authorized rebuild replaces only the staged replica/window.
    remote.set_page(
        0,
        page(
            9,
            10,
            vec![
                RemoteEvent::upsert(10, "HDB-9", "remote-10").expect("e10"),
                RemoteEvent::upsert(11, "HDB-10", "remote-11").expect("e11"),
                RemoteEvent::tombstone(12, "HDB-1").expect("e12"),
            ],
            2_020,
        ),
    );
    let rebuilt = sync
        .rebuild(&alice, &source_hrn(), REF, 2_020)
        .await
        .expect("rebuild");
    assert_eq!(rebuilt.applied, 3);
    assert_eq!(rebuilt.tombstones_applied, 1);
    assert_eq!(rebuilt.cursor_before, 2);
    assert_eq!(rebuilt.cursor_after, 12);
    assert!(!rebuilt.needs_rebuild);
    let staged = store
        .staged_events(&key)
        .await
        .expect("staged after rebuild");
    assert_eq!(
        staged
            .iter()
            .map(|event| event.sequence())
            .collect::<Vec<_>>(),
        vec![10, 11, 12]
    );
    // Local work survived the rebuild byte for byte.
    assert_eq!(
        project.confirmed_head().await.expect("head after rebuild"),
        Some("boards:1".to_string())
    );
    assert_eq!(
        fs::read(&task_path).expect("task bytes after rebuild"),
        task_bytes_before
    );
    assert_eq!(project.list_tasks().expect("list after rebuild").len(), 1);

    // Internal gap on a second ref: only the contiguous prefix lands.
    let other_ref = "refs/heads/feature";
    remote.set_page(
        0,
        page(
            3,
            1,
            vec![
                RemoteEvent::upsert(1, "HDB-1", "f-1").expect("f1"),
                RemoteEvent::upsert(3, "HDB-3", "f-3").expect("f3"),
            ],
            3_000,
        ),
    );
    let prefix_report = sync
        .fetch(&alice, &source_hrn(), other_ref, 3_000)
        .await
        .expect("prefix fetch");
    assert!(prefix_report.needs_rebuild);
    assert_eq!(prefix_report.applied, 1);
    assert_eq!(prefix_report.cursor_after, 1);
    let other_key = sync_key(other_ref);
    assert_eq!(
        store
            .staged_events(&other_key)
            .await
            .expect("other staged")
            .len(),
        1
    );
}

#[tokio::test]
async fn permission_change_purges_staged_views_and_status_works_without_network() {
    let root = scratch("perms");
    let registry = registry().await;
    let remote = Arc::new(FakeRemote::default());
    let store = sync_store(&root);
    let sync = sync_service(POLICY_READ, registry.clone(), remote.clone(), store.clone());
    let alice = context_for("alice").await;

    let project_root = root.join("data").join("projects").join("demo");
    let project = local_project(&project_root, "demo", SourceProfile::ServiceManaged).await;
    project
        .create_task(NewTask {
            title: "Local work".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("create local task");

    // An external-remote project with one prepared (pending) operation.
    let ext_root = root.join("data").join("projects").join("ext");
    let ext = local_project(&ext_root, "ext", SourceProfile::ExternalRemote).await;
    ext.create_task(NewTask {
        title: "Pending work".to_string(),
        ..NewTask::default()
    })
    .await
    .expect("create pending task");
    let ext_authority = ext.authority();
    let pending_local = ext
        .operation_store()
        .unresolved(&ext_authority.source_key, &ext_authority.ref_name)
        .await
        .expect("unresolved");
    assert_eq!(pending_local.len(), 1);

    remote.set_page(
        0,
        page(
            1,
            1,
            vec![RemoteEvent::upsert(1, "HDB-1", "remote-1").expect("e1")],
            1_000,
        ),
    );
    sync.fetch(&alice, &source_hrn(), REF, 1_000)
        .await
        .expect("fetch before revocation");

    // Offline: the adapter fails, status still answers from disk and
    // distinguishes base, observed remote, age and pending counts.
    remote.set_fail(true);
    let calls_before = remote.calls().len();
    let offline = sync
        .status(
            &alice,
            &source_hrn(),
            REF,
            Some("boards:1".to_string()),
            pending_local.len(),
            1_050,
            3_600,
        )
        .await
        .expect("offline status");
    assert_eq!(
        remote.calls().len(),
        calls_before,
        "status must not call the adapter"
    );
    assert_eq!(offline.base_label(), Some("boards:1"));
    assert_eq!(offline.remote_observed(), Some(&rev(1)));
    assert_eq!(offline.age_seconds(), Some(50));
    assert_eq!(offline.pending_local(), 1);
    assert_eq!(offline.staged_upserts(), 1);
    assert_eq!(offline.state(), SyncState::Behind);

    // Fetch under a failing adapter leaves the cursor unmoved.
    let failed = sync.fetch(&alice, &source_hrn(), REF, 1_060).await;
    assert!(matches!(failed, Err(FederationError::Provider(_))));
    let key = sync_key(REF);
    assert_eq!(
        store
            .load_cursor(&key)
            .await
            .expect("cursor")
            .expect("cursor")
            .sequence(),
        1
    );

    // Permission change: a policy without ReadSource purges the views.
    remote.set_fail(false);
    let revoked = sync_service(
        POLICY_NO_READ,
        registry.clone(),
        remote.clone(),
        store.clone(),
    );
    let denied = revoked
        .status(
            &alice,
            &source_hrn(),
            REF,
            Some("boards:1".to_string()),
            0,
            1_100,
            3_600,
        )
        .await
        .expect("denied status");
    assert_eq!(denied.state(), SyncState::PermissionDenied);
    assert_eq!(denied.coverage(), CoverageStatus::Unknown);
    assert_eq!(denied.remote_observed(), None);
    assert_eq!(denied.staged_upserts(), 0);
    assert!(store
        .load_cursor(&key)
        .await
        .expect("cursor purged")
        .is_none());
    assert!(store
        .staged_events(&key)
        .await
        .expect("staged purged")
        .is_empty());

    // Fetch after revocation is refused redacted and stays purged.
    let refused = revoked.fetch(&alice, &source_hrn(), REF, 1_110).await;
    assert!(matches!(refused, Err(FederationError::NotFound)));
    assert!(store
        .load_cursor(&key)
        .await
        .expect("cursor still purged")
        .is_none());

    // Local work was never deleted by the purge.
    assert_eq!(
        project.confirmed_head().await.expect("head after purge"),
        Some("boards:1".to_string())
    );
    assert_eq!(project.list_tasks().expect("list after purge").len(), 1);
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

#[tokio::test]
async fn fetch_does_not_move_git_head_or_federated_index() {
    let root = scratch("githead");
    let repo = root.join("repo");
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
        fs::create_dir_all(repo.join(dir)).expect("project dirs");
    }
    fs::write(
        repo.join("backlog/config.yml"),
        "project_name: \"Alpha\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/bin/true\"\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: false\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"HDB\"\n",
    )
    .expect("config");
    fs::write(
        repo.join("backlog/tasks/hdb-1-alpha-one.md"),
        "---\nid: HDB-1\ntitle: Alpha one\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nreferences: []\n---\n\n## Description\n\nAlpha one.\n",
    )
    .expect("task file");
    run_git(&repo, &["init", "-q", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Hodei Test"]);
    run_git(&repo, &["config", "user.email", "test@example.invalid"]);
    run_git(&repo, &["add", "-A"]);
    run_git(
        &repo,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    let head_before = run_git(&repo, &["rev-parse", "HEAD"]);

    let registry = registry().await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn(), &repo);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY_READ),
        registry.clone(),
        adapter,
    ));
    let alice = context_for("alice").await;
    let before = federation.query(&alice, None, 1_000).expect("query before");
    assert_eq!(before.items.len(), 1);
    let provider_before = before
        .providers
        .iter()
        .find(|provider| provider.source_id.as_deref() == Some("src-a"))
        .expect("provider")
        .revision
        .clone()
        .expect("provider revision");
    assert_eq!(provider_before.value(), head_before.as_str());

    // A background fetch stages remote novelties elsewhere; the Git
    // HEAD and the federated index observe exactly the same revision
    // and items afterwards (an earlier edit expectation still holds).
    let remote = Arc::new(FakeRemote::default());
    remote.set_page(
        0,
        page(
            5,
            1,
            vec![RemoteEvent::upsert(1, "HDB-1", "remote-doc").expect("e1")],
            1_000,
        ),
    );
    let store = sync_store(&root);
    let sync = sync_service(POLICY_READ, registry.clone(), remote, store);
    let report = sync
        .fetch(&alice, &source_hrn(), REF, 1_000)
        .await
        .expect("fetch");
    assert_eq!(report.applied, 1);

    assert_eq!(run_git(&repo, &["rev-parse", "HEAD"]), head_before);
    let after = federation.query(&alice, None, 1_010).expect("query after");
    assert_eq!(after.items.len(), 1);
    assert_eq!(after.items[0].title, "Alpha one");
    assert_eq!(after.items[0].revision, provider_before);
    let seen: BTreeSet<&str> = after.items.iter().map(|_| "seen").collect();
    assert_eq!(seen.len(), 1);
}

#[tokio::test]
async fn up_to_date_fetch_preserves_prior_gap_until_rebuild() {
    let root = scratch("gap-preserved");
    let registry = registry().await;
    let remote = Arc::new(FakeRemote::default());
    let store = sync_store(&root);
    let sync = sync_service(POLICY_READ, registry.clone(), remote.clone(), store.clone());
    let alice = context_for("alice").await;

    remote.set_page(
        0,
        page(
            1,
            1,
            vec![
                RemoteEvent::upsert(1, "HDB-1", "remote-1").expect("e1"),
                RemoteEvent::upsert(2, "HDB-2", "remote-2").expect("e2"),
            ],
            1_000,
        ),
    );
    sync.fetch(&alice, &source_hrn(), REF, 1_000)
        .await
        .expect("initial fetch");

    // Observe a history jump: gap flag set, cursor stays at 2.
    remote.set_page(
        2,
        page(
            9,
            10,
            vec![RemoteEvent::upsert(10, "HDB-9", "remote-10").expect("e10")],
            2_000,
        ),
    );
    let jumped = sync
        .fetch(&alice, &source_hrn(), REF, 2_000)
        .await
        .expect("jumped fetch");
    assert!(jumped.needs_rebuild);
    assert_eq!(jumped.cursor_after, 2);

    // A later page with nothing fresh must not clear the gap flag:
    // no rebuild happened, so the gap is still unhealed.
    remote.set_page(
        2,
        page(
            1,
            1,
            vec![
                RemoteEvent::upsert(1, "HDB-1", "remote-1").expect("e1 replay"),
                RemoteEvent::upsert(2, "HDB-2", "remote-2").expect("e2 replay"),
            ],
            2_010,
        ),
    );
    let replay = sync
        .fetch(&alice, &source_hrn(), REF, 2_010)
        .await
        .expect("up-to-date fetch after gap");
    assert!(replay.already_up_to_date);
    assert_eq!(replay.duplicates_skipped, 2);
    assert_eq!(replay.cursor_after, 2);
    assert!(
        replay.needs_rebuild,
        "report must keep the preserved gap flag"
    );
    assert_eq!(replay.coverage, CoverageStatus::Partial);

    let key = sync_key(REF);
    let cursor = store
        .load_cursor(&key)
        .await
        .expect("cursor")
        .expect("cursor exists");
    assert_eq!(cursor.sequence(), 2);
    assert!(
        cursor.needs_rebuild(),
        "persisted cursor must keep the gap flag"
    );

    let status = sync
        .status(&alice, &source_hrn(), REF, None, 0, 2_020, 3_600)
        .await
        .expect("status after preserved gap");
    assert_eq!(status.state(), SyncState::NeedsRebuild);
    assert_eq!(status.coverage(), CoverageStatus::Partial);
}

#[tokio::test]
async fn incomplete_rebuild_report_matches_persisted_cursor() {
    let root = scratch("rebuild-incomplete");
    let registry = registry().await;
    let remote = Arc::new(FakeRemote::default());
    let store = sync_store(&root);
    let sync = sync_service(POLICY_READ, registry.clone(), remote.clone(), store.clone());
    let alice = context_for("alice").await;

    remote.set_page(
        0,
        page(
            1,
            1,
            vec![RemoteEvent::upsert(1, "HDB-1", "remote-1").expect("e1")],
            1_000,
        ),
    );
    sync.fetch(&alice, &source_hrn(), REF, 1_000)
        .await
        .expect("initial fetch");

    // Rebuild from an incomplete snapshot: report and persisted
    // cursor must agree that a rebuild is still required.
    remote.set_page(
        0,
        FetchPage::new(
            rev(8),
            None,
            5,
            vec![
                RemoteEvent::upsert(5, "HDB-5", "remote-5").expect("e5"),
                RemoteEvent::tombstone(6, "HDB-1").expect("e6"),
            ],
            false,
            3_000,
        )
        .expect("incomplete page"),
    );
    let rebuilt = sync
        .rebuild(&alice, &source_hrn(), REF, 3_000)
        .await
        .expect("incomplete rebuild");
    assert_eq!(rebuilt.applied, 2);
    assert_eq!(rebuilt.tombstones_applied, 1);
    assert_eq!(rebuilt.cursor_after, 6);
    assert_eq!(rebuilt.coverage, CoverageStatus::Partial);
    assert!(
        rebuilt.needs_rebuild,
        "report must reflect the persisted flag"
    );

    let key = sync_key(REF);
    let cursor = store
        .load_cursor(&key)
        .await
        .expect("cursor")
        .expect("cursor exists");
    assert_eq!(cursor.sequence(), 6);
    assert!(
        cursor.needs_rebuild(),
        "persisted cursor must keep the flag"
    );
    assert!(!cursor.last_page_complete());
    assert_eq!(rebuilt.needs_rebuild, cursor.needs_rebuild());

    let status = sync
        .status(&alice, &source_hrn(), REF, None, 0, 3_010, 3_600)
        .await
        .expect("status after incomplete rebuild");
    assert_eq!(status.state(), SyncState::NeedsRebuild);
    assert_eq!(status.coverage(), CoverageStatus::Partial);
}
