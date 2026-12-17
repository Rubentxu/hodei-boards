//! Integration tests for HDB-12 (PAR-07): Git auto-commit scope, commit
//! failure receipts, hooks and bypass, status callbacks, worktree ID
//! allocation, and document/decision/draft commit messages.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::status_callback::{
    execute_status_callback, CallbackProfile, StatusCallbackOptions,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn config(auto_commit: bool, filesystem_only: bool, bypass_hooks: bool, extra: &str) -> String {
    format!(
        "project_name: \"Git Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: {auto_commit}\nfilesystem_only: {filesystem_only}\nbypass_git_hooks: {bypass_hooks}\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n{extra}"
    )
}

fn unique_project(tag: &str, config_text: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb12-{tag}-{}-{nanos}-{counter}",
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

fn task_file(id: &str, title: &str, extra: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n{extra}---\n\n## Description\n\n{title}.\n"
    )
}

fn isolated(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
}

fn git_in(project: &Path, args: &[&str]) -> Output {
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
    isolated(&mut command).output().expect("run git")
}

fn git_ok(project: &Path, args: &[&str]) {
    let result = git_in(project, args);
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

fn run_in(cwd: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(cwd)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args);
    isolated(&mut command).output().expect("run hodei-boards")
}

fn run(project: &Path, args: &[&str]) -> Output {
    run_in(project, args)
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn git_text(project: &Path, args: &[&str]) -> String {
    let result = git_in(project, args);
    assert!(
        result.status.success(),
        "git {:?} failed: {}",
        args,
        stderr(&result)
    );
    String::from_utf8_lossy(&result.stdout).trim().to_string()
}

fn subjects(project: &Path) -> Vec<String> {
    git_text(project, &["log", "--reverse", "--format=%s"])
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn auto_commit_scope_leaves_peer_state_and_respects_disabled_config() {
    let project = unique_project("scope", &config(true, false, false, ""));
    init_repository(&project);
    write_file(&project, "PEER.txt", "peer staged\n");
    write_file(&project, "OTHER.txt", "other untracked\n");
    git_ok(&project, &["add", "PEER.txt"]);

    let create = run(&project, &["task", "create", "Scoped Work"]);
    assert!(create.status.success(), "stderr: {}", stderr(&create));
    assert!(stdout(&create).contains("Created task TASK-1"));
    assert_eq!(
        subjects(&project),
        vec!["chore: baseline", "Create task TASK-1"]
    );
    let committed = git_text(&project, &["show", "--name-only", "--format=", "HEAD"]);
    assert!(committed.contains("backlog/tasks/task-1 - Scoped-Work.md"));
    assert!(!committed.contains("PEER.txt"));
    assert!(!committed.contains("OTHER.txt"));
    let status = git_text(&project, &["status", "--porcelain"]);
    assert!(status.contains("A  PEER.txt"), "status: {status}");
    assert!(status.contains("?? OTHER.txt"), "status: {status}");

    fs::write(
        project.join("backlog/config.yml"),
        config(false, false, false, ""),
    )
    .expect("disable auto commit");
    let disabled = run(&project, &["task", "create", "No Commit"]);
    assert!(disabled.status.success(), "stderr: {}", stderr(&disabled));
    assert!(project
        .join("backlog/tasks/task-2 - No-Commit.md")
        .is_file());
    assert_eq!(
        subjects(&project),
        vec!["chore: baseline", "Create task TASK-1"]
    );

    fs::write(
        project.join("backlog/config.yml"),
        config(true, true, false, ""),
    )
    .expect("filesystem only");
    let filesystem_only = run(&project, &["task", "create", "Only Disk"]);
    assert!(
        filesystem_only.status.success(),
        "stderr: {}",
        stderr(&filesystem_only)
    );
    assert_eq!(
        subjects(&project),
        vec!["chore: baseline", "Create task TASK-1"]
    );
}

#[test]
fn commit_failure_reports_receipt_and_keeps_applied_effects() {
    let project = unique_project("failure", &config(true, false, false, ""));
    write_file(
        &project,
        "backlog/tasks/task-1 - Archive Me.md",
        &task_file("TASK-1", "Archive Me", ""),
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Edit Me.md",
        &task_file("TASK-2", "Edit Me", ""),
    );
    init_repository(&project);
    let baseline = git_text(&project, &["rev-parse", "HEAD"]);
    write_file(&project, ".git/index.lock", "");

    let archive = run(&project, &["task", "archive", "1"]);
    assert!(!archive.status.success());
    let archive_err = stderr(&archive);
    assert!(
        archive_err.starts_with(
            "Task TASK-1 was archived, but committing the change failed: Git command failed (exit code 128):"
        ),
        "stderr: {archive_err}"
    );
    assert!(project
        .join("backlog/archive/tasks/task-1 - Archive Me.md")
        .is_file());
    assert_eq!(git_text(&project, &["rev-parse", "HEAD"]), baseline);

    let edit = run(&project, &["task", "edit", "2", "--status", "Done"]);
    assert!(!edit.status.success());
    let edit_err = stderr(&edit);
    assert!(
        edit_err.starts_with("Git operation 'commit task file "),
        "stderr: {edit_err}"
    );
    assert!(edit_err.contains("failed after 3 attempts: Git command failed"));
    assert!(
        fs::read_to_string(project.join("backlog/tasks/task-2 - Edit Me.md"))
            .expect("edited task")
            .contains("status: Done")
    );

    let create = run(&project, &["task", "create", "Never Created"]);
    assert!(!create.status.success());
    let create_err = stderr(&create);
    assert!(
        create_err.starts_with("Git operation 'commit task file "),
        "stderr: {create_err}"
    );
    assert!(!project
        .join("backlog/tasks/task-3 - Never-Created.md")
        .exists());
    assert_eq!(git_text(&project, &["rev-parse", "HEAD"]), baseline);
}

#[test]
fn commit_hooks_run_and_bypass_only_keeps_message_hooks() {
    let project = unique_project("hooks", &config(true, false, false, ""));
    init_repository(&project);
    for hook in [
        "pre-commit",
        "prepare-commit-msg",
        "commit-msg",
        "post-commit",
    ] {
        let path = write_file(
            &project,
            &format!(".git/hooks/{hook}"),
            &format!("#!/bin/sh\necho {hook} >> hooks.log\n"),
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod hook");
    }

    let create = run(&project, &["task", "create", "Hook Check"]);
    assert!(create.status.success(), "stderr: {}", stderr(&create));
    assert_eq!(
        fs::read_to_string(project.join("hooks.log"))
            .expect("hooks log")
            .lines()
            .collect::<Vec<_>>(),
        vec![
            "pre-commit",
            "prepare-commit-msg",
            "commit-msg",
            "post-commit"
        ]
    );

    fs::write(
        project.join("backlog/config.yml"),
        config(true, false, true, ""),
    )
    .expect("bypass hooks");
    let bypass = run(&project, &["task", "create", "Bypass Check"]);
    assert!(bypass.status.success(), "stderr: {}", stderr(&bypass));
    assert_eq!(
        fs::read_to_string(project.join("hooks.log"))
            .expect("hooks log")
            .lines()
            .collect::<Vec<_>>(),
        vec![
            "pre-commit",
            "prepare-commit-msg",
            "commit-msg",
            "post-commit",
            "prepare-commit-msg",
            "post-commit"
        ]
    );
}

#[test]
fn status_callbacks_use_per_task_override_and_fail_without_blocking() {
    let project = unique_project(
        "callbacks",
        &config(
            false,
            true,
            false,
            "on_status_change: 'echo global:$TASK_ID:$OLD_STATUS:$NEW_STATUS:$TASK_TITLE >> callback.log'\n",
        ),
    );
    write_file(
        &project,
        "backlog/tasks/task-1 - Per Task.md",
        &task_file(
            "TASK-1",
            "Per Task",
            "onStatusChange: 'echo task:$TASK_ID:$OLD_STATUS:$NEW_STATUS >> callback.log'\n",
        ),
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Global Task.md",
        &task_file("TASK-2", "Global Task", ""),
    );
    write_file(
        &project,
        "backlog/tasks/task-3 - Failing Task.md",
        &task_file("TASK-3", "Failing Task", "onStatusChange: 'exit 1'\n"),
    );

    let per_task = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(per_task.status.success(), "stderr: {}", stderr(&per_task));
    let global = run(&project, &["task", "edit", "2", "--status", "In Progress"]);
    assert!(global.status.success(), "stderr: {}", stderr(&global));
    let unchanged = run(&project, &["task", "edit", "2", "--title", "Renamed"]);
    assert!(unchanged.status.success(), "stderr: {}", stderr(&unchanged));
    let failing = run(&project, &["task", "edit", "3", "--status", "Done"]);
    assert!(
        failing.status.success(),
        "callback failure must not block: {}",
        stderr(&failing)
    );
    assert!(stderr(&failing).contains("Status change callback failed for TASK-3: Unknown error"));
    let log = fs::read_to_string(project.join("callback.log")).expect("callback log");
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        vec![
            "task:TASK-1:To Do:In Progress",
            "global:TASK-2:To Do:In Progress:Global Task"
        ]
    );
    assert!(
        fs::read_to_string(project.join("backlog/tasks/task-3 - Failing Task.md"))
            .expect("failing task")
            .contains("status: Done")
    );

    let hosted = execute_status_callback(
        CallbackProfile::Hosted,
        &StatusCallbackOptions {
            command: "echo hosted > hosted.txt".to_string(),
            task_id: "TASK-1".to_string(),
            old_status: "To Do".to_string(),
            new_status: "Done".to_string(),
            task_title: "Per Task".to_string(),
            cwd: project.clone(),
        },
    );
    assert!(!hosted.success);
    assert!(!project.join("hosted.txt").exists());
    assert!(hosted.error.is_some());
}

#[test]
fn worktree_allocation_shares_ids_and_reserves_archived_numbers() {
    let project = unique_project("worktrees", &config(true, false, false, ""));
    write_file(
        &project,
        "backlog/tasks/task-1 - Shared Base.md",
        &task_file("TASK-1", "Shared Base", ""),
    );
    init_repository(&project);
    git_ok(&project, &["worktree", "add", "-q", "-b", "wt", "wt"]);

    let main = run(&project, &["task", "create", "Main New"]);
    assert!(main.status.success(), "stderr: {}", stderr(&main));
    assert!(stdout(&main).contains("Created task TASK-2"));

    let worktree = project.join("wt");
    let from_worktree = run_in(&worktree, &["task", "create", "Worktree New"]);
    assert!(
        from_worktree.status.success(),
        "stderr: {}",
        stderr(&from_worktree)
    );
    assert!(
        stdout(&from_worktree).contains("Created task TASK-3"),
        "{}",
        stdout(&from_worktree)
    );
    assert!(worktree
        .join("backlog/tasks/task-3 - Worktree-New.md")
        .is_file());

    let archive = run(&project, &["task", "archive", "2"]);
    assert!(archive.status.success(), "stderr: {}", stderr(&archive));
    let after_archive = run_in(&worktree, &["task", "create", "After Archive"]);
    assert!(
        after_archive.status.success(),
        "stderr: {}",
        stderr(&after_archive)
    );
    assert!(
        stdout(&after_archive).contains("Created task TASK-4"),
        "{}",
        stdout(&after_archive)
    );
}

/// Spawns the CLI with the extra environment a race fixture needs.
fn spawn_with_env(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> std::process::Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(cwd)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    isolated(&mut command).spawn().expect("spawn hodei-boards")
}

#[test]
fn concurrent_change_is_rejected_instead_of_committing_foreign_content() {
    let project = unique_project("race", &config(true, false, false, ""));
    let task_path = write_file(
        &project,
        "backlog/tasks/task-1 - Raced.md",
        &task_file("TASK-1", "Raced", ""),
    );
    init_repository(&project);
    let baseline = git_text(&project, &["rev-parse", "HEAD"]);

    // A concurrent writer rewrites the task file while the commit is running
    // and then fails the commit. The candidate must reject the operation
    // instead of committing the foreign content.
    let hook = write_file(
        &project,
        ".git/hooks/pre-commit",
        "#!/bin/sh\nprintf 'status: Forged\\n' > \"$RACE_TARGET\"\nexit 1\n",
    );
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("chmod hook");

    let edit = spawn_with_env(
        &project,
        &["task", "edit", "1", "--status", "In Progress"],
        &[("RACE_TARGET", task_path.to_str().unwrap_or_default())],
    );
    let output = edit.wait_with_output().expect("edit output");

    assert!(
        !output.status.success(),
        "a concurrent change must be rejected: {}",
        stdout(&output)
    );
    let edit_err = stderr(&output);
    assert!(
        edit_err.contains("pre-commit"),
        "the failure must name the diverging hook: {edit_err}"
    );
    assert_eq!(
        git_text(&project, &["rev-parse", "HEAD"]),
        baseline,
        "no commit may land when the file changed under the operation"
    );
    let committed = git_text(
        &project,
        &["show", "HEAD:./backlog/tasks/task-1 - Raced.md"],
    );
    assert!(
        !committed.contains("Forged"),
        "the foreign content must not be committed: {committed}"
    );
    assert!(
        fs::read_to_string(&task_path)
            .expect("task file")
            .contains("status: Forged"),
        "the concurrent writer keeps its content"
    );
}

#[test]
fn concurrent_writers_on_one_repository_keep_every_change_committed() {
    let project = unique_project("race-all", &config(true, false, false, ""));
    init_repository(&project);
    let baseline = subjects(&project).len();

    let first = spawn_with_env(
        &project,
        &["task", "create", "First Writer"],
        &[("RACE_TARGET", "unused")],
    );
    let second = spawn_with_env(
        &project,
        &["task", "create", "Second Writer"],
        &[("RACE_TARGET", "unused")],
    );
    let first_out = first.wait_with_output().expect("first output");
    let second_out = second.wait_with_output().expect("second output");

    assert!(first_out.status.success(), "stderr: {}", stderr(&first_out));
    assert!(
        second_out.status.success(),
        "stderr: {}",
        stderr(&second_out)
    );
    assert_eq!(
        subjects(&project).len(),
        baseline + 2,
        "both concurrent changes must be committed"
    );
    let status = git_text(&project, &["status", "--porcelain"]);
    assert!(status.is_empty(), "the tree must be clean: {status}");
    let identifiers = format!("{}{}", stdout(&first_out), stdout(&second_out));
    assert!(
        identifiers.contains("TASK-1") && identifiers.contains("TASK-2"),
        "the concurrent writers must take different identifiers: {identifiers}"
    );
}

#[test]
fn document_decision_draft_and_rename_commit_messages_match_oracle() {
    let project = unique_project("messages", &config(true, false, false, ""));
    init_repository(&project);

    for args in [
        vec!["doc", "create", "Spec A", "-t", "guide"],
        vec!["doc", "update", "doc-1", "--content", "# Spec body\n"],
        vec!["doc", "archive", "doc-1"],
        vec!["decision", "create", "Pick A", "--decision", "Use A"],
        vec![
            "decision",
            "edit",
            "decision-1",
            "--decision",
            "Use A updated",
        ],
        vec!["decision", "archive", "decision-1"],
        vec!["draft", "create", "Scratch"],
        vec!["draft", "promote", "DRAFT-1"],
        vec!["task", "edit", "TASK-1", "--title", "Renamed Task"],
        vec!["task", "demote", "TASK-1"],
    ] {
        let result = run(&project, &args);
        assert!(
            result.status.success(),
            "args {:?} failed: {}",
            args,
            stderr(&result)
        );
    }

    assert_eq!(
        subjects(&project),
        vec![
            "chore: baseline",
            "backlog: Add document doc-1",
            "backlog: Add document doc-1",
            "backlog: Archive document doc-1",
            "backlog: Add decision decision-1",
            "backlog: Update decision decision-1",
            "backlog: Archive decision decision-1",
            "DRAFT-1 - Create draft DRAFT-1",
            "backlog: Promote draft DRAFT-1",
            "Update task TASK-1",
            "backlog: Demote task TASK-1",
        ]
    );
}

#[test]
fn create_commit_failure_preserves_changed_file_and_restores_index() {
    let project = unique_project("rollback-changed", &config(true, false, false, ""));
    init_repository(&project);
    let baseline = git_text(&project, &["rev-parse", "HEAD"]);
    let hook = write_file(
        &project,
        ".git/hooks/pre-commit",
        "#!/bin/sh\nfor f in backlog/tasks/task-1*; do\n  [ -e \"$f\" ] || continue\n  printf '\\nchanged by hook\\n' >> \"$f\"\ndone\nexit 1\n",
    );
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("chmod hook");

    let created = run(&project, &["task", "create", "Changed Then Failed"]);
    assert!(
        !created.status.success(),
        "a failed create must exit non-zero: {}",
        stdout(&created)
    );
    let err = stderr(&created);
    assert!(
        err.starts_with(
            "Task creation failed, and cleanup could not safely remove the changed file at "
        ),
        "stderr: {err}"
    );
    assert!(
        err.contains("Your changes were preserved."),
        "stderr: {err}"
    );
    assert!(err.contains("TASK-1 remains in use."), "stderr: {err}");
    assert!(stdout(&created).is_empty(), "stdout: {}", stdout(&created));

    let created_path = project.join("backlog/tasks/task-1 - Changed-Then-Failed.md");
    let content = fs::read_to_string(&created_path).expect("preserved created file");
    assert!(content.contains("id: TASK-1"), "content: {content}");
    assert!(content.contains("changed by hook"), "content: {content}");
    assert_eq!(
        git_text(&project, &["rev-parse", "HEAD"]),
        baseline,
        "no commit may land when the create commit failed"
    );
    let tracked = git_text(
        &project,
        &[
            "ls-files",
            "--",
            "backlog/tasks/task-1 - Changed-Then-Failed.md",
        ],
    );
    assert!(
        tracked.is_empty(),
        "the staged entry the creation produced must be restored: {tracked}"
    );
    let status = git_text(
        &project,
        &["status", "--porcelain", "--untracked-files=all"],
    );
    assert!(
        status.contains("?? \"backlog/tasks/task-1 - Changed-Then-Failed.md\""),
        "the preserved file must stay untracked: {status}"
    );
}

#[test]
fn create_commit_failure_preserves_index_when_no_longer_owned() {
    let project = unique_project("rollback-unowned", &config(true, false, false, ""));
    init_repository(&project);
    let baseline = git_text(&project, &["rev-parse", "HEAD"]);
    let hook = write_file(
        &project,
        ".git/hooks/pre-commit",
        "#!/bin/sh\nfor f in backlog/tasks/task-1*; do\n  [ -e \"$f\" ] || continue\n  printf '\\nchanged and restaged\\n' >> \"$f\"\n  env -u GIT_INDEX_FILE git add \"$f\"\ndone\nexit 1\n",
    );
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("chmod hook");

    let created = run(&project, &["task", "create", "Restaged Then Failed"]);
    assert!(!created.status.success());
    let err = stderr(&created);
    assert!(
        err.starts_with("Task creation failed, and Backlog no longer owned the staged entry for "),
        "stderr: {err}"
    );
    assert!(
        err.contains("The task file and staged Git state were preserved, TASK-1 remains in use"),
        "stderr: {err}"
    );
    let created_path = project.join("backlog/tasks/task-1 - Restaged-Then-Failed.md");
    let content = fs::read_to_string(&created_path).expect("preserved created file");
    assert!(
        content.contains("changed and restaged"),
        "content: {content}"
    );
    assert_eq!(git_text(&project, &["rev-parse", "HEAD"]), baseline);
    let status = git_text(&project, &["status", "--porcelain"]);
    assert!(
        status.contains("A  \"backlog/tasks/task-1 - Restaged-Then-Failed.md\""),
        "the foreign staged entry must be preserved: {status}"
    );
}

#[test]
fn batch_edit_commits_each_task_with_its_own_message() {
    let project = unique_project("batch-success", &config(true, false, false, ""));
    write_file(
        &project,
        "backlog/tasks/task-1 - First.md",
        &task_file("TASK-1", "First", ""),
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Second.md",
        &task_file("TASK-2", "Second", ""),
    );
    init_repository(&project);

    let result = run(&project, &["task", "edit", "1", "2", "--status", "Done"]);
    assert!(result.status.success(), "stderr: {}", stderr(&result));
    assert_eq!(
        stdout(&result),
        "Updated task TASK-1\nUpdated task TASK-2\n",
        "each task must be reported once"
    );
    assert_eq!(
        subjects(&project),
        vec![
            "chore: baseline",
            "Update task TASK-1",
            "Update task TASK-2",
        ],
        "each task edit must commit with its own oracle message"
    );
    for relative in [
        "backlog/tasks/task-1 - First.md",
        "backlog/tasks/task-2 - Second.md",
    ] {
        let content = fs::read_to_string(project.join(relative)).expect("edited task");
        assert!(content.contains("status: Done"), "{relative}: {content}");
    }
    let status = git_text(&project, &["status", "--porcelain"]);
    assert!(status.is_empty(), "the tree must be clean: {status}");
}

#[test]
fn batch_edit_commit_failure_reports_every_task_and_keeps_edits() {
    let project = unique_project("batch-failure", &config(true, false, false, ""));
    write_file(
        &project,
        "backlog/tasks/task-1 - First.md",
        &task_file("TASK-1", "First", ""),
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Second.md",
        &task_file("TASK-2", "Second", ""),
    );
    init_repository(&project);
    let baseline = git_text(&project, &["rev-parse", "HEAD"]);
    write_file(&project, ".git/index.lock", "");

    let result = run(&project, &["task", "edit", "1", "2", "--status", "Done"]);
    assert!(!result.status.success());
    assert!(stdout(&result).is_empty(), "stdout: {}", stdout(&result));
    let err = stderr(&result);
    assert!(
        err.contains("Failed to update TASK-1: Git operation 'commit task file "),
        "stderr: {err}"
    );
    assert!(
        err.contains("Failed to update TASK-2: Git operation 'commit task file "),
        "stderr: {err}"
    );
    assert_eq!(
        err.matches("failed after 3 attempts:").count(),
        2,
        "each task failure must come from a real retried commit: {err}"
    );
    assert!(
        !err.contains("No changes were applied."),
        "edits persisted before the failed commits: {err}"
    );
    assert_eq!(
        git_text(&project, &["rev-parse", "HEAD"]),
        baseline,
        "no commit may land while the index is locked"
    );
    for relative in [
        "backlog/tasks/task-1 - First.md",
        "backlog/tasks/task-2 - Second.md",
    ] {
        let content = fs::read_to_string(project.join(relative)).expect("edited task");
        assert!(content.contains("status: Done"), "{relative}: {content}");
    }
}

#[test]
fn task_edit_keeps_lock_across_commit_and_status_callback() {
    let project = unique_project("lock-hold", &config(true, false, false, ""));
    write_file(
        &project,
        "backlog/tasks/task-1 - Locked.md",
        &task_file("TASK-1", "Locked", ""),
    );
    init_repository(&project);
    let marker = project.join(".git/edit-hook-started");
    let hook = write_file(
        &project,
        ".git/hooks/pre-commit",
        "#!/bin/sh\n: > \"$HDB_EDIT_LOCK_MARKER\"\nsleep 1\n",
    );
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("chmod hook");

    let first = spawn_with_env(
        &project,
        &["task", "edit", "1", "--status", "Done"],
        &[("HDB_EDIT_LOCK_MARKER", marker.to_str().unwrap_or_default())],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "the first edit never reached its commit hook"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let contended = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(
        !contended.status.success(),
        "a concurrent edit must be rejected while the owner commits: {}",
        stdout(&contended)
    );
    let contended_err = stderr(&contended);
    assert!(
        contended_err.contains("TASK-1 is being modified by another process"),
        "stderr: {contended_err}"
    );
    assert!(
        contended_err.contains("No changes were applied."),
        "stderr: {contended_err}"
    );

    let first_output = first.wait_with_output().expect("first edit output");
    assert!(
        first_output.status.success(),
        "the owner edit must succeed: {}",
        stderr(&first_output)
    );
    assert_eq!(stdout(&first_output), "Updated task TASK-1\n");
    assert_eq!(
        subjects(&project),
        vec!["chore: baseline", "Update task TASK-1"],
        "the rejected edit must not add a commit"
    );
    let content =
        fs::read_to_string(project.join("backlog/tasks/task-1 - Locked.md")).expect("edited task");
    assert!(content.contains("status: Done"), "content: {content}");
    let status = git_text(&project, &["status", "--porcelain"]);
    assert!(status.is_empty(), "the tree must be clean: {status}");
}
