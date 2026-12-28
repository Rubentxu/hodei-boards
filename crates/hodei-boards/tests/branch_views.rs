//! Branch views and watch lifecycle for the local CLI.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::branch_view::{
    build_branch_index, list_branch_sources, merge_working_copy, reconcile, relative_backlog_dir,
    repository_root, BranchIndex, BranchReadOptions, BranchSource, BranchSourceKind, BranchTask,
    BranchTaskKind,
};
use hodei_boards_backlog::ConfigNumber;

const BINARY: &str = env!("CARGO_BIN_EXE_hodei-boards");

/// Creates a temporary directory that disappears with the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "hodei-hdb13-{name}-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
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

/// Writes the configuration of a local project.
fn write_config(root: &Path, extra: &str) {
    std::fs::create_dir_all(root.join("backlog/tasks")).expect("tasks directory");
    let config = format!(
        "project_name: \"HDB13\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"Done\"]\n\
labels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\n\
default_editor: '/usr/bin/msedit'\nauto_open_browser: true\ndefault_port: 6420\n\
browser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\n\
filesystem_only: false\ncheck_active_branches: true\nactive_branch_days: 30\n\
task_prefix: \"task\"\n{extra}"
    );
    std::fs::write(root.join("backlog/config.yml"), config).expect("configuration");
}

/// Writes one task file.
fn write_task(root: &Path, id: &str, title: &str, status: &str) -> PathBuf {
    let path = root.join(format!("backlog/tasks/task-{id} - {title}.md"));
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\n\
created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n\
## Description\n\nBody.\n"
    );
    std::fs::write(&path, content).expect("task file");
    path
}

/// Writes one task file under an explicit file name.
fn write_named_task(root: &Path, id: &str, filename: &str, title: &str, status: &str) -> PathBuf {
    let path = root.join("backlog/tasks").join(filename);
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\n\
created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n\
## Description\n\nBody.\n"
    );
    std::fs::write(&path, content).expect("task file");
    path
}

/// Rewrites a same-length title inside an existing task file.
fn rewrite_title(path: &Path, old: &str, new: &str) {
    assert_eq!(old.len(), new.len(), "the rewrite keeps the file size");
    let content = std::fs::read_to_string(path).expect("task content");
    assert!(content.contains(old), "the title to replace is present");
    std::fs::write(path, content.replace(old, new)).expect("rewritten task");
}

/// Reads one document from the watch stream, failing the test on timeout.
fn receive_document(receiver: &mpsc::Receiver<Option<String>>, child: &mut Child) -> String {
    match receiver.recv_timeout(Duration::from_secs(5)) {
        Ok(Some(document)) => document,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the watch closed the stream before a document arrived");
        }
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the watch did not emit a document before the deadline: {error}");
        }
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

/// Runs a Git command with a fixed commit date.
fn git_with_date(root: &Path, args: &[&str], date: &str) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .output()
        .expect("git command");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Runs a Git command with a commit date relative to now.
fn git_seconds_ago(root: &Path, args: &[&str], seconds_ago: u64) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs();
    let date = format!("@{} +0000", now.saturating_sub(seconds_ago));
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .expect("git command");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Statuses configured by write_config, in board order.
fn configured_statuses() -> Vec<String> {
    vec!["To Do".to_string(), "Done".to_string()]
}

/// Finds a resolved task by identifier.
fn task_by_id<'a>(index: &'a BranchIndex, id: &str) -> Option<&'a BranchTask> {
    index.tasks.iter().find(|task| task.id == id)
}

/// Writes a task file at an explicit path with an explicit creation date.
fn write_task_at(
    root: &Path,
    relative: &str,
    id: &str,
    title: &str,
    status: &str,
    created: &str,
) -> PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("task directory");
    }
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\n\
created_date: '{created}'\nlabels: []\ndependencies: []\n---\n\n\
## Description\n\nBody.\n"
    );
    std::fs::write(&path, content).expect("task file");
    path
}

/// Initializes a repository with configuration only.
fn prepare_empty_repository(root: &Path) {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "HDB13"]);
    git(root, &["config", "user.email", "hdb13@example.invalid"]);
    write_config(root, "");
}

/// Commits every change with a timestamp relative to now.
fn commit_seconds_ago(root: &Path, message: &str, seconds_ago: u64) {
    git(root, &["add", "-A"]);
    git_seconds_ago(
        root,
        &["commit", "-q", "--no-verify", "-m", message],
        seconds_ago,
    );
}

/// Builds a branch index over a repository root with the test defaults.
fn branch_index(root: &Path, options: &BranchReadOptions) -> BranchIndex {
    let statuses = configured_statuses();
    let repository = repository_root(root).expect("repository root");
    let backlog_dir = relative_backlog_dir(&repository, &root.join("backlog"));
    build_branch_index(&repository, &backlog_dir, options, &statuses)
}

/// Test branch read options with the default prefix and no remotes.
fn branch_options() -> BranchReadOptions {
    BranchReadOptions {
        active_branch_days: ConfigNumber::Int(30),
        include_remote: false,
        filesystem_only: false,
        check_active_branches: true,
        task_prefix: "task".to_string(),
    }
}

/// Builds a working-copy record for a task file under backlog/tasks.
fn working_task(id: &str, title: &str, status: &str, created: &str) -> BranchTask {
    BranchTask {
        id: id.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        kind: BranchTaskKind::Task,
        path: format!(
            "backlog/tasks/task-{} - {title}.md",
            id.to_lowercase().trim_start_matches("task-")
        ),
        source: BranchSource {
            kind: BranchSourceKind::WorkingCopy,
            name: "working-copy".to_string(),
            commit: String::new(),
            committed_at: 0,
        },
        last_modified: 1_000,
        created_date: created.to_string(),
    }
}

/// Creates a repository with one committed task.
fn prepare_repository(root: &Path) {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "HDB13"]);
    git(root, &["config", "user.email", "hdb13@example.invalid"]);
    write_config(root, "");
    write_task(root, "1", "Main", "To Do");
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
}

/// Reads one JSON document from the watch stream.
fn read_document(reader: &mut BufReader<std::process::ChildStdout>) -> String {
    let mut document = String::new();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("watch output");
        assert!(
            read > 0,
            "the watch closed the stream before a document arrived"
        );
        document.push_str(&line);
        if line.trim_end() == "}" {
            return document;
        }
    }
}

/// Keeps the writer of the test output alive.
#[allow(dead_code)]
fn unused_writer(writer: &mut impl Write) {
    let _ = writer.write_all(b"");
}

#[path = "branch_views/branches.rs"]
mod branches;
#[path = "branch_views/watch.rs"]
mod watch;
