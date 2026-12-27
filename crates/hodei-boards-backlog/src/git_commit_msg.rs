//! Optional local commit-message conventions (HDB-83 / DIST-GIT5).
//!
//! Boards can suggest a `Task-Id:` trailer through the managed
//! `prepare-commit-msg` hook, validate it through `commit-msg`, and
//! revalidate the same rule on the authority commit path
//! ([`crate::git_write`]), so a mandatory rule is never enforced by
//! the client hook alone: even when the user bypasses Git hooks, the
//! authority commit still applies or rejects the trailer.
//!
//! The feature is strictly opt-in. The mode is read from the local
//! Git configuration key `hodei-boards.commit-trailer-mode`
//! (`off`, `informative` or `strict`; absent means `off`), with the
//! `HODEI_BOARDS_COMMIT_TRAILER_MODE` environment variable taking
//! precedence when set. Without opt-in nothing changes: commit
//! messages are preserved byte for byte.
//!
//! The trailer carries exactly one public task identifier derived
//! from the committed task-file paths. It is written once and
//! idempotently: repeating the hook, amending, or starting from an
//! already prepared message never duplicates it and never discards
//! message text. When several candidate tasks match, no identifier
//! is assigned at all. Only identifiers matching the safe public
//! shape (`<letters>-<digits>`, the product task-id shape) are ever
//! written, so session data and credentials can never reach the
//! public history through a trailer.
//!
//! `pre-commit` is deliberately not given any Boards-imposed check:
//! the managed `pre-commit` hook only delegates to the user's
//! previously installed hook, which is the locally configured check.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git_write::{repository_root, GitWriteError};
use crate::project::{find_project_root, resolve_backlog_directory};

/// Trailer key carrying the public task identifier.
pub const TASK_TRAILER_KEY: &str = "Task-Id";

/// Environment variable overriding the commit trailer mode.
pub const COMMIT_TRAILER_MODE_ENV: &str = "HODEI_BOARDS_COMMIT_TRAILER_MODE";

/// Local Git configuration key holding the commit trailer mode.
pub const COMMIT_TRAILER_MODE_CONFIG: &str = "hodei-boards.commit-trailer-mode";

/// How strongly the optional `Task-Id:` trailer convention applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitTrailerMode {
    /// No opt-in: commit messages are left exactly as they are.
    #[default]
    Off,
    /// Suggest the trailer when the task identity is unambiguous;
    /// never block a commit and never assign an ambiguous identity.
    Informative,
    /// Require exactly one matching trailer; an ambiguous or missing
    /// identity blocks the commit instead of assigning anything.
    Strict,
}

impl CommitTrailerMode {
    /// Parses a configured mode value (`off`, `informative`, `strict`).
    ///
    /// `source` names where the value came from (the Git configuration
    /// key or the environment variable) for error reporting.
    pub fn parse(value: &str, source: &str) -> Result<Self, GitWriteError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "off" => Ok(Self::Off),
            "informative" => Ok(Self::Informative),
            "strict" => Ok(Self::Strict),
            other => Err(GitWriteError::CommitConvention(format!(
                "invalid commit trailer mode '{other}' from {source}; expected off, informative or strict"
            ))),
        }
    }

    /// Stable wire label of the mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Informative => "informative",
            Self::Strict => "strict",
        }
    }
}

impl fmt::Display for CommitTrailerMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether `value` has the safe public shape of a task identifier.
///
/// Only `<letters>-<digits>` (optionally zero-padded, as produced by
/// the configured zero padding) is accepted. Anything carrying
/// whitespace, paths, credentials, session material or other unsafe
/// characters is refused, so a trailer can only ever hold a public
/// identifier.
#[must_use]
pub fn is_safe_public_task_id(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    let Some((prefix, digits)) = value.split_once('-') else {
        return false;
    };
    !prefix.is_empty()
        && prefix.chars().all(|ch| ch.is_ascii_alphabetic())
        && !digits.is_empty()
        && digits.chars().all(|ch| ch.is_ascii_digit())
}

