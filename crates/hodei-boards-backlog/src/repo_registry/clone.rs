//! Selective cloning of exactly one repository binding: fresh
//! clone through a staging sibling, in-place resume of a partial
//! matching checkout, and refusal of foreign trees.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use hodei_boards_core::{
    clone_url, plan_clone, repository_identity_matches, CloneAction, RepositoryBinding, TargetState,
};

use crate::project::git_remotes_at;
use crate::workspace::valid_account_segment;

use super::io_error;
use super::record::has_credential_userinfo;
use super::RepoRegistryError;

/// Outcome of a selective clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneOutcome {
    /// Destination that now holds (or already held) the clone.
    pub target: PathBuf,
    /// Action that was taken.
    pub action: CloneAction,
}

fn git_output(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git_run(dir: Option<&Path>, args: &[String]) -> Result<std::process::Output, RepoRegistryError> {
    let mut command = Command::new("git");
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    command.args(args).stdin(Stdio::null());
    command.output().map_err(|error| RepoRegistryError::Io {
        path: "git".to_string(),
        message: format!("failed to run git: {error}"),
    })
}

fn remote_urls(dir: &Path) -> Vec<String> {
    git_remotes_at(dir)
        .iter()
        .map(|remote| remote.url.clone())
        .collect()
}

fn status_is_only_deletions(dir: &Path) -> bool {
    let Some(status) = git_output(dir, &["status", "--porcelain=v1"]) else {
        return false;
    };
    status.lines().all(|line| {
        let mut chars = line.chars();
        let (Some(x), Some(y)) = (chars.next(), chars.next()) else {
            return false;
        };
        (x == 'D' || y == 'D') && (x == ' ' || x == 'D') && (y == ' ' || y == 'D')
    })
}

/// Classifies a clone target by Git probes; see [`TargetState`].
fn classify_target(target: &Path, url: &str) -> TargetState {
    let metadata = match target.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(_) => return TargetState::Absent,
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return TargetState::ForeignNonEmpty;
    }
    let mut entries = match fs::read_dir(target) {
        Ok(entries) => entries,
        Err(_) => return TargetState::ForeignNonEmpty,
    };
    if entries.next().is_none() {
        return TargetState::EmptyDirectory;
    }
    if git_output(target, &["rev-parse", "--git-dir"]).is_none() {
        return TargetState::ForeignNonEmpty;
    }
    if !repository_identity_matches(url, &remote_urls(target)) {
        return TargetState::ForeignNonEmpty;
    }
    let head_ok = git_output(target, &["rev-parse", "--verify", "-q", "HEAD"]).is_some();
    let clean =
        git_output(target, &["status", "--porcelain=v1"]).is_some_and(|status| status.is_empty());
    if head_ok && clean {
        TargetState::MatchingClone
    } else {
        TargetState::PartialMatchingClone
    }
}

fn resume_partial(target: &Path, url: &str) -> Result<(), RepoRegistryError> {
    if !status_is_only_deletions(target) {
        return Err(RepoRegistryError::RefusedNonEmpty {
            path: target.display().to_string(),
        });
    }
    let remote_name = git_remotes_at(target)
        .iter()
        .find(|remote| repository_identity_matches(url, &[remote.url.clone()]))
        .map(|remote| remote.name.clone())
        .ok_or_else(|| RepoRegistryError::CloneFailed {
            url: url.to_string(),
            message: "no matching remote to fetch from".to_string(),
        })?;
    let fetch = git_run(
        Some(target),
        &[
            "fetch".to_string(),
            "--quiet".to_string(),
            remote_name.clone(),
        ],
    )?;
    if !fetch.status.success() {
        return Err(RepoRegistryError::CloneFailed {
            url: url.to_string(),
            message: String::from_utf8_lossy(&fetch.stderr).trim().to_string(),
        });
    }
    let checkout_target = if git_output(target, &["rev-parse", "--verify", "-q", "HEAD"]).is_some()
    {
        "HEAD".to_string()
    } else {
        format!("{remote_name}/HEAD")
    };
    let checkout = git_run(
        Some(target),
        &["checkout".to_string(), "-f".to_string(), checkout_target],
    )?;
    if !checkout.status.success() {
        return Err(RepoRegistryError::CloneFailed {
            url: url.to_string(),
            message: String::from_utf8_lossy(&checkout.stderr).trim().to_string(),
        });
    }
    Ok(())
}

/// Clones exactly one repository binding into `target`.
///
/// Only this binding is downloaded: sibling bindings of the project
/// are neither cloned nor scaffolded, and no Home structure is
/// created. A fresh clone runs in a staging sibling and is published
/// by rename only on success, so a failure leaves the target (and
/// every local tree) untouched and the call can simply be retried.
/// An already-cloned target downloads nothing. A partial matching
/// checkout whose only local state is missing tracked files is
/// completed in place (fetch plus forced checkout); any other local
/// work refuses without being overwritten.
pub fn clone_repository(
    binding: &RepositoryBinding,
    target: &Path,
) -> Result<CloneOutcome, RepoRegistryError> {
    let url = clone_url(binding.canonical_url().as_str());
    if has_credential_userinfo(&url) {
        return Err(RepoRegistryError::Invalid(format!(
            "clone URL for {} carries credential userinfo; credentials come from the system secret store",
            binding.hrn().canonical()
        )));
    }
    let Some(name) = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return Err(RepoRegistryError::Invalid(format!(
            "clone target {} has no final directory name",
            target.display()
        )));
    };
    if !valid_account_segment(&name) {
        return Err(RepoRegistryError::Invalid(format!(
            "clone target name {name:?} must be a single directory segment"
        )));
    }
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| io_error(parent, error.to_string()))?;
    let state = classify_target(target, &url);
    match plan_clone(state) {
        CloneAction::AlreadyPresent => Ok(CloneOutcome {
            target: target.to_path_buf(),
            action: CloneAction::AlreadyPresent,
        }),
        CloneAction::RefuseNonEmpty => Err(RepoRegistryError::RefusedNonEmpty {
            path: target.display().to_string(),
        }),
        CloneAction::ResumeInPlace => {
            resume_partial(target, &url)?;
            Ok(CloneOutcome {
                target: target.to_path_buf(),
                action: CloneAction::ResumeInPlace,
            })
        }
        CloneAction::CloneFresh => {
            let staging = parent.join(format!(".{name}-hodei-clone-{}", std::process::id()));
            if staging.exists() {
                let _ = fs::remove_dir_all(&staging);
            }
            // Run inside the destination parent: the caller's cwd is
            // unrelated (often another checkout) and must not leak
            // into the clone.
            let clone = git_run(
                Some(parent),
                &[
                    "clone".to_string(),
                    "--quiet".to_string(),
                    url.clone(),
                    staging.display().to_string(),
                ],
            )?;
            if !clone.status.success() {
                let _ = fs::remove_dir_all(&staging);
                return Err(RepoRegistryError::CloneFailed {
                    url: url.clone(),
                    message: String::from_utf8_lossy(&clone.stderr).trim().to_string(),
                });
            }
            if state == TargetState::EmptyDirectory {
                // Succeeds only while the target is still empty.
                fs::remove_dir(target).map_err(|error| io_error(target, error.to_string()))?;
            }
            fs::rename(&staging, target).map_err(|error| {
                let _ = fs::remove_dir_all(&staging);
                io_error(target, error.to_string())
            })?;
            Ok(CloneOutcome {
                target: target.to_path_buf(),
                action: CloneAction::CloneFresh,
            })
        }
    }
}
