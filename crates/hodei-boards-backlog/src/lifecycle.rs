//! Draft and task lifecycle: promote, demote, archive, restore and delete.
//!
//! Moves between folders preserve the record bytes except for the lifecycle
//! stamp lines recording the move (or its preserving document representation),
//! release or reserve IDs exactly like the pinned oracle at the
//! local working copy, and clean dependencies/references that would otherwise
//! rebind to a reused task ID.
//!
//! The implementation is split by reason to change into private
//! submodules: `archive` (moving task and draft files into the archive
//! without rewriting them), `restore` (moving an archived task back to
//! the board), `draft` (draft identity, resolution and listing, plus
//! promote, edit and create) and `reference_patch` (collecting, locking
//! and rewriting the records that link to a vacated task ID). This module
//! keeps the public facade: the shared types and errors, the record
//! moves, and the delete/demote coordination that sequences a state
//! change with its reference cleanup, and it re-exports the submodule
//! items at their original paths.

mod archive;
mod draft;
mod impact;
mod reference_patch;
mod restore;

#[cfg(test)]
mod tests;

use std::fmt;
use std::fs;
use std::path::Path;

use crate::config::ConfigNumber;
use crate::locks::{
    acquire_content_record_lock, acquire_create_lock, acquire_task_lock,
    ensure_session_checkout_current, utc_now_timestamp, ContentRecordLockGuard, LockError,
};
use crate::mutate::{
    build_document, collect_unknown_frontmatter, occupied_task_records, sanitize_filename,
    split_document, task_prefix, validate_merged_owned_fields, validate_owned_yaml_fields,
    validate_preserved_yaml, write_new_file_owned, MutationError,
};
use crate::project::ProjectContext;
use crate::task::{canonical_task_id, Task, TaskError};

use draft::allocate_draft_id;
use reference_patch::{
    apply_vacated_cleanup, direct_subtasks, is_exact_task_reference, prepare_vacated_cleanup,
    without_vacated_links,
};

pub use archive::{archive_draft, archive_task};
pub use draft::{
    create_draft, edit_draft, healthy_drafts, list_drafts, promote_draft, resolve_draft_path,
    view_draft,
};
pub use impact::{
    delete_decision_confirmed, delete_document_confirmed, delete_task_confirmed, inspect_lifecycle,
    remove_milestone_confirmed, DeleteConfirmation, IdPolicy, LifecycleAction, LifecycleImpact,
    LifecycleKind, LinkPolicy, ReservationInfo,
};
pub use restore::restore_task;

/// Hint appended to local task lookup failures.
pub const LOCAL_TASK_LOOKUP_HINT: &str =
    "Task lookups read only the local working copy; use 'backlog browser' to see tasks from other branches.";

/// Outcome of deleting or demoting a task that vacated its ID.
#[derive(Debug, Clone)]
pub struct VacatedOutcome {
    /// Canonical ID of the vacated task.
    pub task_id: String,
    /// IDs of tasks and drafts whose references were removed, in reporting order.
    pub cleaned_task_ids: Vec<String>,
}