/// Derives the public task identifier for one committed path.
///
/// Task files are named `<lowercase-id> - <title>.md`; the segment
/// before the title separator must equal `<task_prefix>-<digits>`
/// (case-insensitively) for the path to count as a task candidate.
#[must_use]
pub fn task_id_from_path(task_prefix: &str, path: &str) -> Option<String> {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let stem = file_name.strip_suffix(".md").unwrap_or(file_name);
    let segment = stem.split(" - ").next().unwrap_or(stem);
    let expected_prefix = format!("{}-", task_prefix.trim().to_ascii_lowercase());
    let lowered = segment.to_ascii_lowercase();
    let digits = lowered.strip_prefix(&expected_prefix)?;
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let candidate = segment.to_ascii_uppercase();
    is_safe_public_task_id(&candidate).then_some(candidate)
}

/// Task candidates resolved for one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskTrailerCandidates {
    /// No committed path names a task.
    None,
    /// Exactly one distinct public task identifier.
    One(String),
    /// Several candidate tasks: assign nothing.
    Ambiguous(Vec<String>),
}

/// Resolves candidate identifiers, keeping only safe public ones,
/// deduplicated and sorted.
#[must_use]
pub fn resolve_task_candidates<I>(ids: I) -> TaskTrailerCandidates
where
    I: IntoIterator<Item = String>,
{
    let distinct: BTreeSet<String> = ids
        .into_iter()
        .filter(|id| is_safe_public_task_id(id))
        .collect();
    match distinct.len() {
        0 => TaskTrailerCandidates::None,
        1 => TaskTrailerCandidates::One(distinct.into_iter().next().unwrap_or_default()),
        _ => TaskTrailerCandidates::Ambiguous(distinct.into_iter().collect()),
    }
}

fn conflict_error(existing: &[String], task_id: &str) -> GitWriteError {
    GitWriteError::CommitConvention(format!(
        "commit message already carries Task-Id trailer(s) [{}] but this commit belongs to {task_id}; refusing to reassign it",
        existing.join(", ")
    ))
}

fn ambiguous_error(candidates: &[String]) -> GitWriteError {
    GitWriteError::CommitConvention(format!(
        "ambiguous task identity for the Task-Id trailer: committed paths name several tasks [{}]; no task is assigned",
        candidates.join(", ")
    ))
}

/// Range `(start, end)` of the trailing trailer block, when the last
/// paragraph of `segments` (already split on `\n`, without trailing
/// empty segments) only holds trailer or continuation lines.
fn trailer_block(segments: &[String]) -> Option<(usize, usize)> {
    let end = segments.len();
    if end == 0 {
        return None;
    }
    let mut start = end;
    while start > 0 && !segments[start - 1].trim().is_empty() {
        start -= 1;
    }
    if start == end {
        return None;
    }
    segments[start..end]
        .iter()
        .all(|line| is_trailer_line(line))
        .then_some((start, end))
}

fn is_trailer_line(line: &str) -> bool {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.starts_with([' ', '\t']) {
        return true;
    }
    let Some(colon) = line.find(':') else {
        return false;
    };
    let token = &line[..colon];
    !token.is_empty()
        && token
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
        && token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        && (colon + 1 == line.len() || line[colon + 1..].starts_with(' '))
}

/// Parses one trailer line into `(key, value)`; continuation and
/// non-trailer lines yield `None`.
fn parse_trailer_line(line: &str) -> Option<(&str, &str)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.starts_with([' ', '\t']) || !is_trailer_line(line) {
        return None;
    }
    let colon = line.find(':')?;
    Some((&line[..colon], line[colon + 1..].trim()))
}

/// Value of an exact `Task-Id: <token>` line anywhere in the
/// message. This keeps detection idempotent even when a previous
/// hook appended plain text after the trailer (for example on
/// amend), so the trailer block is no longer the last paragraph.
fn exact_task_id_value(line: &str) -> Option<String> {
    let line = line.strip_suffix('\r').unwrap_or(line).trim();
    let (key, value) = line.split_once(':')?;
    if !key.eq_ignore_ascii_case(TASK_TRAILER_KEY) {
        return None;
    }
    let value = value.trim();
    (!value.is_empty() && !value.chars().any(|ch| ch.is_whitespace())).then(|| value.to_string())
}

