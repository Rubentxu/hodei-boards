//! Integration tests for HDB-80 (DIST-GIT2): branch, commit and
//! merge registration from captured hook events, with real
//! temporary Git repositories - worktree add/switch revalidation
//! and file-restore stability, external vs Boards commits linked
//! once, unresolved merges never integrated, and hook failure
//! diagnostics that reconcile later without network or recursion.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::workspace::{
    task_worktree_manifest_path, TaskWorktreeEntryStatus, TaskWorktreeManifest,
    TaskWorktreeManifestEntry,
};
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb80-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn config(auto_commit: bool) -> String {
    format!(
        "project_name: \"Events Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: {auto_commit}\nfilesystem_only: false\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n"
    )
}

fn make_project(root: &Path, auto_commit: bool) {
    for dir in ["backlog/tasks", "backlog/drafts"] {
        fs::create_dir_all(root.join(dir)).expect("project dirs");
    }
    fs::write(root.join("backlog/config.yml"), config(auto_commit)).expect("config");
}

fn isolated(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
}

/// Git with hooks disabled: arranges history without managed events.
fn git_setup(project: &Path, args: &[&str]) -> Output {
    let mut command = Command::new("git");
    command
        .current_dir(project)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
    isolated(&mut command).output().expect("run git setup")
}

fn git_setup_ok(project: &Path, args: &[&str]) {
    assert_success(&git_setup(project, args), &format!("git setup {args:?}"));
}

/// Git with the real local hook chain: the scenario under test.
fn git_real_env(project: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new("git");
    command
        .current_dir(project)
        .args(["-c", "commit.gpgsign=false"])
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    isolated(&mut command).output().expect("run git")
}

fn git_real(project: &Path, args: &[&str]) -> Output {
    git_real_env(project, args, &[])
}

fn git_real_ok(project: &Path, args: &[&str]) -> Output {
    let output = git_real(project, args);
    assert_success(&output, &format!("git {args:?}"));
    output
}

