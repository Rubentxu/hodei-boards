//! Branch source identification and reads (HDB-196): which Git
//! branches carry backlog content inside the activity window (the
//! current branch excluded, remotes kept apart from local branches),
//! the last-modified map of a committed tree, the raw records read
//! from a branch tree, and the repository-root helpers the callers
//! share. Extracted verbatim from `branch_view`; identification of
//! the tasks inside a tree lives in [`super::identity`] and the
//! emitted view in [`super::projection`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::ConfigNumber;
use crate::task::parse_task;

use super::identity::{
    extract_configured_task_id, normalize_task_identity_path, to_posix_path, TaskData, TaskRecord,
};
use super::{BranchReadOptions, BranchSource, BranchSourceKind, BranchTaskKind};
/// Runs a read-only Git command and returns its standard output.
fn git_output(root: &Path, args: &[String]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}
/// Milliseconds since the Unix epoch, used for the active-branch cutoff.
fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_millis() as i64)
        .unwrap_or_default()
}
/// Seconds since the Unix epoch.
fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_secs() as i64)
        .unwrap_or_default()
}
/// Midnight-anchored history cutoff upstream uses for branch file timestamps.
///
/// Upstream returns no cutoff for a zero window or an unparseable window and
/// computes the UTC midnight of the day `active_branch_days` ago otherwise.
pub(super) fn history_cutoff_seconds(active_branch_days: ConfigNumber) -> Option<i64> {
    let ConfigNumber::Int(days) = active_branch_days else {
        return None;
    };
    if days == 0 {
        return None;
    }
    let second_of_day = 86_400;
    let now = now_seconds();
    let midnight = now - now.rem_euclid(second_of_day);
    Some(midnight - days * second_of_day)
}
/// Branch tips inside the activity window.
///
/// The current branch is skipped because the working copy already carries its
/// files, and the names go through the same filters as upstream. The order is
/// deterministic (local before remote, newest first, then by name); precedence
/// is resolved separately by identity and progress, not by this order.
#[must_use]
pub fn list_branch_sources(root: &Path, options: &BranchReadOptions) -> Vec<BranchSource> {
    if options.filesystem_only || !options.check_active_branches {
        return Vec::new();
    }
    let ConfigNumber::Int(active_branch_days) = options.active_branch_days else {
        return Vec::new();
    };
    if active_branch_days <= 0 {
        return Vec::new();
    }
    let format = "--format=%(HEAD)|%(refname:short)|%(objectname)|%(committerdate:unix)";
    let mut refs = vec!["refs/heads".to_string()];
    if options.include_remote {
        refs.push("refs/remotes/origin".to_string());
    }
    let mut arguments = vec!["for-each-ref".to_string(), format.to_string()];
    arguments.extend(refs.iter().cloned());
    let Some(text) = git_output(root, &arguments) else {
        return Vec::new();
    };
    let cutoff = now_millis() - active_branch_days * 86_400_000;
    let mut sources: Vec<BranchSource> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split('|');
        let head = fields.next().unwrap_or_default();
        let Some(name) = fields.next() else { continue };
        let Some(commit) = fields.next() else {
            continue;
        };
        let committed_at = fields
            .next()
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or_default();
        if name.is_empty() || commit.is_empty() || head == "*" {
            continue;
        }
        let kind = if let Some(branch) = name.strip_prefix("origin/") {
            if branch.is_empty() || branch == "HEAD" || branch == "origin" {
                continue;
            }
            BranchSourceKind::RemoteBranch
        } else {
            if name == "HEAD"
                || name.contains("HEAD")
                || name == "origin"
                || name.starts_with("origin/")
                || name.starts_with("refs/remotes/")
            {
                continue;
            }
            BranchSourceKind::LocalBranch
        };
        if committed_at * 1000 < cutoff {
            continue;
        }
        sources.push(BranchSource {
            kind,
            name: name.to_string(),
            commit: commit.to_string(),
            committed_at,
        });
    }
    sources.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| right.committed_at.cmp(&left.committed_at))
            .then_with(|| left.name.cmp(&right.name))
    });
    sources
}
/// Last commit timestamp in milliseconds for every path of a branch under the
/// backlog directory.
fn branch_last_modified_map(root: &Path, backlog_dir: &str, commit: &str) -> HashMap<String, i64> {
    let arguments = vec![
        "log".to_string(),
        "--pretty=format:%ct%x00".to_string(),
        "--name-only".to_string(),
        "--relative".to_string(),
        "-z".to_string(),
        commit.to_string(),
        "--".to_string(),
        backlog_dir.to_string(),
    ];
    let Some(text) = git_output(root, &arguments) else {
        return HashMap::new();
    };
    let mut timestamps: HashMap<String, i64> = HashMap::new();
    let mut current: Option<i64> = None;
    for part in text.split('\0') {
        let value = part.trim();
        if value.is_empty() {
            continue;
        }
        if value.bytes().all(|byte| byte.is_ascii_digit()) {
            current = value.parse::<i64>().ok().map(|seconds| seconds * 1000);
        } else if let Some(timestamp) = current {
            timestamps.entry(value.to_string()).or_insert(timestamp);
        }
    }
    timestamps
}
/// Reads the raw task state records of one branch from its committed tree.
pub(super) fn read_branch_records(
    root: &Path,
    backlog_dir: &str,
    source: &BranchSource,
    task_prefix: &str,
    cutoff_ms: Option<i64>,
) -> Vec<TaskRecord> {
    let arguments = vec![
        "ls-tree".to_string(),
        "-r".to_string(),
        "-z".to_string(),
        "--name-only".to_string(),
        source.commit.clone(),
        "--".to_string(),
        backlog_dir.to_string(),
    ];
    let Some(text) = git_output(root, &arguments) else {
        return Vec::new();
    };
    let prefix = format!("{backlog_dir}/");
    let last_modified = branch_last_modified_map(root, backlog_dir, &source.commit);
    let mut records = Vec::new();
    for path in text.split('\0').filter(|entry| !entry.is_empty()) {
        let relative = path.strip_prefix(&prefix).unwrap_or(path);
        let kind = if relative.starts_with("tasks/") {
            BranchTaskKind::Task
        } else if relative.starts_with("drafts/") {
            BranchTaskKind::Draft
        } else if relative.starts_with("archive/tasks/") || relative.starts_with("completed/") {
            BranchTaskKind::Archived
        } else {
            continue;
        };
        let Some(identity_id) = extract_configured_task_id(path, task_prefix) else {
            continue;
        };
        let mut modified = last_modified.get(path).copied().unwrap_or_default();
        if let Some(cutoff) = cutoff_ms {
            if modified < cutoff {
                modified = 0;
            }
        }
        let task = if matches!(kind, BranchTaskKind::Task | BranchTaskKind::Archived) {
            let blob_arguments = vec![
                "cat-file".to_string(),
                "blob".to_string(),
                format!("{}:{}", source.commit, path),
            ];
            git_output(root, &blob_arguments).and_then(|content| {
                parse_task(&content, None).ok().map(|task| TaskData {
                    id: task.id,
                    title: task.title,
                    status: task.status,
                    created_date: task.created_date,
                })
            })
        } else {
            None
        };
        let normalized_path = normalize_task_identity_path(
            &to_posix_path(path),
            backlog_dir,
            &identity_id,
            task_prefix,
        );
        records.push(TaskRecord {
            identity_id,
            kind,
            path: path.to_string(),
            normalized_path,
            branch: source.name.clone(),
            source: source.clone(),
            last_modified: modified,
            working_copy: false,
            task,
        });
    }
    records
}
/// Backlog directory of a project relative to the repository root.
#[must_use]
pub fn relative_backlog_dir(root: &Path, backlog_path: &Path) -> String {
    backlog_path
        .strip_prefix(root)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| backlog_path.to_string_lossy().replace('\\', "/"))
}
/// Absolute path of the repository that owns the project.
#[must_use]
pub fn repository_root(project_root: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(path))
    }
}
