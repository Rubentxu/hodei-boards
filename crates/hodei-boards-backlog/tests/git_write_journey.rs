//! Durable journey for the Git write adapter (HDB-197): through the
//! public `git_write` API only, with real Git in a temporary
//! repository, a commit built on a temporary index leaves a peer's
//! staged work staged and unstaged work unstaged, and a concurrent
//! commit that moves HEAD while the operation is in flight becomes
//! the parent of the landed commit without losing either change.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::git_write;
use hodei_boards_backlog::ProjectContext;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const TASK_REL: &str = "backlog/tasks/task-1 - Alpha.md";

fn config_text() -> String {
    "project_name: \"Git Write Journey\"\n\
     default_status: \"To Do\"\n\
     statuses: [\"To Do\", \"In Progress\", \"Done\"]\n\
     labels: []\n\
     date_format: \"yyyy-mm-dd\"\n\
     max_column_width: 20\n\
     default_editor: \"/usr/bin/msedit\"\n\
     auto_open_browser: true\n\
     default_port: 6420\n\
     browser_hostname: \"127.0.0.1\"\n\
     remote_operations: false\n\
     auto_commit: true\n\
     filesystem_only: false\n\
     bypass_git_hooks: false\n\
     check_active_branches: false\n\
     active_branch_days: 30\n\
     task_prefix: \"task\"\n"
        .to_string()
}

fn unique_repo(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-git-write-journey-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/tasks")).expect("create project dirs");
    root
}

fn isolated(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
}

/// Git for fixture setup: never runs repository hooks.
fn git_fixture(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
    isolated(&mut command).output().expect("run git fixture")
}

fn git_ok(dir: &Path, args: &[&str]) {
    let output = git_fixture(dir, args);
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Git for plain assertions against the finished repository state.
fn git_text(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args);
    let output = isolated(&mut command).output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn head_content(repo: &Path, relative: &str) -> String {
    git_text(repo, &["show", &format!("HEAD:{relative}")])
}

fn staged_content(repo: &Path, relative: &str) -> String {
    git_text(repo, &["show", &format!(":{relative}")])
}

/// Creates a repository whose baseline commit holds the task file and
/// three side files the journey then treats differently.
fn setup_repo(tag: &str) -> (PathBuf, PathBuf) {
    let repo = unique_repo(tag);
    fs::write(repo.join("backlog/config.yml"), config_text()).expect("write config");
    let task_path = repo.join(TASK_REL);
    fs::write(&task_path, "task v1\n").expect("write task v1");
    fs::write(repo.join("peer.txt"), "peer v1\n").expect("write peer v1");
    fs::write(repo.join("other.txt"), "other v1\n").expect("write other v1");
    fs::write(repo.join("concurrent.txt"), "concurrent v1\n").expect("write concurrent v1");
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    git_ok(&repo, &["config", "user.name", "Hodei Test"]);
    git_ok(&repo, &["config", "user.email", "test@example.invalid"]);
    git_ok(&repo, &["add", "-A"]);
    git_ok(&repo, &["commit", "-q", "-m", "chore: baseline"]);
    (repo, task_path)
}

/// The in-process `git_write` calls spawn Git directly, so isolate
/// them from any global hook or signing configuration of the host.
fn isolate_process_git_env() {
    std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    std::env::set_var("GIT_TERMINAL_PROMPT", "0");
}

/// Stages this operation's task change through the public API, a
/// peer's staged change directly, and leaves a third file unstaged.
fn stage_owning_change(repo: &Path, context: &ProjectContext, task_path: &Path) {
    fs::write(task_path, "task v2\n").expect("write task v2");
    git_write::stage_add_file(context, task_path).expect("stage own task file");
    fs::write(repo.join("peer.txt"), "peer v2\n").expect("write peer v2");
    git_ok(repo, &["add", "--", "peer.txt"]);
    fs::write(repo.join("other.txt"), "other v2\n").expect("write other v2");
}

#[test]
fn previous_index_stays_intact_around_the_owning_commit() {
    let (repo, task_path) = setup_repo("index");
    isolate_process_git_env();
    let context = ProjectContext::open(&repo).expect("open project");
    stage_owning_change(&repo, &context, &task_path);
    let baseline = git_text(&repo, &["rev-parse", "HEAD"]);

    git_write::commit_files(&context, "Update task TASK-1", &[task_path.clone()])
        .expect("owning commit lands");

    // The landed commit carries only the owning path, on the baseline.
    assert_eq!(git_text(&repo, &["rev-parse", "HEAD^"]), baseline);
    assert_eq!(
        git_text(&repo, &["log", "-1", "--format=%s"]),
        "Update task TASK-1"
    );
    assert_eq!(head_content(&repo, TASK_REL), "task v2");
    assert_eq!(head_content(&repo, "peer.txt"), "peer v1");
    assert_eq!(head_content(&repo, "other.txt"), "other v1");
    assert_eq!(head_content(&repo, "concurrent.txt"), "concurrent v1");

    // The repository index still holds exactly the peer's staged work,
    // and the unstaged file is still unstaged.
    assert_eq!(
        git_text(&repo, &["diff", "--cached", "--name-only"]),
        "peer.txt"
    );
    assert_eq!(staged_content(&repo, "peer.txt"), "peer v2");
    assert_eq!(git_text(&repo, &["diff", "--name-only"]), "other.txt");
    assert_eq!(
        fs::read_to_string(repo.join("other.txt")).expect("read other"),
        "other v2\n"
    );
}

/// A pre-commit hook that lands a concurrent commit on its own
/// temporary index while the owning operation is still preparing
/// its commit: HEAD moves under the operation before its
/// compare-and-swap update.
const CONCURRENT_PRE_COMMIT: &str = "#!/bin/sh\n\
if [ -f concurrent.done ]; then exit 0; fi\n\
touch concurrent.done\n\
printf 'concurrent v2\\n' > concurrent.txt\n\
export GIT_INDEX_FILE=\"$PWD/.git/concurrent-index\"\n\
rm -f \"$GIT_INDEX_FILE\"\n\
git read-tree HEAD || exit 1\n\
git add -- concurrent.txt || exit 1\n\
tree=$(git write-tree) || exit 1\n\
parent=$(git rev-parse HEAD) || exit 1\n\
new=$(printf 'Concurrent work\\n' | git commit-tree \"$tree\" -p \"$parent\") || exit 1\n\
git update-ref HEAD \"$new\" \"$parent\" || exit 1\n\
rm -f \"$GIT_INDEX_FILE\"\n\
unset GIT_INDEX_FILE\n\
git add -- concurrent.txt || exit 1\n\
exit 0\n";

fn install_concurrent_hook(repo: &Path) {
    let hook_path = repo.join(".git/hooks/pre-commit");
    fs::write(&hook_path, CONCURRENT_PRE_COMMIT).expect("write pre-commit hook");
    fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).expect("chmod hook");
}

