//! Rehearsal inventory (HDB-191): filesystem observation of
//! source and destination trees — nesting checks, relative
//! path joining and rendering, and file fingerprints.
//! Extracted verbatim from `rehearsal`; claiming and copying
//! live in [`super::apply`], the plan comparison in
//! [`super::compare`] and the reversal in [`super::revert`].

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::journal::payload_hash;

use super::{io_at, RehearsalError};

/// Lexically resolves `.`/`..` against the current directory for
/// nesting checks, without touching the filesystem.
fn normalized_absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut result = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// Refuses identical or nested source and destination trees.
pub(super) fn ensure_trees_disjoint(
    source_root: &Path,
    destination_root: &Path,
) -> Result<(), RehearsalError> {
    let source = normalized_absolute(source_root);
    let destination = normalized_absolute(destination_root);
    if source == destination {
        return Err(RehearsalError::SourceEqualsDestination);
    }
    if destination.starts_with(&source) {
        return Err(RehearsalError::DestinationInsideSource);
    }
    if source.starts_with(&destination) {
        return Err(RehearsalError::SourceInsideDestination);
    }
    Ok(())
}

/// Joins a validated forward-slash relative path under a tree root.
pub(super) fn join_relative(root: &Path, relative: &str) -> PathBuf {
    let mut target = root.to_path_buf();
    for segment in relative.split('/') {
        target.push(segment);
    }
    target
}

fn forward_relative(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .map(|relative| {
            relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_else(|_| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

/// Fingerprint of the file at `path`, or `None` when it is absent.
pub(super) fn file_fingerprint(path: &Path) -> Result<Option<String>, RehearsalError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(payload_hash(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_at(path, &error)),
    }
}

/// Lists every file below a root as forward-slash relative paths.
pub(super) fn collect_destination_files(root: &Path) -> Result<BTreeSet<String>, RehearsalError> {
    let mut found = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let entries = std::fs::read_dir(&directory).map_err(|error| io_at(&directory, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_at(&directory, &error))?;
            let path = entry.path();
            let metadata =
                std::fs::symlink_metadata(&path).map_err(|error| io_at(&path, &error))?;
            if metadata.is_dir() {
                stack.push(path);
            } else {
                found.insert(forward_relative(root, &path));
            }
        }
    }
    Ok(found)
}
