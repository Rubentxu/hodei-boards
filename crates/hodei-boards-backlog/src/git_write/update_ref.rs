//! HEAD resolution and the guards around moving it.

use std::fs;
use std::path::Path;

use super::{run_git, GitWriteError};

pub(super) fn resolve_head(repo_root: &Path) -> Result<Option<String>, GitWriteError> {
    match run_git(
        repo_root,
        &["rev-parse", "--verify", "HEAD"],
        None,
        None,
        &[128],
    ) {
        Ok((stdout, _)) => {
            let value = stdout.trim().to_string();
            Ok(if value.is_empty() { None } else { Some(value) })
        }
        Err(_) => Ok(None),
    }
}

pub(super) fn assert_no_operation_in_progress(repo_root: &Path) -> Result<(), GitWriteError> {
    const MARKERS: [(&str, &str); 5] = [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ];
    for (file, name) in MARKERS {
        let (stdout, _) = run_git(
            repo_root,
            &["rev-parse", "--git-path", file],
            None,
            None,
            &[],
        )?;
        let configured = stdout.trim();
        if configured.is_empty() {
            continue;
        }
        let marker = Path::new(configured);
        let marker_path = if marker.is_absolute() {
            marker.to_path_buf()
        } else {
            repo_root.join(marker)
        };
        if fs::symlink_metadata(&marker_path).is_ok() {
            return Err(GitWriteError::Message(format!(
                "Cannot auto-commit selected files while a Git {name} is in progress"
            )));
        }
    }
    Ok(())
}

pub(super) fn should_sign(repo_root: &Path) -> Result<bool, GitWriteError> {
    let (stdout, _) = run_git(
        repo_root,
        &["config", "--bool", "--get", "commit.gpgSign"],
        None,
        None,
        &[1],
    )?;
    Ok(stdout.trim() == "true")
}
