//! Editor launching for the browser server.
//!
//! The oracle never lends a terminal to a browser request: it resolves the
//! editor the CLI would use (`EDITOR`, then configured `defaultEditor`, then
//! the platform default), refuses terminal editors with an explicit reason so
//! the browser can report it, and otherwise starts the editor detached with
//! no input or output so the HTTP request does not wait for it to close.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hodei_boards_backlog::config::BacklogConfig;

/// How long the server waits for an editor that fails as soon as it starts.
const FAILED_START_WAIT: Duration = Duration::from_millis(1000);

/// Poll interval while watching for an early editor exit.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Name of the platform default editor when neither `EDITOR` nor
/// `defaultEditor` is configured.
fn platform_default_editor() -> &'static str {
    if cfg!(target_os = "windows") {
        "notepad"
    } else if cfg!(target_os = "macos") || cfg!(target_os = "linux") {
        "nano"
    } else {
        "vi"
    }
}

struct ResolvedEditor {
    command: String,
    origin: &'static str,
}

fn resolve_editor(config: &BacklogConfig, editor_env: Option<&str>) -> ResolvedEditor {
    if let Some(value) = editor_env {
        if !value.is_empty() {
            return ResolvedEditor {
                command: value.to_string(),
                origin: "It is set by the EDITOR environment variable.",
            };
        }
    }
    if let Some(value) = config.default_editor.as_deref() {
        if !value.is_empty() {
            return ResolvedEditor {
                command: value.to_string(),
                origin: "It is set by defaultEditor in the Backlog.md configuration.",
            };
        }
    }
    ResolvedEditor {
        command: platform_default_editor().to_string(),
        origin: "It is the default editor when neither EDITOR nor defaultEditor is set.",
    }
}

/// Program name without its folder or a Windows `.exe` suffix.
fn program_name(program: &str) -> String {
    let base = Path::new(program)
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.to_string());
    if base.len() >= 4 && base[base.len() - 4..].eq_ignore_ascii_case(".exe") {
        base[..base.len() - 4].to_string()
    } else {
        base
    }
}

/// Editors that only run inside a terminal.
fn needs_terminal(program: &str, args: &[String]) -> bool {
    let name = program_name(program);
    if matches!(
        name.as_str(),
        "vi" | "vim"
            | "nvim"
            | "nano"
            | "pico"
            | "micro"
            | "hx"
            | "kak"
            | "joe"
            | "ne"
            | "mg"
            | "ed"
    ) {
        return true;
    }
    if name == "emacs" {
        return args
            .iter()
            .any(|arg| arg == "-nw" || arg == "--no-window-system");
    }
    if name == "emacsclient" {
        return args
            .iter()
            .any(|arg| arg == "-t" || arg == "-nw" || arg == "--tty");
    }
    false
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn which(command: &str, cwd: &Path) -> Option<PathBuf> {
    if command.is_empty() {
        return None;
    }
    if command.contains('/') || (cfg!(windows) && command.contains('\\')) {
        let path = Path::new(command);
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        return is_executable_file(&candidate).then_some(candidate);
    }
    let paths = env::var_os("PATH")?;
    for entry in env::split_paths(&paths) {
        let directory = if entry.is_absolute() {
            entry
        } else {
            cwd.join(entry)
        };
        let candidate = directory.join(command);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Starts `file_path` with the resolved editor without lending it a terminal.
///
/// Returns `Err(reason)` with the oracle's message when the editor is a
/// terminal editor, is not installed on the server PATH, fails to spawn, or
/// exits with an error within a second. The caller maps that reason to a 422
/// unsupported response carrying the project-relative path.
pub fn start_editor_without_terminal(
    file_path: &Path,
    config: &BacklogConfig,
    working_directory: &Path,
) -> Result<(), String> {
    start_editor_without_terminal_with_env(
        file_path,
        config,
        working_directory,
        env::var("EDITOR").ok().as_deref(),
    )
}

/// Starts the editor with an explicit `EDITOR` value, keeping the process
/// environment out of the decision when a caller supplies its own value.
fn start_editor_without_terminal_with_env(
    file_path: &Path,
    config: &BacklogConfig,
    working_directory: &Path,
    editor_env: Option<&str>,
) -> Result<(), String> {
    if !file_path.is_absolute() {
        return Err(format!(
            "The editor opens absolute paths only: {}",
            file_path.display()
        ));
    }
    let editor = resolve_editor(config, editor_env);
    let parts: Vec<&str> = editor.command.split(' ').collect();
    let program = parts.first().copied().unwrap_or("");
    let args: Vec<String> = parts
        .iter()
        .skip(1)
        .map(|value| (*value).to_string())
        .collect();
    if needs_terminal(program, &args) {
        return Err(format!(
            "{} runs in a terminal, so the browser cannot open it. {}",
            program_name(program),
            editor.origin
        ));
    }
    let Some(executable) = which(program, working_directory) else {
        return Err(format!(
            "{program} is not installed or not on the PATH of the server. {}",
            editor.origin
        ));
    };
    let mut command = Command::new(executable);
    command
        .args(&args)
        .arg(file_path)
        .current_dir(working_directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("{program} could not be started: {error}. {}", editor.origin))?;
    let deadline = Instant::now() + FAILED_START_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let code = status.code().unwrap_or(-1);
                return Err(format!(
                    "{program} stopped with exit code {code}. {}",
                    editor.origin
                ));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    return Ok(());
                }
                std::thread::sleep(EXIT_POLL_INTERVAL);
            }
            Err(error) => {
                return Err(format!(
                    "{program} could not be started: {error}. {}",
                    editor.origin
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_editors_are_detected_by_program_name() {
        assert!(needs_terminal("nano", &[]));
        assert!(needs_terminal("/usr/bin/vim", &[]));
        assert!(needs_terminal("emacs", &["-nw".to_string()]));
        assert!(!needs_terminal("code", &["--wait".to_string()]));
    }

    #[test]
    fn a_terminal_editor_reports_the_oracle_reason() {
        let config = BacklogConfig {
            default_editor: Some("nano".to_string()),
            ..BacklogConfig::default()
        };
        let error = start_editor_without_terminal_with_env(
            Path::new("/tmp/example.md"),
            &config,
            Path::new("/tmp"),
            None,
        )
        .expect_err("nano is refused");
        assert_eq!(
            error,
            "nano runs in a terminal, so the browser cannot open it. It is set by defaultEditor in the Backlog.md configuration."
        );
    }

    #[test]
    fn editor_environment_overrides_the_configuration() {
        let config = BacklogConfig {
            default_editor: Some("nano".to_string()),
            ..BacklogConfig::default()
        };
        let error = start_editor_without_terminal_with_env(
            Path::new("/tmp/example.md"),
            &config,
            Path::new("/tmp"),
            Some("vim"),
        )
        .expect_err("vim is refused");
        assert_eq!(
            error,
            "vim runs in a terminal, so the browser cannot open it. It is set by the EDITOR environment variable."
        );
    }
}
