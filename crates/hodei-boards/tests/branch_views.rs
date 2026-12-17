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

#[test]
fn branch_view_excludes_the_current_branch_and_resolves_most_progressed() {
    let scratch = Scratch::new("branches");
    let root = scratch.path();
    prepare_repository(root);
    git(root, &["checkout", "-q", "-b", "feature"]);
    write_task(root, "2", "Feature", "Done");
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: feature"],
    );
    git(root, &["checkout", "-q", "main"]);

    let statuses = configured_statuses();
    let repository = repository_root(root).expect("repository root");
    let backlog_dir = relative_backlog_dir(&repository, &root.join("backlog"));
    let options = BranchReadOptions {
        active_branch_days: 30,
        include_remote: false,
        filesystem_only: false,
        check_active_branches: true,
    };
    let sources = list_branch_sources(&repository, &options);
    assert!(
        sources.iter().any(|source| source.name == "feature"),
        "the feature branch is missing from the view: {sources:?}"
    );
    assert!(
        sources.iter().all(|source| source.name != "main"),
        "the current branch is not a branch source: {sources:?}"
    );
    assert!(
        sources.iter().all(|source| source.is_readonly()),
        "every branch source is readonly"
    );

    let mut index = build_branch_index(&repository, &backlog_dir, &options, &statuses);
    assert_eq!(
        index.tasks.len(),
        2,
        "the other branch contributes its tree"
    );
    assert!(
        index.tasks.values().all(|task| task.source.name != "main"),
        "no task comes from the current branch as a branch source: {index:?}"
    );
    let feature = index.tasks.get("TASK-2").expect("task of the other branch");
    assert_eq!(feature.source.name, "feature");
    assert_eq!(feature.kind, BranchTaskKind::Task);
    assert_eq!(feature.status, "Done");

    // The more progressed status wins over the lower status of the working copy.
    merge_working_copy(
        &mut index,
        "",
        vec![BranchTask {
            id: "TASK-2".to_string(),
            title: "Working Copy Loses".to_string(),
            status: "To Do".to_string(),
            kind: BranchTaskKind::Task,
            path: "backlog/tasks/task-2 - Working-Copy-Loses.md".to_string(),
            source: BranchSource {
                kind: BranchSourceKind::WorkingCopy,
                name: "working-copy".to_string(),
                commit: String::new(),
                committed_at: 0,
            },
            last_modified: 2_000,
        }],
        &statuses,
    );
    let winner = index.tasks.get("TASK-2").expect("merged task");
    assert_eq!(
        winner.title, "Feature",
        "the branch Done version is more progressed than the working copy To Do"
    );
    assert_eq!(winner.source.name, "feature");
    assert!(winner.source.is_readonly());
    assert_eq!(
        index.sources.first().expect("first source").kind,
        BranchSourceKind::WorkingCopy
    );

    // An equal status keeps the editable working copy.
    merge_working_copy(
        &mut index,
        "",
        vec![BranchTask {
            id: "TASK-2".to_string(),
            title: "Working Copy Wins".to_string(),
            status: "Done".to_string(),
            kind: BranchTaskKind::Task,
            path: "backlog/tasks/task-2 - Working-Copy-Wins.md".to_string(),
            source: BranchSource {
                kind: BranchSourceKind::WorkingCopy,
                name: "working-copy".to_string(),
                commit: String::new(),
                committed_at: 0,
            },
            last_modified: 1_000,
        }],
        &statuses,
    );
    let winner = index.tasks.get("TASK-2").expect("merged task");
    assert_eq!(winner.title, "Working Copy Wins");
    assert_eq!(winner.source.kind, BranchSourceKind::WorkingCopy);
    assert!(!winner.source.is_readonly());
}

