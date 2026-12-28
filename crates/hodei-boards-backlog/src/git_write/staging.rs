//! Staging paths in the repository index and its retry helpers.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::project::ProjectContext;

use super::index::{read_index_entries, relative_in_repo, IndexEntry};
use super::{commit_files_in_repo, repository_root, run_git, GitWriteError};

/// Stages one path the way the oracle's `addFile` does: `git add <path>`.
pub fn stage_add_file(project: &ProjectContext, path: &Path) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    let Some(relative) = relative_in_repo(&repo_root, path) else {
        return Err(GitWriteError::Message(format!(
            "Cannot commit {}: the path cannot be addressed in repository {}.",
            path.display(),
            repo_root.display()
        )));
    };
    run_git(&repo_root, &["add", &relative], None, None, &[])?;
    Ok(())
}

/// Stages each changed path, skipping a missing path the index does not track.
///
/// Mirrors the oracle's `stageChangedPath`, which uses plain `git add` for each
/// path a multi-file operation touched.
pub fn stage_changed_paths(
    project: &ProjectContext,
    paths: &[PathBuf],
) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    for path in paths {
        let Some(relative) = relative_in_repo(&repo_root, path) else {
            return Err(GitWriteError::Message(format!(
                "Cannot commit {}: the path cannot be addressed in repository {}.",
                path.display(),
                repo_root.display()
            )));
        };
        if !path.exists() && read_index_entries(&repo_root, &relative, None)?.is_empty() {
            continue;
        }
        run_git(&repo_root, &["add", &relative], None, None, &[])?;
    }
    Ok(())
}

/// Stages a moved record: the old path is only removed when the index tracks
/// it, and the new path is always added.
pub fn stage_file_move(
    project: &ProjectContext,
    from: &Path,
    to: &Path,
) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    let Some(old_relative) = relative_in_repo(&repo_root, from) else {
        return Err(GitWriteError::Message(format!(
            "Cannot commit {}: the path cannot be addressed in repository {}.",
            from.display(),
            repo_root.display()
        )));
    };
    let Some(new_relative) = relative_in_repo(&repo_root, to) else {
        return Err(GitWriteError::Message(format!(
            "Cannot commit {}: the path cannot be addressed in repository {}.",
            to.display(),
            repo_root.display()
        )));
    };
    let tracked = !read_index_entries(&repo_root, &old_relative, None)?.is_empty();
    if tracked {
        run_git(
            &repo_root,
            &["add", "--all", "--", &old_relative],
            None,
            None,
            &[],
        )?;
    }
    run_git(&repo_root, &["add", "--", &new_relative], None, None, &[])?;
    Ok(())
}

/// Number of staging attempts an operation makes before it gives up.
pub(super) const STAGING_ATTEMPTS: u32 = 3;

/// Backoff between staging attempts: 100 ms after the first failure and
/// 200 ms after the second.
pub(super) fn staging_backoff(attempt: u32) -> Duration {
    Duration::from_millis(100 * 2u64.pow(attempt.saturating_sub(1)))
}

/// Hash of a working file as Git would store it.
///
/// Mirrors the oracle's `hashFile`: the value is the one `git add` would
/// stage, so a concurrent change in the file is visible before the commit.
pub(super) fn hash_working_file(
    repo_root: &Path,
    relative_path: &str,
) -> Result<Option<String>, GitWriteError> {
    let path_argument = format!("--path={relative_path}");
    let output = Command::new("git")
        .args(["hash-object", path_argument.as_str(), "--", relative_path])
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| {
            GitWriteError::Message(format!(
                "Git command failed: git hash-object --path={relative_path} -- {relative_path}\n{error}"
            ))
        })?;
    if !output.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(if value.is_empty() { None } else { Some(value) })
}

/// Stages one path and commits it, recording the index entries it staged.
///
/// The index entries are handed back so the caller can tell whether the index
/// still belongs to this operation before it retries.
pub(super) fn stage_once_and_commit(
    project: &ProjectContext,
    repo_root: &Path,
    message: &str,
    path: &Path,
    relative: &str,
    expected_index_entries: &mut Vec<IndexEntry>,
    on_staged: &mut dyn FnMut(&[IndexEntry]),
) -> Result<(), GitWriteError> {
    run_git(repo_root, &["add", relative], None, None, &[])?;
    *expected_index_entries = read_index_entries(repo_root, relative, None)?;
    on_staged(expected_index_entries);
    let prefix = crate::mutate::task_prefix(&project.config);
    commit_files_in_repo(
        repo_root,
        message,
        &[path.to_path_buf()],
        project.config.bypass_git_hooks == Some(true),
        true,
        &prefix,
    )
}

/// Decides what a changed working file means for the current attempt.
///
/// The oracle keeps the previous error when the operation already failed and
/// otherwise reports that the file changed before it could be committed.
pub(super) fn changed_working_file_error(
    last_error: Option<GitWriteError>,
    path: &Path,
) -> GitWriteError {
    last_error.unwrap_or_else(|| {
        GitWriteError::Message(format!(
            "Task file changed before it could be committed: {}",
            path.display()
        ))
    })
}

/// Removes a path just staged by a failed create from the repository index.
///
/// Used when a created record is rolled back, so an aborted create leaves no
/// staged entry behind for a path that no longer exists.
pub fn untrack_path(project: &ProjectContext, path: &Path) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    let Some(relative) = relative_in_repo(&repo_root, path) else {
        return Ok(());
    };
    if read_index_entries(&repo_root, &relative, None)?.is_empty() {
        return Ok(());
    }
    run_git(
        &repo_root,
        &["update-index", "--force-remove", "--", &relative],
        None,
        None,
        &[],
    )?;
    Ok(())
}

pub(super) fn stage_removed_aware(
    project: &ProjectContext,
    path: &Path,
) -> Result<(), GitWriteError> {
    stage_changed_paths(project, &[path.to_path_buf()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_working_file_reports_the_oracle_message() {
        let error = changed_working_file_error(None, Path::new("backlog/tasks/task-1 - A.md"));
        assert_eq!(
            error.to_string(),
            "Task file changed before it could be committed: backlog/tasks/task-1 - A.md"
        );
    }

    #[test]
    fn changed_working_file_keeps_the_previous_error() {
        let previous = GitWriteError::Message("Git command failed".to_string());
        let error = changed_working_file_error(Some(previous.clone()), Path::new("task.md"));
        assert_eq!(error, previous);
    }

    #[test]
    fn staging_backoff_grows_like_the_oracle() {
        assert_eq!(staging_backoff(1), Duration::from_millis(100));
        assert_eq!(staging_backoff(2), Duration::from_millis(200));
    }
}
