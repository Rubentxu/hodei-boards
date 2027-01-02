//! Shell completion scripts and the internal `__complete` protocol.
//!
//! The embedded scripts delegate candidate generation to
//! `hodei-boards completion __complete <line> <point>`, which prints one
//! candidate per line. Candidates cover the command structure: top-level
//! commands, subcommands (including workspace nesting) and the declared
//! flags of the bounded parents below. Option values (task IDs, statuses,
//! paths) are never guessed, so no candidate is offered where the CLI
//! would need project data to answer.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const BASH_SCRIPT: &str = include_str!("../assets/completions/hodei-boards.bash");
const ZSH_SCRIPT: &str = include_str!("../assets/completions/_hodei-boards");
const FISH_SCRIPT: &str = include_str!("../assets/completions/hodei-boards.fish");
const PWSH_SCRIPT: &str = include_str!("../assets/completions/hodei-boards.ps1");

const COMPLETION_HELP: &str = "Usage: hodei-boards completion [options] [command]\n\nManage shell completion scripts.\n\nCommands:\n  install [options]    Install the completion script for a shell\n  __complete <line> <point>  Internal command for shell completion (do not call directly)\n\nOptions:\n  -h, --help           Display this help\n";

const INSTALL_HELP: &str = "Usage: hodei-boards completion install [options]\n\nInstall the shell completion script.\n\nOptions:\n  --shell <shell>      Shell type (bash, zsh, fish, pwsh); detected from $SHELL when omitted\n  -h, --help           Display this help\n";

const COMPLETE_HELP: &str = "Usage: hodei-boards completion __complete [options] <line> <point>\n\nInternal command for shell completion (do not call directly).\nPrints one completion candidate per line for the given line and cursor point.\n";

/// Top-level commands offered at the first word after the program name.
const TOP_COMMANDS: &[&str] = &[
    "agents",
    "board",
    "branch",
    "branches",
    "browser",
    "capabilities",
    "cleanup",
    "completion",
    "config",
    "context",
    "decision",
    "decisions",
    "describe",
    "discover",
    "doc",
    "docs",
    "doctor",
    "draft",
    "extension",
    "group",
    "handoff",
    "hooks",
    "init",
    "instructions",
    "interop",
    "mcp",
    "milestone",
    "milestones",
    "open",
    "overview",
    "resume",
    "review",
    "search",
    "service",
    "sync",
    "task",
    "tasks",
    "watch",
    "worktree",
    "workspace",
];

/// Subcommands by canonical parent path (aliases resolve beforehand).
fn subcommands(path: &[&str]) -> &'static [&'static str] {
    match path {
        ["board"] => &["export", "view"],
        ["browser"] => &["export"],
        ["branch"] => &["list", "view"],
        ["capabilities"] => &["describe", "discover"],
        ["completion"] => &["__complete", "install"],
        ["config"] => &["get", "list", "set"],
        ["decision"] => &[
            "archive", "create", "delete", "edit", "list", "restore", "view",
        ],
        ["doc"] => &[
            "archive", "create", "delete", "list", "restore", "search", "update", "view",
        ],
        ["draft"] => &["archive", "create", "edit", "list", "promote", "view"],
        ["extension"] => &["export", "import"],
        ["interop"] => &["github"],
        ["interop", "github"] => &["apply", "preview"],
        ["group"] => &["add", "create", "delete", "list", "projects", "remove"],
        ["hooks"] => &[
            "doctor",
            "install",
            "reconcile",
            "status",
            "uninstall",
            "verify-pushes",
        ],
        ["worktree"] => &["cleanup", "inspect", "start"],
        ["mcp"] => &["config", "doctor", "start"],
        ["milestone"] => &["add", "archive", "list", "remove", "rename"],
        ["task"] => &[
            "answer",
            "archive",
            "ask",
            "board-cards",
            "create",
            "delete",
            "demote",
            "edit",
            "history-tasks",
            "list",
            "next",
            "promote-answer",
            "restore",
            "run",
            "view",
            "why",
        ],
        ["review"] => &["open", "show", "verdict"],
        ["service"] => &["start", "status", "stop"],
        ["workspace"] => &["browse", "decision", "doc", "list"],
        ["workspace", "decision"] => &[
            "archive", "create", "delete", "edit", "list", "promote", "restore", "view",
        ],
        ["workspace", "doc"] => &[
            "archive", "create", "delete", "list", "restore", "search", "update", "view",
        ],
        _ => &[],
    }
}