fn assert_success(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_text(project: &Path, args: &[&str]) -> String {
    let output = git_setup(project, args);
    assert_success(&output, &format!("git {args:?}"));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn init_repository(project: &Path) {
    git_setup_ok(project, &["init", "-q", "-b", "main"]);
    git_setup_ok(project, &["config", "user.name", "Hodei Test"]);
    git_setup_ok(project, &["config", "user.email", "test@example.invalid"]);
    fs::write(project.join("f.txt"), "base\n").expect("base file");
    git_setup_ok(project, &["add", "-A"]);
    git_setup_ok(
        project,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
}

fn commit_setup(project: &Path, file: &str, content: &str, message: &str) {
    fs::write(project.join(file), content).expect("write change");
    git_setup_ok(project, &["add", file]);
    git_setup_ok(project, &["commit", "-q", "--no-verify", "-m", message]);
}

fn commit_real(project: &Path, file: &str, content: &str, message: &str, env: &[(&str, &str)]) {
    fs::write(project.join(file), content).expect("write change");
    let add = git_real_env(project, &["add", file], env);
    assert_success(&add, "git add");
    let commit = git_real_env(project, &["commit", "-q", "-m", message], env);
    assert_success(&commit, "git commit");
}

fn run_with_env(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(cwd)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env("NO_COLOR", "1")
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    isolated(&mut command).output().expect("run hodei-boards")
}

fn run(project: &Path, args: &[&str]) -> Output {
    run_with_env(project, args, &[])
}

fn install_hooks(project: &Path) {
    let install = run(project, &["hooks", "install"]);
    assert!(
        install.status.success(),
        "hooks install: {}",
        stderr(&install)
    );
}

fn reconcile(project: &Path) -> Value {
    let output = run(project, &["hooks", "reconcile", "--json"]);
    assert!(
        output.status.success(),
        "hooks reconcile: {}\n{}",
        stdout(&output),
        stderr(&output)
    );
    serde_json::from_str(&stdout(&output)).expect("reconcile JSON")
}

fn links(report: &Value) -> Vec<Value> {
    report["links"].as_array().expect("links array").clone()
}

fn links_with<'a>(report: &'a Value, predicate: impl Fn(&Value) -> bool) -> Vec<Value> {
    links(report)
        .into_iter()
        .filter(|link| predicate(link))
        .collect()
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Whether a captured worktree root names `path`, symlink-tolerant.
fn captured_root_is(link: &Value, path: &Path) -> bool {
    link["checkout"]["worktreeRoot"]
        .as_str()
        .is_some_and(|root| canonical(Path::new(root)) == canonical(path))
}

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent dir");
    }
    fs::write(path, content).expect("write file");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

const PREV_COUNTER: &str = "#!/bin/sh\necho prev >> prev.log\n";

/// Durable task-worktree manifest binding TASK-1 to the prepared
/// tree on `feature/task-1`, as `worktree start` (HDB-86) writes it.
fn write_task_manifest(repo: &Path, worktree: &Path, branch: &str) {
    let common = canonical(&repo.join(".git"));
    let manifest = TaskWorktreeManifest {
        version: 1,
        task_id: "TASK-1".to_string(),
        session_id: "session-1".to_string(),
        actor: "tester".to_string(),
        claim_scope: "scope".to_string(),
        claim_generation: 1,
        primary_root: canonical(repo),
        primary_common_dir: common.clone(),
        entries: vec![TaskWorktreeManifestEntry {
            source: canonical(repo),
            source_common_dir: common.clone(),
            worktree: worktree.to_path_buf(),
            branch: branch.to_string(),
            status: TaskWorktreeEntryStatus::Ready,
            error: None,
        }],
    };
    let path = task_worktree_manifest_path(&common, "TASK-1", "session-1");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("manifest dir");
    }
    fs::write(
        &path,
        serde_json::to_string_pretty(&manifest).expect("manifest json"),
    )
    .expect("write manifest");
}

#[test]
fn worktree_add_and_switch_revalidate_and_file_restore_keeps_task() {
    let root = unique_dir("worktree");
    let repo = root.join("project");
    fs::create_dir_all(&repo).expect("repo dir");
    make_project(&repo, false);
    init_repository(&repo);
    git_setup_ok(&repo, &["branch", "other"]);
    git_setup_ok(&repo, &["checkout", "-q", "-b", "feature/task-1"]);
    commit_setup(&repo, "f.txt", "feat\n", "feat: task work");
    git_setup_ok(&repo, &["checkout", "-q", "main"]);
    install_hooks(&repo);

    let worktree = root.with_file_name(format!(
        "{}-wt",
        root.file_name().expect("dir name").to_string_lossy()
    ));
    write_task_manifest(&repo, &worktree, "feature/task-1");
    // Real `git worktree add` fires post-checkout in the new tree.
    git_real_ok(
        &repo,
        &[
            "worktree",
            "add",
            &worktree.to_string_lossy(),
            "feature/task-1",
        ],
    );

    let report = reconcile(&repo);
    let bound: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "checkout"
            && link["branch"] == "feature/task-1"
            && link["checkout"]["branch"] == "feature/task-1"
            && link["taskId"] == "TASK-1"
    });
    assert_eq!(bound.len(), 1, "worktree add link bound once: {report}");
    assert!(
        bound[0]["suggestedTaskIds"]
            .as_array()
            .is_some_and(|s| s.is_empty()),
        "exact binding suggests nothing: {bound:?}"
    );
    assert!(
        captured_root_is(&bound[0], &worktree),
        "captured destination is the new worktree: {bound:?}"
    );
    assert_eq!(bound[0]["fileOnly"], false);

    // Restoring a file fires post-checkout with the file flag: the
    // task binding must not change and no branch change appears.
    fs::write(worktree.join("f.txt"), "dirty\n").expect("dirty file");
    git_real_ok(&worktree, &["checkout", "-q", "HEAD", "--", "f.txt"]);
    let report = reconcile(&repo);
    let file_only: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "checkout" && link["fileOnly"] == true
    });
    assert_eq!(file_only.len(), 1, "one file-only checkout: {report}");
    assert_eq!(file_only[0]["taskId"], "TASK-1", "restore keeps the task");
    assert_eq!(file_only[0]["branch"], "feature/task-1");
    let still_bound: Vec<Value> = links_with(&report, |link| {
        link["taskId"] == "TASK-1" && link["pending"] == false
    });
    assert!(!still_bound.is_empty(), "bound links stay bound: {report}");

    // Switching the task worktree away: the captured bound link is
    // revalidated as drifted (pending) but its task never moves to
    // whatever the checkout shows now.
    // `other` is free: `main` stays checked out in the primary tree.
    git_real_ok(&worktree, &["switch", "other"]);
    let report = reconcile(&repo);
    let drifted: Vec<Value> = links_with(&report, |link| {
        link["taskId"] == "TASK-1"
            && link["branch"] == "feature/task-1"
            && link["fileOnly"] == false
            && captured_root_is(link, &worktree)
            && link["pending"] == true
    });
    assert_eq!(
        drifted.len(),
        1,
        "captured link preserved as pending: {report}"
    );
    assert!(
        drifted[0]["diagnostics"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item
                .as_str()
                .is_some_and(|text| text.contains("checkout changed")))),
        "drift diagnostic recorded: {drifted:?}"
    );
    let on_main: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "checkout" && link["branch"] == "other" && captured_root_is(link, &worktree)
    });
    assert_eq!(
        on_main.len(),
        1,
        "switch recorded at captured destination: {report}"
    );
    assert_eq!(
        on_main[0]["taskId"],
        Value::Null,
        "other branch in that tree binds nothing"
    );

    // The same branch name in the primary checkout only suggests.
    git_real_ok(&repo, &["checkout", "-q", "feature/task-1"]);
    let report = reconcile(&repo);
    let suggested: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "checkout"
            && link["branch"] == "feature/task-1"
            && captured_root_is(link, &repo)
    });
    assert_eq!(suggested.len(), 1, "primary checkout link: {report}");
    assert_eq!(
        suggested[0]["taskId"],
        Value::Null,
        "branch name alone never assigns"
    );
    assert_eq!(
        suggested[0]["suggestedTaskIds"],
        serde_json::json!(["TASK-1"]),
        "branch coincidence only suggests: {suggested:?}"
    );

    // Switching back clears the drift on the next reconciliation.
    git_real_ok(&repo, &["switch", "main"]);
    git_real_ok(&worktree, &["switch", "feature/task-1"]);
    let report = reconcile(&repo);
    let settled: Vec<Value> = links_with(&report, |link| {
        link["taskId"] == "TASK-1" && link["branch"] == "feature/task-1" && link["pending"] == false
    });
    assert!(
        !settled.is_empty(),
        "drift clears after switching back: {report}"
    );
}