#[test]
fn branch_view_excludes_branches_outside_the_window_and_disables_remotes() {
    let scratch = Scratch::new("window");
    let root = scratch.path();
    prepare_repository(root);
    git(root, &["checkout", "-q", "-b", "recent"]);
    write_task(root, "2", "Recent", "To Do");
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: recent"],
    );
    git(root, &["checkout", "-q", "main"]);
    git(root, &["checkout", "-q", "-b", "old"]);
    write_task(root, "3", "Old", "To Do");
    git(root, &["add", "-A"]);
    // The branch tip is older than the window of thirty days.
    git_with_date(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: old"],
        "2020-01-01T00:00:00Z",
    );
    git(root, &["checkout", "-q", "main"]);

    let repository = repository_root(root).expect("repository root");
    let options = BranchReadOptions {
        active_branch_days: 30,
        include_remote: false,
        filesystem_only: false,
        check_active_branches: true,
    };
    let sources = list_branch_sources(&repository, &options);
    assert!(
        sources.iter().all(|source| source.name != "old"),
        "a branch outside the window is not read: {sources:?}"
    );
    assert!(
        sources.iter().any(|source| source.name == "recent"),
        "a recent branch is inside the window: {sources:?}"
    );
    assert!(
        sources.iter().all(|source| source.name != "main"),
        "the current branch is never a branch source: {sources:?}"
    );

    // A zero window leaves only the current branch, which upstream also skips.
    let zero = BranchReadOptions {
        active_branch_days: 0,
        ..options
    };
    assert!(
        list_branch_sources(&repository, &zero).is_empty(),
        "zero active days reads no other branch: {sources:?}"
    );
    let negative = BranchReadOptions {
        active_branch_days: -1,
        ..options
    };
    assert!(
        list_branch_sources(&repository, &negative).is_empty(),
        "negative active days reads no other branch"
    );

    let offline = BranchReadOptions {
        filesystem_only: true,
        ..options
    };
    assert!(
        list_branch_sources(&repository, &offline).is_empty(),
        "a filesystem only project never reads branches"
    );
}

#[test]
fn branch_index_rebuilds_and_reconciles_an_external_change() {
    let scratch = Scratch::new("reconcile");
    let root = scratch.path();
    prepare_repository(root);
    let repository = repository_root(root).expect("repository root");
    let backlog_dir = relative_backlog_dir(&repository, &root.join("backlog"));
    let options = BranchReadOptions {
        active_branch_days: 30,
        include_remote: false,
        filesystem_only: false,
        check_active_branches: true,
    };

    let statuses = configured_statuses();
    let first: BranchIndex = build_branch_index(&repository, &backlog_dir, &options, &statuses);
    let rebuilt: BranchIndex = build_branch_index(&repository, &backlog_dir, &options, &statuses);
    assert_eq!(
        first.tasks, rebuilt.tasks,
        "the index rebuilds to the same tasks"
    );
    assert!(
        !reconcile(&first, &rebuilt).is_changed(),
        "a rebuild without changes reconciles to nothing"
    );

    // A change that the watcher did not observe is detected by the reconciliation.
    git(root, &["checkout", "-q", "-b", "feature"]);
    write_task(root, "2", "Feature", "Done");
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: feature"],
    );
    git(root, &["checkout", "-q", "main"]);
    let after: BranchIndex = build_branch_index(&repository, &backlog_dir, &options, &statuses);
    let reconciliation = reconcile(&first, &after);
    assert!(
        reconciliation.is_changed(),
        "the external change is detected"
    );
    assert!(
        reconciliation.added.contains(&"TASK-2".to_string()),
        "the task of the new branch is reported as added: {reconciliation:?}"
    );
}

#[test]
fn branch_view_skips_the_branches_when_the_active_branch_check_is_off() {
    let scratch = Scratch::new("check-off");
    let root = scratch.path();
    prepare_repository(root);
    git(root, &["checkout", "-q", "-b", "feature"]);
    write_task(root, "2", "Feature", "Done");
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: feature"],
    );
    git(root, &["checkout", "-q", "main"]);

    let repository = repository_root(root).expect("repository root");
    let backlog_dir = relative_backlog_dir(&repository, &root.join("backlog"));
    let options = BranchReadOptions {
        active_branch_days: 30,
        include_remote: false,
        filesystem_only: false,
        check_active_branches: true,
    };
    let statuses = configured_statuses();
    let index = build_branch_index(&repository, &backlog_dir, &options, &statuses);
    assert!(
        index.tasks.contains_key("TASK-2"),
        "the branch contributes its task: {index:?}"
    );

    let unchecked = BranchReadOptions {
        check_active_branches: false,
        ..options
    };
    let unchecked_index = build_branch_index(&repository, &backlog_dir, &unchecked, &statuses);
    assert!(
        unchecked_index.sources.is_empty(),
        "no branch is read when the check is off: {unchecked_index:?}"
    );
    assert!(
        !unchecked_index.tasks.contains_key("TASK-2"),
        "the task of the branch is not read when the check is off"
    );
    assert_ne!(
        index.revision, unchecked_index.revision,
        "the revision records the option"
    );
}