/// Every `Task-Id:` value in the message, in line order: values in
/// the trailing trailer block plus exact trailer lines elsewhere.
#[must_use]
pub fn trailer_task_ids(message: &str) -> Vec<String> {
    let mut segments: Vec<String> = message.split('\n').map(ToString::to_string).collect();
    while segments.last().is_some_and(|line| line.trim().is_empty()) {
        segments.pop();
    }
    task_id_occurrences(&segments)
        .into_iter()
        .map(|(_, value)| value)
        .collect()
}

fn task_id_occurrences(segments: &[String]) -> Vec<(usize, String)> {
    let block = trailer_block(segments);
    let mut occurrences = Vec::new();
    for (index, line) in segments.iter().enumerate() {
        let in_block = block.is_some_and(|(start, end)| (start..end).contains(&index));
        if in_block {
            if let Some((key, value)) = parse_trailer_line(line) {
                if key.eq_ignore_ascii_case(TASK_TRAILER_KEY) {
                    occurrences.push((index, value.to_string()));
                }
            }
        } else if let Some(value) = exact_task_id_value(line) {
            occurrences.push((index, value));
        }
    }
    occurrences
}

/// Writes `task_id` as the single `Task-Id:` trailer of `message`.
///
/// Idempotent: when the trailer block already carries the same
/// identifier it is kept exactly once (later duplicates of the same
/// trailer line are dropped) and the rest of the message is returned
/// unchanged, which covers repeated hook runs, amends and already
/// prepared messages. A trailer for a different task, or an unsafe
/// identifier, is a typed [`GitWriteError::CommitConvention`]
/// instead of a silent reassignment.
pub fn ensure_task_trailer(message: &str, task_id: &str) -> Result<String, GitWriteError> {
    if !is_safe_public_task_id(task_id) {
        return Err(GitWriteError::CommitConvention(format!(
            "refusing to write unsafe task identifier '{task_id}' into a commit trailer; only public identifiers with the <letters>-<digits> shape are allowed"
        )));
    }
    let segments: Vec<String> = message.split('\n').map(ToString::to_string).collect();
    let mut content_end = segments.len();
    while content_end > 0 && segments[content_end - 1].trim().is_empty() {
        content_end -= 1;
    }
    let block = trailer_block(&segments[..content_end]);
    let occurrences = task_id_occurrences(&segments[..content_end]);
    let existing = distinct_trailers_from(&occurrences);
    if existing.iter().any(|value| value == task_id) {
        if existing.iter().any(|value| value != task_id) {
            return Err(conflict_error(&existing, task_id));
        }
        let duplicate_lines: BTreeSet<usize> = occurrences
            .iter()
            .filter(|(_, value)| value == task_id)
            .skip(1)
            .map(|(index, _)| *index)
            .collect();
        if duplicate_lines.is_empty() {
            return Ok(message.to_string());
        }
        let kept: Vec<String> = segments
            .iter()
            .enumerate()
            .filter(|(index, _)| !duplicate_lines.contains(index))
            .map(|(_, segment)| segment.clone())
            .collect();
        return Ok(kept.join("\n"));
    }
    if !existing.is_empty() {
        return Err(conflict_error(&existing, task_id));
    }
    let mut rebuilt: Vec<String> = segments[..content_end].to_vec();
    if block.is_none() && content_end > 0 {
        rebuilt.push(String::new());
    }
    rebuilt.push(format!("{TASK_TRAILER_KEY}: {task_id}"));
    rebuilt.push(String::new());
    Ok(rebuilt.join("\n"))
}