#[test]
fn external_and_boards_commits_are_linked_once() {
    let root = unique_dir("commits");
    let repo = root.join("project");
    fs::create_dir_all(&repo).expect("repo dir");
    make_project(&repo, true);
    init_repository(&repo);
    install_hooks(&repo);

    // A commit emitted by Boards itself (auto-commit on task
    // create) plus its post-commit hook event converge on one link.
    let create = run(&repo, &["task", "create", "Linked Work"]);
    assert!(
        create.status.success(),
        "task create: {}\n{}",
        stdout(&create),
        stderr(&create)
    );
    let boards_sha = git_text(&repo, &["rev-parse", "HEAD"]);
    for _ in 0..2 {
        let report = reconcile(&repo);
        let found: Vec<Value> = links_with(&report, |link| link["commit"] == boards_sha);
        assert_eq!(
            found.len(),
            1,
            "Boards commit linked exactly once: {report}"
        );
        assert_eq!(found[0]["kind"], "commit");
        assert_eq!(found[0]["source"], "boards-and-hook", "{found:?}");
        assert_eq!(
            found[0]["taskId"], "TASK-1",
            "Boards subject hint: {found:?}"
        );
    }

    // An external commit by the person links by the same identity,
    // also exactly once across repeated reconciliations.
    commit_real(
        &repo,
        "external.txt",
        "external\n",
        "feat: external work",
        &[],
    );
    let external_sha = git_text(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(external_sha, boards_sha);
    for _ in 0..2 {
        let report = reconcile(&repo);
        let found: Vec<Value> = links_with(&report, |link| link["commit"] == external_sha);
        assert_eq!(
            found.len(),
            1,
            "external commit linked exactly once: {report}"
        );
        assert_eq!(found[0]["source"], "hook-event", "{found:?}");
        assert_eq!(found[0]["taskId"], Value::Null);
    }

    // The Rust twin re-records the identical occurrence the shell
    // script already wrote (HDB-106): presenting the shell line's
    // own EventId collapses onto its receipt — same semantic key,
    // no second line.
    let log_path = repo.join(".git/hodei-boards/hook-events.log");
    let shell_log = fs::read_to_string(&log_path).expect("event log");
    let shell_line = shell_log
        .lines()
        .find(|line| {
            line.contains("\tpost-commit\t") && line.contains(&format!("\thead={external_sha}\t"))
        })
        .expect("shell post-commit line for the external commit");
    let mut shell_fields = shell_line.split('\t');
    assert_eq!(
        shell_fields.next(),
        Some("v4"),
        "shell writes minimized v4: {shell_line}"
    );
    let _ = shell_fields.next();
    let shell_event_id = shell_fields.next().expect("shell event id");
    let shell_key = shell_fields.next().expect("shell semantic key");
    let capture = hodei_boards_backlog::git_hooks::HookCheckoutCapture::capture_at(&repo);
    let receipt = hodei_boards_backlog::git_hooks::record_hook_event_occurrence(
        &repo.join(".git"),
        "post-commit",
        &external_sha,
        &[],
        b"",
        Some(&capture),
        &hodei_boards_backlog::git_hooks::EventId::new(shell_event_id)
            .expect("valid shell event id"),
    )
    .expect("rust twin record");
    assert!(
        !receipt.recorded && receipt.duplicate,
        "same occurrence collapses onto its receipt: {receipt:?}"
    );
    assert_eq!(
        receipt.idempotency_key.as_str(),
        shell_key,
        "shell and Rust semantic keys must agree for the same occurrence"
    );

    // Replaying the post-commit hook is a NEW occurrence (fresh
    // EventId, same content) and appends its own line, yet the
    // commit identity still converges on exactly one link.
    let before = fs::read_to_string(&log_path).expect("event log");
    let replay = {
        let mut command = Command::new(repo.join(".git/hooks/post-commit"));
        command.current_dir(&repo).stdin(Stdio::null());
        isolated(&mut command).output().expect("replay hook")
    };
    assert_success(&replay, "post-commit replay");
    let after = fs::read_to_string(&log_path).expect("event log");
    assert_eq!(
        after.lines().count(),
        before.lines().count() + 1,
        "replay is a new occurrence line: {after}"
    );
    let report = reconcile(&repo);
    let found: Vec<Value> = links_with(&report, |link| link["commit"] == external_sha);
    assert_eq!(found.len(), 1, "replay adds no link: {report}");
}

#[test]
fn clean_merge_is_integrated() {
    let root = unique_dir("cleanmerge");
    let repo = root.join("project");
    fs::create_dir_all(&repo).expect("repo dir");
    make_project(&repo, false);
    init_repository(&repo);
    git_setup_ok(&repo, &["checkout", "-q", "-b", "clean"]);
    commit_setup(&repo, "clean.txt", "clean\n", "feat: clean");
    git_setup_ok(&repo, &["checkout", "-q", "main"]);
    install_hooks(&repo);

    git_real_ok(&repo, &["merge", "-q", "clean"]);
    let merged_head = git_text(&repo, &["rev-parse", "HEAD"]);
    let report = reconcile(&repo);
    let found: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "merge" && link["commit"] == merged_head
    });
    assert_eq!(found.len(), 1, "clean merge linked once: {report}");
    assert_eq!(found[0]["integrated"], true);
    assert_eq!(found[0]["pending"], false);
}