/// Flags offered for a parent path when the current word starts with `-`.
fn flags(path: &[&str]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = vec!["--help"];
    match path {
        [] => out.push("--version"),
        ["init"] => out.extend([
            "--agent-instructions",
            "--auto-open-browser",
            "--backlog-dir",
            "--bypass-git-hooks",
            "--branch-days",
            "--check-branches",
            "--config-location",
            "--default-editor",
            "--defaults",
            "--include-remote",
            "--integration-mode",
            "--no-git",
            "--personal",
            "--slug",
            "--task-prefix",
            "--web-port",
            "--writer",
            "--zero-padded-ids",
        ]),
        ["browser"] => out.extend(["--host", "--port"]),
        ["open"] => out.extend(["--host", "--idle-seconds", "--no-open", "--port"]),
        ["context"] => out.extend([
            "bootstrap",
            "explain",
            "--budget",
            "--checkpoint",
            "--cwd",
            "--json",
            "--max-age",
            "--plain",
            "--save-checkpoint",
            "--since",
        ]),
        ["group"] => out.extend([
            "--group",
            "--json",
            "--limit",
            "--name",
            "--offset",
            "--project",
            "--workspace",
        ]),
        ["handoff"] => out.extend(["--json", "--now", "--plain", "--save-checkpoint"]),
        ["review"] | ["review", "open"] | ["review", "verdict"] | ["review", "show"] => {
            out.extend([
                "--actor",
                "--export",
                "--json",
                "--now",
                "--plain",
                "--reason",
                "--verdict",
            ])
        }
        ["resume"] => out.extend([
            "--actor",
            "--json",
            "--max-age",
            "--now",
            "--plain",
            "--since",
        ]),
        ["context", "explain"] => out.extend(["--cwd", "--json", "--plain"]),
        ["context", "bootstrap"] => out.extend([
            "--budget",
            "--json",
            "--permission",
            "--plain",
            "--skill",
            "--task",
            "--version",
        ]),
        ["capabilities"] | ["discover"] | ["describe"] => out.extend(["--json", "--plain"]),
        ["capabilities", "discover"] | ["capabilities", "describe"] => out.extend([
            "--actor",
            "--json",
            "--permission",
            "--plain",
            "--surface",
            "--version",
        ]),
        ["cleanup"] => out.extend(["--age", "--dry-run", "--yes"]),
        ["completion", "install"] => out.push("--shell"),
        ["mcp", "start"] => out.extend([
            "--cwd",
            "--debug",
            "--workspace-file",
            "--workspace-project",
        ]),
        ["mcp", "doctor"] => out.extend([
            "--client",
            "--config",
            "--cwd",
            "--json",
            "--name",
            "--profiles",
            "--remote-profile",
        ]),
        ["mcp", "config"] => out.extend([
            "--binary",
            "--client",
            "--cwd",
            "--name",
            "--output",
            "--workspace-file",
            "--workspace-project",
        ]),
        ["watch"] => out.extend(["--actor", "--cursor", "--follow", "--json"]),
        ["doctor"] => out.extend(["--fix", "--support", "--yes", "--metrics", "--json"]),
        ["worktree"] => out.extend(["--help", "--json", "--plain"]),
        ["worktree", "start"] => out.extend([
            "--actor",
            "--branch",
            "--help",
            "--json",
            "--plain",
            "--repo",
            "--session",
            "--ttl",
            "--worktrees-dir",
        ]),
        ["worktree", "inspect"] => {
            out.extend(["--cwd", "--help", "--json", "--plain", "--session"])
        }
        ["worktree", "cleanup"] => out.extend([
            "--actor",
            "--cwd",
            "--help",
            "--json",
            "--plain",
            "--session",
            "--yes",
        ]),
        ["hooks"] => out.extend(["--help", "--json", "--plain"]),
        ["sync"] => out.extend([
            "--actor",
            "--all",
            "--allow",
            "--authorize-accept-criteria",
            "--authorize-change-criteria",
            "--authorize-delete",
            "--dry-run",
            "--help",
            "--json",
            "--mode",
            "--now",
            "--plain",
            "--source",
            "--token",
            "--token-for",
            "--workspace-file",
            "--yes",
        ]),
        ["hooks", "install"] => out.extend(["--help", "--integrate", "--json", "--plain"]),
        ["task"] | ["draft"] | ["doc"] | ["decision"] | ["search"] => {
            out.extend(["--json", "--plain"])
        }
        ["task", "create"] | ["task", "edit"] | ["task", "view"] => out.extend(["--personal"]),
        ["task", "next"] => out.extend([
            "--actor", "--budget", "--claim", "--json", "--plain", "--ttl",
        ]),
        ["task", "why"] => out.extend(["--actor", "--json", "--plain"]),
        ["task", "run"] => out.extend([
            "--artifact",
            "--authorize-local",
            "--code-revision",
            "--command",
            "--criterion",
            "--idempotency-key",
            "--json",
            "--key",
            "--max-output-bytes",
            "--method",
            "--note",
            "--plain",
            "--producer",
            "--timeout-ms",
        ]),
        ["task", "board-cards"] => out.extend([
            "--after", "--json", "--limit", "--plain", "--status-id",
        ]),
        ["task", "history-tasks"] => out.extend([
            "--after",
            "--assignee",
            "--from",
            "--json",
            "--limit",
            "--milestone",
            "--plain",
            "--q",
            "--scope",
            "--tag",
            "--tz-offset-minutes",
            "--unknown-date",
            "--until",
        ]),
        ["task", "list"] => out.extend([
            "--assignee",
            "--count",
            "--exclude-status",
            "--json",
            "--labels",
            "--limit",
            "--max-count",
            "--milestone",
            "--needs-feedback",
            "--parent",
            "--personal",
            "--plain",
            "--priority",
            "--project",
            "--ready",
            "--search",
            "--skip",
            "--sort",
            "--status",
            "--type",
            "--unassigned",
        ]),
        _ => {}
    }
    out
}

