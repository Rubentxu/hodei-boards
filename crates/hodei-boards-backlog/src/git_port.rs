//! Read-only Git port for reserving task IDs across local worktrees.
//!
//! The port exposes only metadata that is safe to read before PAR-07/PAR-08
//! define the full Git write and branch-reading adapters: the working trees
//! that share this repository. It never commits, stages, or touches remotes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::project::ProjectContext;

/// Read-only view of Git worktree information used when reserving task IDs.
pub trait GitPort {
    /// Absolute roots of the working trees that share the repository that
    /// contains `project_root`, or an empty list when Git metadata is unavailable.
    fn worktree_roots(&self, project_root: &Path) -> Vec<PathBuf>;
}

/// Adapter that reads local Git metadata through the `git` executable.
///
/// It only lists worktrees and never commits, stages, or accesses remotes.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalGitPort;

impl GitPort for LocalGitPort {
    fn worktree_roots(&self, project_root: &Path) -> Vec<PathBuf> {
        let output = Command::new("git")
            .arg("-C")
            .arg(project_root)
            .args(["worktree", "list", "--porcelain"])
            .output();
        let Ok(output) = output else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let mut roots = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("worktree ") {
                let trimmed = rest.trim();
                if !trimmed.is_empty() {
                    roots.push(PathBuf::from(trimmed));
                }
            }
        }
        roots
    }
}

/// Port used when no Git information is available or injected.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoGitPort;

impl GitPort for NoGitPort {
    fn worktree_roots(&self, _project_root: &Path) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// Backlog directories of sibling worktrees that share this repository.
///
/// The current worktree is skipped so callers scan it only once. The mapping
/// preserves a project placed in a subdirectory of the repository and the
/// configured backlog directory name.
#[must_use]
pub fn sibling_worktree_backlog_dirs(port: &dyn GitPort, project: &ProjectContext) -> Vec<PathBuf> {
    if project.config.filesystem_only == Some(true) {
        return Vec::new();
    }
    let Ok(backlog_relative) = project.backlog_path.strip_prefix(&project.root) else {
        return Vec::new();
    };
    let roots = port.worktree_roots(&project.root);
    if roots.is_empty() {
        return Vec::new();
    }
    let current_root = fs::canonicalize(&project.root).unwrap_or_else(|_| project.root.clone());
    let current_backlog =
        fs::canonicalize(&project.backlog_path).unwrap_or_else(|_| project.backlog_path.clone());
    let canonical_roots: Vec<PathBuf> = roots
        .into_iter()
        .map(|root| fs::canonicalize(&root).unwrap_or(root))
        .collect();
    let Some(current_worktree) = canonical_roots
        .iter()
        .filter_map(|root| current_root.strip_prefix(root).ok().map(|sub| (root, sub)))
        // Worktree roots can be nested (a linked worktree under the main
        // checkout). The containing root leaves the shortest project suffix.
        .min_by_key(|(_, sub)| sub.as_os_str().len())
        .map(|(root, sub)| (root.clone(), sub.to_path_buf()))
    else {
        return Vec::new();
    };
    let (current_worktree_root, project_subpath) = current_worktree;
    let mut directories: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for canonical_root in canonical_roots {
        if canonical_root == current_worktree_root {
            continue;
        }
        let worktree_project = if project_subpath.as_os_str().is_empty() {
            canonical_root.clone()
        } else {
            canonical_root.join(&project_subpath)
        };
        let backlog_dir = worktree_project.join(backlog_relative);
        let canonical_backlog =
            fs::canonicalize(&backlog_dir).unwrap_or_else(|_| backlog_dir.clone());
        if canonical_backlog == current_backlog || seen.contains(&canonical_backlog) {
            continue;
        }
        seen.push(canonical_backlog);
        directories.push(backlog_dir);
    }
    directories
}

/// Task file names found in a backlog directory tree, as filename-derived IDs.
///
/// Mirrors the oracle: a task file reserves the number in its name in any
/// worktree, whatever its frontmatter says, before the file is committed.
#[must_use]
pub fn worktree_task_file_ids(backlog_dir: &Path) -> Vec<String> {
    let mut ids = Vec::new();
    for relative in ["tasks", "archive/tasks", "completed"] {
        let directory = backlog_dir.join(relative);
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "md") {
                continue;
            }
            let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if let Some(id) = crate::mutate::extract_task_id_from_filename(name) {
                ids.push(id);
            }
        }
    }
    ids
}