#[test]
fn unresolved_merge_is_never_integrated_and_recovers_after_resolution() {
    let root = unique_dir("conflict");
    let repo = root.join("project");
    fs::create_dir_all(&repo).expect("repo dir");
    make_project(&repo, false);
    init_repository(&repo);
    git_setup_ok(&repo, &["checkout", "-q", "-b", "feature"]);
    commit_setup(&repo, "f.txt", "feat\n", "feat: change");
    git_setup_ok(&repo, &["checkout", "-q", "main"]);
    commit_setup(&repo, "f.txt", "main\n", "main: change");
    install_hooks(&repo);

    // A real conflicted merge: Git fires no post-merge, and no
    // merge may figure as integrated while it stands unresolved.
    let merge = git_real(&repo, &["merge", "feature"]);
    assert!(!merge.status.success(), "conflicting merge must stop");
    assert!(repo.join(".git/MERGE_HEAD").exists(), "merge in progress");
    let main_head = git_text(&repo, &["rev-parse", "HEAD"]);
    let report = reconcile(&repo);
    let integrated: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "merge" && link["integrated"] == true
    });
    assert!(
        integrated.is_empty(),
        "nothing integrated during conflict: {report}"
    );
    assert!(
        report["diagnostics"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item
                .as_str()
                .is_some_and(|t| t.contains("merge in progress")))),
        "in-progress diagnostic surfaced: {report}"
    );

    // Even a premature post-merge event for the current HEAD must
    // reconcile as pending and unintegrated, never as integrated.
    let state = repo.join(".git/hodei-boards");
    fs::create_dir_all(&state).expect("state dir");
    let crafted = format!(
        "v2\tpost-merge\tcrafteddigest\targs=0\thead={main_head}\tstdin=\tbranch=main\troot={}\tgitdir={}\tcommon={}\tdetached=0\n",
        canonical(&repo).display(),
        canonical(&repo.join(".git")).display(),
        canonical(&repo.join(".git")).display(),
    );
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("hook-events.log"))
        .expect("event log");
    log.write_all(crafted.as_bytes()).expect("append crafted");
    drop(log);
    let report = reconcile(&repo);
    let found: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "merge" && link["commit"] == main_head
    });
    assert_eq!(
        found.len(),
        1,
        "premature merge event linked pending: {report}"
    );
    assert_eq!(found[0]["integrated"], false, "{found:?}");
    assert_eq!(found[0]["pending"], true, "{found:?}");

    // Resolving and committing finishes the merge: the same link
    // reconciles to integrated, and the merge commit itself links
    // as an integrated merge, exactly once each.
    fs::write(repo.join("f.txt"), "resolved\n").expect("resolution");
    git_real_ok(&repo, &["add", "f.txt"]);
    git_real_ok(&repo, &["commit", "-q", "-m", "Merge branch feature"]);
    assert!(!repo.join(".git/MERGE_HEAD").exists());
    let merge_sha = git_text(&repo, &["rev-parse", "HEAD"]);
    let report = reconcile(&repo);
    let premature: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "merge" && link["commit"] == main_head
    });
    assert_eq!(premature.len(), 1, "{report}");
    assert_eq!(
        premature[0]["integrated"], true,
        "recovered after resolution: {premature:?}"
    );
    assert_eq!(premature[0]["pending"], false, "{premature:?}");
    let merged: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "merge" && link["commit"] == merge_sha
    });
    assert_eq!(merged.len(), 1, "merge commit linked once: {report}");
    assert_eq!(merged[0]["integrated"], true);
    let unresolved: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "merge" && link["integrated"] == false
    });
    assert!(
        unresolved.is_empty(),
        "no pending merge figures unintegrated: {report}"
    );
}