fn canonical(word: &str) -> &str {
    match word {
        "tasks" => "task",
        "branches" => "branch",
        "docs" => "doc",
        "decisions" => "decision",
        "milestones" => "milestone",
        other => other,
    }
}

/// Candidates for `line` truncated at cursor `point` (byte offset, clamped
/// to a char boundary). The first token is the program name and is skipped.
fn candidates(line: &str, point: usize) -> Vec<&'static str> {
    let mut end = point.min(line.len());
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    let upto = &line[..end];
    let trailing_space = upto.ends_with([' ', '\t']);
    let tokens: Vec<&str> = upto.split_whitespace().collect();
    let (words, current) = if tokens.is_empty() {
        (Vec::new(), "")
    } else if trailing_space {
        (tokens, "")
    } else {
        let (done, last) = tokens.split_at(tokens.len() - 1);
        (done.to_vec(), last[0])
    };
    // Skip the program name token.
    let path_words: Vec<&str> = if words.is_empty() {
        Vec::new()
    } else {
        words[1..].to_vec()
    };
    let path: Vec<&str> = path_words.iter().map(|w| canonical(w)).collect();

    let pool: Vec<&'static str> = if let Some(flag_pool) = flag_pool(&path, current) {
        flag_pool
    } else if path.is_empty() {
        TOP_COMMANDS.to_vec()
    } else {
        subcommands(&path).to_vec()
    };
    pool.into_iter()
        .filter(|candidate| candidate.starts_with(current))
        .collect()
}