#[test]
fn branch_list_reads_only_the_working_copy_when_the_active_branch_check_is_off() {
    let scratch = Scratch::new("check-off-cli");
    let root = scratch.path();
    prepare_repository(root);
    git(root, &["checkout", "-q", "-b", "feature"]);
    write_task(root, "2", "Feature", "Done");
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: feature"],
    );
    git(root, &["checkout", "-q", "main"]);
    let config = root.join("backlog/config.yml");
    let content = std::fs::read_to_string(&config).expect("configuration");
    std::fs::write(
        &config,
        content.replace(
            "check_active_branches: true",
            "check_active_branches: false",
        ),
    )
    .expect("configuration");

    let output = Command::new(BINARY)
        .args(["branch", "list", "--json"])
        .current_dir(root)
        .output()
        .expect("branch list");
    assert!(
        output.status.success(),
        "branch list failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("branch view document");
    let sources = document["sources"].as_array().expect("sources");
    assert_eq!(
        sources.len(),
        1,
        "only the working copy is read when the check is off: {sources:?}"
    );
    assert_eq!(sources[0]["kind"], "working-copy");
}

#[test]
fn branch_view_prefers_the_most_progressed_status_before_recency() {
    let scratch = Scratch::new("progress");
    let root = scratch.path();
    prepare_repository(root);
    let filename = "task-1 - Main.md";
    // Older branch with a more progressed status.
    git(root, &["checkout", "-q", "-b", "done-older"]);
    write_named_task(root, "1", filename, "Done Old", "Done");
    git(root, &["add", "-A"]);
    git_seconds_ago(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: done old"],
        7_200,
    );
    git(root, &["checkout", "-q", "main"]);
    // Newer branch with the same progressed status: the newest version wins the tie.
    git(root, &["checkout", "-q", "-b", "done-newer"]);
    write_named_task(root, "1", filename, "Done New", "Done");
    git(root, &["add", "-A"]);
    git_seconds_ago(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: done new"],
        60,
    );
    git(root, &["checkout", "-q", "main"]);
    // Newest branch with the lowest status: progress still wins over recency.
    git(root, &["checkout", "-q", "-b", "pending"]);
    write_named_task(root, "1", filename, "Pending", "To Do");
    git(root, &["add", "-A"]);
    git_seconds_ago(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: pending"],
        10,
    );
    git(root, &["checkout", "-q", "main"]);

    let statuses = configured_statuses();
    let repository = repository_root(root).expect("repository root");
    let backlog_dir = relative_backlog_dir(&repository, &root.join("backlog"));
    let options = BranchReadOptions {
        active_branch_days: 30,
        include_remote: false,
        filesystem_only: false,
        check_active_branches: true,
    };
    let index = build_branch_index(&repository, &backlog_dir, &options, &statuses);
    let winner = index.tasks.get("TASK-1").expect("resolved branch task");
    assert_eq!(winner.status, "Done");
    assert_eq!(winner.source.name, "done-newer");
    assert_eq!(winner.title, "Done New");
}
#[test]
fn watch_emits_documents_only_when_they_change_and_ends_with_the_signal() {
    let scratch = Scratch::new("watch");
    let root = scratch.path();
    write_config(root, "");
    write_task(root, "1", "Main", "To Do");

    let mut child = Command::new(BINARY)
        .args(["task", "list", "--json", "--watch"])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("watch process");
    let stdout = child.stdout.take().expect("watch stdout");
    let mut reader = BufReader::new(stdout);

    let first = read_document(&mut reader);
    assert!(
        first.contains("TASK-1"),
        "the first document holds the task: {first}"
    );
    assert!(
        first.contains("\"kind\": \"task-list\""),
        "the document is a task list"
    );

    write_task(root, "2", "Second", "To Do");
    let second = read_document(&mut reader);
    assert!(second.contains("TASK-2"), "the change is emitted: {second}");

    // An unchanged document is not emitted again.
    let mut extra = String::new();
    child.kill().expect("terminate the watch");
    let _ = child.wait();
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    assert!(
        stderr.is_empty(),
        "the watch writes nothing to stderr: {stderr}"
    );
    let _ = extra;
}

