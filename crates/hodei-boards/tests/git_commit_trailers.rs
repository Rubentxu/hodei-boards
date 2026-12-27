//! Integration tests for HDB-83 (DIST-GIT5): optional local commit
//! conventions — the `Task-Id:` trailer suggested by
//! prepare-commit-msg, validated by commit-msg, and revalidated at
//! the authority commit path, with real temporary Git repositories.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn config(auto_commit: bool, bypass_hooks: bool) -> String {
    format!(
        "project_name: \"Trailer Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: {auto_commit}\nfilesystem_only: false\nbypass_git_hooks: {bypass_hooks}\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n"
    )
}

fn unique_project(tag: &str, config_text: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb83-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
        "backlog/docs",
        "backlog/archive/docs",
        "backlog/decisions",
        "backlog/archive/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), config_text).expect("write config");
    fs::write(root.join("README.md"), "readme v1\n").expect("write readme");
    root
}

fn write_file(project: &Path, relative: &str, content: &str) -> PathBuf {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(&path, content).expect("write fixture");
    path
}

fn task_file(id: &str, title: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\n{title}.\n"
    )
}

fn isolated(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
}

fn binary_path_env() -> String {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_hodei-boards"));
    let dir = exe.parent().expect("binary dir").display().to_string();
    match std::env::var("PATH") {
        Ok(existing) => format!("{dir}:{existing}"),
        Err(_) => dir,
    }
}

/// Git for fixture setup: never runs repository hooks.
fn git_fixture(project: &Path, args: &[&str]) -> Output {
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
    isolated(&mut command).output().expect("run git fixture")
}

/// Git for commits that must run the real hook chain.
fn git_plain(project: &Path, args: &[&str]) -> Output {
    let mut command = Command::new("git");
    command
        .current_dir(project)
        .args(["-c", "commit.gpgsign=false"])
        .env("PATH", binary_path_env())
        .args(args);
    isolated(&mut command).output().expect("run git")
}

fn git_ok(project: &Path, args: &[&str]) {
    let result = git_fixture(project, args);
    assert!(
        result.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&result.stderr)
    );
}

