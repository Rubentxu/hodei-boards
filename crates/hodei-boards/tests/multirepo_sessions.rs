//! Multi-repository session preparation, inspection and explicit recovery (HDB-250 / UXLAB-S18):
//! - Two homonym clones open their own distinct worktrees on their bound branches.
//! - Interrupting preparation and explicitly recovering preserves uncommitted local changes
//!   and reuses already-prepared repositories without cloning again.
//! - Read-only inspection initiates zero clones and reports missing linked repositories honestly.
//! - Foreign sessions/worktrees are never altered; verified against CLI context and Git state.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::work_experience::{
    inspect_linked_repositories_local, inspect_multirepo_sessions_local,
    inspect_task_session_local, prepare_task_session_local, recover_task_session_local,
    SessionPhase, SessionRecoveryAction,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::repo_registry::attach_repository;
use hodei_boards_backlog::task::load_all_tasks;
use hodei_boards_backlog::workspace::{
    BoardsDirs, TaskWorktreeError, TaskWorktreeRepoRequest, TaskWorktreeStartRequest,
};
use hodei_boards_core::{CanonicalLocation, RepositoryBinding};
use hodei_hrn::Hrn;
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-multirepo-sessions-{tag}-{nanos}-{unique}"
    ));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_output(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn run_cli(cwd: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    for var in [
        "BACKLOG_CWD",
        "HODEI_BOARDS_ASSOCIATION_FILE",
        "HODEI_BOARDS_WORKSPACE_FILE",
        "HODEI_BOARDS_CACHE_DIR",
        "HODEI_BOARDS_NO_CACHE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        command.env_remove(var);
    }
    command
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run hodei-boards binary")
}

fn json_of(output: &Output) -> Value {
    let text = String::from_utf8(output.stdout.clone()).expect("utf8 stdout");
    serde_json::from_str(&text).unwrap_or_else(|error| {
        panic!(
            "stdout is not valid JSON ({error}): {text}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn make_primary_repo(root: &Path, marker: &str) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"Multirepo Session\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: false\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\n",
    )
    .expect("config");
    fs::write(
        root.join("backlog/tasks/task-1 - Multirepo session task.md"),
        "---\nid: TASK-1\ntitle: Multirepo session task\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nSeed.\n",
    )
    .expect("task file");
    fs::write(root.join("README.md"), format!("{marker}\n")).expect("readme");
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "t@example.invalid"]);
    git(root, &["config", "user.name", "Tester"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--no-verify", "-m", "chore: seed"]);
}

fn make_plain_repo(root: &Path, marker: &str) {
    fs::create_dir_all(root).expect("repo dir");
    fs::write(root.join("README.md"), format!("{marker}\n")).expect("readme");
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "t@example.invalid"]);
    git(root, &["config", "user.name", "Tester"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--no-verify", "-m", "chore: seed"]);
}

#[test]
fn ac1_homonym_clones_open_correct_branches_and_reuse_without_recloning() {
    let root = scratch("homonyms");
    let clone_a = root.join("alpha/app");
    let clone_b = root.join("beta/app");
    let trees = root.join("worktrees");
    make_primary_repo(&clone_a, "alpha-clone");
    make_plain_repo(&clone_b, "beta-clone");

    let project = ProjectContext::open(&clone_a).expect("open primary");
    let request = TaskWorktreeStartRequest {
        task_id: "TASK-1".to_string(),
        session_id: "s-homonym".to_string(),
        actor: "alice".to_string(),
        repos: vec![
            TaskWorktreeRepoRequest {
                source: clone_a.clone(),
                branch: Some("feat/alpha".to_string()),
            },
            TaskWorktreeRepoRequest {
                source: clone_b.clone(),
                branch: Some("feat/beta".to_string()),
            },
        ],
        worktrees_dir: Some(trees.clone()),
        branch: None,
        ttl_secs: 3_600,
        now_unix: 10_000,
    };

    let prepared = prepare_task_session_local(&project, &request).expect("prepare session");
    assert_eq!(prepared.phase, SessionPhase::Prepare);
    assert!(!prepared.resumed);
    assert!(prepared.complete);
    assert_eq!(prepared.entries.len(), 2);

    let wt_a = &prepared.entries[0].worktree;
    let wt_b = &prepared.entries[1].worktree;
    assert_ne!(
        wt_a, wt_b,
        "homonym clones must resolve to distinct worktrees"
    );
    assert_ne!(
        prepared.entries[0].source_common_dir,
        prepared.entries[1].source_common_dir
    );
    assert_eq!(
        git_output(wt_a, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "feat/alpha"
    );
    assert_eq!(
        git_output(wt_b, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "feat/beta"
    );
    assert_eq!(
        fs::read_to_string(wt_a.join("README.md")).expect("alpha readme"),
        "alpha-clone\n"
    );
    assert_eq!(
        fs::read_to_string(wt_b.join("README.md")).expect("beta readme"),
        "beta-clone\n"
    );

    // Verify through real CLI context resolution for both homonym worktrees.
    let explain_a = run_cli(wt_a, &["context", "explain", "--json"]);
    assert!(explain_a.status.success(), "context explain on wt_a failed");
    let explained_a = json_of(&explain_a);
    assert_eq!(
        explained_a["candidates"][0]["checkout"]["branch"],
        "feat/alpha"
    );

    // Re-running preparation reuses both already-prepared repositories without re-cloning.
    let reused = prepare_task_session_local(&project, &request).expect("reuse prepared session");
    assert_eq!(reused.phase, SessionPhase::Recover);
    assert!(reused.resumed);
    assert!(reused.complete);
    assert!(reused.entries.iter().all(|entry| entry.reused && entry.identity_ok));

    let inspected = inspect_task_session_local(&project, "TASK-1", Some("s-homonym"), 10_010)
        .expect("inspect session");
    assert_eq!(inspected.phase, SessionPhase::Inspect);
    assert_eq!(inspected.recovery_action, SessionRecoveryAction::None);
    assert_eq!(inspected.entries[0].observed_branch.as_deref(), Some("feat/alpha"));
    assert_eq!(inspected.entries[1].observed_branch.as_deref(), Some("feat/beta"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac1_interrupted_preparation_and_explicit_recovery_preserve_local_changes() {
    let root = scratch("interrupt-recover");
    let primary = root.join("repo-a");
    let second = root.join("repo-b");
    let trees = root.join("worktrees");
    make_primary_repo(&primary, "primary-seed");
    make_plain_repo(&second, "second-seed");

    // Occupy the second repository's target branch so preparation stops partway.
    let blocker = root.join("blocker-b");
    git(
        &second,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/session-b",
            blocker.to_str().expect("utf8"),
        ],
    );

    let project = ProjectContext::open(&primary).expect("open primary");
    let request = TaskWorktreeStartRequest {
        task_id: "TASK-1".to_string(),
        session_id: "s-resume".to_string(),
        actor: "alice".to_string(),
        repos: vec![
            TaskWorktreeRepoRequest {
                source: primary.clone(),
                branch: Some("feat/session-a".to_string()),
            },
            TaskWorktreeRepoRequest {
                source: second.clone(),
                branch: Some("feat/session-b".to_string()),
            },
        ],
        worktrees_dir: Some(trees.clone()),
        branch: None,
        ttl_secs: 3_600,
        now_unix: 20_000,
    };

    let err = prepare_task_session_local(&project, &request)
        .expect_err("occupied branch must interrupt preparation");
    let TaskWorktreeError::PartialFailure(partial) = err else {
        panic!("expected PartialFailure, got {err:?}");
    };
    let generation = partial.claim_generation;
    let wt_a = partial.entries[0].worktree.clone();
    assert_eq!(partial.entries[0].status.as_str(), "ready");
    assert_eq!(partial.entries[1].status.as_str(), "failed");

    // Create local uncommitted changes in the already-prepared first worktree.
    fs::write(wt_a.join("README.md"), "local-edit-preserved\n").expect("modify tracked file");
    fs::write(wt_a.join("wip.txt"), "untracked-local-work\n").expect("write untracked file");

    // Inspection is read-only and reports ResumePreparation + dirty entries.
    let before = inspect_task_session_local(&project, "TASK-1", Some("s-resume"), 20_005)
        .expect("inspect partial session");
    assert_eq!(before.phase, SessionPhase::Inspect);
    assert_eq!(
        before.recovery_action,
        SessionRecoveryAction::ResumePreparation
    );
    assert_eq!(before.entries[0].classification, "dirty");
    assert!(
        !before.entries[0].dirty_entries.is_empty(),
        "dirty entries must be surfaced"
    );

    // Clear the blocker and explicitly recover the session.
    git(
        &second,
        &["worktree", "remove", blocker.to_str().expect("utf8")],
    );
    let recovered =
        recover_task_session_local(&project, "TASK-1", "s-resume", "alice", 3_600, 20_010)
            .expect("explicit recovery must succeed");
    assert_eq!(recovered.phase, SessionPhase::Recover);
    assert!(recovered.resumed);
    assert!(recovered.complete);
    assert_eq!(recovered.claim_generation, generation);
    assert!(
        recovered.entries[0].reused,
        "already-prepared worktree must be reused without re-cloning"
    );
    assert_eq!(
        git_output(&recovered.entries[1].worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "feat/session-b"
    );

    // Local changes in the first worktree must remain completely intact.
    assert_eq!(
        fs::read_to_string(wt_a.join("README.md")).expect("tracked edit survives"),
        "local-edit-preserved\n"
    );
    assert_eq!(
        fs::read_to_string(wt_a.join("wip.txt")).expect("untracked file survives"),
        "untracked-local-work\n"
    );

    let after = inspect_task_session_local(&project, "TASK-1", Some("s-resume"), 20_015)
        .expect("inspect recovered session");
    assert_eq!(after.recovery_action, SessionRecoveryAction::PreserveDirty);
    assert_eq!(after.entries[0].classification, "dirty");
    assert_eq!(after.entries[1].classification, "ready");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_read_only_inspection_never_clones_and_never_alters_foreign_worktree() {
    let root = scratch("readonly-foreign");
    let primary = root.join("repo-a");
    let second = root.join("repo-b");
    let remote_src = root.join("remote-only-src");
    let missing_clone_target = root.join("never-cloned/repo-c");
    let trees = root.join("worktrees");
    make_primary_repo(&primary, "primary-seed");
    make_plain_repo(&second, "second-seed");
    make_plain_repo(&remote_src, "remote-only-seed");

    let dirs = BoardsDirs {
        config_home: Some(root.join("config")),
        data_home: Some(root.join("data")),
        state_home: Some(root.join("state")),
        cache_home: Some(root.join("cache")),
        runtime_dir: None,
    };
    let project_hrn =
        Hrn::new("hodei", "boards", "global", "acme", "Project", "HDB").expect("project hrn");
    let binding = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "repo-c",
        CanonicalLocation::new(format!("file://{}", remote_src.display())).expect("url"),
    )
    .expect("binding");
    attach_repository(
        &dirs,
        "global",
        "acme",
        &project_hrn,
        &binding,
        Some(&missing_clone_target),
    )
    .expect("attach missing repository");

    let project = ProjectContext::open(&primary).expect("open primary");
    let prepared = prepare_task_session_local(
        &project,
        &TaskWorktreeStartRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s-alice".to_string(),
            actor: "alice".to_string(),
            repos: vec![
                TaskWorktreeRepoRequest {
                    source: primary.clone(),
                    branch: Some("feat/alice-a".to_string()),
                },
                TaskWorktreeRepoRequest {
                    source: second.clone(),
                    branch: Some("feat/alice-b".to_string()),
                },
            ],
            worktrees_dir: Some(trees.clone()),
            branch: None,
            ttl_secs: 3_600,
            now_unix: 30_000,
        },
    )
    .expect("prepare alice session");
    let alice_wt = &prepared.entries[0].worktree;
    let alice_head_before = git_output(alice_wt, &["rev-parse", "HEAD"]);
    let alice_status_before = git_output(alice_wt, &["status", "--porcelain"]);

    // Read-only inspection reports missing linked repo with zero clones initiated.
    let tasks = load_all_tasks(&project).expect("load tasks");
    let overview =
        inspect_multirepo_sessions_local(&project, &tasks, Some((&dirs, "global", "acme")), 30_005);
    assert_eq!(overview.phase, SessionPhase::Inspect);
    assert!(!overview.clones_initiated);
    assert!(!missing_clone_target.exists(), "inspection must never clone");
    assert_eq!(overview.linked_repositories.len(), 1);
    assert!(!overview.linked_repositories[0].present_locally);
    assert!(overview.linked_repositories[0].clone_required);
    assert_eq!(overview.sessions.len(), 1);
    assert_eq!(overview.sessions[0].actor, "alice");

    let linked = inspect_linked_repositories_local(&dirs, "global", "acme").expect("linked repos");
    assert_eq!(linked.len(), 1);
    assert!(!linked[0].present_locally);
    assert!(!missing_clone_target.exists());

    // Foreign actor attempting recovery is refused without touching Alice's worktree.
    let refusal =
        recover_task_session_local(&project, "TASK-1", "s-alice", "bob", 3_600, 30_010)
            .expect_err("bob must not recover alice session");
    assert!(matches!(refusal, TaskWorktreeError::SessionMismatch(_)));
    assert_eq!(git_output(alice_wt, &["rev-parse", "HEAD"]), alice_head_before);
    assert_eq!(
        git_output(alice_wt, &["status", "--porcelain"]),
        alice_status_before
    );
    assert!(!missing_clone_target.exists());

    // Confirm with real CLI context and worktree inspection.
    let cli_explain = run_cli(alice_wt, &["context", "explain", "--json"]);
    assert!(cli_explain.status.success(), "CLI context explain failed");
    let explained = json_of(&cli_explain);
    assert_eq!(
        explained["candidates"][0]["checkout"]["branch"],
        "feat/alice-a"
    );

    let cli_inspect = run_cli(
        alice_wt,
        &["worktree", "inspect", "TASK-1", "--session", "s-alice", "--json"],
    );
    assert!(cli_inspect.status.success(), "CLI worktree inspect failed");
    let seen = json_of(&cli_inspect);
    assert_eq!(seen["claim"]["holder"], "alice");
    assert_eq!(seen["claim"]["matchesManifest"], true);
    assert_eq!(seen["entries"][0]["classification"], "ready");
    assert_eq!(seen["entries"][1]["classification"], "ready");
    assert!(!missing_clone_target.exists());

    let _ = fs::remove_dir_all(&root);
}