/// Applies the trailer convention to a prepared commit message.
///
/// * `Off` returns the message untouched.
/// * `Informative` appends the trailer only when exactly one safe
///   candidate task matches; ambiguity, a conflicting existing
///   trailer or any other problem leaves the message untouched.
/// * `Strict` appends the trailer for exactly one candidate and
///   rejects ambiguous identities, conflicting or unsafe existing
///   trailers, and messages with no resolvable task and no valid
///   trailer of their own. An already prepared message carrying
///   exactly one safe trailer is accepted as-is (deduplicated).
pub fn apply_commit_conventions(
    message: &str,
    mode: CommitTrailerMode,
    candidates: &[String],
) -> Result<String, GitWriteError> {
    match mode {
        CommitTrailerMode::Off => Ok(message.to_string()),
        CommitTrailerMode::Informative => match resolve_task_candidates(candidates.iter().cloned())
        {
            TaskTrailerCandidates::One(task_id) => {
                ensure_task_trailer(message, &task_id).or_else(|_| Ok(message.to_string()))
            }
            _ => Ok(message.to_string()),
        },
        CommitTrailerMode::Strict => match resolve_task_candidates(candidates.iter().cloned()) {
            TaskTrailerCandidates::One(task_id) => ensure_task_trailer(message, &task_id),
            TaskTrailerCandidates::Ambiguous(ids) => Err(ambiguous_error(&ids)),
            TaskTrailerCandidates::None => {
                let existing = distinct_trailers(message);
                match existing.as_slice() {
                    [] => Err(GitWriteError::CommitConvention(
                        "strict commit-trailer mode requires a Task-Id trailer, but no task could be resolved from the committed paths and the message carries none"
                            .to_string(),
                    )),
                    [only] if is_safe_public_task_id(only) => {
                        ensure_task_trailer(message, only)
                    }
                    [only] => Err(GitWriteError::CommitConvention(format!(
                        "commit message carries an unsafe Task-Id trailer value '{only}'; only public identifiers with the <letters>-<digits> shape are allowed"
                    ))),
                    many => Err(GitWriteError::CommitConvention(format!(
                        "ambiguous Task-Id trailers in the commit message [{}]; no task is assigned",
                        many.join(", ")
                    ))),
                }
            }
        },
    }
}

/// Validates a finished commit message under the trailer convention.
///
/// `Informative` (and `Off`) never reject; callers surface
/// [`commit_convention_warning`] instead. `Strict` requires exactly
/// one trailer matching the unambiguous candidate, or exactly one
/// safe trailer of its own when no candidate resolves.
pub fn validate_commit_message(
    message: &str,
    mode: CommitTrailerMode,
    candidates: &[String],
) -> Result<(), GitWriteError> {
    match mode {
        CommitTrailerMode::Off | CommitTrailerMode::Informative => Ok(()),
        CommitTrailerMode::Strict => {
            // Reuse the apply path's rules without writing anything:
            // a message that apply would accept unchanged (apart from
            // deduplication) is valid.
            let existing = distinct_trailers(message);
            match resolve_task_candidates(candidates.iter().cloned()) {
                TaskTrailerCandidates::One(task_id) => {
                    if existing.iter().any(|value| value != &task_id) {
                        return Err(conflict_error(&existing, &task_id));
                    }
                    if existing.is_empty() {
                        return Err(GitWriteError::CommitConvention(format!(
                            "strict commit-trailer mode requires the trailer '{TASK_TRAILER_KEY}: {task_id}' in the commit message"
                        )));
                    }
                    Ok(())
                }
                TaskTrailerCandidates::Ambiguous(ids) => Err(ambiguous_error(&ids)),
                TaskTrailerCandidates::None => match existing.as_slice() {
                    [only] if is_safe_public_task_id(only) => Ok(()),
                    [] => Err(GitWriteError::CommitConvention(
                        "strict commit-trailer mode requires a Task-Id trailer, but the message carries none"
                            .to_string(),
                    )),
                    [only] => Err(GitWriteError::CommitConvention(format!(
                        "commit message carries an unsafe Task-Id trailer value '{only}'; only public identifiers with the <letters>-<digits> shape are allowed"
                    ))),
                    many => Err(GitWriteError::CommitConvention(format!(
                        "ambiguous Task-Id trailers in the commit message [{}]; no task is assigned",
                        many.join(", ")
                    ))),
                },
            }
        }
    }
}

