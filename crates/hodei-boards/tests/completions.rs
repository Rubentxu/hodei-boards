//! Contract tests for `hodei-boards completion install` and `__complete`.

use std::path::PathBuf;
use std::process::Command;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
}

fn run(args: &[&str]) -> (bool, String, String) {
    let output = binary()
        .args(args)
        .output()
        .expect("run hodei-boards completion");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn complete(line: &str) -> Vec<String> {
    let (ok, stdout, stderr) = run(&["completion", "__complete", line, &line.len().to_string()]);
    assert!(ok, "__complete failed for {line:?}: {stderr}");
    stdout.lines().map(str::to_string).collect()
}

fn temp_home(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-completions-{test}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp home");
    dir
}

#[test]
fn complete_offers_top_level_commands() {
    let candidates = complete("hodei-boards ");
    assert!(candidates.contains(&"task".to_string()), "{candidates:?}");
    assert!(
        candidates.contains(&"completion".to_string()),
        "{candidates:?}"
    );
    assert!(
        candidates.contains(&"milestone".to_string()),
        "{candidates:?}"
    );
}

#[test]
fn complete_filters_by_prefix() {
    let candidates = complete("hodei-boards ta");
    assert!(candidates.contains(&"task".to_string()), "{candidates:?}");
    assert!(candidates.contains(&"tasks".to_string()), "{candidates:?}");
    assert!(!candidates.contains(&"board".to_string()), "{candidates:?}");
}

#[test]
fn complete_offers_subcommands_and_flags() {
    let subcommands = complete("hodei-boards task ");
    for expected in [
        "list",
        "view",
        "create",
        "edit",
        "archive",
        "board-cards",
        "history-tasks",
    ] {
        assert!(
            subcommands.contains(&expected.to_string()),
            "{expected} missing in {subcommands:?}"
        );
    }
    let alias_subcommands = complete("hodei-boards tasks ");
    assert!(
        alias_subcommands.contains(&"list".to_string()),
        "{alias_subcommands:?}"
    );
    let flags = complete("hodei-boards task list --st");
    assert!(flags.contains(&"--status".to_string()), "{flags:?}");
    for op in ["create", "edit", "view", "list"] {
        let personal = complete(&format!("hodei-boards task {op} --pe"));
        assert!(
            personal.contains(&"--personal".to_string()),
            "--personal missing for task {op}: {personal:?}"
        );
    }
    let init_personal = complete("hodei-boards init --pe");
    assert!(
        init_personal.contains(&"--personal".to_string()),
        "{init_personal:?}"
    );
    let board_flags = complete("hodei-boards task board-cards --st");
    assert!(
        board_flags.contains(&"--status-id".to_string()),
        "{board_flags:?}"
    );
    let history_flags = complete("hodei-boards task history-tasks --un");
    assert!(
        history_flags.contains(&"--unknown-date".to_string()),
        "{history_flags:?}"
    );
    let top_flags = complete("hodei-boards --");
    assert!(
        top_flags.contains(&"--version".to_string()),
        "{top_flags:?}"
    );
    let workspace_nested = complete("hodei-boards workspace decision ");
    assert!(
        workspace_nested.contains(&"create".to_string()),
        "{workspace_nested:?}"
    );
}

#[test]
fn install_writes_bash_zsh_and_fish_scripts_under_home() {
    let cases = [
        (
            "bash",
            ".local/share/bash-completion/completions/hodei-boards",
            "_hodei_boards",
        ),
        ("zsh", ".zsh/completions/_hodei-boards", "_hodei_boards"),
        (
            "fish",
            ".config/fish/completions/hodei-boards.fish",
            "__hodei_boards_complete",
        ),
    ];
    for (shell, relative, marker) in cases {
        let home = temp_home(shell);
        let output = binary()
            .args(["completion", "install", "--shell", shell])
            .env("HOME", &home)
            .output()
            .expect("run completion install");
        assert!(
            output.status.success(),
            "{shell} install failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = home.join(relative);
        let script = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{shell} script readable at {path:?}: {e}"));
        assert!(script.contains(marker), "{shell} script missing {marker}");
        assert!(
            script.contains("completion __complete"),
            "{shell} script must delegate to __complete"
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[test]
fn install_rejects_unsupported_shell() {
    let (ok, _stdout, stderr) = run(&["completion", "install", "--shell", "tcsh"]);
    assert!(!ok);
    assert!(stderr.contains("Unsupported shell: tcsh"), "{stderr}");
}

#[test]
fn completion_help_documents_subcommands() {
    let (ok, stdout, _stderr) = run(&["completion", "--help"]);
    assert!(ok);
    assert!(
        stdout.contains("Usage: hodei-boards completion"),
        "{stdout}"
    );
    assert!(stdout.contains("install"), "{stdout}");
    assert!(stdout.contains("__complete"), "{stdout}");
    let (ok, stdout, _stderr) = run(&["completion", "install", "--help"]);
    assert!(ok);
    assert!(stdout.contains("--shell"), "{stdout}");
}

#[test]
fn top_level_help_lists_completion_command() {
    let output = binary().arg("--help").output().expect("run --help");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("completion install"), "{stdout}");
}
