//! Project discovery: the ancestor walk that collects candidate
//! project roots and the exact-root selection rule for opening.
//! Association validity is not decided here; the facade's
//! explanation composes discovery with `super::association`.

use std::path::{Path, PathBuf};

use super::checkout::git_toplevel_at;
use super::config_location::resolve_backlog_directory;
use super::{absolute_lexical, ProjectError};

fn backlog_context_at(directory: &Path) -> bool {
    let resolution = resolve_backlog_directory(directory);
    resolution.config_path.is_some() || directory.join("backlog.json").is_file()
}
/// Finds the enclosing Backlog.md project root starting at a directory.
///
/// Walks ancestors first and falls back to Git's work-tree root so a
/// GIT_WORK_TREE outside the ancestry still resolves like upstream.
///
/// This is the legacy nearest-ancestor lookup. [`super::ProjectContext::open`]
/// applies the stricter candidate policy of
/// [`resolve_project_root_for_open`].
pub fn find_project_root(start_dir: &Path) -> Option<PathBuf> {
    let mut current = start_dir.to_path_buf();
    loop {
        if backlog_context_at(&current) {
            return Some(current);
        }
        let parent = current.parent()?.to_path_buf();
        if parent == current {
            break;
        }
        current = parent;
    }
    let root_path = git_toplevel_at(start_dir)?;
    if backlog_context_at(&root_path) {
        Some(root_path)
    } else {
        None
    }
}
/// Every Backlog.md project root enclosing a directory, nearest first.
///
/// Unlike [`find_project_root`], the ancestor walk does not stop at the
/// first hit: in a monorepo an inner project and the project at the
/// repository root can both contain the working directory. Git's
/// work-tree top level is appended last when it is a project outside
/// the ancestry (for example through `GIT_WORK_TREE`).
#[must_use]
pub fn find_project_candidates(start_dir: &Path) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut current = start_dir.to_path_buf();
    loop {
        if backlog_context_at(&current) && !candidates.contains(&current) {
            candidates.push(current.clone());
        }
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent;
    }
    if let Some(root_path) = git_toplevel_at(start_dir) {
        if backlog_context_at(&root_path) && !candidates.contains(&root_path) {
            candidates.push(root_path);
        }
    }
    candidates
}
/// Resolves the one project root an open may use from a directory.
///
/// A single candidate wins. When several incompatible candidates
/// contain the directory, none is guessed: opening is refused with
/// [`ProjectError::AmbiguousCandidates`] unless the directory itself
/// is one candidate root, which counts as explicit selection (the
/// same selection `--workspace-project` performs by pointing
/// `BACKLOG_CWD` at the chosen root).
pub fn resolve_project_root_for_open(start_dir: &Path) -> Result<PathBuf, ProjectError> {
    let candidates = find_project_candidates(start_dir);
    match candidates.as_slice() {
        [] => Err(ProjectError::NotFound),
        [only] => Ok(only.clone()),
        _ => {
            let start = absolute_lexical(start_dir);
            if let Some(selected) = candidates
                .iter()
                .find(|root| absolute_lexical(root) == start)
            {
                return Ok(selected.clone());
            }
            Err(ProjectError::AmbiguousCandidates {
                candidates: candidates
                    .iter()
                    .map(|root| root.display().to_string())
                    .collect(),
            })
        }
    }
}
