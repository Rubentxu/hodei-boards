//! Path resolution for a local project: the on-disk layout names
//! (`project.toml`, `boards.db`, `tasks/`), identifier and prefix
//! validation, and lexical absolutization for containment checks.
//! No persistence happens here; `storage` writes what these paths
//! resolve to.

use std::path::{Path, PathBuf};

use super::{invalid, LocalProjectError};

pub(super) const MANIFEST_FILE: &str = "project.toml";
pub(super) const DATABASE_FILE: &str = "boards.db";
pub(super) const TASKS_DIR: &str = "tasks";

/// Whether a slug can be one safe directory segment below `projects/`.
/// Mirrors the account-segment rule of the XDG layer, plus the journal
/// rule that no path component may be named `backlog`.
pub(super) fn valid_slug(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    value != "."
        && value != ".."
        && !value.eq_ignore_ascii_case("backlog")
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// Whether a value can be a task identifier token in a file name.
pub(super) fn valid_task_id(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
}

pub(super) fn validate_prefix(value: &str) -> Result<String, LocalProjectError> {
    let trimmed = value.trim();
    let mut chars = trimmed.chars();
    let well_formed = matches!(chars.next(), Some(first) if first.is_ascii_alphabetic())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'));
    if !well_formed {
        return Err(invalid(format!("invalid task prefix {value:?}")));
    }
    Ok(trimmed.to_ascii_uppercase())
}

/// Lexically absolutizes a path (resolving `.`/`..` without touching
/// the filesystem) for containment comparisons.
pub(super) fn absolute_lexical(path: &Path) -> PathBuf {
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
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}