/// Typed failures of the draft and task lifecycle.
#[derive(Debug, Clone)]
pub enum LifecycleError {
    /// No task in the working copy claims the requested ID.
    TaskNotFound {
        /// Requested identifier.
        id: String,
    },
    /// No draft in the drafts folder claims the requested ID.
    DraftNotFound {
        /// Requested identifier.
        id: String,
    },
    /// More than one draft file claims the identifier.
    AmbiguousDraft {
        /// Canonical identifier shown in the message.
        id: String,
        /// Conflicting file names.
        candidates: Vec<String>,
    },
    /// An edit targeted an archived task, which is read-only.
    ArchivedReadOnly {
        /// Canonical task identifier.
        id: String,
    },
    /// Delete or restore targeted a task that is not archived.
    NotArchived {
        /// Canonical task identifier.
        id: String,
        /// Operation name that refused.
        operation: &'static str,
    },
    /// Delete was refused because subtasks still exist as tasks or drafts.
    HasSubtasks {
        /// Canonical task identifier.
        id: String,
        /// Direct subtask identifiers.
        subtasks: Vec<String>,
    },
    /// A folder move found a file already at the destination name.
    FileExists {
        /// Canonical task identifier.
        id: String,
        /// Operation name that refused.
        operation: &'static str,
        /// Destination file name.
        file_name: String,
    },
    /// Input failed validation.
    Validation(String),
    /// Draft file could not be parsed.
    DraftUnreadable {
        /// File name.
        file_name: String,
    },
    /// Draft frontmatter identity does not agree with its file name.
    DraftIdentity {
        /// File name.
        file_name: String,
        /// Frontmatter identifier.
        frontmatter_id: String,
        /// Filename-derived identifier.
        filename_id: String,
    },
    /// A mutation failed after earlier effects had already been applied.
    Applied {
        /// Message naming the effects already applied.
        message: String,
    },
    /// Irreversible delete was refused because target/effect confirmation was missing or invalid, or a policy blocker applied.
    ConfirmationRequired {
        /// Record kind.
        kind: String,
        /// Canonical record identifier.
        id: String,
        /// Specific refusal reason.
        reason: String,
        /// Real policy summary shown to the caller.
        policy_summary: String,
    },
    /// Wrapped task mutation error.
    Mutation(MutationError),
    /// Lock operation failed.
    Lock(LockError),
    /// Filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error text.
        message: String,
    },
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TaskNotFound { id } => write!(f, "Task {id} not found. {LOCAL_TASK_LOOKUP_HINT}"),
            Self::DraftNotFound { id } => write!(f, "Draft {id} not found."),
            Self::AmbiguousDraft { id, candidates } => {
                let mut sorted = candidates.clone();
                sorted.sort();
                writeln!(
                    f,
                    "Draft ID {id} is ambiguous; {} files match:",
                    sorted.len()
                )?;
                for candidate in &sorted {
                    writeln!(f, "  - {candidate}")?;
                }
                f.write_str("Rename one file to a distinct numeric id, then make its frontmatter agree.")
            }
            Self::ArchivedReadOnly { id } => write!(
                f,
                "Task {id} is archived. Archived tasks are read-only. Restore it to the board first: backlog task restore {id}"
            ),
            Self::NotArchived { id, operation } => {
                if *operation == "delete" {
                    write!(
                        f,
                        "Task {id} is not archived. A task must be archived before it can be deleted."
                    )
                } else {
                    write!(f, "Task {id} is not archived. It is already on the board.")
                }
            }
            Self::HasSubtasks { id, subtasks } => write!(
                f,
                "Task {id} cannot be deleted while its subtasks exist: {}.",
                subtasks.join(", ")
            ),
            Self::FileExists {
                id,
                operation,
                file_name,
            } => {
                if *operation == "archive" {
                    write!(
                        f,
                        "Task {id} cannot be archived: the archive already has a file named {file_name}."
                    )
                } else {
                    write!(
                        f,
                        "Task {id} cannot be restored: the board already has a file named {file_name}."
                    )
                }
            }
            Self::Validation(message) | Self::Applied { message } => f.write_str(message),
            Self::ConfirmationRequired {
                kind,
                id,
                reason,
                policy_summary,
            } => write!(
                f,
                "Delete blocked for {kind} {id}: {reason} Policy: {policy_summary}"
            ),
            Self::DraftUnreadable { file_name } => write!(
                f,
                "Draft file {file_name} could not be parsed. Repair or remove the file, then rerun the edit."
            ),
            Self::DraftIdentity {
                file_name,
                frontmatter_id,
                filename_id,
            } => write!(
                f,
                "Draft file {file_name} declares frontmatter id {frontmatter_id}, which does not match its filename id {filename_id}. Fix the frontmatter id or rename the file so they agree, then rerun the edit."
            ),
            Self::Mutation(error) => error.fmt(f),
            Self::Lock(error) => error.fmt(f),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for LifecycleError {}

impl From<MutationError> for LifecycleError {
    fn from(error: MutationError) -> Self {
        Self::Mutation(error)
    }
}

impl From<LockError> for LifecycleError {
    fn from(error: LockError) -> Self {
        Self::Lock(error)
    }
}

impl From<TaskError> for LifecycleError {
    fn from(error: TaskError) -> Self {
        Self::Mutation(MutationError::from(error))
    }
}