/// Flag pool when the current word looks like a flag, else `None`.
fn flag_pool(path: &[&str], current: &str) -> Option<Vec<&'static str>> {
    if current.starts_with('-') {
        Some(flags(path))
    } else {
        None
    }
}

fn print_text(text: &str) {
    let _ = write!(std::io::stdout(), "{text}");
}

fn fail(message: &str) -> ExitCode {
    let _ = writeln!(std::io::stderr(), "{message}");
    ExitCode::from(1)
}

/// Entry point for `hodei-boards completion ...`.
pub fn run(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        None => {
            print_text(COMPLETION_HELP);
            ExitCode::SUCCESS
        }
        Some("-h" | "--help") => {
            print_text(COMPLETION_HELP);
            ExitCode::SUCCESS
        }
        Some("install") => run_install(&args[1..]),
        Some("__complete") => run_complete(&args[1..]),
        Some(other) => fail(&format!(
            "error: unknown command '{other}'\n\n{COMPLETION_HELP}"
        )),
    }
}

fn run_complete(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_text(COMPLETE_HELP);
        return ExitCode::SUCCESS;
    }
    let (Some(line), Some(point)) = (args.first(), args.get(1)) else {
        return fail("error: '__complete' requires <line> and <point> arguments");
    };
    let Ok(point) = point.parse::<usize>() else {
        return ExitCode::from(1);
    };
    for candidate in candidates(line, point) {
        let _ = writeln!(std::io::stdout(), "{candidate}");
    }
    ExitCode::SUCCESS
}

fn detect_shell() -> Option<&'static str> {
    let shell = std::env::var("SHELL").unwrap_or_default();
    if shell.contains("bash") {
        Some("bash")
    } else if shell.contains("zsh") {
        Some("zsh")
    } else if shell.contains("fish") {
        Some("fish")
    } else if shell.contains("pwsh") {
        Some("pwsh")
    } else {
        None
    }
}

fn resolve_pwsh_profile() -> Result<PathBuf, String> {
    let output = Command::new("pwsh")
        .args(["-NoProfile", "-Command", "$PROFILE.CurrentUserAllHosts"])
        .output()
        .map_err(|error| {
            format!(
                "Could not resolve your PowerShell profile path automatically.\n\
                 Ensure PowerShell 7+ (pwsh) is installed (PATH lookup was checked).\n\
                 Resolution attempts:\n  - pwsh: {error}"
            )
        })?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if detail.is_empty() {
            format!("exit code {}", output.status.code().unwrap_or(1))
        } else {
            detail
        };
        return Err(format!(
            "Could not resolve your PowerShell profile path automatically.\n\
             Ensure PowerShell 7+ (pwsh) is installed (PATH lookup was checked).\n\
             Resolution attempts:\n  - pwsh: {detail}"
        ));
    }
    let profile = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if profile.is_empty() {
        return Err(
            "Could not resolve your PowerShell profile path automatically.\n\
             pwsh: returned empty profile path"
                .to_string(),
        );
    }
    Ok(PathBuf::from(profile))
}