/// Human-readable suggestion for informative mode, when the message
/// ends without an assigned trailer despite a resolvable candidate
/// (or with an ambiguous one). Never blocks a commit.
#[must_use]
pub fn commit_convention_warning(
    message: &str,
    mode: CommitTrailerMode,
    candidates: &[String],
) -> Option<String> {
    if mode != CommitTrailerMode::Informative {
        return None;
    }
    let trailers = trailer_task_ids(message);
    match resolve_task_candidates(candidates.iter().cloned()) {
        TaskTrailerCandidates::One(task_id) => {
            if trailers.iter().any(|value| value == &task_id) {
                None
            } else if trailers.is_empty() {
                Some(format!(
                    "the message carries no {TASK_TRAILER_KEY} trailer for {task_id}; add '{TASK_TRAILER_KEY}: {task_id}' to link this commit to its task"
                ))
            } else {
                Some(format!(
                    "the message carries {TASK_TRAILER_KEY} trailer(s) [{}] instead of {task_id}; it was left unchanged",
                    trailers.join(", ")
                ))
            }
        }
        TaskTrailerCandidates::Ambiguous(ids) => {
            if trailers.is_empty() {
                Some(format!(
                    "no {TASK_TRAILER_KEY} trailer was assigned: the committed paths name several tasks [{}] and an ambiguous identity is never assigned",
                    ids.join(", ")
                ))
            } else {
                None
            }
        }
        TaskTrailerCandidates::None => None,
    }
}

fn distinct_trailers(message: &str) -> Vec<String> {
    let segments: Vec<String> = message.split('\n').map(ToString::to_string).collect();
    distinct_trailers_from(&task_id_occurrences(&segments))
}

fn distinct_trailers_from(occurrences: &[(usize, String)]) -> Vec<String> {
    let distinct: BTreeSet<String> = occurrences.iter().map(|(_, value)| value.clone()).collect();
    distinct.into_iter().collect()
}

/// Resolves the configured commit trailer mode for a repository.
///
/// The `HODEI_BOARDS_COMMIT_TRAILER_MODE` environment variable wins
/// when set and non-empty; otherwise the local Git configuration key
/// `hodei-boards.commit-trailer-mode` is read. Absent means `off`.
/// An invalid value is a typed error rather than a silent fallback,
/// so a mistyped `strict` cannot quietly weaken the rule.
pub fn resolve_commit_trailer_mode(repo_root: &Path) -> Result<CommitTrailerMode, GitWriteError> {
    if let Ok(value) = std::env::var(COMMIT_TRAILER_MODE_ENV) {
        if !value.trim().is_empty() {
            return CommitTrailerMode::parse(&value, COMMIT_TRAILER_MODE_ENV);
        }
    }
    let output = Command::new("git")
        .args(["config", "--get", COMMIT_TRAILER_MODE_CONFIG])
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            GitWriteError::Message(format!(
                "Git command failed: git config --get {COMMIT_TRAILER_MODE_CONFIG}\n{error}"
            ))
        })?;
    if !output.status.success() {
        return Ok(CommitTrailerMode::Off);
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    CommitTrailerMode::parse(&value, COMMIT_TRAILER_MODE_CONFIG)
}

/// Which managed commit hook a [`run_commit_msg_hook`] call serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitMsgHookAction {
    /// `prepare-commit-msg`: suggest the trailer in the message file.
    Prepare,
    /// `commit-msg`: validate the finished message file.
    Validate,
}

/// Outcome of one managed commit-hook step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMsgHookOutcome {
    /// Mode that was in effect.
    pub mode: CommitTrailerMode,
    /// Trailer identifier present in the message afterwards, if any.
    pub trailer: Option<String>,
    /// Informative-mode suggestion for stderr; never present in
    /// `strict` or `off`.
    pub warning: Option<String>,
}

