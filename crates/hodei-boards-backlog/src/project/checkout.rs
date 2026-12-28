//! Git checkout identity: work-tree and clone-common directories,
//! HEAD attachment, configured remotes and checkout revalidation
//! (HDB-69). Pure capture/validation rules; the facade decides how
//! a changed checkout affects an open session.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use super::{normalize_path, ProjectError};

/// Git work-tree top level enclosing a directory, when one exists.
#[must_use]
pub fn git_toplevel_at(start_dir: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(start_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if root.is_empty() {
        None
    } else {
        Some(PathBuf::from(root))
    }
}
/// Runs one Git plumbing command in a directory and returns its
/// trimmed stdout on success.
fn git_output_at(directory: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}
fn canonical_or_absolute(base: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    fs::canonicalize(&joined).unwrap_or_else(|_| normalize_path(&joined))
}
fn display_path(path: &Path) -> String {
    path.display().to_string()
}
/// Git-resolved identity of one checkout: the clone (common Git
/// directory), the worktree (per-worktree Git directory and top
/// level), and the HEAD attachment (branch ref, or detached).
///
/// Two linked worktrees of one clone share `common_dir` but differ
/// in `git_dir` and `worktree_root`; two clones on the same branch
/// name differ in every directory. The commit SHA is deliberately
/// not part of the identity: committing advances HEAD without
/// changing which checkout a session belongs to (HDB-69).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutIdentity {
    /// Git work-tree top level enclosing the directory.
    pub worktree_root: Option<PathBuf>,
    /// Per-worktree Git directory (`--absolute-git-dir`).
    pub git_dir: Option<PathBuf>,
    /// Clone-wide Git directory shared by linked worktrees.
    pub common_dir: Option<PathBuf>,
    /// Full HEAD ref (`refs/heads/<branch>`) when HEAD is attached.
    pub head_ref: Option<String>,
    /// Short branch name when HEAD is attached to a branch.
    pub branch: Option<String>,
    /// Whether HEAD is detached (no symbolic ref).
    pub detached: bool,
}

impl CheckoutIdentity {
    /// Resolves the checkout identity of a directory through Git, or
    /// `None` when the directory is not inside a Git work tree (or
    /// no longer exists).
    #[must_use]
    pub fn capture_at(directory: &Path) -> Option<Self> {
        let worktree_root = canonical_or_absolute(
            directory,
            &git_output_at(directory, &["rev-parse", "--show-toplevel"])?,
        );
        let git_dir = canonical_or_absolute(
            directory,
            &git_output_at(directory, &["rev-parse", "--absolute-git-dir"])
                .or_else(|| git_output_at(directory, &["rev-parse", "--git-dir"]))?,
        );
        let common_dir = canonical_or_absolute(
            directory,
            &git_output_at(
                directory,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .or_else(|| git_output_at(directory, &["rev-parse", "--git-common-dir"]))?,
        );
        let head_ref = git_output_at(directory, &["symbolic-ref", "-q", "HEAD"]);
        let branch = head_ref
            .as_deref()
            .and_then(|reference| reference.strip_prefix("refs/heads/"))
            .map(str::to_string);
        Some(Self {
            detached: head_ref.is_none(),
            branch,
            head_ref,
            worktree_root: Some(worktree_root),
            git_dir: Some(git_dir),
            common_dir: Some(common_dir),
        })
    }

    /// Revalidates this pinned identity against the checkout that
    /// `directory` resolves to now.
    ///
    /// A moved or removed worktree, a different clone, a branch
    /// change, or a HEAD that became detached (or attached) since
    /// the pin was taken yields [`ProjectError::CheckoutChanged`];
    /// ordinary commits on the same branch pass.
    pub fn ensure_current_at(&self, directory: &Path) -> Result<(), ProjectError> {
        let changed = |message: String| ProjectError::CheckoutChanged { message };
        let Some(current) = Self::capture_at(directory) else {
            return Err(changed(format!(
                "the pinned worktree at {} no longer resolves through Git (it was moved or removed)",
                directory.display()
            )));
        };
        let mut differences: Vec<String> = Vec::new();
        if self.worktree_root != current.worktree_root {
            differences.push(format!(
                "worktree root moved from {} to {}",
                self.worktree_root
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string()),
                current
                    .worktree_root
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string())
            ));
        }
        if self.git_dir != current.git_dir {
            differences.push(format!(
                "git directory changed from {} to {}",
                self.git_dir
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string()),
                current
                    .git_dir
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string())
            ));
        }
        if self.common_dir != current.common_dir {
            differences.push(format!(
                "clone changed (common Git directory {} -> {})",
                self.common_dir
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string()),
                current
                    .common_dir
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string())
            ));
        }
        if self.head_ref != current.head_ref {
            let describe = |identity: &Self| match &identity.branch {
                Some(branch) => format!("branch '{branch}'"),
                None if identity.detached => "a detached HEAD".to_string(),
                None => "HEAD".to_string(),
            };
            differences.push(format!(
                "HEAD changed from {} to {}",
                describe(self),
                describe(&current)
            ));
        }
        if differences.is_empty() {
            Ok(())
        } else {
            Err(changed(differences.join("; ")))
        }
    }
}
/// Resolves the checkout identity of a directory through Git.
///
/// See [`CheckoutIdentity::capture_at`].
#[must_use]
pub fn checkout_identity_at(directory: &Path) -> Option<CheckoutIdentity> {
    CheckoutIdentity::capture_at(directory)
}
/// One configured Git remote of a checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRemote {
    /// Remote name (for example `origin`).
    pub name: String,
    /// Configured remote URL as written.
    pub url: String,
}
/// Lists the push URL of every configured Git remote of a directory.
#[must_use]
pub fn git_remotes_at(directory: &Path) -> Vec<GitRemote> {
    let output = match Command::new("git")
        .args(["remote", "-v"])
        .current_dir(directory)
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return Vec::new(),
    };
    let mut remotes: Vec<GitRemote> = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace();
        let (Some(name), Some(url), Some(kind)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if kind != "(push)" {
            continue;
        }
        let remote = GitRemote {
            name: name.to_string(),
            url: url.to_string(),
        };
        if let Some(existing) = remotes.iter_mut().find(|r| r.name == remote.name) {
            *existing = remote;
        } else {
            remotes.push(remote);
        }
    }
    remotes
}
/// Returns whether start_dir or one of its ancestors contains Git metadata.
#[must_use]
pub fn has_git_repository(start_dir: &Path) -> bool {
    let mut current = start_dir.to_path_buf();
    loop {
        if current.join(".git").exists() {
            return true;
        }
        let Some(parent) = current.parent() else {
            return false;
        };
        if parent == current {
            return false;
        }
        current = parent.to_path_buf();
    }
}