fn init_repository(project: &Path) {
    git_ok(project, &["init", "-q", "-b", "main"]);
    git_ok(project, &["config", "user.name", "Hodei Test"]);
    git_ok(project, &["config", "user.email", "test@example.invalid"]);
    git_ok(project, &["add", "-A"]);
    git_ok(
        project,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
}

fn run_cli(project: &Path, args: &[&str]) -> Output {
    run_cli_env(project, args, &[])
}

fn run_cli_env(project: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_COMMIT_TRAILER_MODE")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .env("PATH", binary_path_env())
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    isolated(&mut command).output().expect("run hodei-boards")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn git_text(project: &Path, args: &[&str]) -> String {
    let result = git_fixture(project, args);
    assert!(
        result.status.success(),
        "git {:?} failed: {}",
        args,
        stderr(&result)
    );
    String::from_utf8_lossy(&result.stdout).trim().to_string()
}

fn head_message(project: &Path) -> String {
    git_text(project, &["log", "-1", "--format=%B"])
}

fn log_messages(project: &Path) -> String {
    git_text(project, &["log", "--format=%B"])
}

fn set_trailer_mode(project: &Path, mode: &str) {
    git_ok(
        project,
        &["config", "hodei-boards.commit-trailer-mode", mode],
    );
}

fn trailer_lines(message: &str) -> Vec<&str> {
    message
        .lines()
        .filter(|line| line.starts_with("Task-Id:"))
        .collect()
}

fn write_executable(path: &Path, content: &str) {
    fs::write(path, content).expect("write hook");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod hook");
}

fn install_hooks(project: &Path) {
    let install = run_cli(project, &["hooks", "install"]);
    assert!(
        install.status.success(),
        "hooks install: {}",
        stderr(&install)
    );
}

#[test]
fn without_opt_in_commit_behavior_is_unchanged() {
    let project = unique_project("off", &config(true, false));
    init_repository(&project);

    let create = run_cli(&project, &["task", "create", "Plain Work"]);
    assert!(create.status.success(), "stderr: {}", stderr(&create));
    assert_eq!(head_message(&project), "Create task TASK-1");

    let edit = run_cli(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(edit.status.success(), "stderr: {}", stderr(&edit));
    assert!(
        !log_messages(&project).contains("Task-Id:"),
        "no trailer without opt-in"
    );
}

#[test]
fn informative_mode_adds_one_trailer_and_preserves_the_message() {
    let project = unique_project("informative", &config(true, false));
    init_repository(&project);
    set_trailer_mode(&project, "informative");

    let create = run_cli(&project, &["task", "create", "Linked Work"]);
    assert!(create.status.success(), "stderr: {}", stderr(&create));
    assert_eq!(
        head_message(&project),
        "Create task TASK-1\n\nTask-Id: TASK-1"
    );

    let edit = run_cli(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(edit.status.success(), "stderr: {}", stderr(&edit));
    let message = head_message(&project);
    assert_eq!(trailer_lines(&message), vec!["Task-Id: TASK-1"]);
    assert!(
        message.starts_with("Update task TASK-1"),
        "subject preserved: {message}"
    );
}

#[test]
fn strict_mode_is_revalidated_at_the_authority_even_when_hooks_are_bypassed() {
    let project = unique_project("strict-bypass", &config(true, true));
    init_repository(&project);
    set_trailer_mode(&project, "strict");
    // A client commit-msg hook that would record its own execution:
    // under bypass_git_hooks it must not run, yet the mandatory
    // trailer rule must still be applied by the authority commit.
    write_executable(
        &project.join(".git/hooks/commit-msg"),
        "#!/bin/sh\necho commit-msg-ran >> hooks.log\n",
    );

    let create = run_cli(&project, &["task", "create", "Mandatory Work"]);
    assert!(create.status.success(), "stderr: {}", stderr(&create));
    let message = head_message(&project);
    assert_eq!(trailer_lines(&message), vec!["Task-Id: TASK-1"]);
    let hooks_log = fs::read_to_string(project.join("hooks.log")).unwrap_or_default();
    assert!(
        !hooks_log.contains("commit-msg-ran"),
        "commit-msg hook must be bypassed, got: {hooks_log}"
    );
}

#[test]
fn ambiguous_identity_assigns_nothing_and_strict_blocks_at_the_authority() {
    use hodei_boards_backlog::{git_write, ProjectContext};

    let project = unique_project("ambiguous", &config(false, false));
    let first = write_file(
        &project,
        "backlog/tasks/task-1 - First.md",
        &task_file("TASK-1", "First"),
    );
    let second = write_file(
        &project,
        "backlog/tasks/task-2 - Second.md",
        &task_file("TASK-2", "Second"),
    );
    init_repository(&project);
    // commit_files runs in-process: isolate its Git calls from any
    // global hook configuration of the host running the tests.
    std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    write_file(
        &project,
        "backlog/tasks/task-1 - First.md",
        &task_file("TASK-1", "First v2"),
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Second.md",
        &task_file("TASK-2", "Second v2"),
    );
    git_ok(&project, &["add", "-A"]);

    let context = ProjectContext::open(&project).expect("open project");
    let paths = vec![first, second];

    // Informative: the commit lands, but no trailer is assigned.
    set_trailer_mode(&project, "informative");
    git_write::commit_files(&context, "Touch both tasks", &paths).expect("informative commit");
    assert_eq!(trailer_lines(&head_message(&project)).len(), 0);
    assert!(head_message(&project).starts_with("Touch both tasks"));

    // Strict: the authority rejects the ambiguous identity outright.
    write_file(
        &project,
        "backlog/tasks/task-1 - First.md",
        &task_file("TASK-1", "First v3"),
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Second.md",
        &task_file("TASK-2", "Second v3"),
    );
    git_ok(&project, &["add", "-A"]);
    let head_before = git_text(&project, &["rev-parse", "HEAD"]);
    set_trailer_mode(&project, "strict");
    let error = git_write::commit_files(&context, "Touch both again", &paths)
        .expect_err("strict ambiguous commit must fail");
    assert!(error.to_string().contains("ambiguous"), "error: {error}");
    assert_eq!(git_text(&project, &["rev-parse", "HEAD"]), head_before);
}

#[test]
fn managed_hooks_compose_with_previous_hook_amend_and_prepared_message() {
    let project = unique_project("managed", &config(false, false));
    write_file(
        &project,
        "backlog/tasks/task-1 - Manual.md",
        &task_file("TASK-1", "Manual"),
    );
    init_repository(&project);
    // Previous (foreign) hooks that the managed chain must preserve.
    write_executable(
        &project.join(".git/hooks/prepare-commit-msg"),
        "#!/bin/sh\nprintf 'prev-prepare\\n' >> \"$1\"\n",
    );
    write_executable(
        &project.join(".git/hooks/commit-msg"),
        "#!/bin/sh\necho commit-msg-prev >> prev.log\n",
    );
    install_hooks(&project);
    set_trailer_mode(&project, "informative");

    write_file(
        &project,
        "backlog/tasks/task-1 - Manual.md",
        &task_file("TASK-1", "Manual v2"),
    );
    git_ok(&project, &["add", "-A"]);
    let commit = git_plain(&project, &["commit", "-q", "-m", "Manual work"]);
    assert!(commit.status.success(), "stderr: {}", stderr(&commit));
    let message = head_message(&project);
    assert!(message.contains("Manual work"), "message: {message}");
    assert!(
        message.contains("prev-prepare"),
        "previous hook edit preserved: {message}"
    );
    assert_eq!(
        trailer_lines(&message),
        vec!["Task-Id: TASK-1"],
        "message: {message}"
    );
    let prev_log = fs::read_to_string(project.join("prev.log")).expect("prev log");
    assert_eq!(prev_log.matches("commit-msg-prev").count(), 1, "{prev_log}");

    // Amend re-runs prepare-commit-msg on the prepared message: the
    // trailer must stay single and the text preserved.
    write_file(
        &project,
        "backlog/tasks/task-1 - Manual.md",
        &task_file("TASK-1", "Manual v3"),
    );
    git_ok(&project, &["add", "-A"]);
    let amend = git_plain(&project, &["commit", "-q", "--amend", "--no-edit"]);
    assert!(amend.status.success(), "amend stderr: {}", stderr(&amend));
    let amended = head_message(&project);
    assert_eq!(
        trailer_lines(&amended),
        vec!["Task-Id: TASK-1"],
        "amended: {amended}"
    );
    assert!(amended.contains("Manual work"), "amended: {amended}");

    // Starting from an already prepared message keeps one trailer.
    write_file(
        &project,
        "backlog/tasks/task-1 - Manual.md",
        &task_file("TASK-1", "Manual v4"),
    );
    git_ok(&project, &["add", "-A"]);
    let prepared = write_file(
        &project,
        "prepared.txt",
        "Prepared work\n\nTask-Id: TASK-1\n",
    );
    let commit = git_plain(
        &project,
        &[
            "commit",
            "-q",
            "-F",
            prepared.to_str().expect("prepared path"),
        ],
    );
    assert!(
        commit.status.success(),
        "prepared stderr: {}",
        stderr(&commit)
    );
    let message = head_message(&project);
    assert_eq!(
        trailer_lines(&message),
        vec!["Task-Id: TASK-1"],
        "message: {message}"
    );
    assert!(message.contains("Prepared work"), "message: {message}");

    // The previous commit-msg hook keeps its veto over the chain.
    let head_before = git_text(&project, &["rev-parse", "HEAD"]);
    write_executable(
        &project.join(".git/hooks/commit-msg.hodei-boards-prev"),
        "#!/bin/sh\nexit 1\n",
    );
    write_file(
        &project,
        "backlog/tasks/task-1 - Manual.md",
        &task_file("TASK-1", "Manual v5"),
    );
    git_ok(&project, &["add", "-A"]);
    let vetoed = git_plain(&project, &["commit", "-q", "-m", "Vetoed work"]);
    assert!(!vetoed.status.success(), "previous veto must be preserved");
    assert_eq!(git_text(&project, &["rev-parse", "HEAD"]), head_before);
}

#[test]
fn strict_manual_commit_without_a_task_is_blocked_informative_one_is_allowed() {
    let project = unique_project("strict-manual", &config(false, false));
    init_repository(&project);
    install_hooks(&project);

    fs::write(project.join("README.md"), "readme v2\n").expect("readme v2");
    git_ok(&project, &["add", "README.md"]);
    set_trailer_mode(&project, "strict");
    let head_before = git_text(&project, &["rev-parse", "HEAD"]);
    let blocked = git_plain(&project, &["commit", "-q", "-m", "Docs tweak"]);
    assert!(
        !blocked.status.success(),
        "strict must block a taskless commit"
    );
    let blocked_err = stderr(&blocked);
    assert!(
        blocked_err.contains("Task-Id"),
        "blocked stderr must name the rule: {blocked_err}"
    );
    assert_eq!(git_text(&project, &["rev-parse", "HEAD"]), head_before);

    set_trailer_mode(&project, "informative");
    let allowed = git_plain(&project, &["commit", "-q", "-m", "Docs tweak"]);
    assert!(
        allowed.status.success(),
        "informative stderr: {}",
        stderr(&allowed)
    );
    assert_eq!(trailer_lines(&head_message(&project)).len(), 0);
    assert!(head_message(&project).starts_with("Docs tweak"));
}

#[test]
fn public_history_never_contains_session_or_credential_material() {
    let project = unique_project("clean-history", &config(true, false));
    init_repository(&project);
    let secret_env = [
        ("HODEI_BOARDS_SESSION_TOKEN", "sekrit-session-9f27ca"),
        ("GH_TOKEN", "gh-token-51bd02"),
    ];

    set_trailer_mode(&project, "informative");
    let first = run_cli_env(&project, &["task", "create", "Clean One"], &secret_env);
    assert!(first.status.success(), "stderr: {}", stderr(&first));

    set_trailer_mode(&project, "strict");
    let second = run_cli_env(&project, &["task", "create", "Clean Two"], &secret_env);
    assert!(second.status.success(), "stderr: {}", stderr(&second));

    let history = log_messages(&project);
    for marker in [
        "sekrit-session-9f27ca",
        "gh-token-51bd02",
        "session",
        "token",
    ] {
        assert!(
            !history.to_ascii_lowercase().contains(marker),
            "public history must not contain {marker}: {history}"
        );
    }
    for line in history.lines().filter(|line| line.starts_with("Task-Id:")) {
        let value = line.strip_prefix("Task-Id: ").expect("trailer shape");
        assert!(
            value
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphabetic())
                && value.rsplit('-').next().is_some_and(|digits| {
                    !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit())
                }),
            "trailer must carry only a public task id: {line}"
        );
    }
    assert_eq!(
        trailer_lines(&head_message(&project)),
        vec!["Task-Id: TASK-2"]
    );
}

#[test]
fn invalid_mode_is_a_typed_error_at_the_authority() {
    let project = unique_project("invalid-mode", &config(true, false));
    init_repository(&project);
    set_trailer_mode(&project, "bogus");
    let head_before = git_text(&project, &["rev-parse", "HEAD"]);

    let create = run_cli(&project, &["task", "create", "Never Committed"]);
    assert!(
        !create.status.success(),
        "invalid mode must fail the commit"
    );
    let err = stderr(&create);
    assert!(
        err.contains("invalid commit trailer mode 'bogus'"),
        "typed error expected: {err}"
    );
    assert_eq!(git_text(&project, &["rev-parse", "HEAD"]), head_before);
}

#[test]
fn managed_pre_commit_only_delegates_to_the_configured_previous_hook() {
    let project = unique_project("pre-commit", &config(false, false));
    init_repository(&project);
    write_executable(
        &project.join(".git/hooks/pre-commit"),
        "#!/bin/sh\necho prev-pre-commit >> prev.log\nexit 1\n",
    );
    install_hooks(&project);
    // No trailer mode is configured: pre-commit delegation is the
    // locally configured check, with no Boards-imposed check added.
    fs::write(project.join("README.md"), "readme v2\n").expect("readme v2");
    git_ok(&project, &["add", "README.md"]);
    let head_before = git_text(&project, &["rev-parse", "HEAD"]);

    let vetoed = git_plain(&project, &["commit", "-q", "-m", "Docs"]);
    assert!(
        !vetoed.status.success(),
        "previous pre-commit veto must be preserved"
    );
    let prev_log = fs::read_to_string(project.join("prev.log")).expect("prev log");
    assert!(prev_log.contains("prev-pre-commit"), "{prev_log}");
    assert_eq!(git_text(&project, &["rev-parse", "HEAD"]), head_before);

    write_executable(
        &project.join(".git/hooks/pre-commit.hodei-boards-prev"),
        "#!/bin/sh\necho prev-pre-commit >> prev.log\n",
    );
    let allowed = git_plain(&project, &["commit", "-q", "-m", "Docs"]);
    assert!(allowed.status.success(), "stderr: {}", stderr(&allowed));
    assert!(head_message(&project).starts_with("Docs"));
}
