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

#[test]
fn ac1_manual_background_skips_and_explicit_order_publishes() {
    let root = unique_project("manual");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );

    let background =
        SyncPolicy::new(SyncMode::Manual).with_invocation(SyncInvocation::BackgroundEvent);
    let skipped = run_sync(&root, &token, &[], &background);
    let entry = item(&skipped, "TASK-1");
    assert_eq!(
        entry["disposition"],
        json!("skipped-manual-order"),
        "{skipped}"
    );
    assert_eq!(entry["reason"], json!("manual-requires-explicit-order"));
    assert!(skipped["published"].is_null(), "{skipped}");
    let (task, _) = (load(&root, "TASK-1"), ());
    assert_eq!(task.title, "Alpha", "nothing synced without an order");

    let ordered = SyncPolicy::new(SyncMode::Manual);
    let report = run_sync(&root, &token, &[], &ordered);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("publish"),
        "{report}"
    );
    assert_eq!(report["published"]["confirmed"], json!(1), "{report}");
    let merged = load(&root, "TASK-1");
    assert_eq!(merged.title, "Beta");
    assert_eq!(merged.status, "In Progress");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac1_offline_preview_is_provisional_and_writes_nothing() {
    let root = unique_project("offline");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    let before = snapshot_tree(&root);

    let report = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Offline));
    assert_eq!(report["provisional"], json!(true), "{report}");
    assert_eq!(report["dryRun"], json!(false));
    let entry = item(&report, "TASK-1");
    assert_eq!(entry["outcome"], json!("converged"));
    assert_eq!(entry["disposition"], json!("preview-only"));
    assert_eq!(entry["reason"], json!("offline"));
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(snapshot_tree(&root), before, "offline wrote a byte");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac1_assisted_publishes_exclusively_the_allow_listed() {
    let root = unique_project("assisted");
    write_task(&root, "TASK-1", "One");
    write_task(&root, "TASK-2", "Two");
    let token = preview(
        &root,
        vec![
            (
                "TASK-1".to_string(),
                ChangeEdit {
                    title: Some("One Local".to_string()),
                    ..ChangeEdit::default()
                },
            ),
            (
                "TASK-2".to_string(),
                ChangeEdit {
                    title: Some("Two Local".to_string()),
                    ..ChangeEdit::default()
                },
            ),
        ],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );

    let policy = SyncPolicy::new(SyncMode::Assisted).with_allow("TASK-2");
    let report = run_sync(&root, &token, &[], &policy);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("hold-not-listed"),
        "{report}"
    );
    assert_eq!(item(&report, "TASK-1")["allowListed"], json!(false));
    assert_eq!(
        item(&report, "TASK-2")["disposition"],
        json!("publish"),
        "{report}"
    );
    assert_eq!(report["published"]["confirmed"], json!(1), "{report}");
    // The unlisted task keeps exactly its remote state.
    let one = load(&root, "TASK-1");
    assert_eq!(one.title, "One");
    assert_eq!(one.status, "In Progress");
    assert_eq!(load(&root, "TASK-2").title, "Two Local");
    let _ = fs::remove_dir_all(&root);

    // An empty assisted list publishes nothing at all.
    let root = unique_project("assisted-empty");
    write_task(&root, "TASK-1", "One");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("One Local".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    let report = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Assisted));
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("hold-not-listed"),
        "{report}"
    );
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(load(&root, "TASK-1").title, "One");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_automatic_requires_specific_grant_for_acceptance() {
    let root = unique_project("accept");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                check_acceptance_criteria: vec![1],
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            title: Some("Remote Title".to_string()),
            ..EditTaskInput::default()
        },
    );

    let held = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Automatic));
    let entry = item(&held, "TASK-1");
    assert_eq!(entry["disposition"], json!("hold-sensitive"), "{held}");
    assert_eq!(
        entry["missingAuthority"],
        json!(["accept-criteria"]),
        "{held}"
    );
    assert!(held["published"].is_null(), "{held}");
    let current = load(&root, "TASK-1");
    assert!(
        !current.acceptance_criteria_items[0].checked,
        "acceptance held back"
    );
    assert_eq!(current.title, "Remote Title");

    let granted = SyncPolicy::new(SyncMode::Automatic)
        .with_decisions(DecisionAuthority::none().grant_accept_criteria());
    let report = run_sync(&root, &token, &[], &granted);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("publish"),
        "{report}"
    );
    let merged = load(&root, "TASK-1");
    assert!(merged.acceptance_criteria_items[0].checked);
    assert_eq!(merged.title, "Remote Title");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_automatic_requires_specific_grant_for_changing_criteria() {
    let root = unique_project("change-criteria");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                add_acceptance_criteria: vec!["new criterion".to_string()],
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );

    let held = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Automatic));
    let entry = item(&held, "TASK-1");
    assert_eq!(entry["disposition"], json!("hold-sensitive"), "{held}");
    assert_eq!(
        entry["missingAuthority"],
        json!(["change-criteria"]),
        "{held}"
    );
    assert_eq!(load(&root, "TASK-1").acceptance_criteria_items.len(), 2);

    let granted = SyncPolicy::new(SyncMode::Automatic)
        .with_decisions(DecisionAuthority::none().grant_change_criteria());
    let report = run_sync(&root, &token, &[], &granted);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("publish"),
        "{report}"
    );
    let merged = load(&root, "TASK-1");
    assert_eq!(merged.acceptance_criteria_items.len(), 3);
    assert_eq!(merged.acceptance_criteria_items[2].text, "new criterion");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_automatic_requires_specific_grant_for_deletion() {
    let root = unique_project("delete");
    write_task(&root, "TASK-1", "Alpha");
    // Empty local edit: the candidate equals the base, so the
    // staged tombstone converges to a deletion.
    let token = preview(&root, vec![("TASK-1".to_string(), ChangeEdit::default())]);
    let staged = vec![RemoteEvent::tombstone(1, "TASK-1").expect("tombstone")];

    let held = run_sync(
        &root,
        &token,
        &staged,
        &SyncPolicy::new(SyncMode::Automatic),
    );
    let entry = item(&held, "TASK-1");
    assert_eq!(entry["outcome"], json!("deleted"), "{held}");
    assert_eq!(entry["disposition"], json!("hold-sensitive"), "{held}");
    assert_eq!(entry["missingAuthority"], json!(["delete"]), "{held}");
    assert_eq!(held["deletionsApplied"], json!([]), "{held}");
    assert_eq!(
        load(&root, "TASK-1").title,
        "Alpha",
        "file preserved without grant"
    );

    let granted = SyncPolicy::new(SyncMode::Automatic)
        .with_decisions(DecisionAuthority::none().grant_delete());
    let report = run_sync(&root, &token, &staged, &granted);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("publish"),
        "{report}"
    );
    assert_eq!(report["deletionsApplied"], json!(["TASK-1"]), "{report}");
    let remaining = task::load_tasks(&project(&root)).expect("load after delete");
    assert!(
        remaining.iter().all(|task| task.id != "TASK-1"),
        "task deleted with grant"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_automatic_respects_source_policy_and_retains_conflicts() {
    // Source policy: a federated (not owned) source never publishes,
    // even with every specific grant present.
    let root = unique_project("source-policy");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    let federated = SyncPolicy::new(SyncMode::Automatic)
        .with_source(SourceSyncPolicy::new(true, true, false))
        .with_decisions(
            DecisionAuthority::none()
                .grant_accept_criteria()
                .grant_delete()
                .grant_change_criteria(),
        );
    let report = run_sync(&root, &token, &[], &federated);
    let entry = item(&report, "TASK-1");
    assert_eq!(entry["disposition"], json!("preview-only"), "{report}");
    assert_eq!(entry["reason"], json!("source-read-only"), "{report}");
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(load(&root, "TASK-1").title, "Alpha");
    let _ = fs::remove_dir_all(&root);

    // Conflicts: retained with the candidate preserved, nothing
    // published, the remote state untouched.
    let root = unique_project("conflict");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            title: Some("Gamma".to_string()),
            ..EditTaskInput::default()
        },
    );
    let report = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Automatic));
    let entry = item(&report, "TASK-1");
    assert_eq!(entry["outcome"], json!("conflicted"), "{report}");
    assert_eq!(entry["disposition"], json!("conflict-retained"), "{report}");
    assert_eq!(entry["preservedCandidate"], json!(true), "{report}");
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(load(&root, "TASK-1").title, "Gamma");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac3_dry_run_writes_nothing_including_staging_and_cursor() {
    let root = unique_project("dry-run");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    // A real staged replica and cursor, loaded at the async edge
    // exactly as a caller would before invoking the merge.
    let store = SqliteOperationStore::in_memory().expect("store");
    let hrn = Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-a",
    )
    .expect("source hrn");
    let key = SyncCursorKey::new("acme", hrn, "refs/heads/main").expect("sync key");
    let revision = SourceRevision::git_sha(format!("{:064x}", 1u64), "HEAD").expect("revision");
    let staged = vec![RemoteEvent::tombstone(1, "TASK-99").expect("staged tombstone")];
    store
        .persist_fetch(&key, &staged, &revision, None, NOW, true, false)
        .await
        .expect("stage events");
    let cursor_before = store.load_cursor(&key).await.expect("cursor before");
    let before = snapshot_tree(&root);

    let policy = SyncPolicy::new(SyncMode::Manual).with_dry_run(true);
    let report = run_sync(&root, &token, &staged, &policy);
    assert_eq!(report["dryRun"], json!(true), "{report}");
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("would-publish"),
        "{report}"
    );
    assert!(report["published"].is_null(), "{report}");
    assert!(report["previewToken"].is_null(), "{report}");

    assert_eq!(snapshot_tree(&root), before, "dry run wrote a project byte");
    let cursor_after = store.load_cursor(&key).await.expect("cursor after");
    assert_eq!(cursor_after, cursor_before, "dry run moved the cursor");
    assert_eq!(
        store.staged_events(&key).await.expect("staged after").len(),
        1,
        "dry run changed staging"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac3_sync_projects_returns_one_result_per_project_and_isolates_failures() {
    // Tenant A: presented binding says "local" but the job claims
    // tenant "acme" — refused before the project is touched.
    let root_a = unique_project("batch-a");
    write_task(&root_a, "TASK-1", "Alpha");
    let token_a = preview(
        &root_a,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    // Tenant B: a valid job that must succeed despite A and C.
    let root_b = unique_project("batch-b");
    write_task(&root_b, "TASK-1", "Alpha");
    let token_b = preview(
        &root_b,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root_b,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    // Tenant C: garbage token — isolated failure.
    let root_c = unique_project("batch-c");
    write_task(&root_c, "TASK-1", "Alpha");

    let job = |label: &str, tenant: &str, root: &Path, token: String| -> SyncProjectJob {
        SyncProjectJob {
            label: label.to_string(),
            tenant: tenant.to_string(),
            project: project(root),
            token,
            presented: binding(root),
            staged: Vec::new(),
            policy: SyncPolicy::new(SyncMode::Manual),
            now_unix: NOW,
        }
    };
    let outcomes = sync_projects(vec![
        job("a", "acme", &root_a, token_a),
        job("b", "local", &root_b, token_b),
        job("c", "local", &root_c, "hdbprev1-garbage".to_string()),
    ]);
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[0].label, "a");
    assert!(!outcomes[0].ok);
    assert_eq!(outcomes[0].code.as_deref(), Some("TENANT_MISMATCH"));
    assert!(
        outcomes[1].ok,
        "valid job isolated from neighbours: {:?}",
        outcomes[1]
    );
    assert_eq!(outcomes[2].label, "c");
    assert!(!outcomes[2].ok);
    assert_eq!(outcomes[2].code.as_deref(), Some("NOT_FOUND"));

    assert_eq!(load(&root_a, "TASK-1").title, "Alpha", "tenant A untouched");
    let merged_b = load(&root_b, "TASK-1");
    assert_eq!(merged_b.title, "Beta");
    assert_eq!(merged_b.status, "In Progress");
    assert_eq!(load(&root_c, "TASK-1").title, "Alpha");
    let _ = fs::remove_dir_all(&root_a);
    let _ = fs::remove_dir_all(&root_b);
    let _ = fs::remove_dir_all(&root_c);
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

impl FetchSourceAdapter for FakeRemote {
    fn fetch_events(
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

#[tokio::test]
async fn ac1_sync_fetch_never_calls_adapter_offline_or_unordered_manual_and_dry_run_persists_nothing(
) {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb77-fetch-{}-{}",
        std::process::id(),
        NOW
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("scratch");
    let store = Arc::new(
        SqliteOperationStore::open_local(&root.join("sync").join("boards.db")).expect("sync store"),
    );
    let remote = Arc::new(FakeRemote::default());
    let bundle: EffectiveBundle = PolicyBundleDraft::new("rev1", None, POLICY_READ)
        .publish()
        .expect("valid bundle");
    let sync = Arc::new(SyncService::new(
        Arc::new(HostedAuthorizer::new(bundle)),
        registry_with_source().await,
        remote.clone(),
        store.clone(),
    ));
    let alice = context_for("alice").await;
    let key = SyncCursorKey::new("acme", source_hrn(), REF).expect("sync key");

    remote.set_page(
        0,
        page(
            1,
            1,
            vec![
                RemoteEvent::upsert(1, "HDB-1", "remote-doc-1").expect("e1"),
                RemoteEvent::upsert(2, "HDB-2", "remote-doc-2").expect("e2"),
            ],
            1_000,
        ),
    );

    // Offline: zero adapter calls, provisional, nothing persisted.
    let offline = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_000,
            &SyncPolicy::new(SyncMode::Offline),
        )
        .await
        .expect("offline advance");
    assert!(!offline.network_opened);
    assert!(offline.provisional);
    assert_eq!(offline.skipped_reason, Some("offline"));
    assert!(offline.staged.is_empty());
    assert_eq!(
        remote.calls(),
        Vec::<u64>::new(),
        "offline opened the network"
    );

    // Manual without an order: still no adapter call.
    let unordered = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_000,
            &SyncPolicy::new(SyncMode::Manual).with_invocation(SyncInvocation::BackgroundEvent),
        )
        .await
        .expect("unordered advance");
    assert!(!unordered.network_opened);
    assert_eq!(
        unordered.skipped_reason,
        Some("manual-requires-explicit-order")
    );
    assert_eq!(remote.calls(), Vec::<u64>::new());

    // Manual dry run: the adapter answers, but nothing persists.
    let dry = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_000,
            &SyncPolicy::new(SyncMode::Manual).with_dry_run(true),
        )
        .await
        .expect("dry advance");
    assert!(dry.network_opened);
    assert!(dry.dry_run);
    let report = dry.report.expect("dry report");
    assert_eq!(report.applied, 2, "dry run previews what would persist");
    assert_eq!(report.cursor_before, 0);
    assert_eq!(report.cursor_after, 0, "dry run must not move the cursor");
    assert!(dry.staged.is_empty());
    assert_eq!(remote.calls(), vec![0]);
    assert!(store.load_cursor(&key).await.expect("cursor").is_none());
    assert!(store.staged_events(&key).await.expect("staged").is_empty());

    // Explicit manual order without dry run: stages for real.
    let fetched = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_010,
            &SyncPolicy::new(SyncMode::Manual),
        )
        .await
        .expect("manual advance");
    assert_eq!(fetched.report.expect("report").cursor_after, 2);
    assert_eq!(fetched.staged.len(), 2);
    assert_eq!(remote.calls(), vec![0, 0]);

    // Automatic background events may download without an order.
    remote.set_page(
        2,
        page(
            2,
            1,
            vec![RemoteEvent::tombstone(3, "HDB-2").expect("e3")],
            1_020,
        ),
    );
    let automatic = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_020,
            &SyncPolicy::new(SyncMode::Automatic).with_invocation(SyncInvocation::BackgroundEvent),
        )
        .await
        .expect("automatic advance");
    assert_eq!(automatic.staged.len(), 3);
    assert_eq!(remote.calls(), vec![0, 0, 2]);
    let _ = fs::remove_dir_all(&root);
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

#[test]
fn cli_help_and_single_dry_run_write_nothing() {
    let (ok, stdout, stderr) = run_cli(Path::new("."), &["sync", "--help"]);
    assert!(ok, "stderr: {stderr}");
    assert!(stdout.contains("--dry-run"), "{stdout}");
    assert!(stdout.contains("--all"), "{stdout}");
    assert!(stdout.contains("offline"), "{stdout}");

    let root = unique_project("cli-dry");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    let before = snapshot_tree(&root);
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--dry-run",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    assert_eq!(report["dryRun"], json!(true), "{report}");
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("would-publish"),
        "{report}"
    );
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(snapshot_tree(&root), before, "CLI dry run wrote a byte");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_all_requires_explicit_selection_and_confirmation() {
    let empty = unique_project("cli-all-empty");
    let (ok, _stdout, stderr) = run_cli(&empty, &["sync", "--all", "--actor", "alice"]);
    assert!(!ok);
    assert!(stderr.contains("explicit selection"), "{stderr}");

    let root = unique_project("cli-all-yes");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    let before = snapshot_tree(&root);
    let (ok, _stdout, stderr) = run_cli(
        &empty,
        &[
            "sync",
            "--all",
            "--actor",
            "alice",
            "--source",
            root.to_str().expect("root"),
            "--token",
            &token,
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(!ok);
    assert!(stderr.contains("--yes"), "{stderr}");
    assert_eq!(snapshot_tree(&root), before, "unconfirmed --all wrote");
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&empty);
}

#[test]
fn cli_all_workspace_returns_per_project_results_and_isolates_failures() {
    let ws = unique_project("cli-all-ws");
    let root_a = ws.join("a");
    let root_b = ws.join("b");
    for (root, title) in [(&root_a, "Alpha"), (&root_b, "Beta")] {
        for dir in [
            "backlog/tasks",
            "backlog/archive/tasks",
            "backlog/milestones",
            "backlog/archive/milestones",
            "backlog/drafts",
            "backlog/docs",
            "backlog/decisions",
        ] {
            fs::create_dir_all(root.join(dir)).expect("project dir");
        }
        fs::write(
            root.join("backlog/config.yml"),
            "\"project_name\": \"WS\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
        )
        .expect("config");
        write_task(root, "TASK-1", title);
    }
    fs::write(
        ws.join("backlog-workspace.yml"),
        "projects:\n  alpha: {path: a}\n  beta: {path: b}\n",
    )
    .expect("manifest");
    let token_a = preview(
        &root_a,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Alpha Local".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root_a,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    let token_b = preview(
        &root_b,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta Local".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );

    let manifest_arg = ws.join("backlog-workspace.yml");
    let (ok, stdout, stderr) = run_cli(
        &ws,
        &[
            "sync",
            "--all",
            "--yes",
            "--actor",
            "alice",
            "--workspace-file",
            manifest_arg.to_str().expect("manifest path"),
            "--token-for",
            &format!("alpha={token_a}"),
            "--token-for",
            &format!("beta={token_b}"),
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    let results = report["results"].as_array().expect("results");
    assert_eq!(results.len(), 2, "{report}");
    assert_eq!(results[0]["label"], json!("alpha"));
    assert_eq!(results[0]["ok"], json!(true), "{report}");
    assert_eq!(results[1]["label"], json!("beta"));
    assert_eq!(results[1]["ok"], json!(true), "{report}");
    assert_eq!(load(&root_a, "TASK-1").title, "Alpha Local");
    assert_eq!(load(&root_a, "TASK-1").status, "In Progress");
    assert_eq!(load(&root_b, "TASK-1").title, "Beta Local");

    // Isolation: a broken beta token must not stop alpha, and the
    // run reports the failure per project with exit 1.
    let root_c = ws.join("c");
    let root_d = ws.join("d");
    for root in [&root_c, &root_d] {
        for dir in [
            "backlog/tasks",
            "backlog/archive/tasks",
            "backlog/milestones",
            "backlog/archive/milestones",
            "backlog/drafts",
            "backlog/docs",
            "backlog/decisions",
        ] {
            fs::create_dir_all(root.join(dir)).expect("project dir");
        }
        fs::write(
            root.join("backlog/config.yml"),
            "\"project_name\": \"WS2\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
        )
        .expect("config");
        write_task(root, "TASK-1", "Gamma");
    }
    fs::write(
        ws.join("backlog-workspace.yml"),
        "projects:\n  alpha: {path: c}\n  beta: {path: d}\n",
    )
    .expect("manifest 2");
    let token_c = preview(
        &root_c,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Gamma Local".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    let (ok, stdout, stderr) = run_cli(
        &ws,
        &[
            "sync",
            "--all",
            "--yes",
            "--actor",
            "alice",
            "--workspace-file",
            manifest_arg.to_str().expect("manifest path"),
            "--token-for",
            &format!("alpha={token_c}"),
            "--token-for",
            "beta=hdbprev1-garbage",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(!ok, "a failed project must fail the run: {stdout} {stderr}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    let results = report["results"].as_array().expect("results");
    assert_eq!(results.len(), 2, "{report}");
    assert_eq!(results[0]["ok"], json!(true), "{report}");
    assert_eq!(results[1]["ok"], json!(false), "{report}");
    assert_eq!(
        load(&root_c, "TASK-1").title,
        "Gamma Local",
        "alpha still published"
    );
    assert_eq!(load(&root_d, "TASK-1").title, "Gamma", "beta untouched");
    let _ = fs::remove_dir_all(&ws);
}
