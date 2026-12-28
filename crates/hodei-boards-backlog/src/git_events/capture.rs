//! Captured-checkout interpretation: read-only Git helpers, task-worktree
//! manifest bindings and revalidation of captured destinations.
//!
//! Everything here is a leaf of the module graph: it depends only on the
//! facade types it is handed and on Git state read without hooks.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git_hooks::HookCheckoutCapture;
use crate::project::CheckoutIdentity;
use crate::workspace::{load_task_worktree_manifest, task_worktree_manifest_dir};

pub(super) fn git_text_at(directory: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether two paths name the same place, tolerating symlinked
/// prefixes through canonicalization when both exist.
pub(super) fn path_eq(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub(super) fn path_str_eq(left: &str, right: &Path) -> bool {
    !left.is_empty() && path_eq(Path::new(left), right)
}

/// One task-worktree manifest entry flattened for binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ManifestBinding {
    pub(super) task_id: String,
    pub(super) worktree: PathBuf,
    pub(super) source_common_dir: PathBuf,
    pub(super) branch: String,
    pub(super) removed: bool,
}

pub(super) fn load_bindings(common_dir: &Path) -> (Vec<ManifestBinding>, Vec<String>) {
    let dir = task_worktree_manifest_dir(common_dir);
    let mut diagnostics = Vec::new();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), diagnostics)
        }
        Err(error) => {
            diagnostics.push(format!(
                "cannot read task-worktree manifests in {}: {error}",
                dir.display()
            ));
            return (Vec::new(), diagnostics);
        }
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    let mut bindings = Vec::new();
    for path in paths {
        match load_task_worktree_manifest(&path) {
            Ok(manifest) => {
                for entry in manifest.entries {
                    bindings.push(ManifestBinding {
                        task_id: manifest.task_id.clone(),
                        worktree: entry.worktree,
                        source_common_dir: entry.source_common_dir,
                        branch: entry.branch,
                        removed: entry.status.as_str() == "removed",
                    });
                }
            }
            Err(error) => diagnostics.push(format!(
                "task-worktree manifest {} is unreadable and was skipped: {error}",
                path.display()
            )),
        }
    }
    (bindings, diagnostics)
}

/// Outcome of resolving a captured checkout against the manifests.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct TaskResolution {
    pub(super) task_id: Option<String>,
    pub(super) suggested_task_ids: Vec<String>,
    pub(super) diagnostics: Vec<String>,
}

/// Binds only on an exact manifest match; a branch-name coincidence
/// with a different checkout only suggests its task.
pub(super) fn resolve_task_binding(
    captured: &HookCheckoutCapture,
    bindings: &[ManifestBinding],
) -> TaskResolution {
    let mut resolution = TaskResolution::default();
    if captured.branch.is_empty() && !captured.detached {
        return resolution;
    }
    let bound: Vec<&ManifestBinding> = bindings
        .iter()
        .filter(|entry| {
            !entry.removed
                && !captured.branch.is_empty()
                && entry.branch == captured.branch
                && path_str_eq(&captured.worktree_root, &entry.worktree)
                && path_str_eq(&captured.common_dir, &entry.source_common_dir)
        })
        .collect();
    let mut bound_tasks: Vec<String> = bound.iter().map(|e| e.task_id.clone()).collect();
    bound_tasks.sort();
    bound_tasks.dedup();
    if bound_tasks.len() == 1 {
        resolution.task_id = bound_tasks.into_iter().next();
    } else if bound_tasks.len() > 1 {
        resolution.diagnostics.push(format!(
            "captured checkout matches several task bindings ({}); no task is assigned",
            bound_tasks.join(", ")
        ));
    }
    let mut suggested: BTreeSet<String> = BTreeSet::new();
    if !captured.branch.is_empty() {
        for entry in bindings {
            if entry.removed || entry.branch != captured.branch {
                continue;
            }
            if bound.iter().any(|candidate| {
                candidate.task_id == entry.task_id && candidate.worktree == entry.worktree
            }) {
                continue;
            }
            if resolution.task_id.as_deref() != Some(entry.task_id.as_str()) {
                suggested.insert(entry.task_id.clone());
            }
        }
    }
    resolution.suggested_task_ids = suggested.into_iter().collect();
    resolution
}