/// User install target and enable instructions for a validated shell.
fn install_target(shell: &str) -> Result<(PathBuf, String), String> {
    if shell == "pwsh" {
        let profile = resolve_pwsh_profile()?;
        let dir = profile
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let path = dir.join("Completions").join("hodei-boards-completion.ps1");
        let instructions = format!(
            "To enable completions, add this to your PowerShell profile ($PROFILE.CurrentUserAllHosts):\n\
             $completionScript = Join-Path (Split-Path -Parent $PROFILE.CurrentUserAllHosts) \"Completions/hodei-boards-completion.ps1\"\n\
             if (Test-Path $completionScript) {{ . $completionScript }}\n\n\
             Then restart PowerShell or run:\n\
             . $PROFILE.CurrentUserAllHosts"
        );
        return Ok((path, instructions));
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "could not determine the home directory (HOME is unset)".to_string())?;
    let (relative, instructions): (PathBuf, String) = match shell {
        "bash" => (
            PathBuf::from(".local/share/bash-completion/completions/hodei-boards"),
            "To enable completions, add this to your ~/.bashrc:\nsource {path}\n\nThen restart your shell or run:\nsource ~/.bashrc".to_string(),
        ),
        "zsh" => (
            PathBuf::from(".zsh/completions/_hodei-boards"),
            "To enable completions, ensure the directory is in your fpath.\nAdd this to your ~/.zshrc:\nfpath=({dir} $fpath)\nautoload -Uz compinit && compinit\n\nThen restart your shell or run:\nsource ~/.zshrc".to_string(),
        ),
        _ => (
            PathBuf::from(".config/fish/completions/hodei-boards.fish"),
            "Completions should be automatically loaded by fish.\nRestart your shell or run:\nexec fish".to_string(),
        ),
    };
    let path = home.join(&relative);
    let instructions = instructions
        .replace("{path}", &path.display().to_string())
        .replace(
            "{dir}",
            path.parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
                .as_str(),
        );
    Ok((path, instructions))
}

fn script_for(shell: &str) -> &'static str {
    match shell {
        "bash" => BASH_SCRIPT,
        "zsh" => ZSH_SCRIPT,
        "fish" => FISH_SCRIPT,
        _ => PWSH_SCRIPT,
    }
}

fn run_install(args: &[String]) -> ExitCode {
    let mut shell: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "-h" | "--help" => {
                print_text(INSTALL_HELP);
                return ExitCode::SUCCESS;
            }
            "--shell" => {
                index += 1;
                match args.get(index) {
                    Some(value) => shell = Some(value.clone()),
                    None => return fail("error: option '--shell' argument missing"),
                }
            }
            other if other.starts_with("--shell=") => {
                shell = Some(other["--shell=".len()..].to_string());
            }
            other => return fail(&format!("error: unexpected argument '{other}'")),
        }
        index += 1;
    }

    let target = match shell {
        Some(value) => value,
        None => match detect_shell() {
            Some(detected) => detected.to_string(),
            None => {
                return fail(
                    "Could not detect your shell.\nPlease specify it manually:\n  hodei-boards completion install --shell bash\n  hodei-boards completion install --shell zsh\n  hodei-boards completion install --shell fish\n  hodei-boards completion install --shell pwsh",
                );
            }
        },
    };
    if !matches!(target.as_str(), "bash" | "zsh" | "fish" | "pwsh") {
        return fail(&format!(
            "Unsupported shell: {target}\nSupported shells: bash, zsh, fish, pwsh"
        ));
    }

    let (path, instructions) = match install_target(&target) {
        Ok(pair) => pair,
        Err(message) => return fail(&message),
    };
    if let Some(dir) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(dir) {
            return fail(&format!(
                "Failed to install completion script automatically.\n{error}\n\nManual installation:\n  mkdir -p {}\n  cp <completion-script> {}",
                dir.display(),
                path.display()
            ));
        }
    }
    if let Err(error) = std::fs::write(&path, script_for(&target)) {
        return fail(&format!(
            "Failed to install completion script automatically.\n{error}\n\nManual installation:\n  cp <completion-script> {}",
            path.display()
        ));
    }
    println!("Installed {target} completion for hodei-boards CLI.");
    println!("Completion script written to {}", path.display());
    println!("{}", instructions.trim_end());
    ExitCode::SUCCESS
}