fn io_error(path: &Path, error: std::io::Error) -> LifecycleError {
    LifecycleError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

fn acquire_draft_record_lock(
    project: &ProjectContext,
    canonical_id: &str,
) -> Result<ContentRecordLockGuard, LifecycleError> {
    // Revalidate the pinned checkout before creating any lock in
    // this tree (HDB-69): a session whose branch changed refuses
    // here, before the draft lock directory exists in the wrong
    // checkout. Covers archive, promote (before its transient task
    // creation) and the vacated-reference cleanup draft guards.
    ensure_session_checkout_current(project)?;
    Ok(acquire_content_record_lock(
        &project.backlog_path,
        "draft",
        canonical_id,
    )?)
}

fn config_task_prefix(project: &ProjectContext) -> String {
    task_prefix(&project.config)
}

fn zero_padding(project: &ProjectContext) -> Option<u32> {
    project
        .config
        .zero_padded_ids
        .and_then(|value| match value {
            ConfigNumber::Int(digits) if digits > 0 => u32::try_from(digits).ok(),
            _ => None,
        })
}

fn resolve_task_record<'a>(
    tasks: &'a [Task],
    requested: &str,
    project: &ProjectContext,
) -> Result<&'a Task, LifecycleError> {
    let prefix = config_task_prefix(project);
    match crate::mutate::resolve_task_strict(tasks, requested, &prefix) {
        crate::mutate::TaskResolution::Found(task) => Ok(task),
        crate::mutate::TaskResolution::Ambiguous(items) => {
            Err(LifecycleError::Mutation(MutationError::Ambiguous {
                id: canonical_task_id(requested, &prefix),
                candidates: items
                    .iter()
                    .filter_map(|task| task.file_path.as_ref())
                    .map(|path| path.display().to_string())
                    .collect(),
            }))
        }
        crate::mutate::TaskResolution::Invalid | crate::mutate::TaskResolution::NotFound => {
            Err(LifecycleError::TaskNotFound {
                id: requested.to_string(),
            })
        }
    }
}

/// Resolves a task against the active and archived working copy.
pub fn find_task(project: &ProjectContext, requested: &str) -> Result<Task, LifecycleError> {
    let tasks = occupied_task_records(project)?;
    Ok(resolve_task_record(&tasks, requested, project)?.clone())
}

/// Permanently removes an archived task, cleaning links to its released ID first.
pub fn delete_task(
    project: &ProjectContext,
    requested: &str,
) -> Result<VacatedOutcome, LifecycleError> {
    delete_task_with(project, requested, &|| {})
}

fn delete_task_with(
    project: &ProjectContext,
    requested: &str,
    before_cleanup: &dyn Fn(),
) -> Result<VacatedOutcome, LifecycleError> {
    let initial = find_task(project, requested)?;
    if !initial.archived {
        return Err(LifecycleError::NotArchived {
            id: initial.id,
            operation: "delete",
        });
    }
    let path = initial
        .file_path
        .clone()
        .ok_or_else(|| LifecycleError::Io {
            path: "<unknown>".to_string(),
            message: "archived task has no file path".to_string(),
        })?;
    let guard = acquire_task_lock(project, &initial.id, &path)?;
    let create_guard = acquire_create_lock(project)?;
    let current = find_task(project, &initial.id)?;
    if !current.archived {
        return Err(LifecycleError::NotArchived {
            id: current.id,
            operation: "delete",
        });
    }
    let current_path = current
        .file_path
        .clone()
        .ok_or_else(|| LifecycleError::Io {
            path: "<unknown>".to_string(),
            message: "archived task has no file path".to_string(),
        })?;
    let prefix = config_task_prefix(project);
    let held = prepare_vacated_cleanup(project, &current.id, &prefix)?;
    let tasks = occupied_task_records(project)?;
    let drafts = healthy_drafts(project)?;
    let subtasks = direct_subtasks(&current, &tasks, &drafts, &prefix);
    if !subtasks.is_empty() {
        return Err(LifecycleError::HasSubtasks {
            id: current.id,
            subtasks,
        });
    }
    let ensure_current_owned = || -> Result<(), LockError> {
        guard.ensure_owned()?;
        create_guard.ensure_owned()?;
        Ok(())
    };
    ensure_current_owned()?;
    before_cleanup();
    let cleaned = apply_vacated_cleanup(project, &held, &current.id, &prefix)?;
    let cleaned_note = || {
        if cleaned.is_empty() {
            "no reference was changed".to_string()
        } else {
            format!(
                "references were already removed from {}",
                cleaned.join(", ")
            )
        }
    };
    // Re-check the current task and create locks before removing the only
    // copy, so a reclaimed lock never deletes or rewrites under a foreign owner.
    if let Err(error) = ensure_current_owned() {
        return Err(LifecycleError::Applied {
            message: format!(
                "Deleting task {} failed: {error}; {}.",
                current.id,
                cleaned_note()
            ),
        });
    }
    if let Err(error) = fs::remove_file(&current_path) {
        return Err(LifecycleError::Applied {
            message: format!(
                "Deleting task {} failed: {error}; {}.",
                current.id,
                cleaned_note()
            ),
        });
    }
    Ok(VacatedOutcome {
        task_id: current.id,
        cleaned_task_ids: cleaned,
    })
}

