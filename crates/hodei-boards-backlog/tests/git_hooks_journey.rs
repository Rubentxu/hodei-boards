//! Durable journey for the reversible Git hook installation
//! (HDB-165): through the public `git_hooks` API only, a previous
//! hook receives the same arguments and stdin byte for byte, its
//! veto still vetoes, reinstallation adds no second chain, and
//! uninstallation restores the previous hook while preserving
//! changed and foreign files untouched.

#![cfg(unix)]

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::git_hooks::{
    inspect_hooks, install_hooks, uninstall_hooks, GitHooksError, HookState, HooksOptions,
    HOOKS_STATE_DIR, HOOK_EVENTS_FILE, HOOK_RECEIPTS_DIR, MANAGED_HOOKS, MANAGED_HOOK_MARKER,
};

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hooks-journey-{tag}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn isolated(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
}

fn git_ok(dir: &Path, args: &[&str]) {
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
    let output = isolated(&mut command).output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn hooks_dir_of(repo: &Path) -> PathBuf {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .args(["rev-parse", "--git-path", "hooks"]);
    let output = isolated(&mut command).output().expect("git path hooks");
    assert!(output.status.success(), "git-path hooks");
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let path = PathBuf::from(text);
    if path.is_absolute() {
        path
    } else {
        repo.join(path)
    }
}

fn write_executable(path: &Path, content: &str) -> Vec<u8> {
    fs::write(path, content).expect("write file");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod file");
    content.as_bytes().to_vec()
}

/// Invokes an installed hook directly, the way Git would.
fn invoke_hook(repo: &Path, hook: &str, args: &[&str], stdin: &[u8], veto: bool) -> Output {
    let mut command = Command::new(repo.join(".git/hooks").join(hook));
    command
        .current_dir(repo)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env_remove("HODEI_BOARDS_BYPASS_GIT_HOOKS");
    if veto {
        command.env("PREV_VETO", "1");
    } else {
        command.env_remove("PREV_VETO");
    }
    isolated(&mut command);
    let mut child = command.spawn().expect("spawn hook");
    child
        .stdin
        .take()
        .expect("hook stdin")
        .write_all(stdin)
        .expect("write hook stdin");
    child.wait_with_output().expect("hook output")
}

fn event_lines(repo: &Path) -> Vec<String> {
    let path = repo
        .join(".git")
        .join(HOOKS_STATE_DIR)
        .join(HOOK_EVENTS_FILE);
    match fs::read_to_string(&path) {
        Ok(content) => content.lines().map(str::to_string).collect(),
        Err(_) => Vec::new(),
    }
}

const PREVIOUS_PRE_PUSH: &str = "#!/bin/sh\n\
{ printf 'args:'; for a in \"$@\"; do printf ' [%s]' \"$a\"; done; printf '\\nstdin:'; cat; printf '\\nEND\\n'; } >> prev.log\n\
if [ \"$PREV_VETO\" = \"1\" ]; then echo veto-message >&2; exit 3; fi\nexit 0\n";

#[test]
fn stdin_veto_reinstall_and_uninstall_journey() {
    let repo = unique_dir("journey");
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    git_ok(&repo, &["config", "user.name", "Hodei Test"]);
    git_ok(&repo, &["config", "user.email", "test@example.invalid"]);
    fs::write(repo.join("f.txt"), "base\n").expect("base file");
    git_ok(&repo, &["add", "f.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "chore: baseline"]);

    let hooks_dir = hooks_dir_of(&repo);
    let previous_bytes = write_executable(&hooks_dir.join("pre-push"), PREVIOUS_PRE_PUSH);
    let options = HooksOptions::default();

    // Install refuses in the hosted profile and under the bypass
    // policy, writing nothing.
    assert_eq!(
        install_hooks(
            &repo,
            &HooksOptions {
                hosted: true,
                ..options
            }
        ),
        Err(GitHooksError::HostedProfile)
    );
    assert_eq!(
        install_hooks(
            &repo,
            &HooksOptions {
                bypass_git_hooks: true,
                ..options
            }
        ),
        Err(GitHooksError::Bypassed)
    );
    assert_eq!(
        fs::read(hooks_dir.join("pre-push")).expect("previous hook"),
        previous_bytes
    );

    // First install: every managed hook lands, the previous
    // pre-push is preserved as its sidecar, and inspection agrees.
    let installed = install_hooks(&repo, &options).expect("install hooks");
    assert_eq!(installed.installed, MANAGED_HOOKS);
    assert!(installed.already_installed.is_empty());
    assert_eq!(installed.previous_preserved, ["pre-push"]);
    assert!(!installed.integrated);
    assert_eq!(
        fs::read(hooks_dir.join("pre-push.hodei-boards-prev")).expect("sidecar"),
        previous_bytes
    );
    let managed_script = fs::read_to_string(hooks_dir.join("pre-push")).expect("managed hook");
    assert!(managed_script.contains(MANAGED_HOOK_MARKER));
    let status = inspect_hooks(&repo, &options).expect("inspect hooks");
    assert!(status.all_installed(), "status: {status:?}");
    let pre_push = status
        .hooks
        .iter()
        .find(|hook| hook.name == "pre-push")
        .expect("pre-push status");
    assert!(pre_push.previous_present && !pre_push.previous_missing);

    // Stdin traversal: the previous hook receives the same
    // arguments (credential-bearing URL included) and the same
    // stdin byte for byte, then exactly one minimized v4 event
    // line is recorded without leaking the locator.
    let url = "https://user:s3cr3tpass@host.invalid/private/repo.git";
    let stdin =
        b"refs/heads/main abc123 refs/heads/main 0000000000000000000000000000000000000000\n";
    let output = invoke_hook(&repo, "pre-push", &["origin", url], stdin, false);
    assert!(
        output.status.success(),
        "managed pre-push: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let prev_log = fs::read_to_string(repo.join("prev.log")).expect("previous hook log");
    assert!(
        prev_log.contains(&format!("args: [origin] [{url}]")),
        "args reached the previous hook: {prev_log}"
    );
    assert!(
        prev_log.contains(&format!("stdin:{}", String::from_utf8_lossy(stdin))),
        "stdin reached the previous hook byte for byte: {prev_log}"
    );
    assert_eq!(prev_log.matches("END\n").count(), 1, "log: {prev_log}");
    let lines = event_lines(&repo);
    assert_eq!(lines.len(), 1, "one event recorded: {lines:?}");
    let line = &lines[0];
    assert!(line.starts_with("v4\tpre-push\t"), "line: {line}");
    assert!(line.contains("\tremoteName=origin\t"), "line: {line}");
    assert!(line.contains("\tlocatorDigest="), "line: {line}");
    assert!(
        line.contains("\trefs=refs/heads/main abc123 refs/heads/main 000"),
        "line: {line}"
    );
    for forbidden in [
        "s3cr3tpass",
        "host.invalid",
        "private/repo",
        "args=",
        "stdin=",
    ] {
        assert!(!line.contains(forbidden), "diary leaks {forbidden}: {line}");
    }
    let fields: Vec<&str> = line.split('\t').collect();
    let first_event_id = fields[2].to_string();
    let first_key = fields[3].to_string();
    let receipt = repo
        .join(".git")
        .join(HOOKS_STATE_DIR)
        .join(HOOK_RECEIPTS_DIR)
        .join(&first_event_id);
    assert!(receipt.is_file(), "receipt for the occurrence exists");

    // Veto: the previous hook still receives its stdin, its exit
    // status propagates as the chain exit status, and no second
    // event is recorded.
    let vetoed = invoke_hook(&repo, "pre-push", &["origin", url], stdin, true);
    assert_eq!(vetoed.status.code(), Some(3), "veto propagates");
    let prev_log = fs::read_to_string(repo.join("prev.log")).expect("previous hook log");
    assert_eq!(prev_log.matches("END\n").count(), 2, "log: {prev_log}");
    assert_eq!(event_lines(&repo).len(), 1, "a veto records nothing");

    // Reinstallation: nothing new is installed, no second sidecar
    // appears, the managed script is byte-identical, and one
    // invocation still delegates exactly once while recording a
    // second distinguishable occurrence with the same key.
    let reinstalled = install_hooks(&repo, &options).expect("reinstall hooks");
    assert!(reinstalled.installed.is_empty(), "{reinstalled:?}");
    assert_eq!(reinstalled.already_installed, MANAGED_HOOKS);
    assert!(reinstalled.previous_preserved.is_empty());
    assert_eq!(
        fs::read(hooks_dir.join("pre-push.hodei-boards-prev")).expect("sidecar"),
        previous_bytes
    );
    assert_eq!(
        fs::read_to_string(hooks_dir.join("pre-push")).expect("managed hook"),
        managed_script
    );
    let output = invoke_hook(&repo, "pre-push", &["origin", url], stdin, false);
    assert!(output.status.success(), "managed pre-push after reinstall");
    let prev_log = fs::read_to_string(repo.join("prev.log")).expect("previous hook log");
    assert_eq!(
        prev_log.matches("END\n").count(),
        3,
        "one delegation per invocation: {prev_log}"
    );
    let lines = event_lines(&repo);
    assert_eq!(lines.len(), 2, "second occurrence recorded: {lines:?}");
    let second_fields: Vec<&str> = lines[1].split('\t').collect();
    assert_ne!(second_fields[2], first_event_id, "occurrences differ");
    assert_eq!(second_fields[3], first_key, "equal content, equal key");

    // Uninstallation: a hook edited after installation is
    // preserved byte for byte and reported as changed, the rest
    // are removed, and the previous pre-push comes back.
    let post_commit = hooks_dir.join("post-commit");
    let mut edited = fs::read(post_commit.clone()).expect("managed post-commit");
    edited.extend_from_slice(b"\n# edited after install\n");
    fs::write(&post_commit, &edited).expect("edit managed hook");
    let uninstalled = uninstall_hooks(&repo, &options).expect("uninstall hooks");
    assert_eq!(uninstalled.changed, ["post-commit"], "{uninstalled:?}");
    assert_eq!(uninstalled.restored_previous, ["pre-push"]);
    assert!(uninstalled.preserved_foreign.is_empty());
    assert!(uninstalled.missing_previous.is_empty());
    assert_eq!(uninstalled.removed.len(), MANAGED_HOOKS.len() - 1);
    assert!(!uninstalled.removed.contains(&"post-commit".to_string()));
    assert_eq!(
        fs::read(&post_commit).expect("edited post-commit"),
        edited,
        "changed hook is preserved untouched"
    );
    assert_eq!(
        fs::read(hooks_dir.join("pre-push")).expect("restored pre-push"),
        previous_bytes,
        "previous hook is restored byte for byte"
    );
    let status = inspect_hooks(&repo, &options).expect("inspect after uninstall");
    let state_of = |name: &str| {
        status
            .hooks
            .iter()
            .find(|hook| hook.name == name)
            .expect("hook status")
            .state
    };
    assert_eq!(state_of("post-commit"), HookState::ChangedSinceInstall);
    assert_eq!(state_of("pre-push"), HookState::Foreign);

    // Foreign preservation: the restored previous pre-push is
    // now a foreign file with no manifest entry, so a second
    // uninstall leaves it (and the still-changed post-commit)
    // untouched and reports both instead of removing anything.
    let uninstalled = uninstall_hooks(&repo, &options).expect("uninstall again");
    assert_eq!(
        uninstalled.preserved_foreign,
        ["pre-push"],
        "{uninstalled:?}"
    );
    assert_eq!(uninstalled.changed, ["post-commit"], "{uninstalled:?}");
    assert!(uninstalled.removed.is_empty(), "{uninstalled:?}");
    assert_eq!(
        fs::read(hooks_dir.join("pre-push")).expect("foreign pre-push"),
        previous_bytes,
        "foreign hook is preserved untouched"
    );
    assert_eq!(
        fs::read(&post_commit).expect("edited post-commit"),
        edited,
        "changed hook stays preserved across uninstalls"
    );

    let _ = fs::remove_dir_all(&repo);
}