#[test]
fn hook_failure_is_recoverable_without_network_or_recursion() {
    let root = unique_dir("failure");
    let repo = root.join("project");
    fs::create_dir_all(&repo).expect("repo dir");
    make_project(&repo, false);
    init_repository(&repo);
    write_executable(&repo.join(".git/hooks/post-commit"), PREV_COUNTER);
    install_hooks(&repo);

    let dead_proxy: &[(&str, &str)] = &[
        ("http_proxy", "http://127.0.0.1:9"),
        ("https_proxy", "http://127.0.0.1:9"),
        ("GIT_TERMINAL_PROMPT", "0"),
    ];
    let prev_count = |repo: &Path| -> usize {
        fs::read_to_string(repo.join("prev.log"))
            .map(|text| text.lines().filter(|line| !line.trim().is_empty()).count())
            .unwrap_or(0)
    };

    // No server, no network route: the commit succeeds at once
    // and only the local previous hook runs.
    commit_real(&repo, "one.txt", "one\n", "feat: one", dead_proxy);
    assert_eq!(prev_count(&repo), 1, "previous hook ran once");
    let first_sha = git_text(&repo, &["rev-parse", "HEAD"]);

    // Reconciliation never re-enters the hook chain.
    let before = prev_count(&repo);
    let output = run_with_env(&repo, &["hooks", "reconcile", "--json"], dead_proxy);
    assert_success(&output, "reconcile under dead proxy");
    assert_eq!(prev_count(&repo), before, "reconcile fired no hook");

    // A local recording failure cannot block Git: the commit
    // lands, delegation still happens, and a recoverable
    // diagnostic is left behind.
    let log_path = repo.join(".git/hodei-boards/hook-events.log");
    fs::remove_file(&log_path).expect("remove event log");
    fs::create_dir_all(&log_path).expect("log path as directory");
    commit_real(&repo, "two.txt", "two\n", "feat: two", dead_proxy);
    assert_eq!(prev_count(&repo), 2, "previous hook still delegated first");
    let failures = repo.join(".git/hodei-boards/hook-failures.log");
    let failure_text = fs::read_to_string(&failures).expect("failure diagnostic");
    assert!(
        failure_text.contains("event-log-append-failed"),
        "recoverable diagnostic recorded: {failure_text}"
    );

    // After fixing the local state, reconciliation surfaces the
    // stored diagnostic and records new events again, still
    // without firing any hook.
    fs::remove_dir_all(&log_path).expect("remove log dir");
    fs::write(&log_path, "").expect("empty event log");
    let report = reconcile(&repo);
    assert!(
        report["diagnostics"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item
                .as_str()
                .is_some_and(|t| t.contains("event-log-append-failed")))),
        "diagnostic recovered into the report: {report}"
    );
    let first: Vec<Value> = links_with(&report, |link| link["commit"] == first_sha);
    assert_eq!(
        first.len(),
        1,
        "registry retains the already-reconciled first link despite the lost log line: {report}"
    );

    let before = prev_count(&repo);
    commit_real(&repo, "three.txt", "three\n", "feat: three", dead_proxy);
    let third_sha = git_text(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(prev_count(&repo), before + 1);
    let report = reconcile(&repo);
    assert_eq!(
        prev_count(&repo),
        before + 1,
        "reconcile still fires no hook"
    );
    let third: Vec<Value> = links_with(&report, |link| link["commit"] == third_sha);
    assert_eq!(third.len(), 1, "recovered recording reconciles: {report}");

    // A corrupt registry is a typed refusal that preserves the
    // file; removing it lets reconciliation rebuild from events.
    let registry = repo.join(".git/hodei-boards/git-links.json");
    fs::write(&registry, "{corrupt\n").expect("corrupt registry");
    let corrupt = run(&repo, &["hooks", "reconcile", "--json"]);
    assert!(!corrupt.status.success(), "corrupt registry must refuse");
    assert_eq!(
        fs::read_to_string(&registry).expect("registry preserved"),
        "{corrupt\n"
    );
    fs::remove_file(&registry).expect("remove registry");
    let report = reconcile(&repo);
    let rebuilt: Vec<Value> = links_with(&report, |link| link["commit"] == third_sha);
    assert_eq!(rebuilt.len(), 1, "registry rebuilds from events: {report}");
}