fn configured_task_prefix(start: &Path) -> String {
    let fallback = || "task".to_string();
    let Some(root) = find_project_root(start) else {
        return fallback();
    };
    let resolution = resolve_backlog_directory(&root);
    let Some(config_path) = resolution.config_path else {
        return fallback();
    };
    let Ok(content) = std::fs::read_to_string(&config_path) else {
        return fallback();
    };
    let Ok(document) = crate::config::parse_config(&content, &config_path) else {
        return fallback();
    };
    document
        .config
        .task_prefix
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(fallback)
}

fn staged_paths(repo_root: &Path) -> Result<Vec<String>, GitWriteError> {
    let output = Command::new("git")
        .args(["diff", "--cached", "--name-only", "-z"])
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            GitWriteError::Message(format!(
                "Git command failed: git diff --cached --name-only\n{error}"
            ))
        })?;
    if !output.status.success() {
        return Err(GitWriteError::Message(format!(
            "Git command failed (exit code {}): git diff --cached --name-only\n{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect())
}

fn resolve_message_file(start: &Path, message_file: &Path) -> PathBuf {
    if message_file.is_absolute() {
        return message_file.to_path_buf();
    }
    let from_start = start.join(message_file);
    if from_start.exists() {
        return from_start;
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(message_file))
        .unwrap_or(from_start)
}

/// Runs one managed commit-hook step against a message file.
///
/// This is the plumbing entry point the managed `prepare-commit-msg`
/// and `commit-msg` scripts call through
/// `hodei-boards hooks commit-msg <prepare|validate> <message-file>`.
/// Candidate tasks come from the currently staged paths; the task
/// prefix is read (without writing) from the enclosing project's
/// configuration, defaulting to `task`. `Prepare` rewrites the file
/// in place when the convention assigns a trailer; `Validate` never
/// writes. In `off` mode the file is not even read. Strict
/// violations return a typed [`GitWriteError::CommitConvention`].
pub fn run_commit_msg_hook(
    start: &Path,
    message_file: &Path,
    action: CommitMsgHookAction,
) -> Result<CommitMsgHookOutcome, GitWriteError> {
    let Some(repo_root) = repository_root(start) else {
        return Err(GitWriteError::Message(format!(
            "not a Git repository: no Git metadata found from {}",
            start.display()
        )));
    };
    let mode = resolve_commit_trailer_mode(&repo_root)?;
    if mode == CommitTrailerMode::Off {
        return Ok(CommitMsgHookOutcome {
            mode,
            trailer: None,
            warning: None,
        });
    }
    let prefix = configured_task_prefix(start);
    let candidates: Vec<String> = staged_paths(&repo_root)?
        .iter()
        .filter_map(|path| task_id_from_path(&prefix, path))
        .collect();
    let resolved = resolve_message_file(start, message_file);
    let message = std::fs::read_to_string(&resolved).map_err(|error| {
        GitWriteError::Message(format!(
            "Cannot read commit message {}: {error}",
            resolved.display()
        ))
    })?;
    let (final_message, warning) = match action {
        CommitMsgHookAction::Prepare => {
            let updated = apply_commit_conventions(&message, mode, &candidates)?;
            let warning = commit_convention_warning(&updated, mode, &candidates);
            if updated != message {
                std::fs::write(&resolved, &updated).map_err(|error| {
                    GitWriteError::Message(format!(
                        "Cannot write commit message {}: {error}",
                        resolved.display()
                    ))
                })?;
            }
            (updated, warning)
        }
        CommitMsgHookAction::Validate => {
            validate_commit_message(&message, mode, &candidates)?;
            (
                message.clone(),
                commit_convention_warning(&message, mode, &candidates),
            )
        }
    };
    Ok(CommitMsgHookOutcome {
        mode,
        trailer: trailer_task_ids(&final_message).into_iter().next(),
        warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_string()).collect()
    }

    #[test]
    fn safe_public_task_id_accepts_only_the_public_shape() {
        assert!(is_safe_public_task_id("TASK-1"));
        assert!(is_safe_public_task_id("task-007"));
        assert!(!is_safe_public_task_id("TASK-1 session abc"));
        assert!(!is_safe_public_task_id("user@example.com"));
        assert!(!is_safe_public_task_id("/tmp/TASK-1"));
        assert!(!is_safe_public_task_id("TASK1"));
        assert!(!is_safe_public_task_id("-1"));
        assert!(!is_safe_public_task_id("TOK-"));
        assert!(!is_safe_public_task_id(""));
    }

    #[test]
    fn candidate_comes_from_the_task_file_name_and_ambiguity_assigns_nothing() {
        assert_eq!(
            task_id_from_path("task", "backlog/tasks/task-12 - Some Work.md").as_deref(),
            Some("TASK-12")
        );
        assert_eq!(
            task_id_from_path("task", "backlog/archive/tasks/task-3 - Old.md").as_deref(),
            Some("TASK-3")
        );
        assert_eq!(task_id_from_path("task", "README.md"), None);
        assert_eq!(
            task_id_from_path("task", "backlog/tasks/notes-1 - X.md"),
            None
        );
        assert_eq!(
            resolve_task_candidates(candidates(&["TASK-1", "TASK-1"])),
            TaskTrailerCandidates::One("TASK-1".to_string())
        );
        assert!(matches!(
            resolve_task_candidates(candidates(&["TASK-2", "TASK-1"])),
            TaskTrailerCandidates::Ambiguous(_)
        ));
        assert_eq!(
            resolve_task_candidates(candidates(&["not an id"])),
            TaskTrailerCandidates::None
        );
    }

    #[test]
    fn trailer_is_written_once_and_preserves_the_message() {
        let once = ensure_task_trailer("Create task TASK-1\n", "TASK-1").expect("append");
        assert_eq!(once, "Create task TASK-1\n\nTask-Id: TASK-1\n");
        let twice = ensure_task_trailer(&once, "TASK-1").expect("idempotent");
        assert_eq!(twice, once);
        // Already prepared message, and an amend re-running the hook.
        let prepared = "Fix the thing\n\nBody text stays.\n\nTask-Id: TASK-1\n";
        assert_eq!(
            ensure_task_trailer(prepared, "TASK-1").expect("prepared"),
            prepared
        );
        // Duplicates in a prepared message collapse to one trailer.
        let doubled = "Fix\n\nTask-Id: TASK-1\nTask-Id: TASK-1\n";
        assert_eq!(
            ensure_task_trailer(doubled, "TASK-1").expect("dedup"),
            "Fix\n\nTask-Id: TASK-1\n"
        );
        // A trailer block keeps its other trailers and message text.
        let with_other = ensure_task_trailer("Fix\n\nSigned-off-by: A <a@b>\n", "TASK-9")
            .expect("append after block");
        assert_eq!(
            with_other,
            "Fix\n\nSigned-off-by: A <a@b>\nTask-Id: TASK-9\n"
        );
        // A Task-Id mention outside the trailer block is not a trailer.
        let prose = ensure_task_trailer("About Task-Id: TASK-1 in prose\n", "TASK-1")
            .expect("prose is not a trailer block");
        assert_eq!(prose, "About Task-Id: TASK-1 in prose\n\nTask-Id: TASK-1\n");
        // Amend where a previous hook appended plain text after the
        // trailer: still one trailer, message preserved.
        let amended = "Fix\n\nTask-Id: TASK-1\nprev-hook-line\n";
        assert_eq!(
            ensure_task_trailer(amended, "TASK-1").expect("amend"),
            amended
        );
        assert_eq!(trailer_task_ids(amended), vec!["TASK-1".to_string()]);
    }

    #[test]
    fn conflicting_or_unsafe_trailer_is_a_typed_error_never_a_reassignment() {
        let message = "Fix\n\nTask-Id: TASK-2\n";
        let error = ensure_task_trailer(message, "TASK-1").expect_err("conflict");
        assert!(matches!(error, GitWriteError::CommitConvention(_)));
        assert!(error.to_string().contains("TASK-2"));
        for unsafe_id in ["../session-1", "tok en-1", "a@b-1"] {
            let error = ensure_task_trailer("Fix\n", unsafe_id).expect_err("unsafe");
            assert!(
                matches!(error, GitWriteError::CommitConvention(_)),
                "{unsafe_id}"
            );
        }
    }

    #[test]
    fn off_never_touches_the_message_and_informative_never_blocks() {
        let message = "Create task TASK-1\n";
        assert_eq!(
            apply_commit_conventions(message, CommitTrailerMode::Off, &candidates(&["TASK-1"]))
                .expect("off"),
            message
        );
        // Ambiguous identity: informative assigns nothing, strict blocks.
        let ambiguous = candidates(&["TASK-1", "TASK-2"]);
        assert_eq!(
            apply_commit_conventions(message, CommitTrailerMode::Informative, &ambiguous)
                .expect("informative ambiguous"),
            message
        );
        let error = apply_commit_conventions(message, CommitTrailerMode::Strict, &ambiguous)
            .expect_err("strict ambiguous");
        assert!(error.to_string().contains("ambiguous"), "{error}");
        // No candidate: informative leaves the message, strict requires
        // a trailer of its own.
        assert_eq!(
            apply_commit_conventions(message, CommitTrailerMode::Informative, &[])
                .expect("informative none"),
            message
        );
        assert!(apply_commit_conventions(message, CommitTrailerMode::Strict, &[]).is_err());
        let prepared = "Manual\n\nTask-Id: TASK-5\n";
        assert_eq!(
            apply_commit_conventions(prepared, CommitTrailerMode::Strict, &[]).expect("prepared"),
            prepared
        );
        // Informative never blocks on a conflicting existing trailer.
        let conflict = "Fix\n\nTask-Id: TASK-2\n";
        assert_eq!(
            apply_commit_conventions(
                conflict,
                CommitTrailerMode::Informative,
                &candidates(&["TASK-1"])
            )
            .expect("informative conflict"),
            conflict
        );
    }

    #[test]
    fn strict_validation_requires_the_matching_trailer() {
        let with = candidates(&["TASK-1"]);
        assert!(validate_commit_message(
            "Fix\n\nTask-Id: TASK-1\n",
            CommitTrailerMode::Strict,
            &with
        )
        .is_ok());
        assert!(validate_commit_message("Fix\n", CommitTrailerMode::Strict, &with).is_err());
        assert!(validate_commit_message(
            "Fix\n\nTask-Id: TASK-2\n",
            CommitTrailerMode::Strict,
            &with
        )
        .is_err());
        assert!(validate_commit_message("Fix\n", CommitTrailerMode::Informative, &with).is_ok());
        assert!(validate_commit_message("Fix\n", CommitTrailerMode::Off, &with).is_ok());
        let warning = commit_convention_warning("Fix\n", CommitTrailerMode::Informative, &with)
            .expect("informative warning");
        assert!(warning.contains("TASK-1"), "{warning}");
        assert!(commit_convention_warning(
            "Fix\n\nTask-Id: TASK-1\n",
            CommitTrailerMode::Informative,
            &with
        )
        .is_none());
    }

    #[test]
    fn mode_parsing_rejects_unknown_values_with_a_typed_error() {
        assert_eq!(
            CommitTrailerMode::parse(" Strict ", "test").expect("strict"),
            CommitTrailerMode::Strict
        );
        assert_eq!(
            CommitTrailerMode::parse("", "test").expect("empty"),
            CommitTrailerMode::Off
        );
        let error =
            CommitTrailerMode::parse("bogus", COMMIT_TRAILER_MODE_CONFIG).expect_err("bogus");
        assert!(matches!(error, GitWriteError::CommitConvention(_)));
        assert!(error.to_string().contains("bogus"));
    }
}