/// Moves an active task to the drafts folder under a fresh draft ID, releasing its task ID.
pub fn demote_task(
    project: &ProjectContext,
    requested: &str,
) -> Result<VacatedOutcome, LifecycleError> {
    demote_task_with(project, requested, &|| {}, false)
}

/// Demotes a task into a draft with the draft status and timestamp, as the MCP edit does.
pub fn demote_task_as_draft(
    project: &ProjectContext,
    requested: &str,
) -> Result<VacatedOutcome, LifecycleError> {
    demote_task_with(project, requested, &|| {}, true)
}

fn demote_task_with(
    project: &ProjectContext,
    requested: &str,
    after_guard_check: &dyn Fn(),
    mark_draft: bool,
) -> Result<VacatedOutcome, LifecycleError> {
    let initial = find_task(project, requested)?;
    if initial.archived {
        return Err(LifecycleError::ArchivedReadOnly { id: initial.id });
    }
    let path = initial
        .file_path
        .clone()
        .ok_or_else(|| LifecycleError::Io {
            path: "<unknown>".to_string(),
            message: "task has no file path".to_string(),
        })?;
    let guard = acquire_task_lock(project, &initial.id, &path)?;
    let create_guard = acquire_create_lock(project)?;
    let current = find_task(project, &initial.id)?;
    if current.archived {
        return Err(LifecycleError::ArchivedReadOnly { id: current.id });
    }
    let from = current
        .file_path
        .clone()
        .ok_or_else(|| LifecycleError::Io {
            path: "<unknown>".to_string(),
            message: "task has no file path".to_string(),
        })?;
    guard.ensure_owned()?;
    create_guard.ensure_owned()?;
    after_guard_check();

    let prefix = config_task_prefix(project);
    let held = prepare_vacated_cleanup(project, &current.id, &prefix)?;
    let draft_id = allocate_draft_id(project)?;
    let mut demoted = current.clone();
    demoted.id = draft_id.clone();
    if mark_draft {
        demoted.status = "Draft".to_string();
        if current.status != "Draft" {
            demoted.updated_date = Some(utc_now_timestamp());
        }
        // Leaving the terminal status retires the completion stamp, as
        // in the shared edit path.
        crate::task::apply_completion_transition(
            &mut demoted,
            &current.status,
            &project.config,
            &utc_now_timestamp(),
        );
    }
    // The record keeps its own links under a new draft identity: drop references
    // to the task ID it is vacating before writing the draft.
    if let Some(sanitized) = without_vacated_links(&demoted, &current.id, &prefix) {
        demoted = sanitized;
    }
    let content = fs::read_to_string(&from).map_err(|error| io_error(&from, error))?;
    let document =
        rewrite_identity_document(&content, &demoted, &["id", "dependencies", "references"])?;
    let draft_file = project.drafts_dir().join(format!(
        "{} - {}.md",
        draft_id.to_lowercase(),
        sanitize_filename(&demoted.title)
    ));
    if let Some(parent) = draft_file.parent() {
        fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
    }
    // The create lock proves no other writer allocated the same draft ID:
    // if it was reclaimed, the freshly created draft is removed before failing.
    let verify_create_owner = || create_guard.ensure_owned().map_err(MutationError::Lock);
    write_new_file_owned(&draft_file, &document, &verify_create_owner)?;
    if let Err(error) = guard.ensure_owned() {
        let note = match rollback_created_file(&draft_file, &document) {
            Ok(()) => "the new draft copy was rolled back".to_string(),
            Err(rollback_error) => format!(
                "the new draft copy {} could not be rolled back: {rollback_error}",
                draft_file.display()
            ),
        };
        return Err(LifecycleError::Applied {
            message: format!("Demoting task {} failed: {error}; {note}.", current.id),
        });
    }
    if let Err(error) = fs::remove_file(&from) {
        let note = match rollback_created_file(&draft_file, &document) {
            Ok(()) => "the new draft copy was rolled back".to_string(),
            Err(rollback_error) => format!(
                "the new draft copy {} could not be rolled back: {rollback_error}",
                draft_file.display()
            ),
        };
        return Err(LifecycleError::Applied {
            message: format!("Demoting task {} failed: {error}; {note}.", current.id),
        });
    }
    let cleaned = match apply_vacated_cleanup(project, &held, &current.id, &prefix) {
        Ok(cleaned) => cleaned,
        Err(error) => {
            return Err(LifecycleError::Applied {
                message: format!(
                    "Task {} was demoted to {}, but cleaning references failed: {error}",
                    current.id, draft_id
                ),
            });
        }
    };
    let ensure_remaining_owned = || -> Result<(), LockError> {
        guard.ensure_owned()?;
        create_guard.ensure_owned()?;
        Ok(())
    };
    if let Err(error) = ensure_remaining_owned() {
        let cleaned_note = if cleaned.is_empty() {
            "no reference was changed".to_string()
        } else {
            format!(
                "references were already removed from {}",
                cleaned.join(", ")
            )
        };
        return Err(LifecycleError::Applied {
            message: format!(
                "Task {} was demoted to {}, but ownership was lost: {error}; {cleaned_note}.",
                current.id, draft_id
            ),
        });
    }
    Ok(VacatedOutcome {
        task_id: current.id,
        cleaned_task_ids: cleaned,
    })
}

