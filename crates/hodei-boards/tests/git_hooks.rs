//! Integration tests for HDB-79 (DIST-GIT1): local Git hook lifecycle
//! with real temporary Git repositories - idempotent double install,
//! previous-hook argument/stdin/veto preservation, uninstall
//! preservation and change detection, incompatible-manager explicit
//! integration, hosted isolation, bypass policy, and the rule that a
//! personal opt-in never travels in the versioned `.board` file.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb79-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn config(bypass_hooks: bool) -> String {
    format!(
        "project_name: \"Hooks Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: false\nbypass_git_hooks: {bypass_hooks}\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n"
    )
}

fn make_project(tag: &str, bypass_hooks: bool) -> PathBuf {
    let root = unique_dir(tag);
    for dir in ["backlog/tasks", "backlog/drafts"] {
        fs::create_dir_all(root.join(dir)).expect("project dirs");
    }
    fs::write(root.join("backlog/config.yml"), config(bypass_hooks)).expect("config");
    root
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
        "git {args:?} failed: {}",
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

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn executable(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent dir");
    }
    fs::write(path, content).expect("write file");
    executable(path);
}

fn bare_remote_next_to(project: &Path) -> PathBuf {
    let remote = project.with_file_name(format!(
        "{}-remote.git",
        project.file_name().expect("dir name").to_string_lossy()
    ));
    let mut command = Command::new("git");
    command
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&remote);
    isolated(&mut command).output().expect("init bare remote");
    git_ok(
        project,
        &["remote", "add", "origin", &remote.to_string_lossy()],
    );
    remote
}

/// Pushes with the real hook chain (no hooksPath override).
fn git_push(project: &Path) -> Output {
    let mut command = Command::new("git");
    command
        .current_dir(project)
        .args(["push", "-q", "origin", "main"]);
    isolated(&mut command).output().expect("git push")
}

/// Commits without running hooks, so only the scenario under test runs them.
fn commit_change(project: &Path, file: &str, content: &str, message: &str) {
    fs::write(project.join(file), content).expect("write change");
    git_ok(project, &["add", file]);
    git_ok(project, &["commit", "-q", "--no-verify", "-m", message]);
}

fn event_lines(project: &Path, hook: &str) -> Vec<String> {
    let log = project.join(".git/hodei-boards/hook-events.log");
    let Ok(content) = fs::read_to_string(&log) else {
        return Vec::new();
    };
    content
        .lines()
        .filter(|line| line.contains(&format!("\t{hook}\t")))
        .map(str::to_string)
        .collect()
}

fn invoke_hook(
    project: &Path,
    hook: &str,
    args: &[&str],
    stdin: &[u8],
    env: &[(&str, &str)],
) -> Output {
    let mut command = Command::new(project.join(format!(".git/hooks/{hook}")));
    command
        .current_dir(project)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn hook");
    child
        .stdin
        .take()
        .expect("hook stdin")
        .write_all(stdin)
        .expect("write hook stdin");
    child.wait_with_output().expect("hook output")
}

const PREV_OK: &str =
    "#!/bin/sh\n{ printf 'prev-args: %s\\n' \"$*\"; printf 'prev-stdin: '; cat; } >> prev.log\n";
const PREV_VETO: &str = "#!/bin/sh\n{ printf 'prev-args: %s\\n' \"$*\"; printf 'prev-stdin: '; cat; } >> prev.log\necho veto-message >&2\nexit 3\n";

