//! Local status-change callback execution.
//!
//! The oracle runs `sh -c` with task variables for the local compatible
//! profile. A hosted or other non-local profile must never execute a command
//! supplied by a project or task file, so the profile is an explicit argument
//! and non-local profiles fail closed without spawning anything.

use std::fmt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Execution profile that decides whether callbacks may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackProfile {
    /// Trusted local compatibility profile of the CLI.
    LocalCompatible,
    /// Hosted or multitenant profile, where supplied commands are refused.
    Hosted,
}

impl CallbackProfile {
    /// Whether this profile may execute user-supplied callbacks.
    #[must_use]
    pub fn allows_status_callbacks(self) -> bool {
        matches!(self, Self::LocalCompatible)
    }
}

impl fmt::Display for CallbackProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LocalCompatible => f.write_str("local-compatible"),
            Self::Hosted => f.write_str("hosted"),
        }
    }
}

/// Inputs of one status-change callback execution.
#[derive(Debug, Clone)]
pub struct StatusCallbackOptions {
    /// Shell command supplied by config or task frontmatter.
    pub command: String,
    /// Task identifier exposed as `TASK_ID`.
    pub task_id: String,
    /// Previous status exposed as `OLD_STATUS`.
    pub old_status: String,
    /// New status exposed as `NEW_STATUS`.
    pub new_status: String,
    /// Task title exposed as `TASK_TITLE`.
    pub task_title: String,
    /// Working directory of the command (project root).
    pub cwd: PathBuf,
}

/// Observable result of one callback attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusCallbackResult {
    /// True when the command exited with status zero.
    pub success: bool,
    /// Combined trimmed stdout and stderr, when either produced output.
    pub output: Option<String>,
    /// Failure reason: empty command, refusal by profile, or stderr on failure.
    pub error: Option<String>,
    /// Process exit code when a process ran.
    pub exit_code: Option<i32>,
}

fn failure(error: impl Into<String>) -> StatusCallbackResult {
    StatusCallbackResult {
        success: false,
        output: None,
        error: Some(error.into()),
        exit_code: None,
    }
}

/// Executes a status-change callback under the given trust profile.
///
/// In the local compatible profile the command runs through `sh -c` in
/// `options.cwd` with `TASK_ID`, `OLD_STATUS`, `NEW_STATUS` and
/// `TASK_TITLE` added to the inherited environment, matching the oracle.
/// Every other profile returns a failed result without spawning a process.
#[must_use]
pub fn execute_status_callback(
    profile: CallbackProfile,
    options: &StatusCallbackOptions,
) -> StatusCallbackResult {
    if !profile.allows_status_callbacks() {
        return failure(format!(
            "Status change callbacks are disabled in the {profile} profile"
        ));
    }
    if options.command.trim().is_empty() {
        return failure("Empty command");
    }
    let output = Command::new("sh")
        .arg("-c")
        .arg(&options.command)
        .current_dir(&options.cwd)
        .env("TASK_ID", &options.task_id)
        .env("OLD_STATUS", &options.old_status)
        .env("NEW_STATUS", &options.new_status)
        .env("TASK_TITLE", &options.task_title)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let output = match output {
        Ok(output) => output,
        Err(error) => return failure(error.to_string()),
    };
    let exit_code = output.status.code();
    let success = output.status.success();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let combined = [stdout.as_str(), stderr.as_str()]
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    StatusCallbackResult {
        success,
        output: if combined.is_empty() {
            None
        } else {
            Some(combined.clone())
        },
        error: if !success && !stderr.is_empty() {
            Some(stderr)
        } else {
            None
        },
        exit_code,
    }
}
