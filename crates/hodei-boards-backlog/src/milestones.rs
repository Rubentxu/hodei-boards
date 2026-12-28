//! Milestone files and their planning operations.
//!
//! Milestones are Markdown records under `backlog/milestones` (and
//! `backlog/archive/milestones`) whose file name and frontmatter share one ID.
//! This module parses that representation, resolves task milestone selectors
//! to the stored ID, and applies the add/rename/remove/archive operations with
//! the same task-reference policy as the pinned upstream implementation.
//!
//! The implementation is split by reason to change into private
//! submodules: `parse` (reading milestone files, directory listing and
//! serialization), `dates` (due-date interpretation), `assignment`
//! (selector resolution, alias matching and task-assignment edits) and
//! `lifecycle` (add, rename, remove, archive, restore and the list
//! buckets). This module keeps the public facade: the shared types, the
//! errors and the write coordination every submodule reports through,
//! and it re-exports the submodule items at their original paths.

mod assignment;
mod dates;
mod lifecycle;
mod parse;

#[cfg(test)]
mod tests;

use std::fmt;
use std::path::{Path, PathBuf};

use crate::locks::{sha256_hex, ContentRecordLockGuard, LockError};
use crate::mutate::{write_document_atomically, AtomicWrite, MutationError};

pub use assignment::{
    build_milestone_match_keys, collect_archived_milestone_keys, format_task_id_summary,
    milestone_key, normalize_milestone_name, resolve_milestone_storage_value,
};
pub use lifecycle::{
    add_milestone, archive_milestone, build_milestone_buckets, remove_milestone,
    remove_milestone_filtered, rename_milestone, rename_milestone_filtered, restore_milestone,
};
pub(crate) use parse::milestone_ref_pairs;
pub use parse::{list_active_milestones, list_archived_milestones, render_milestone_document};

/// Typed failures of milestone operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MilestoneError {
    /// User input is not acceptable.
    Validation(String),
    /// The addressed milestone does not exist.
    NotFound(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl fmt::Display for MilestoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(message) | Self::NotFound(message) => f.write_str(message),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for MilestoneError {}

fn io_error(path: &Path, error: std::io::Error) -> MilestoneError {
    MilestoneError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Lock scope of the per-milestone identity lock.
const MILESTONE_LOCK_SCOPE: &str = "milestone";

impl From<LockError> for MilestoneError {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Io { path, message } => MilestoneError::Io { path, message },
            other => MilestoneError::Validation(other.to_string()),
        }
    }
}

impl From<MutationError> for MilestoneError {
    fn from(error: MutationError) -> Self {
        match error {
            MutationError::Io { path, message } => MilestoneError::Io { path, message },
            MutationError::Lock(error) => error.into(),
            other => MilestoneError::Validation(other.to_string()),
        }
    }
}

/// Ownership check shared by every milestone write.
///
/// The write only commits while the milestone identity lock is still owned by
/// this process, so a writer whose lock was reclaimed fails closed instead of
/// overwriting a confirmed update.
fn milestone_owner_check(
    guard: Option<&ContentRecordLockGuard>,
) -> impl Fn() -> Result<(), MutationError> + '_ {
    move || {
        if let Some(guard) = guard {
            guard.ensure_owned().map_err(MutationError::Lock)?;
        }
        Ok(())
    }
}

/// Reports an atomic write failure against the milestone file the user
/// addressed, instead of the internal temporary path of the exchange.
fn milestone_write_error(path: &Path, error: MutationError) -> MilestoneError {
    match error {
        MutationError::Io { message, .. } => MilestoneError::Io {
            path: path.display().to_string(),
            message,
        },
        MutationError::Lock(error) => error.into(),
        other => MilestoneError::Validation(other.to_string()),
    }
}

/// Restores the original milestone content after a failed rename.
///
/// The rollback uses the same atomic exchange as the commit, so the record
/// keeps its original bytes and never lands truncated.
fn restore_milestone_content(
    source_path: &Path,
    target_path: &Path,
    original_content: &str,
    written_content: &str,
    verify_owner: &dyn Fn() -> Result<(), MutationError>,
    id: &str,
) -> Result<(), MutationError> {
    let written_preimage = sha256_hex(written_content.as_bytes());
    let changed = || MutationError::Validation(milestone_changed_message(id));
    let spec = AtomicWrite {
        expected_preimage: &written_preimage,
        verify_owner,
        changed: &changed,
    };
    write_document_atomically(target_path, source_path, original_content, &spec)
}