/// Moves a record to another folder of the corpus.
///
/// The destination folder is created when the corpus does not have it, the
/// target is never replaced, and the held locks must still own the move when
/// it completes.
pub(crate) fn move_record(
    from: &Path,
    to: &Path,
    conflict: impl FnOnce() -> LifecycleError,
    verify_owner: &dyn Fn() -> Result<(), LifecycleError>,
) -> Result<(), LifecycleError> {
    if fs::symlink_metadata(to).is_ok() {
        return Err(conflict());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
    }
    match move_and_verify_owner(from, to, verify_owner) {
        Ok(()) => Ok(()),
        Err(LifecycleError::Mutation(MutationError::Validation(message)))
            if message.contains("another file already exists") =>
        {
            Err(conflict())
        }
        Err(error) => Err(error),
    }
}

/// Moves a record and proves the held locks still own the move, rolling the
/// move back atomically when ownership was lost; a failed rollback names the
/// path that already changed so no false success is returned.
fn move_and_verify_owner(
    from: &Path,
    to: &Path,
    verify_owner: &dyn Fn() -> Result<(), LifecycleError>,
) -> Result<(), LifecycleError> {
    verify_owner()?;
    crate::mutate::move_to_new_path(from, to)?;
    if let Err(error) = verify_owner() {
        return match crate::mutate::move_to_new_path(to, from) {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(LifecycleError::Applied {
                message: format!(
                    "Record was moved from {} to {} but ownership was lost ({error}) and the move could not be rolled back ({rollback_error}).",
                    from.display(),
                    to.display()
                ),
            }),
        };
    }
    Ok(())
}

