//! HDB-196 characterization of the branch view through the public API
//! only: a remote-tracking branch named `task-42-remote` carries a
//! task file whose name extracts TASK-42, the same identifier as a
//! working-copy task. The journey pins the current contract before
//! `branch_view.rs` is split by responsibility (branch/source
//! identification separate from the view projection): the remote
//! version is presented as remote-branch and readonly, never
//! relabelled as a local branch or as the working copy, even when the
//! identifiers coincide; only an equal-status working copy wins the
//! tie, and then it is presented as the working copy.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::branch_view::{
    build_branch_index, list_branch_sources, merge_working_copy, read_branch_tasks,
    BranchReadOptions, BranchSource, BranchSourceKind, BranchTask, BranchTaskKind,
};
use hodei_boards_backlog::ConfigNumber;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Creates a temporary directory that disappears with the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "hodei-hdb196-{}-{unique}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("scratch directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs a Git command inside the repository.
fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git command");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Writes one task file with an explicit identifier and status.
fn write_task(root: &Path, id: &str, title: &str, status: &str) {
    let directory = root.join("backlog/tasks");
    std::fs::create_dir_all(&directory).expect("tasks directory");
    let path = directory.join(format!(
        "task-{} - {title}.md",
        id.trim_start_matches("TASK-").to_lowercase()
    ));
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\n\
        created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n\
        ## Description\n\nBody.\n"
    );
    std::fs::write(&path, content).expect("task file");
}

/// Builds a working-copy record for TASK-42.
fn working_task(title: &str, status: &str) -> BranchTask {
    BranchTask {
        id: "TASK-42".to_string(),
        title: title.to_string(),
        status: status.to_string(),
        kind: BranchTaskKind::Task,
        path: format!("backlog/tasks/task-42 - {title}.md"),
        source: BranchSource {
            kind: BranchSourceKind::WorkingCopy,
            name: "working-copy".to_string(),
            commit: String::new(),
            committed_at: 0,
        },
        last_modified: 1_000,
        created_date: "2026-01-01T00:00:00Z".to_string(),
    }
}

/// The tasks of an index that carry one identifier.
fn tasks_with_id<'a>(
    index: &'a hodei_boards_backlog::branch_view::BranchIndex,
    id: &str,
) -> Vec<&'a BranchTask> {
    index.tasks.iter().filter(|task| task.id == id).collect()
}

#[test]
fn remote_branch_task_keeps_remote_source_when_id_matches_working_copy() {
    let scratch = Scratch::new();
    let root = scratch.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "HDB196"]);
    git(root, &["config", "user.email", "hdb196@example.invalid"]);
    write_task(root, "TASK-1", "Main", "To Do");
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );

    // The remote-tracking branch is named after the same identifier the
    // working copy will carry, and its tree holds TASK-42 as Done.
    git(root, &["checkout", "-q", "-b", "task-42-remote"]);
    write_task(root, "TASK-42", "Remote Wins", "Done");
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: remote"],
    );
    git(
        root,
        &["update-ref", "refs/remotes/origin/task-42-remote", "HEAD"],
    );
    git(root, &["checkout", "-q", "main"]);
    git(root, &["branch", "-D", "task-42-remote"]);

    let statuses = vec!["To Do".to_string(), "Done".to_string()];
    let options = BranchReadOptions {
        active_branch_days: ConfigNumber::Int(30),
        include_remote: true,
        filesystem_only: false,
        check_active_branches: true,
        task_prefix: "task".to_string(),
    };

    // Source identification: origin/task-42-remote is a remote source.
    let sources = list_branch_sources(root, &options);
    let remote = sources
        .iter()
        .find(|source| source.name == "origin/task-42-remote")
        .expect("the remote-tracking branch is a listed source");
    assert_eq!(remote.kind, BranchSourceKind::RemoteBranch);
    assert_eq!(remote.kind.as_str(), "remote-branch");
    assert!(remote.is_readonly(), "a remote source is readonly");
    assert!(
        sources.iter().all(|source| source.name != "main"),
        "the current branch is not a branch source: {sources:?}"
    );
    let offline = BranchReadOptions {
        include_remote: false,
        ..options.clone()
    };
    assert!(
        list_branch_sources(root, &offline)
            .iter()
            .all(|source| source.name != "origin/task-42-remote"),
        "disabling remotes drops the remote source"
    );

    // Direct read of the remote tree keeps the remote source.
    let remote_tasks = read_branch_tasks(root, "backlog", remote, "task");
    let read_remote = remote_tasks
        .iter()
        .find(|task| task.id == "TASK-42")
        .expect("TASK-42 read from the remote tree");
    assert_eq!(read_remote.title, "Remote Wins");
    assert_eq!(read_remote.status, "Done");
    assert_eq!(read_remote.source.kind, BranchSourceKind::RemoteBranch);
    assert_eq!(read_remote.source.name, "origin/task-42-remote");
    assert!(read_remote.source.is_readonly());

    // The branch index presents TASK-42 once, from the remote source.
    let mut index = build_branch_index(root, "backlog", &options, &statuses);
    let matches = tasks_with_id(&index, "TASK-42");
    assert_eq!(
        matches.len(),
        1,
        "TASK-42 appears exactly once: {matches:?}"
    );
    let only = matches[0];
    assert_eq!(only.title, "Remote Wins");
    assert_eq!(only.status, "Done");
    assert_eq!(only.path, "backlog/tasks/task-42 - Remote Wins.md");
    assert_eq!(only.source.kind, BranchSourceKind::RemoteBranch);
    assert_eq!(only.source.name, "origin/task-42-remote");
    assert!(only.source.is_readonly());

    // A working copy with the same identifier but a less progressed
    // status does not relabel the remote version as local: the more
    // progressed remote version still wins, still as remote-branch.
    merge_working_copy(
        &mut index,
        "",
        vec![working_task("Working Loses", "To Do")],
        &statuses,
    );
    let matches = tasks_with_id(&index, "TASK-42");
    assert_eq!(
        matches.len(),
        1,
        "TASK-42 stays a single identity: {matches:?}"
    );
    let winner = matches[0];
    assert_eq!(winner.title, "Remote Wins");
    assert_eq!(winner.status, "Done");
    assert_eq!(
        winner.source.kind,
        BranchSourceKind::RemoteBranch,
        "the winning remote version keeps its remote source"
    );
    assert_eq!(winner.source.name, "origin/task-42-remote");
    assert_eq!(winner.source.kind.as_str(), "remote-branch");
    assert!(winner.source.is_readonly());
    assert_eq!(
        index.sources.first().expect("first source").kind,
        BranchSourceKind::WorkingCopy,
        "the merged working copy is still listed as its own source"
    );

    // Only an equal status lets the working copy win, and then the
    // presentation names the working copy, not the remote branch.
    merge_working_copy(
        &mut index,
        "",
        vec![working_task("Working Wins", "Done")],
        &statuses,
    );
    let matches = tasks_with_id(&index, "TASK-42");
    assert_eq!(
        matches.len(),
        1,
        "TASK-42 stays a single identity: {matches:?}"
    );
    let winner = matches[0];
    assert_eq!(winner.title, "Working Wins");
    assert_eq!(winner.source.kind, BranchSourceKind::WorkingCopy);
    assert!(!winner.source.is_readonly());
}