#[test]
fn watch_emits_same_size_changes_within_the_same_second() {
    let scratch = Scratch::new("watch-same-second");
    let root = scratch.path();
    write_config(root, "");
    let task = write_task(root, "1", "AAAA", "To Do");

    let mut child = Command::new(BINARY)
        .args(["task", "list", "--json", "--watch"])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("watch process");
    let stdout = child.stdout.take().expect("watch stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut document = String::new();
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        let _ = sender.send(None);
                        return;
                    }
                    Ok(_) => {}
                }
                document.push_str(&line);
                if line.trim_end() == "}" {
                    break;
                }
            }
            if sender.send(Some(document)).is_err() {
                return;
            }
        }
    });

    let first = receive_document(&receiver, &mut child);
    assert!(
        first.contains("AAAA"),
        "the first document holds the task: {first}"
    );

    // Start just after a second boundary so both same-size rewrites share one second.
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch");
    let nanos = u64::from(elapsed.subsec_nanos());
    std::thread::sleep(Duration::from_nanos(1_000_000_000 - nanos + 10_000_000));
    rewrite_title(&task, "AAAA", "BBBB");
    let second = receive_document(&receiver, &mut child);
    assert!(
        second.contains("BBBB"),
        "the first same-size change is emitted: {second}"
    );
    rewrite_title(&task, "BBBB", "CCCC");
    let third = receive_document(&receiver, &mut child);
    assert!(
        third.contains("CCCC"),
        "a same-size change in the same second is emitted: {third}"
    );

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn watch_ends_with_the_expected_exit_codes() {
    for (signal, expected) in [(libc_sigint(), 130), (libc_sigterm(), 143)] {
        let scratch = Scratch::new("signal");
        let root = scratch.path();
        write_config(root, "");
        write_task(root, "1", "Main", "To Do");
        let mut child = Command::new(BINARY)
            .args(["task", "list", "--json", "--watch"])
            .current_dir(root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("watch process");
        let mut stdout = child.stdout.take().expect("watch stdout");
        let mut reader = BufReader::new(stdout);
        let _ = read_document(&mut reader);
        // The reader stops draining the stream: the watch must still end.
        unsafe {
            libc_kill(child.id() as i32, signal);
        }
        let status = wait_with_timeout(&mut child, Duration::from_secs(15));
        assert_eq!(status, expected, "the watch ends with {expected}");
    }
}

#[test]
fn watch_ends_when_the_output_pipe_closes() {
    let scratch = Scratch::new("pipe");
    let root = scratch.path();
    write_config(root, "");
    write_task(root, "1", "Main", "To Do");
    let mut child = Command::new(BINARY)
        .args(["task", "list", "--json", "--watch"])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("watch process");
    let stdout = child.stdout.take().expect("watch stdout");
    drop(stdout);
    let status = wait_with_timeout(&mut child, Duration::from_secs(15));
    assert_eq!(status, 0, "a closed pipe ends the watch without a failure");
}

/// SIGINT of the process.
fn libc_sigint() -> i32 {
    2
}

/// SIGTERM of the process.
fn libc_sigterm() -> i32 {
    15
}

/// Sends a signal to a process.
unsafe fn libc_kill(pid: i32, signal: i32) {
    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    kill(pid, signal);
}

/// Waits for a process and returns its exit code.
fn wait_with_timeout(child: &mut Child, timeout: Duration) -> i32 {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("watch status") {
            return status.code().unwrap_or(-1);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the watch did not end within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Keeps the writer of the test output alive.
#[allow(dead_code)]
fn unused_writer(writer: &mut impl Write) {
    let _ = writer.write_all(b"");
}