/// Removes a file this call just created only when it still holds the exact
/// bytes it wrote; any foreign replacement is left in place and reported.
fn rollback_created_file(path: &Path, content: &str) -> Result<(), String> {
    match fs::read(path) {
        Ok(bytes) if bytes == content.as_bytes() => {
            fs::remove_file(path).map_err(|error| error.to_string())
        }
        Ok(_) => {
            Err("the file no longer matches the created content and was left in place".to_string())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

/// Applies lifecycle stamp lines to a document's frontmatter in place.
///
/// Only the stamp lines change: every other byte (unknown fields, body,
/// line endings outside the edited lines) is preserved, so archiving or
/// restoring a record never rewrites its content beyond recording the
/// transition. A `Some` stamp replaces or inserts its `<key>` and
/// `<key>_origin` lines; a `None` stamp removes them. Documents without
/// frontmatter cannot carry a stamp and refuse.
fn apply_lifecycle_stamps(
    content: &str,
    stamps: &[(&str, Option<&crate::task::LifecycleStamp>)],
) -> Result<String, LifecycleError> {
    let split = split_document(content).ok_or_else(|| {
        LifecycleError::Validation("Cannot update record without YAML frontmatter.".to_string())
    })?;
    let eol = split.eol;
    let mut lines: Vec<String> = split
        .header
        .split_inclusive('\n')
        .map(|line| line.trim_end_matches(['\r', '\n']).to_string())
        .collect();
    let mut entries: Vec<(String, Option<String>)> = Vec::new();
    for (key, stamp) in stamps {
        match stamp {
            Some(stamp) => {
                entries.push((key.to_string(), Some(stamp.at.clone())));
                entries.push((
                    format!("{key}_origin"),
                    Some(stamp.origin.as_str().to_string()),
                ));
            }
            None => {
                entries.push((key.to_string(), None));
                entries.push((format!("{key}_origin"), None));
            }
        }
    }
    for (key, value) in &entries {
        let found = lines.iter().position(|line| {
            crate::mutate::top_level_key_of(line).as_deref() == Some(key.as_str())
        });
        match (found, value) {
            (Some(index), Some(value)) => {
                lines[index] = format!("{key}: {}", crate::mutate::yaml_scalar(value));
                let mut end = index + 1;
                while end < lines.len()
                    && (lines[end].starts_with(' ') || lines[end].starts_with('\t'))
                {
                    end += 1;
                }
                lines.drain(index + 1..end);
            }
            (Some(index), None) => {
                let mut end = index + 1;
                while end < lines.len()
                    && (lines[end].starts_with(' ') || lines[end].starts_with('\t'))
                {
                    end += 1;
                }
                lines.drain(index..end);
            }
            (None, Some(value)) => {
                lines.push(format!("{key}: {}", crate::mutate::yaml_scalar(value)));
            }
            (None, None) => {}
        }
    }
    let mut out = String::new();
    out.push_str(split.bom);
    out.push_str("---");
    out.push_str(eol);
    for line in &lines {
        out.push_str(line);
        out.push_str(eol);
    }
    out.push_str("---");
    out.push_str(eol);
    out.push_str(split.body);
    Ok(out)
}

/// Stamps a record that was just moved `from -> to`, in place at its new
/// path, rolling the move back when the stamp cannot be written so the
/// corpus never shows an archived record carrying the previous
/// transition's stamp (or none) as if the move had been recorded. The
/// moved record is re-parsed from the stamped document on success.
fn stamp_moved_record(
    from: &Path,
    to: &Path,
    stamps: &[(&str, Option<&crate::task::LifecycleStamp>)],
    verify_owner: &dyn Fn() -> Result<(), LifecycleError>,
) -> Result<Task, LifecycleError> {
    let attempt = || -> Result<Task, LifecycleError> {
        verify_owner()?;
        let bytes = fs::read(to).map_err(|error| io_error(to, error))?;
        let content = String::from_utf8(bytes.clone()).map_err(|error| LifecycleError::Io {
            path: to.display().to_string(),
            message: format!("file is not valid UTF-8: {error}"),
        })?;
        let stamped = apply_lifecycle_stamps(&content, stamps)?;
        if stamped != content {
            let revision = crate::locks::sha256_hex(&bytes);
            let verify = || {
                verify_owner().map_err(|error| MutationError::Io {
                    path: to.display().to_string(),
                    message: error.to_string(),
                })
            };
            let changed = || MutationError::TaskChanged { id: String::new() };
            let spec = crate::mutate::AtomicWrite {
                expected_preimage: &revision,
                verify_owner: &verify,
                changed: &changed,
            };
            crate::mutate::write_document_atomically(to, to, &stamped, &spec)
                .map_err(LifecycleError::from)?;
        }
        let mut task = crate::task::parse_task(&stamped, Some(to))?;
        task.file_path = Some(to.to_path_buf());
        Ok(task)
    };
    match attempt() {
        Ok(task) => Ok(task),
        Err(error) => match crate::mutate::move_to_new_path(to, from) {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(LifecycleError::Applied {
                message: format!(
                    "Record was moved from {} to {} but stamping it failed ({error}) and the move could not be rolled back ({rollback_error}).",
                    from.display(),
                    to.display()
                ),
            }),
        },
    }
}

fn rewrite_identity_document(
    content: &str,
    updated: &Task,
    changed_keys: &[&str],
) -> Result<String, LifecycleError> {
    let split = split_document(content).ok_or_else(|| {
        LifecycleError::Validation("Cannot update record without YAML frontmatter.".to_string())
    })?;
    let eol = split.eol;
    let unknown = collect_unknown_frontmatter(split.header, eol);
    let changed: Vec<String> = changed_keys.iter().map(|key| (*key).to_string()).collect();
    validate_owned_yaml_fields(&updated.id, split.header)?;
    validate_merged_owned_fields(&updated.id, split.header, &unknown)?;
    validate_preserved_yaml(&updated.id, &unknown, &changed)?;
    Ok(build_document(
        updated, split.body, &unknown, eol, split.bom,
    ))
}

/// Helper used by tests and callers to check whether a reference names a task exactly.
#[must_use]
pub fn names_task_exactly(reference: &str, task_id: &str, project: &ProjectContext) -> bool {
    is_exact_task_reference(reference, task_id, &config_task_prefix(project))
}