#[test]
fn concurrent_head_commit_becomes_the_parent_and_keeps_both_trees() {
    let (repo, task_path) = setup_repo("race");
    isolate_process_git_env();
    let context = ProjectContext::open(&repo).expect("open project");
    stage_owning_change(&repo, &context, &task_path);
    install_concurrent_hook(&repo);
    let baseline = git_text(&repo, &["rev-parse", "HEAD"]);

    git_write::commit_files(&context, "Update task TASK-1", &[task_path.clone()])
        .expect("owning commit lands on the moved HEAD");

    // The hook really moved HEAD, so the race was exercised.
    assert!(
        repo.join("concurrent.done").exists(),
        "pre-commit hook must have landed the concurrent commit"
    );
    let concurrent_head = git_text(&repo, &["rev-parse", "HEAD^"]);
    assert_ne!(concurrent_head, baseline);
    assert_eq!(git_text(&repo, &["rev-parse", "HEAD^^"]), baseline);
    assert_eq!(
        git_text(&repo, &["log", "-1", "--format=%s", "HEAD^"]),
        "Concurrent work"
    );
    assert_eq!(
        git_text(&repo, &["log", "-1", "--format=%s"]),
        "Update task TASK-1"
    );

    // The landed tree carries both changes and neither side file.
    assert_eq!(head_content(&repo, TASK_REL), "task v2");
    assert_eq!(head_content(&repo, "concurrent.txt"), "concurrent v2");
    assert_eq!(head_content(&repo, "peer.txt"), "peer v1");
    assert_eq!(head_content(&repo, "other.txt"), "other v1");

    // The peer's staged work and the unstaged file survive the race.
    assert_eq!(
        git_text(&repo, &["diff", "--cached", "--name-only"]),
        "peer.txt"
    );
    assert_eq!(staged_content(&repo, "peer.txt"), "peer v2");
    assert_eq!(git_text(&repo, &["diff", "--name-only"]), "other.txt");
}
