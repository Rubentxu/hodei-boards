//! Commit hooks run against the temporary index.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use super::{run_git, GitWriteError};

pub(super) fn run_commit_hook(
    repo_root: &Path,
    hook: &str,
    args: &[&str],
    env: &[(&str, String)],
) -> Result<(), GitWriteError> {
    let mut hook_env: Vec<(&str, String)> = env.to_vec();
    hook_env.push(("GIT_EDITOR", ":".to_string()));
    let mut command_args: Vec<String> = vec![
        "hook".to_string(),
        "run".to_string(),
        "--ignore-missing".to_string(),
        hook.to_string(),
    ];
    if !args.is_empty() {
        command_args.push("--".to_string());
        command_args.extend(args.iter().map(|value| (*value).to_string()));
    }
    let borrowed: Vec<&str> = command_args.iter().map(String::as_str).collect();
    match run_git(repo_root, &borrowed, Some(&hook_env), None, &[]) {
        Ok(_) => Ok(()),
        Err(GitWriteError::Command { stderr, .. }) if stderr.contains("is not a git command") => {
            run_legacy_hook(repo_root, hook, args, &hook_env)
        }
        Err(error) => Err(error),
    }
}

fn run_legacy_hook(
    repo_root: &Path,
    hook: &str,
    args: &[&str],
    env: &[(&str, String)],
) -> Result<(), GitWriteError> {
    let (stdout, _) = run_git(
        repo_root,
        &["rev-parse", "--git-path", &format!("hooks/{hook}")],
        None,
        None,
        &[],
    )?;
    let configured = stdout.trim();
    if configured.is_empty() {
        return Ok(());
    }
    let path = Path::new(configured);
    let hook_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo_root.join(path)
    };
    let Ok(metadata) = fs::metadata(&hook_path) else {
        return Ok(());
    };
    if !metadata.is_file() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Ok(());
        }
    }
    let mut command = Command::new(&hook_path);
    command
        .args(args)
        .current_dir(repo_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().map_err(|error| {
        GitWriteError::Message(format!("Git command failed: hook {hook}\n{error}"))
    })?;
    if !output.status.success() {
        return Err(GitWriteError::Command {
            args: vec![hook.to_string()],
            exit_code: output.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        });
    }
    Ok(())
}