/// Revalidates a captured checkout against what resolves now.
///
/// Returns drift diagnostics; an empty result means the captured
/// destination is still the checkout at that root. Drift never
/// feeds back into task resolution: the binding was decided from
/// the captured destination, and a later switch away and back
/// clears the diagnostic on the next pass.
pub(super) fn revalidate_captured(captured: &HookCheckoutCapture) -> Vec<String> {
    if captured.worktree_root.is_empty() {
        return vec![
            "captured checkout has no worktree root; it cannot be revalidated".to_string(),
        ];
    }
    let root = Path::new(&captured.worktree_root);
    let current = HookCheckoutCapture::capture_at(root);
    if current.worktree_root.is_empty() {
        return vec![format!(
            "captured worktree {} no longer resolves through Git (moved or removed); the captured link is preserved",
            captured.worktree_root
        )];
    }
    let mut differences: Vec<String> = Vec::new();
    if !path_str_eq(&captured.worktree_root, Path::new(&current.worktree_root)) {
        differences.push(format!(
            "worktree root {} -> {}",
            captured.worktree_root, current.worktree_root
        ));
    }
    if !captured.common_dir.is_empty()
        && !path_str_eq(&captured.common_dir, Path::new(&current.common_dir))
    {
        differences.push(format!(
            "clone changed (common {} -> {})",
            captured.common_dir, current.common_dir
        ));
    }
    if !captured.git_dir.is_empty() && !path_str_eq(&captured.git_dir, Path::new(&current.git_dir))
    {
        differences.push(format!(
            "Git directory {} -> {}",
            captured.git_dir, current.git_dir
        ));
    }
    if captured.detached != current.detached || captured.branch != current.branch {
        let describe = |capture: &HookCheckoutCapture| {
            if capture.detached {
                "a detached HEAD".to_string()
            } else if capture.branch.is_empty() {
                "HEAD".to_string()
            } else {
                format!("branch '{}'", capture.branch)
            }
        };
        differences.push(format!(
            "HEAD changed from {} to {}",
            describe(captured),
            describe(&current)
        ));
    }
    if differences.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "checkout changed since the event was captured: {}",
            differences.join("; ")
        )]
    }
}

pub(super) fn current_head_at(root: &Path) -> Option<String> {
    git_text_at(root, &["rev-parse", "--verify", "-q", "HEAD"]).filter(|value| !value.is_empty())
}

/// Whether a merge stands unresolved at `root`: a `MERGE_HEAD`
/// marker or any unmerged index path.
pub(super) fn merge_in_progress_at(root: &Path) -> bool {
    if let Some(git_dir) = CheckoutIdentity::capture_at(root).and_then(|id| id.git_dir) {
        if git_dir.join("MERGE_HEAD").exists() {
            return true;
        }
    }
    git_text_at(root, &["ls-files", "-u"]).is_some_and(|output| !output.trim().is_empty())
}

/// Whether the merge behind a captured commit still stands
/// unresolved. A captured HEAD that no longer is the current HEAD
/// proves the checkout moved on (for example the resolution was
/// committed), so the merge no longer counts as unresolved.
pub(super) fn merge_unresolved(
    captured: &HookCheckoutCapture,
    captured_commit: Option<&str>,
    fallback_root: &Path,
) -> bool {
    let root = if !captured.worktree_root.is_empty() && Path::new(&captured.worktree_root).exists()
    {
        PathBuf::from(&captured.worktree_root)
    } else {
        fallback_root.to_path_buf()
    };
    if !merge_in_progress_at(&root) {
        return false;
    }
    match (captured_commit, current_head_at(&root).as_deref()) {
        (Some(captured_head), Some(current_head)) => captured_head == current_head,
        _ => !captured.worktree_root.is_empty(),
    }
}

/// Whether `commit` is a merge commit in the clone at `root`.
pub(super) fn commit_is_merge(root: &Path, commit: &str) -> bool {
    git_text_at(root, &["rev-list", "--parents", "-n", "1", commit])
        .is_some_and(|line| line.split_whitespace().count() >= 3)
}

pub(super) fn commit_lookup_root(capture: &HookCheckoutCapture, fallback_root: &Path) -> PathBuf {
    if !capture.worktree_root.is_empty() && Path::new(&capture.worktree_root).exists() {
        PathBuf::from(&capture.worktree_root)
    } else {
        fallback_root.to_path_buf()
    }
}

/// Parents of one commit in the clone at `root`, when resolvable.
pub(super) fn commit_parents(root: &Path, commit: &str) -> Vec<String> {
    git_text_at(root, &["rev-list", "--parents", "-n", "1", commit])
        .map(|line| {
            line.split_whitespace()
                .skip(1)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn git_exit_ok(directory: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Whether `commit` still resolves to a commit object in the
/// clone at `root` (read-only).
pub(super) fn commit_resolves(root: &Path, commit: &str) -> bool {
    let object = format!("{commit}^{{commit}}");
    git_text_at(root, &["rev-parse", "--verify", "-q", &object])
        .is_some_and(|value| !value.is_empty())
}

/// Whether `ancestor` is reachable from `descendant` (equal
/// counts) in the clone at `root` (read-only).
pub(super) fn commit_is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> bool {
    git_exit_ok(root, &["merge-base", "--is-ancestor", ancestor, descendant])
}
