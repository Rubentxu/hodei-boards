//! Repository discovery, local attachment and selective cloning
//! (HDB-71 / DIST-REG1).
//!
//! This adapter replaces manual `repos.md` bookkeeping: it scans a
//! directory tree for Git checkouts, classifies them against the
//! registered bindings by stable repository identity (the pure rules
//! live in `hodei_boards_core::registry`), records attachments in the
//! per-account local registry file below the CTX2 config directories
//! (`instances/<instance>/tenants/<tenant>/repositories.toml`), and
//! clones one requested repository at a time.
//!
//! Boundaries honored here:
//! - identity is the stable instance/tenant/project/source scope plus
//!   the canonical repository identity, never a directory name;
//! - attaching never duplicates, and detaching only rewrites the
//!   local registry file: checkouts, files and Git data are preserved
//!   byte for byte;
//! - a failed clone leaves the target untouched (the clone runs in a
//!   staging sibling published by rename only on success), so it can
//!   be retried; a non-empty foreign tree is refused, never
//!   overwritten;
//! - cloning one binding downloads only that repository and creates
//!   no Home structure or sibling repository;
//! - no credentials are stored: the registry file rejects
//!   credential-shaped keys, and repository URLs with password
//!   userinfo are rejected on attach, on clone, and at load time
//!   (user-only userinfo without a password is accepted). Error
//!   messages never echo the URL, so a secret cannot leak through
//!   them.
//!
//! Split by reason to change into private submodules: `record`
//! (the logical registry file: records, rendering, parsing and
//! load/save, plus the no-secret predicate every path shares),
//! `attach` and `detach` (the logical transitions over that
//! file), `discover` (scanning checkouts and previewing them)
//! and `clone` (the selective clone and its resume/refusal
//! rules). This facade keeps the shared error type and
//! re-exports the same public surface, so order, errors and
//! effects are unchanged; submodules reach shared rules through
//! `record` and this facade, never through a sibling cycle.

mod attach;
mod clone;
mod detach;
mod discover;
mod record;

#[cfg(test)]
mod tests;

pub use attach::attach_repository;
pub use clone::{clone_repository, CloneOutcome};
pub use detach::detach_repository;
pub use discover::{discover_preview, discover_repositories, DEFAULT_DISCOVER_DEPTH};
pub use record::{load_repositories, RepositoriesFile, RepositoryRecord};

use std::fmt;
use std::path::Path;

use hodei_boards_core::RegistryError;

use crate::workspace::DirsError;

/// Failure of repository discovery, attachment, detachment or cloning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoRegistryError {
    /// Base-directory resolution failed.
    Dirs(DirsError),
    /// A pure registry rule rejected the transition.
    Core(RegistryError),
    /// Caller input is invalid (segment, path, record shape, ...).
    Invalid(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system (or storage) message.
        message: String,
    },
    /// The clone target holds a local tree that must not be
    /// overwritten; the tree was left exactly as found.
    RefusedNonEmpty {
        /// Target path that was refused.
        path: String,
    },
    /// The Git clone/resume command failed; the target was left
    /// untouched and the operation can be retried.
    CloneFailed {
        /// Clone URL that was attempted.
        url: String,
        /// Git standard error, trimmed.
        message: String,
    },
}

impl fmt::Display for RepoRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dirs(error) => error.fmt(f),
            Self::Core(error) => error.fmt(f),
            Self::Invalid(message) => write!(f, "invalid repository registry input: {message}"),
            Self::Io { path, message } => write!(f, "cannot access {path}: {message}"),
            Self::RefusedNonEmpty { path } => write!(
                f,
                "refusing to overwrite the non-empty local tree at {path}; move it aside or pick another target"
            ),
            Self::CloneFailed { url, message } => {
                write!(f, "cloning {url} failed: {message}")
            }
        }
    }
}

impl std::error::Error for RepoRegistryError {}

impl From<DirsError> for RepoRegistryError {
    fn from(error: DirsError) -> Self {
        Self::Dirs(error)
    }
}

impl From<RegistryError> for RepoRegistryError {
    fn from(error: RegistryError) -> Self {
        Self::Core(error)
    }
}

fn io_error(path: &Path, message: String) -> RepoRegistryError {
    RepoRegistryError::Io {
        path: path.display().to_string(),
        message,
    }
}
