//! Scanning a directory tree for Git checkouts and previewing
//! them against the registered bindings.

use std::fs;
use std::path::{Path, PathBuf};

use hodei_boards_core::{
    preview_discoveries, DiscoveryPreview, ObservedCheckout, RepositoryBinding,
};

use crate::project::{git_remotes_at, CheckoutIdentity, GitRemote};

use super::RepoRegistryError;

/// Default scan depth for discovery, relative to the scan root.
pub const DEFAULT_DISCOVER_DEPTH: usize = 2;

/// Scans a directory tree for Git checkouts and reports their
/// identity facts as pure [`ObservedCheckout`] data.
///
/// Depth is relative to `scan_root` (the root itself is depth 0 and
/// is reported when it is a checkout). Hidden directories and `.git`
/// internals are not descended, symlinked directories are not
/// followed, and entries are visited in path order so previews are
/// deterministic. Identity comes from each checkout's remotes; a
/// checkout without remotes is still reported (the preview marks it
/// unidentifiable) instead of being guessed.
pub fn discover_repositories(
    scan_root: &Path,
    max_depth: usize,
) -> Result<Vec<ObservedCheckout>, RepoRegistryError> {
    if !scan_root.is_dir() {
        return Err(RepoRegistryError::Invalid(format!(
            "scan root {} is not a directory",
            scan_root.display()
        )));
    }
    let mut observed = Vec::new();
    discover_walk(scan_root, 0, max_depth, &mut observed);
    Ok(observed)
}

fn discover_walk(dir: &Path, depth: usize, max_depth: usize, observed: &mut Vec<ObservedCheckout>) {
    if dir.join(".git").symlink_metadata().is_ok() {
        let remotes: Vec<String> = git_remotes_at(dir)
            .iter()
            .map(|remote: &GitRemote| remote.url.clone())
            .collect();
        let common_dir = CheckoutIdentity::capture_at(dir)
            .and_then(|identity| identity.common_dir)
            .map(|path| path.display().to_string());
        observed.push(ObservedCheckout::new(
            dir.display().to_string(),
            remotes,
            common_dir,
        ));
    }
    if depth >= max_depth {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            !name.starts_with('.')
        })
        .collect();
    children.sort();
    for child in children {
        let Ok(metadata) = child.symlink_metadata() else {
            continue;
        };
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            discover_walk(&child, depth + 1, max_depth, observed);
        }
    }
}

/// Discovers checkouts under `scan_root` and previews them against
/// the registered bindings in one step (the pure classification of
/// [`preview_discoveries`]).
pub fn discover_preview(
    scan_root: &Path,
    max_depth: usize,
    registered: &[RepositoryBinding],
) -> Result<DiscoveryPreview, RepoRegistryError> {
    let observed = discover_repositories(scan_root, max_depth)?;
    Ok(preview_discoveries(registered, &observed))
}