#[test]
fn double_install_produces_one_invocation_and_preserves_pre_push() {
    let project = make_project("double", false);
    init_repository(&project);
    write_executable(&project.join(".git/hooks/pre-push"), PREV_OK);
    bare_remote_next_to(&project);

    let first = run(&project, &["hooks", "install"]);
    assert!(first.status.success(), "first install: {}", stderr(&first));
    assert!(stdout(&first).contains("Preserved previous pre-push"));
    let second = run(&project, &["hooks", "install"]);
    assert!(
        second.status.success(),
        "second install: {}",
        stderr(&second)
    );
    assert!(
        stdout(&second).contains("Already installed pre-push (unchanged)"),
        "second install must be a no-op for pre-push: {}",
        stdout(&second)
    );
    // No second sidecar generation: the preserved previous hook is original.
    assert_eq!(
        fs::read_to_string(project.join(".git/hooks/pre-push.hodei-boards-prev")).expect("sidecar"),
        PREV_OK
    );

    let status = run(&project, &["hooks", "status", "--json"]);
    assert!(status.status.success(), "status: {}", stderr(&status));
    assert!(stdout(&status).contains("\"manager\":\"none\""));
    assert!(stdout(&status).contains("\"name\":\"pre-push\",\"path\":"));
    assert!(stdout(&status).contains("\"state\":\"installed\""));

    let doctor = run(&project, &["hooks", "doctor"]);
    assert!(doctor.status.success(), "doctor: {}", stdout(&doctor));
    assert!(stdout(&doctor).contains("no hook findings"));

    commit_change(&project, "change.txt", "one\n", "feat: one");
    let push = git_push(&project);
    assert!(push.status.success(), "push failed: {}", stderr(&push));

    let prev_log = fs::read_to_string(project.join("prev.log")).expect("prev log");
    assert_eq!(
        prev_log.matches("prev-args:").count(),
        1,
        "two installations must produce one previous-hook invocation: {prev_log}"
    );
    assert!(
        prev_log.contains("origin"),
        "arguments preserved to previous hook: {prev_log}"
    );
    assert!(
        prev_log.contains("refs/heads/main"),
        "stdin preserved to previous hook: {prev_log}"
    );

    let events = event_lines(&project, "pre-push");
    assert_eq!(events.len(), 1, "exactly one pre-push event: {events:?}");
    assert!(
        events[0].contains("refs/heads/main"),
        "event carries refs: {}",
        events[0]
    );

    // Re-invoking the push hook with the same args/stdin/HEAD still
    // delegates to the previous hook; each invocation is its own
    // occurrence (HDB-106).
    let head = String::from_utf8_lossy(&git_in(&project, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_string();
    let zeros = "0".repeat(40);
    let stdin = format!("refs/heads/main {head} refs/heads/main {zeros}\n");
    let again = invoke_hook(
        &project,
        "pre-push",
        &["origin", "nowhere"],
        stdin.as_bytes(),
        &[],
    );
    assert!(again.status.success(), "direct invoke: {}", stderr(&again));
    let prev_log = fs::read_to_string(project.join("prev.log")).expect("prev log");
    assert_eq!(
        prev_log.matches("prev-args:").count(),
        2,
        "delegation repeats: {prev_log}"
    );
    // The direct invocation used different args, so its semantic
    // key differs from the real push. Invoking it once more with
    // identical content is a NEW occurrence (HDB-106): it records
    // its own line with a fresh EventId while sharing the
    // semantic IdempotencyKey of its twin. Content alone no
    // longer collapses distinct occurrences.
    let again2 = invoke_hook(
        &project,
        "pre-push",
        &["origin", "nowhere"],
        stdin.as_bytes(),
        &[],
    );
    assert!(again2.status.success());
    let events = event_lines(&project, "pre-push");
    assert_eq!(
        events.len(),
        3,
        "each invocation is one occurrence: {events:?}"
    );
    let fields: Vec<Vec<&str>> = events
        .iter()
        .map(|line| line.split('\t').collect())
        .collect();
    assert!(
        fields.iter().all(|line| line[0] == "v4"),
        "managed script writes minimized v4 occurrences: {events:?}"
    );
    assert_ne!(
        fields[1][2], fields[2][2],
        "identical invocations carry distinct EventIds: {events:?}"
    );
    assert_eq!(
        fields[1][3], fields[2][3],
        "identical content shares the semantic IdempotencyKey: {events:?}"
    );
}

#[test]
fn previous_pre_push_veto_is_preserved() {
    let project = make_project("veto", false);
    init_repository(&project);
    write_executable(&project.join(".git/hooks/pre-push"), PREV_VETO);
    bare_remote_next_to(&project);
    let install = run(&project, &["hooks", "install"]);
    assert!(install.status.success(), "install: {}", stderr(&install));

    let stdin = b"refs/heads/main abc refs/heads/main 000\n";
    let direct = invoke_hook(&project, "pre-push", &["origin", "url"], stdin, &[]);
    assert_eq!(direct.status.code(), Some(3), "veto exit code propagates");
    assert!(
        stderr(&direct).contains("veto-message"),
        "veto output preserved: {}",
        stderr(&direct)
    );
    assert!(
        event_lines(&project, "pre-push").is_empty(),
        "a vetoed push records no boards event"
    );

    commit_change(&project, "change.txt", "x\n", "feat: vetoed");
    let push = git_push(&project);
    assert!(
        !push.status.success(),
        "real push must be vetoed by the previous hook"
    );
    let prev_log = fs::read_to_string(project.join("prev.log")).expect("prev log");
    assert!(
        prev_log.contains("refs/heads/main"),
        "push stdin reached veto hook: {prev_log}"
    );
}

#[test]
fn uninstall_restores_previous_and_preserves_foreign_files() {
    let project = make_project("uninstall", false);
    init_repository(&project);
    write_executable(&project.join(".git/hooks/pre-push"), PREV_OK);
    let foreign = "#!/bin/sh\necho mine\n";
    write_executable(&project.join(".git/hooks/commit-msg"), foreign);

    let install = run(&project, &["hooks", "install"]);
    assert!(install.status.success(), "install: {}", stderr(&install));
    let uninstall = run(&project, &["hooks", "uninstall"]);
    assert!(
        uninstall.status.success(),
        "uninstall: {}",
        stderr(&uninstall)
    );
    assert!(
        stdout(&uninstall).contains("Restored previous pre-push"),
        "{}",
        stdout(&uninstall)
    );
    assert!(
        stdout(&uninstall).contains("Removed post-commit"),
        "{}",
        stdout(&uninstall)
    );

    assert_eq!(
        fs::read_to_string(project.join(".git/hooks/pre-push")).expect("restored pre-push"),
        PREV_OK,
        "previous hook restored byte-for-byte"
    );
    assert!(
        !project
            .join(".git/hooks/pre-push.hodei-boards-prev")
            .exists(),
        "sidecar consumed by restore"
    );
    assert_eq!(
        fs::read_to_string(project.join(".git/hooks/commit-msg")).expect("foreign commit-msg"),
        foreign,
        "foreign hook never touched"
    );
    assert!(
        !project.join(".git/hooks/post-commit").exists(),
        "managed hook removed"
    );
    assert!(
        !project
            .join(".git/hodei-boards/hooks-manifest.json")
            .exists(),
        "manifest removed when the chain is empty"
    );
}

#[test]
fn uninstall_detects_changes_after_install_and_preserves_them() {
    let project = make_project("changed", false);
    init_repository(&project);
    write_executable(&project.join(".git/hooks/pre-push"), PREV_OK);
    let install = run(&project, &["hooks", "install"]);
    assert!(install.status.success(), "install: {}", stderr(&install));

    // A later local edit on top of the managed hook.
    let managed_path = project.join(".git/hooks/pre-push");
    let edited = format!(
        "{}# my later edit\n",
        fs::read_to_string(&managed_path).expect("managed")
    );
    fs::write(&managed_path, &edited).expect("edit managed hook");

    let doctor = run(&project, &["hooks", "doctor", "--json"]);
    assert!(
        !doctor.status.success(),
        "doctor must fail on a changed hook"
    );
    assert!(
        stdout(&doctor).contains("changed-since-install"),
        "doctor names the change: {}",
        stdout(&doctor)
    );

    let uninstall = run(&project, &["hooks", "uninstall"]);
    assert!(
        !uninstall.status.success(),
        "uninstall reports the change with exit 1"
    );
    assert!(
        stdout(&uninstall).contains("Changed since install pre-push"),
        "{}",
        stdout(&uninstall)
    );
    assert_eq!(
        fs::read_to_string(&managed_path).expect("changed hook preserved"),
        edited,
        "changed hook preserved byte-for-byte"
    );
    assert_eq!(
        fs::read_to_string(project.join(".git/hooks/pre-push.hodei-boards-prev"))
            .expect("sidecar preserved"),
        PREV_OK,
        "previous sidecar preserved next to the changed hook"
    );
    assert!(
        !project.join(".git/hooks/post-commit").exists(),
        "unchanged managed hooks are still removed"
    );
}

#[test]
fn incompatible_manager_needs_explicit_integration_and_is_not_substituted() {
    let project = make_project("husky", false);
    init_repository(&project);
    let wrapper = "#!/bin/sh\necho husky-wrapper >> husky.log\n";
    let user_hook = "#!/bin/sh\necho user-husky-hook >> husky.log\n";
    write_executable(&project.join(".husky/_/pre-push"), wrapper);
    write_executable(&project.join(".husky/pre-push"), user_hook);
    git_ok(&project, &["config", "core.hooksPath", ".husky/_"]);
    bare_remote_next_to(&project);

    let status = run(&project, &["hooks", "status"]);
    assert!(status.status.success(), "status: {}", stderr(&status));
    assert!(
        stdout(&status).contains("husky"),
        "manager detected: {}",
        stdout(&status)
    );
    assert!(
        stdout(&status).contains("core.hooksPath: .husky/_"),
        "hooksPath reported: {}",
        stdout(&status)
    );

    let plain = run(&project, &["hooks", "install"]);
    assert!(
        !plain.status.success(),
        "plain install must refuse under Husky"
    );
    assert!(
        stderr(&plain).contains("--integrate"),
        "explicit integration offered: {}",
        stderr(&plain)
    );
    assert_eq!(
        fs::read_to_string(project.join(".husky/_/pre-push")).expect("wrapper untouched"),
        wrapper,
        "refusal writes nothing into the manager directory"
    );
    assert!(!project.join(".husky/_/pre-push.hodei-boards-prev").exists());

    let integrated = run(&project, &["hooks", "install", "--integrate"]);
    assert!(
        integrated.status.success(),
        "integrate: {}",
        stderr(&integrated)
    );
    let hooks_path = {
        // Read the persisted local config directly: `git_in` injects
        // `-c core.hooksPath=/dev/null`, which would shadow the value.
        let config_text = fs::read_to_string(project.join(".git/config")).expect("git config");
        config_text
            .lines()
            .find_map(|line| line.trim().strip_prefix("hooksPath = "))
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(hooks_path, ".husky/_", "core.hooksPath value never changed");
    assert_eq!(
        fs::read_to_string(project.join(".husky/pre-push")).expect("user husky hook"),
        user_hook,
        "Husky user hook never substituted"
    );
    assert_eq!(
        fs::read_to_string(project.join(".husky/_/pre-push.hodei-boards-prev"))
            .expect("wrapper preserved"),
        wrapper,
        "previous manager hook preserved and delegated to"
    );

    commit_change(&project, "change.txt", "one\n", "feat: husky");
    let push = git_push(&project);
    assert!(
        push.status.success(),
        "push via integrated chain: {}",
        stderr(&push)
    );
    let log = fs::read_to_string(project.join("husky.log")).expect("husky log");
    assert_eq!(
        log.matches("husky-wrapper").count(),
        1,
        "manager hook invoked once: {log}"
    );

    // Lefthook detection is reported the same way.
    let lefthook = make_project("lefthook", false);
    init_repository(&lefthook);
    fs::write(lefthook.join("lefthook.yml"), "pre-push:\n  commands: {}\n")
        .expect("lefthook config");
    let status = run(&lefthook, &["hooks", "status"]);
    assert!(
        stdout(&status).contains("lefthook"),
        "lefthook detected: {}",
        stdout(&status)
    );
    let plain = run(&lefthook, &["hooks", "install"]);
    assert!(!plain.status.success());
    assert!(stderr(&plain).contains("--integrate"), "{}", stderr(&plain));
    assert!(
        !lefthook.join(".git/hooks/pre-push").exists(),
        "nothing installed without integration"
    );
}

#[test]
fn bypass_policy_refuses_install_and_script_delegates_without_recording() {
    let project = make_project("bypass", true);
    init_repository(&project);
    let refused = run(&project, &["hooks", "install"]);
    assert!(
        !refused.status.success(),
        "install refuses while bypass is on"
    );
    assert!(
        stderr(&refused).contains("bypass_git_hooks"),
        "{}",
        stderr(&refused)
    );
    assert!(
        !project.join(".git/hooks/pre-push").exists(),
        "nothing installed under bypass"
    );

    let project = make_project("bypass-script", false);
    init_repository(&project);
    write_executable(&project.join(".git/hooks/pre-push"), PREV_OK);
    let install = run(&project, &["hooks", "install"]);
    assert!(install.status.success(), "install: {}", stderr(&install));
    let stdin = b"refs/heads/main abc refs/heads/main 000\n";
    let delegated = invoke_hook(
        &project,
        "pre-push",
        &["origin", "url"],
        stdin,
        &[("HODEI_BOARDS_BYPASS_GIT_HOOKS", "1")],
    );
    assert!(delegated.status.success());
    let prev_log = fs::read_to_string(project.join("prev.log")).expect("prev log");
    assert!(
        prev_log.contains("prev-args:"),
        "bypass invocation still delegates: {prev_log}"
    );
    assert!(
        event_lines(&project, "pre-push").is_empty(),
        "bypass invocation records no event"
    );

    // Turning the policy on after installation surfaces in doctor.
    fs::write(project.join("backlog/config.yml"), config(true)).expect("flip bypass");
    let doctor = run(&project, &["hooks", "doctor"]);
    assert!(!doctor.status.success());
    assert!(
        stdout(&doctor).contains("bypass-mismatch"),
        "{}",
        stdout(&doctor)
    );
}

#[test]
fn hosted_invocation_never_delegates_or_records() {
    let project = make_project("hosted", false);
    init_repository(&project);
    write_executable(&project.join(".git/hooks/pre-push"), PREV_OK);
    let install = run(&project, &["hooks", "install"]);
    assert!(install.status.success(), "install: {}", stderr(&install));

    // Hosted mode exits before reading stdin. A prefilled file keeps
    // real input available without racing a write against that exit.
    // Repeat the inactive invocation: the pipe write it replaces
    // failed intermittently with BrokenPipe (HDB-266). Hooks that
    // consume stdin keep using `invoke_hook`'s pipe, so their write
    // errors still fail the calling test.
    let input = project.join("hosted-input");
    fs::write(&input, b"refs/heads/main abc refs/heads/main 000\n").expect("fixture");
    for _ in 0..30 {
        let hosted = Command::new(project.join(".git/hooks/pre-push"))
            .current_dir(&project)
            .args(["origin", "url"])
            .env("HODEI_BOARDS_HOSTED_MODE", "1")
            .stdin(fs::File::open(&input).expect("fixture input"))
            .output()
            .expect("invoke hosted hook");
        assert_eq!(
            hosted.status.code(),
            Some(0),
            "hosted invocation is a no-op success"
        );
    }
    assert!(
        !project.join("prev.log").exists(),
        "hosted checkout never runs the tenant/previous hook"
    );
    assert!(
        event_lines(&project, "pre-push").is_empty(),
        "hosted invocation records nothing"
    );

    // The CLI itself refuses in hosted mode before writing anything.
    let fresh = make_project("hosted-cli", false);
    init_repository(&fresh);
    let refused = run_with_env(
        &fresh,
        &["hooks", "install"],
        &[("HODEI_BOARDS_HOSTED_MODE", "1")],
    );
    assert!(!refused.status.success(), "hosted CLI refuses");
    assert!(stderr(&refused).contains("hosted"), "{}", stderr(&refused));
    assert!(
        !fresh.join(".git/hooks/pre-push").exists(),
        "hosted CLI writes no hook"
    );
}

#[test]
fn minimized_diary_preserves_previous_hook_and_hides_credential_url() {
    let project = make_project("minimized", false);
    init_repository(&project);
    write_executable(&project.join(".git/hooks/pre-push"), PREV_OK);
    let install = run(&project, &["hooks", "install"]);
    assert!(install.status.success(), "install: {}", stderr(&install));

    // The previous hook receives arguments and stdin byte for byte,
    // including the credential-bearing URL Git would pass it
    // (HDB-107 criterion 1): minimization applies only to the diary.
    let url = "https://user:s3cr3tpass@host.invalid/private/repo.git";
    let stdin =
        b"refs/heads/main abc123refs refs/heads/main 0000000000000000000000000000000000000000\n";
    let invoked = invoke_hook(&project, "pre-push", &["origin", url], stdin, &[]);
    assert!(invoked.status.success(), "invoke: {}", stderr(&invoked));
    let prev_log = fs::read_to_string(project.join("prev.log")).expect("prev log");
    assert!(
        prev_log.contains(url),
        "previous hook receives the full URL: {prev_log}"
    );
    assert!(
        prev_log.contains("refs/heads/main abc123refs"),
        "previous hook receives stdin intact: {prev_log}"
    );

    // The diary keeps the remote alias and refs, never the full
    // private address or its credentials.
    let events = event_lines(&project, "pre-push");
    assert_eq!(events.len(), 1, "one pre-push event: {events:?}");
    let line = &events[0];
    assert!(line.starts_with("v4\tpre-push\t"), "v4 line: {line}");
    assert!(line.contains("\tremoteName=origin\t"), "alias kept: {line}");
    assert!(line.contains("refs/heads/main"), "refs kept: {line}");
    for forbidden in ["s3cr3tpass", "host.invalid", "private/repo", "args="] {
        assert!(!line.contains(forbidden), "diary leaks {forbidden}: {line}");
    }

    // Reconciliation resolves the same push destination from the
    // minimized line: alias and locator digest, no persisted locator.
    let report = run(&project, &["hooks", "reconcile", "--json"]);
    assert!(report.status.success(), "reconcile: {}", stderr(&report));
    let text = stdout(&report);
    assert!(text.contains("\"remoteName\":\"origin\""), "report: {text}");
    assert!(
        !text.contains("\"remoteLocator\":"),
        "no full locator persists in the registry: {text}"
    );
    assert!(
        !text.contains("s3cr3tpass") && !text.contains("host.invalid"),
        "no credential or private host in the report: {text}"
    );
}

#[test]
fn board_file_never_grants_opt_in_and_is_never_modified() {
    let project = make_project("board", false);
    let board_content =
        "[board]\ninstance = \"inst1\"\ntenant = \"tenant1\"\nproject = \"proj1\"\n";
    fs::write(project.join(".board"), board_content).expect("write .board");
    init_repository(&project);
    bare_remote_next_to(&project);
    let board_before = fs::read(project.join(".board")).expect(".board before");

    // Presence of a versioned .board alone installs nothing: a push
    // writes no boards event.
    commit_change(&project, "change.txt", "one\n", "feat: board");
    let push = git_push(&project);
    assert!(push.status.success(), "push: {}", stderr(&push));
    assert!(
        !project.join(".git/hodei-boards/hook-events.log").exists(),
        ".board presence must not opt in to hooks (no event log)"
    );

    let install = run(&project, &["hooks", "install"]);
    assert!(
        install.status.success(),
        "explicit install: {}",
        stderr(&install)
    );
    assert_eq!(
        fs::read(project.join(".board")).expect(".board after"),
        board_before,
        ".board byte-identical"
    );
    let status = git_in(&project, &["status", "--porcelain"]);
    let status_text = String::from_utf8_lossy(&status.stdout).to_string();
    assert!(
        status_text.trim().is_empty(),
        "installation touches no tracked or untracked checkout file: {status_text}"
    );

    let uninstall = run(&project, &["hooks", "uninstall"]);
    assert!(
        uninstall.status.success(),
        "uninstall: {}",
        stderr(&uninstall)
    );
    assert_eq!(
        fs::read(project.join(".board")).expect(".board final"),
        board_before
    );
}

#[test]
fn install_works_in_a_bare_git_checkout_without_a_project() {
    let project = unique_dir("bare");
    git_ok(&project, &["init", "-q", "-b", "main"]);
    git_ok(&project, &["config", "user.name", "Hodei Test"]);
    git_ok(&project, &["config", "user.email", "test@example.invalid"]);
    fs::write(project.join("file.txt"), "x\n").expect("file");
    git_ok(&project, &["add", "-A"]);
    git_ok(
        &project,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );

    let install = run(&project, &["hooks", "install"]);
    assert!(
        install.status.success(),
        "bare checkout install: {}",
        stderr(&install)
    );
    assert!(
        !stderr(&install).contains("No Backlog.md project found"),
        "a bare checkout stays silent about the missing project: {}",
        stderr(&install)
    );
    assert!(project.join(".git/hooks/pre-push").is_file());
    let status = run(&project, &["hooks", "status"]);
    assert!(
        stdout(&status).contains("pre-push: installed"),
        "{}",
        stdout(&status)
    );
}