/// Message reported when the milestone file changed between the read and the
/// committed write.
fn milestone_changed_message(id: &str) -> String {
    format!(
        "Milestone {id} changed on disk before the write was committed; retry to apply the change."
    )
}

/// A milestone record read from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Milestone {
    /// Canonical identifier (for example m-0).
    pub id: String,
    /// Display title stored in frontmatter.
    pub title: String,
    /// Normalized day-only due date.
    pub due_date: Option<String>,
    /// Trimmed Description section body.
    pub description: String,
    /// Trimmed Markdown body after frontmatter.
    pub raw_content: String,
    /// File name inside the milestones directory.
    pub file_name: String,
    /// Absolute path of the milestone file.
    pub file_path: PathBuf,
    /// Whether the record lives in archive/milestones.
    pub archived: bool,
}

/// Task-reference policy used when a milestone is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskHandling {
    /// Clear the milestone from matching tasks.
    Clear,
    /// Keep task values unchanged.
    Keep,
    /// Point matching tasks at another active milestone.
    Reassign,
}

/// Due-date update requested by a milestone rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DueDateChange {
    /// Keep the current due date.
    Keep,
    /// Clear the due date.
    Clear,
    /// Set the due date to the provided value.
    Set(String),
}

/// Options for renaming a milestone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameMilestoneOptions {
    /// Update local task references; defaults to true.
    pub update_tasks: bool,
    /// Due-date policy.
    pub due_date: DueDateChange,
}

/// Observable result of a milestone rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameOutcome {
    /// Title before the rename.
    pub previous_title: String,
    /// Title after the rename.
    pub title: String,
    /// Milestone ID (unchanged).
    pub id: String,
    /// Whether the title changed.
    pub title_changed: bool,
    /// Whether the due date changed.
    pub due_date_changed: bool,
    /// Resulting due date.
    pub due_date: Option<String>,
    /// Matching task IDs updated.
    pub updated_task_ids: Vec<String>,
    /// Whether task updating was requested for a title change.
    pub updated_tasks: bool,
    /// Source file path.
    pub source_path: PathBuf,
    /// Target file path.
    pub target_path: PathBuf,
    /// Text printed for an unchanged rename.
    pub unchanged_message: Option<String>,
}

/// Observable result of a milestone removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveOutcome {
    /// Removed milestone title.
    pub title: String,
    /// Removed milestone ID.
    pub id: String,
    /// Applied task handling.
    pub handling: TaskHandling,
    /// Target milestone title when reassigning.
    pub reassign_title: Option<String>,
    /// Target milestone ID when reassigning.
    pub reassign_id: Option<String>,
    /// Matching task IDs updated.
    pub updated_task_ids: Vec<String>,
}

/// Observable result of archiving a milestone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveOutcome {
    /// Archived milestone title.
    pub title: String,
    /// Archived milestone ID.
    pub id: String,
    /// Milestone snapshot as it was archived.
    pub milestone: Milestone,
}

/// Observable result of restoring an archived milestone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Restored milestone title.
    pub title: String,
    /// Restored milestone ID.
    pub id: String,
    /// Milestone snapshot as it was restored.
    pub milestone: Milestone,
}

/// One milestone bucket for \`milestone list\`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MilestoneBucket {
    /// Bucket milestone ID (None for tasks without milestone).
    pub id: Option<String>,
    /// Display label (entity title or ID).
    pub label: String,
    /// Whether this bucket collects tasks without a milestone.
    pub is_no_milestone: bool,
    /// Whether all tasks in the bucket are terminal.
    pub is_completed: bool,
    /// Number of terminal tasks.
    pub done_count: usize,
    /// Number of tasks in the bucket.
    pub total: usize,
    /// Due date shown for the milestone entity.
    pub due_date: Option<String>,
}
