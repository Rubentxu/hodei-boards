//! Draft and task lifecycle: promote, demote, archive, restore and delete.
//!
//! Moves between folders preserve the record bytes (or its preserving document
//! representation), release or reserve IDs exactly like the pinned oracle at the
//! local working copy, and clean dependencies/references that would otherwise
//! rebind to a reused task ID.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::ConfigNumber;
use crate::locks::{
    acquire_content_record_lock, acquire_create_lock, acquire_task_lock,
    ensure_session_checkout_current, sha256_hex, utc_now_timestamp, ContentRecordLockGuard,
    LockError, TaskLockGuard,
};
use crate::mutate::{
    build_document, collect_unknown_frontmatter, extract_task_id_from_filename,
    generate_next_task_id, occupied_ids, occupied_task_records, sanitize_filename, split_document,
    task_prefix, validate_merged_owned_fields, validate_owned_yaml_fields, validate_preserved_yaml,
    write_document_atomically, write_new_file_owned, AtomicWrite, CreateTaskInput, MutationError,
};
use crate::project::ProjectContext;
use crate::task::{
    canonical_task_id, compare_task_ids, extract_any_prefix, parse_task, task_ids_equal, Task,
    TaskError,
};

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

/// Moves an active task file into the archive folder without rewriting its bytes.
///
/// The ID stays reserved and no other record is changed.
pub fn archive_task(project: &ProjectContext, requested: &str) -> Result<Task, LifecycleError> {
    archive_task_with(project, requested, &|| {})
}

fn archive_task_with(
    project: &ProjectContext,
    requested: &str,
    before_move: &dyn Fn(),
) -> Result<Task, LifecycleError> {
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
    let mut current = find_task(project, &initial.id)?;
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
    let file_name = from
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    let target = project.archived_tasks_dir().join(&file_name);
    let verify_owner = || -> Result<(), LifecycleError> {
        guard.ensure_owned()?;
        create_guard.ensure_owned()?;
        Ok(())
    };
    verify_owner()?;
    before_move();
    move_record(
        &from,
        &target,
        || LifecycleError::FileExists {
            id: current.id.clone(),
            operation: "archive",
            file_name: file_name.clone(),
        },
        &verify_owner,
    )?;
    current.file_path = Some(target);
    current.archived = true;
    Ok(current)
}

/// Moves an archived task file back to the board folder without rewriting its bytes.
pub fn restore_task(project: &ProjectContext, requested: &str) -> Result<Task, LifecycleError> {
    restore_task_with(project, requested, &|| {})
}

fn restore_task_with(
    project: &ProjectContext,
    requested: &str,
    before_move: &dyn Fn(),
) -> Result<Task, LifecycleError> {
    let initial = find_task(project, requested)?;
    if !initial.archived {
        return Err(LifecycleError::NotArchived {
            id: initial.id,
            operation: "restore",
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
    let mut current = find_task(project, &initial.id)?;
    if !current.archived {
        return Err(LifecycleError::NotArchived {
            id: current.id,
            operation: "restore",
        });
    }
    let from = current
        .file_path
        .clone()
        .ok_or_else(|| LifecycleError::Io {
            path: "<unknown>".to_string(),
            message: "archived task has no file path".to_string(),
        })?;
    let file_name = from
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    let target = project.tasks_dir().join(&file_name);
    let verify_owner = || -> Result<(), LifecycleError> {
        guard.ensure_owned()?;
        create_guard.ensure_owned()?;
        Ok(())
    };
    verify_owner()?;
    before_move();
    move_record(
        &from,
        &target,
        || LifecycleError::FileExists {
            id: current.id.clone(),
            operation: "restore",
            file_name: file_name.clone(),
        },
        &verify_owner,
    )?;
    current.file_path = Some(target);
    current.archived = false;
    Ok(current)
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

fn allocate_draft_id(project: &ProjectContext) -> Result<String, LifecycleError> {
    let occupied = occupied_draft_ids_for_lifecycle(project)?;
    Ok(generate_next_task_id(
        &occupied,
        "draft",
        zero_padding(project),
        None,
    ))
}

fn occupied_draft_ids_for_lifecycle(
    project: &ProjectContext,
) -> Result<Vec<String>, LifecycleError> {
    let mut ids: Vec<String> = Vec::new();
    for (path, _filename_id) in draft_files(project)? {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if let Some(id) = extract_task_id_from_filename(name) {
            if id
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("draft-"))
            {
                ids.push(id);
            }
        }
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(task) = parse_task(&content, Some(&path)) {
                if !task.id.trim().is_empty() {
                    ids.push(task.id.trim().to_string());
                }
            }
        }
    }
    Ok(ids)
}

fn draft_files(project: &ProjectContext) -> Result<Vec<(PathBuf, String)>, LifecycleError> {
    let directory = project.drafts_dir();
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error(&directory, error)),
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_string();
        if !name
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("draft-"))
        {
            continue;
        }
        let Some(id) = extract_task_id_from_filename(&name) else {
            continue;
        };
        if !id
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("draft-"))
        {
            continue;
        }
        out.push((path, id));
    }
    Ok(out)
}

fn draft_body(id: &str) -> String {
    let trimmed = id.trim();
    let dash = trimmed.find('-');
    match dash {
        Some(index)
            if trimmed[..index].eq_ignore_ascii_case("draft")
                && trimmed[index + 1..]
                    .chars()
                    .all(|ch| ch.is_ascii_digit() || ch == '.') =>
        {
            trimmed[index + 1..].to_string()
        }
        _ => trimmed.to_string(),
    }
}

fn canonical_draft_body(body: &str) -> String {
    body.split('.')
        .map(|segment| {
            let trimmed = segment.trim_start_matches('0');
            if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn draft_ids_match_loose(input: &str, filename_id: &str) -> bool {
    let left = draft_body(input);
    let right = draft_body(filename_id);
    !left.is_empty()
        && !right.is_empty()
        && canonical_draft_body(&left) == canonical_draft_body(&right)
}

fn draft_filename_matches_id(name: &str, filename_id: &str) -> bool {
    let stem = name.strip_suffix(".md").unwrap_or(name);
    let id_part = stem.split(" - ").next().unwrap_or(stem);
    id_part.eq_ignore_ascii_case(filename_id)
}

fn canon_draft_id_from_filename(filename_id: &str) -> String {
    format!("DRAFT-{}", draft_body(filename_id))
}

/// Resolves a draft argument selecting the file by filename binding, failing closed on ambiguity.
pub fn resolve_draft_path(
    project: &ProjectContext,
    requested: &str,
) -> Result<Option<(PathBuf, String)>, LifecycleError> {
    let files = draft_files(project)?;
    let normalized = format!("draft-{}", draft_body(requested));
    let mut matches: Vec<(PathBuf, String)> = Vec::new();
    for (path, filename_id) in files {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        let matches_filename = draft_filename_matches_id(name, &normalized);
        let matches_loose = draft_ids_match_loose(requested, &filename_id);
        if matches_filename || matches_loose {
            matches.push((path, filename_id));
        }
    }
    if matches.len() > 1 {
        let candidates: Vec<String> = matches
            .iter()
            .filter_map(|(path, _)| {
                path.file_name()
                    .and_then(|value| value.to_str())
                    .map(str::to_string)
            })
            .collect();
        return Err(LifecycleError::AmbiguousDraft {
            id: canon_draft_id_from_filename(&normalized),
            candidates,
        });
    }
    Ok(matches
        .into_iter()
        .next()
        .map(|(path, id)| (path, canon_draft_id_from_filename(&id))))
}

fn load_draft_loose(path: &Path) -> Result<Option<Task>, LifecycleError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(path, error)),
    };
    match parse_task(&content, Some(path)) {
        Ok(mut task) => {
            task.archived = false;
            Ok(Some(task))
        }
        Err(_) => Ok(None),
    }
}

fn load_draft_strict(path: &Path, filename_id: &str) -> Result<Task, LifecycleError> {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_string();
    let content = fs::read_to_string(path).map_err(|error| io_error(path, error))?;
    let task = parse_task(&content, Some(path)).map_err(|_| LifecycleError::DraftUnreadable {
        file_name: name.clone(),
    })?;
    if !draft_ids_match_loose(&task.id, filename_id) {
        return Err(LifecycleError::DraftIdentity {
            file_name: name,
            frontmatter_id: task.id.clone(),
            filename_id: canon_draft_id_from_filename(filename_id),
        });
    }
    Ok(task)
}

/// Lists healthy drafts in ID order, skipping unreadable or contested files.
pub fn healthy_drafts(
    project: &ProjectContext,
) -> Result<Vec<(PathBuf, String, Task)>, LifecycleError> {
    let files = draft_files(project)?;
    let mut drafts: Vec<(PathBuf, String, Task)> = Vec::new();
    for (path, filename_id) in &files {
        let count = files
            .iter()
            .filter(|(_, other_id)| {
                canonical_draft_body(&draft_body(other_id))
                    == canonical_draft_body(&draft_body(filename_id))
            })
            .count();
        if count > 1 {
            continue;
        }
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(task) = parse_task(&content, Some(path)) else {
            continue;
        };
        if !draft_ids_match_loose(&task.id, filename_id) {
            continue;
        }
        let canonical_id = canon_draft_id_from_filename(filename_id);
        drafts.push((path.clone(), canonical_id, task));
    }
    drafts.sort_by(|left, right| compare_task_ids(&left.1, &right.1));
    Ok(drafts)
}

/// Lists drafts for the read surface (returns an empty list when the corpus cannot be read).
pub fn list_drafts(project: &ProjectContext) -> Vec<Task> {
    let mut drafts: Vec<Task> = Vec::new();
    let Ok(files) = draft_files(project) else {
        return drafts;
    };
    for (path, _) in files {
        let Ok(content) = fs::read_to_string(&path) else {
            return Vec::new();
        };
        let Ok(mut task) = parse_task(&content, Some(&path)) else {
            return Vec::new();
        };
        task.archived = false;
        drafts.push(task);
    }
    drafts.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    drafts
}

/// Resolves one draft for the draft view command.
pub fn view_draft(project: &ProjectContext, requested: &str) -> Result<Task, LifecycleError> {
    let Some((path, _canonical)) = resolve_draft_path(project, requested)? else {
        return Err(LifecycleError::DraftNotFound {
            id: requested.to_string(),
        });
    };
    load_draft_loose(&path)?.ok_or_else(|| LifecycleError::DraftNotFound {
        id: requested.to_string(),
    })
}

/// Archives one draft by moving its file to archive/drafts without rewriting it.
pub fn archive_draft(project: &ProjectContext, requested: &str) -> Result<String, LifecycleError> {
    archive_draft_with(project, requested, &|| {})
}

fn archive_draft_with(
    project: &ProjectContext,
    requested: &str,
    before_move: &dyn Fn(),
) -> Result<String, LifecycleError> {
    let Some((path, canonical_id)) = resolve_draft_path(project, requested)? else {
        return Err(LifecycleError::DraftNotFound {
            id: requested.to_string(),
        });
    };
    let guard = acquire_draft_record_lock(project, &canonical_id)?;
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_string();
    let target = project.archived_drafts_dir().join(&file_name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(LifecycleError::Validation(format!(
            "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
            target.display()
        )));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
    }
    let verify_owner = || -> Result<(), LifecycleError> {
        guard.ensure_owned()?;
        Ok(())
    };
    verify_owner()?;
    before_move();
    move_and_verify_owner(&path, &target, &verify_owner)?;
    Ok(canonical_id)
}

/// Promotes one draft into a task with a fresh task ID, preserving metadata and body.
pub fn promote_draft(project: &ProjectContext, requested: &str) -> Result<Task, LifecycleError> {
    promote_draft_with(project, requested, &|| {})
}

fn promote_draft_with(
    project: &ProjectContext,
    requested: &str,
    after_guard_check: &dyn Fn(),
) -> Result<Task, LifecycleError> {
    let Some((source_path, canonical_id)) = resolve_draft_path(project, requested)? else {
        return Err(LifecycleError::DraftNotFound {
            id: requested.to_string(),
        });
    };
    let guard = acquire_draft_record_lock(project, &canonical_id)?;
    let create_guard = acquire_create_lock(project)?;
    let Some(draft) = load_draft_loose(&source_path)? else {
        return Err(LifecycleError::DraftNotFound {
            id: requested.to_string(),
        });
    };
    guard.ensure_owned()?;
    create_guard.ensure_owned()?;
    after_guard_check();
    let prefix = config_task_prefix(project);
    let occupied = occupied_ids(project)?;
    let parent = draft.parent_task_id.as_deref();
    let new_id = generate_next_task_id(&occupied, &prefix, zero_padding(project), parent);
    let promoted_status =
        if draft.status.trim().is_empty() || draft.status.trim().eq_ignore_ascii_case("draft") {
            project
                .config
                .default_status
                .clone()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| project.config.statuses.first().cloned())
                .unwrap_or_else(|| "To Do".to_string())
        } else {
            draft.status.clone()
        };
    let mut promoted = draft.clone();
    promoted.id = new_id.clone();
    promoted.status = promoted_status;
    promoted.archived = false;
    let content =
        fs::read_to_string(&source_path).map_err(|error| io_error(&source_path, error))?;
    let document = rewrite_identity_document(&content, &promoted, &["id", "status"])?;
    let target = project.tasks_dir().join(format!(
        "{} - {}.md",
        new_id.to_lowercase(),
        sanitize_filename(&promoted.title)
    ));
    if let Some(parent_dir) = target.parent() {
        fs::create_dir_all(parent_dir).map_err(|error| io_error(parent_dir, error))?;
    }
    // The create lock proves no other writer allocated the same task ID:
    // if it was reclaimed, the freshly created task is removed before failing.
    let verify_create_owner = || create_guard.ensure_owned().map_err(MutationError::Lock);
    write_new_file_owned(&target, &document, &verify_create_owner)?;
    let ensure_guards = || -> Result<(), LockError> {
        guard.ensure_owned()?;
        create_guard.ensure_owned()?;
        Ok(())
    };
    if let Err(error) = ensure_guards() {
        let note = match rollback_created_file(&target, &document) {
            Ok(()) => "the new task copy was rolled back".to_string(),
            Err(rollback_error) => format!(
                "the new task copy {} could not be rolled back: {rollback_error}",
                target.display()
            ),
        };
        return Err(LifecycleError::Applied {
            message: format!("Promoting draft {} failed: {error}; {note}.", canonical_id),
        });
    }
    if let Err(error) = fs::remove_file(&source_path) {
        let note = match rollback_created_file(&target, &document) {
            Ok(()) => "the new task copy was rolled back".to_string(),
            Err(rollback_error) => format!(
                "the new task copy {} could not be rolled back: {rollback_error}",
                target.display()
            ),
        };
        return Err(LifecycleError::Applied {
            message: format!("Promoting draft {} failed: {error}; {note}.", canonical_id),
        });
    }
    if let Err(error) = ensure_guards() {
        return Err(LifecycleError::Applied {
            message: format!(
                "Draft {} was promoted to {}, but ownership was lost: {error}; the task copy exists and the draft was removed.",
                canonical_id, new_id
            ),
        });
    }
    promoted.file_path = Some(target);
    Ok(promoted)
}

/// Edits a draft, enforcing that drafts keep status Draft.
pub fn edit_draft(
    project: &ProjectContext,
    requested: &str,
    input: crate::mutate::EditTaskInput,
) -> Result<crate::mutate::MutatedTask, LifecycleError> {
    // Entering the draft edit path revalidates the pinned checkout
    // (HDB-69) before any draft lock or write in this tree.
    ensure_session_checkout_current(project)?;
    let Some((path, canonical_id)) = resolve_draft_path(project, requested)? else {
        return Err(LifecycleError::DraftNotFound {
            id: requested.to_string(),
        });
    };
    let filename_id = path
        .file_name()
        .and_then(|value| value.to_str())
        .and_then(extract_task_id_from_filename)
        .unwrap_or_else(|| canonical_id.to_lowercase());
    let _ = load_draft_strict(&path, &filename_id)?;
    let tasks = occupied_task_records(project)?;
    Ok(crate::mutate::edit_record(
        project,
        canonical_id,
        path,
        tasks,
        input,
        true,
        None,
    )?)
}

/// Creates a draft through the shared create path with status Draft.
pub fn create_draft(
    project: &ProjectContext,
    input: CreateTaskInput,
) -> Result<crate::mutate::MutatedTask, LifecycleError> {
    Ok(crate::mutate::create_task(project, input)?)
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

fn is_exact_task_reference(reference: &str, task_id: &str, prefix: &str) -> bool {
    let trimmed = reference.trim();
    if trimmed.is_empty() {
        return false;
    }
    let task_prefix_value = extract_any_prefix(task_id);
    let reference_prefix = extract_any_prefix(trimmed);
    let (Some(task_prefix_value), Some(reference_prefix)) = (task_prefix_value, reference_prefix)
    else {
        return false;
    };
    if task_prefix_value != reference_prefix {
        return false;
    }
    task_ids_equal(trimmed, task_id, prefix)
}

fn without_vacated_links(task: &Task, vacated_task_id: &str, prefix: &str) -> Option<Task> {
    let dependencies: Vec<String> = task
        .dependencies
        .iter()
        .filter(|dependency| !task_ids_equal(dependency, vacated_task_id, prefix))
        .cloned()
        .collect();
    let references: Vec<String> = task
        .references
        .iter()
        .filter(|reference| !is_exact_task_reference(reference, vacated_task_id, prefix))
        .cloned()
        .collect();
    if dependencies == task.dependencies && references == task.references {
        return None;
    }
    let mut updated = task.clone();
    updated.dependencies = dependencies;
    updated.references = references;
    Some(updated)
}

fn direct_subtasks(
    parent: &Task,
    tasks: &[Task],
    drafts: &[(PathBuf, String, Task)],
    prefix: &str,
) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for task in tasks {
        if task
            .parent_task_id
            .as_deref()
            .is_some_and(|value| task_ids_equal(value, &parent.id, prefix))
        {
            ids.push(task.id.clone());
        }
    }
    for (_, _, draft) in drafts {
        if draft
            .parent_task_id
            .as_deref()
            .is_some_and(|value| task_ids_equal(value, &parent.id, prefix))
        {
            ids.push(draft.id.clone());
        }
    }
    ids.sort_by(|left, right| compare_task_ids(left, right));
    ids
}

#[derive(Debug, Clone)]
struct CleanupCandidate {
    path: PathBuf,
    record_id: String,
    is_draft: bool,
}

struct HeldCleanup {
    candidates: Vec<CleanupCandidate>,
    task_guards: Vec<TaskLockGuard>,
    draft_guards: Vec<ContentRecordLockGuard>,
}

impl HeldCleanup {
    fn ensure_owned(&self) -> Result<(), LockError> {
        for guard in &self.task_guards {
            guard.ensure_owned()?;
        }
        for guard in &self.draft_guards {
            guard.ensure_owned()?;
        }
        Ok(())
    }
}

fn collect_cleanup_candidates(
    project: &ProjectContext,
    vacated_task_id: &str,
    prefix: &str,
) -> Result<Vec<CleanupCandidate>, LifecycleError> {
    let tasks = occupied_task_records(project)?;
    let mut active: Vec<Task> = tasks
        .iter()
        .filter(|task| !task.archived)
        .filter(|task| !task_ids_equal(&task.id, vacated_task_id, prefix))
        .cloned()
        .collect();
    let mut archived: Vec<Task> = tasks
        .iter()
        .filter(|task| task.archived)
        .filter(|task| !task_ids_equal(&task.id, vacated_task_id, prefix))
        .cloned()
        .collect();
    active.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    archived.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    let drafts = healthy_drafts(project)?;
    let mut candidates: Vec<CleanupCandidate> = Vec::new();
    for task in active.iter().chain(archived.iter()) {
        if without_vacated_links(task, vacated_task_id, prefix).is_some() {
            if let Some(path) = &task.file_path {
                candidates.push(CleanupCandidate {
                    path: path.clone(),
                    record_id: task.id.clone(),
                    is_draft: false,
                });
            }
        }
    }
    for (path, canonical_id, draft) in &drafts {
        if without_vacated_links(draft, vacated_task_id, prefix).is_some() {
            candidates.push(CleanupCandidate {
                path: path.clone(),
                record_id: canonical_id.clone(),
                is_draft: true,
            });
        }
    }
    Ok(candidates)
}

fn prepare_vacated_cleanup(
    project: &ProjectContext,
    vacated_task_id: &str,
    prefix: &str,
) -> Result<HeldCleanup, LifecycleError> {
    // A cleanup whose candidates are all drafts takes no guarded
    // task lock, so revalidate the pinned checkout up front
    // (HDB-69) before collecting or locking anything.
    ensure_session_checkout_current(project)?;
    for _attempt in 0..3 {
        let candidates = collect_cleanup_candidates(project, vacated_task_id, prefix)?;
        // Hold every dependent record lock before any write: task locks first,
        // then draft locks, each in stable ID order, matching the oracle lock set.
        let mut task_candidates: Vec<(PathBuf, String)> = candidates
            .iter()
            .filter(|candidate| !candidate.is_draft)
            .map(|candidate| (candidate.path.clone(), candidate.record_id.clone()))
            .collect();
        task_candidates.sort_by(|left, right| compare_task_ids(&left.1, &right.1));
        let mut task_guards: Vec<TaskLockGuard> = Vec::new();
        for (path, record_id) in &task_candidates {
            task_guards.push(acquire_task_lock(project, record_id, path)?);
        }
        let mut draft_ids: Vec<String> = candidates
            .iter()
            .filter(|candidate| candidate.is_draft)
            .map(|candidate| candidate.record_id.clone())
            .collect();
        draft_ids.sort_by(|left, right| compare_task_ids(left, right));
        let mut draft_guards: Vec<ContentRecordLockGuard> = Vec::new();
        for record_id in &draft_ids {
            draft_guards.push(acquire_draft_record_lock(project, record_id)?);
        }
        let refreshed = collect_cleanup_candidates(project, vacated_task_id, prefix)?;
        let stable = refreshed.len() == candidates.len()
            && refreshed
                .iter()
                .zip(candidates.iter())
                .all(|(left, right)| {
                    left.path == right.path
                        && left.record_id == right.record_id
                        && left.is_draft == right.is_draft
                });
        if stable {
            return Ok(HeldCleanup {
                candidates: refreshed,
                task_guards,
                draft_guards,
            });
        }
    }
    Err(LifecycleError::Validation(format!(
        "Could not take a stable set of locks to clean references to {vacated_task_id}. Retry once the tasks and drafts referencing it stop changing."
    )))
}

fn apply_vacated_cleanup(
    project: &ProjectContext,
    held: &HeldCleanup,
    vacated_task_id: &str,
    prefix: &str,
) -> Result<Vec<String>, LifecycleError> {
    apply_vacated_cleanup_with(project, held, vacated_task_id, prefix, &|_| {})
}

fn apply_vacated_cleanup_with(
    project: &ProjectContext,
    held: &HeldCleanup,
    vacated_task_id: &str,
    prefix: &str,
    after_candidate: &dyn Fn(&str),
) -> Result<Vec<String>, LifecycleError> {
    // Every retained dependent lock must still belong to this process before
    // the first rewrite; a reclaimed lock fails closed without touching files.
    held.ensure_owned()?;
    let timestamp = utc_now_timestamp();
    let mut cleaned: Vec<String> = Vec::new();
    let mut applied: Vec<String> = Vec::new();
    for candidate in &held.candidates {
        match rewrite_record_removing_links(
            project,
            held,
            &candidate.path,
            &candidate.record_id,
            candidate.is_draft,
            vacated_task_id,
            prefix,
            &timestamp,
        ) {
            Ok(true) => {
                cleaned.push(candidate.record_id.clone());
                applied.push(candidate.record_id.clone());
                after_candidate(&candidate.record_id);
            }
            Ok(false) => {}
            Err(error) => {
                let note = if applied.is_empty() {
                    "no earlier reference was changed".to_string()
                } else {
                    format!(
                        "references were already removed from {}",
                        applied.join(", ")
                    )
                };
                return Err(LifecycleError::Applied {
                    message: format!(
                        "Cleaning references to {vacated_task_id} failed at {}: {error}; {note}.",
                        candidate.record_id
                    ),
                });
            }
        }
    }
    if let Err(error) = held.ensure_owned() {
        let note = if cleaned.is_empty() {
            "no reference was changed".to_string()
        } else {
            format!(
                "references were already removed from {}",
                cleaned.join(", ")
            )
        };
        return Err(LifecycleError::Applied {
            message: format!("Cleaning references to {vacated_task_id} failed: {error}; {note}."),
        });
    }
    Ok(cleaned)
}

fn rewrite_record_removing_links(
    project: &ProjectContext,
    held: &HeldCleanup,
    path: &Path,
    record_id: &str,
    is_draft: bool,
    vacated_task_id: &str,
    prefix: &str,
    timestamp: &str,
) -> Result<bool, LifecycleError> {
    let content = fs::read_to_string(path).map_err(|error| io_error(path, error))?;
    let task = parse_task(&content, Some(path))?;
    let Some(mut updated) = without_vacated_links(&task, vacated_task_id, prefix) else {
        return Ok(false);
    };
    updated.updated_date = Some(timestamp.to_string());
    let mut changed: Vec<String> = Vec::new();
    if updated.dependencies != task.dependencies {
        changed.push("dependencies".to_string());
    }
    if updated.references != task.references {
        changed.push("references".to_string());
    }
    let split = split_document(&content).ok_or_else(|| {
        LifecycleError::Validation(format!(
            "Cannot rewrite {} without YAML frontmatter.",
            path.display()
        ))
    })?;
    let eol = split.eol;
    let unknown = collect_unknown_frontmatter(split.header, eol);
    validate_owned_yaml_fields(&updated.id, split.header)?;
    validate_merged_owned_fields(&updated.id, split.header, &unknown)?;
    validate_preserved_yaml(&updated.id, &unknown, &changed)?;
    let document = build_document(&updated, split.body, &unknown, eol, split.bom);
    // A draft goes through the same save every draft update uses, which names the
    // file after the draft's ID and title; a legacy filename is therefore renamed.
    let target = if is_draft {
        project.drafts_dir().join(format!(
            "{} - {}.md",
            record_id.to_lowercase(),
            sanitize_filename(&updated.title)
        ))
    } else {
        path.to_path_buf()
    };
    let preimage = sha256_hex(content.as_bytes());
    let verify_owner = || held.ensure_owned().map_err(MutationError::Lock);
    let changed = || MutationError::TaskChanged {
        id: updated.id.clone(),
    };
    let spec = AtomicWrite {
        expected_preimage: &preimage,
        verify_owner: &verify_owner,
        changed: &changed,
    };
    write_document_atomically(path, &target, &document, &spec)?;
    Ok(true)
}

/// Helper used by tests and callers to check whether a reference names a task exactly.
#[must_use]
pub fn names_task_exactly(reference: &str, task_id: &str, project: &ProjectContext) -> bool {
    is_exact_task_reference(reference, task_id, &config_task_prefix(project))
}

#[cfg(test)]
mod fencing_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    const CONFIG: &str = "project_name: \"Lifecycle Fencing Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

    const ARCHIVED_TARGET: &str = "---\nid: TASK-1\ntitle: Target\nstatus: Done\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n";

    const ACTIVE_TARGET: &str = "---\nid: TASK-1\ntitle: Target\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n";

    const DRAFT: &str = "---\nid: DRAFT-1\ntitle: Draft One\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nDraft one.\n";

    fn dependent(id: u32) -> String {
        format!(
            "---\nid: TASK-{id}\ntitle: Dependent {id}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nDependent {id}.\n"
        )
    }

    fn temp_project(tag: &str) -> (PathBuf, ProjectContext) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "hodei-lifecycle-fencing-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        for dir in [
            "backlog/tasks",
            "backlog/drafts",
            "backlog/archive/tasks",
            "backlog/archive/drafts",
        ] {
            fs::create_dir_all(root.join(dir)).expect("create project dir");
        }
        fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
        let project = ProjectContext::open(&root).expect("open project");
        (root, project)
    }

    fn write_fixture(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::write(&path, content).expect("write fixture");
    }

    /// Reclaims a held lock directory the way a stale-lock writer would: the
    /// original directory is captured under a tombstone and a fresh directory
    /// (foreign inode) takes its place.
    fn replace_lock(lock_dir: &Path) {
        let name = lock_dir
            .file_name()
            .and_then(|value| value.to_str())
            .expect("lock name");
        let tombstone = lock_dir.with_file_name(format!("{name}.foreign"));
        let _ = fs::remove_dir_all(&tombstone);
        fs::rename(lock_dir, &tombstone).expect("capture held lock directory");
        fs::create_dir(lock_dir).expect("create foreign lock directory");
    }

    fn markdown_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn delete_fails_closed_when_dependent_lock_is_replaced_before_cleanup() {
        let (root, project) = temp_project("delete-held-lock");
        write_fixture(
            &root,
            "backlog/archive/tasks/task-1 - Target.md",
            ARCHIVED_TARGET,
        );
        write_fixture(
            &root,
            "backlog/tasks/task-2 - Dependent 2.md",
            &dependent(2),
        );
        let dependent_path = root.join("backlog/tasks/task-2 - Dependent 2.md");
        let before = fs::read_to_string(&dependent_path).expect("read dependent");
        let lock_path = root.join("backlog/.locks/task-task-2");
        let result = delete_task_with(&project, "1", &|| replace_lock(&lock_path));
        assert!(
            matches!(result, Err(LifecycleError::Lock(_))),
            "delete must fail closed on lost ownership: {result:?}"
        );
        assert_eq!(
            fs::read_to_string(&dependent_path).expect("read dependent"),
            before,
            "dependent must not be rewritten under a foreign lock"
        );
        assert!(
            root.join("backlog/archive/tasks/task-1 - Target.md")
                .is_file(),
            "target must remain the single valid copy"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_reports_applied_cleanup_when_current_lock_is_lost() {
        let (root, project) = temp_project("delete-current-lock");
        write_fixture(
            &root,
            "backlog/archive/tasks/task-1 - Target.md",
            ARCHIVED_TARGET,
        );
        write_fixture(
            &root,
            "backlog/tasks/task-2 - Dependent 2.md",
            &dependent(2),
        );
        let lock_path = root.join("backlog/.locks/task-task-1");
        let result = delete_task_with(&project, "1", &|| replace_lock(&lock_path));
        let Err(LifecycleError::Applied { message }) = result else {
            panic!("delete must fail closed after losing its own lock: {result:?}");
        };
        assert!(
            message.contains("references were already removed from TASK-2"),
            "{message}"
        );
        assert!(
            root.join("backlog/archive/tasks/task-1 - Target.md")
                .is_file(),
            "target must not be removed under a foreign lock"
        );
        let dependent = fs::read_to_string(root.join("backlog/tasks/task-2 - Dependent 2.md"))
            .expect("read dependent");
        assert!(!dependent.contains("TASK-1"), "{dependent}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cleanup_rewrites_fail_closed_when_later_lock_is_replaced_mid_cleanup() {
        let (root, project) = temp_project("cleanup-mid-lock");
        write_fixture(
            &root,
            "backlog/archive/tasks/task-1 - Target.md",
            ARCHIVED_TARGET,
        );
        write_fixture(
            &root,
            "backlog/tasks/task-2 - Dependent 2.md",
            &dependent(2),
        );
        write_fixture(
            &root,
            "backlog/tasks/task-3 - Dependent 3.md",
            &dependent(3),
        );
        let held = prepare_vacated_cleanup(&project, "TASK-1", "task").expect("hold locks");
        let third_path = root.join("backlog/tasks/task-3 - Dependent 3.md");
        let third_before = fs::read_to_string(&third_path).expect("read TASK-3");
        let third_lock = root.join("backlog/.locks/task-task-3");
        let result = apply_vacated_cleanup_with(&project, &held, "TASK-1", "task", &|cleaned| {
            if cleaned == "TASK-2" {
                replace_lock(&third_lock);
            }
        });
        let Err(LifecycleError::Applied { message }) = result else {
            panic!("cleanup must fail closed when a retained lock is lost: {result:?}");
        };
        assert!(
            message.contains("references were already removed from TASK-2"),
            "{message}"
        );
        assert_eq!(
            fs::read_to_string(&third_path).expect("read TASK-3"),
            third_before,
            "the later dependent must not be rewritten under a foreign lock"
        );
        let cleaned = fs::read_to_string(root.join("backlog/tasks/task-2 - Dependent 2.md"))
            .expect("read TASK-2");
        assert!(!cleaned.contains("TASK-1"), "{cleaned}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn demote_fails_closed_and_removes_draft_when_create_lock_is_replaced() {
        let (root, project) = temp_project("demote-create-lock");
        write_fixture(&root, "backlog/tasks/task-1 - Target.md", ACTIVE_TARGET);
        let task_path = root.join("backlog/tasks/task-1 - Target.md");
        let before = fs::read_to_string(&task_path).expect("read task");
        let create_lock = root.join("backlog/.locks/create");
        let result = demote_task_with(&project, "1", &|| replace_lock(&create_lock), false);
        assert!(
            matches!(
                result,
                Err(LifecycleError::Lock(_))
                    | Err(LifecycleError::Mutation(MutationError::Lock(_)))
            ),
            "demote must fail closed on a lost create lock: {result:?}"
        );
        assert_eq!(
            fs::read_to_string(&task_path).expect("read task"),
            before,
            "the original task must remain untouched"
        );
        assert!(
            markdown_files(&root.join("backlog/drafts")).is_empty(),
            "no draft with a duplicate ID may remain"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn promote_fails_closed_and_removes_task_copy_when_create_lock_is_replaced() {
        let (root, project) = temp_project("promote-create-lock");
        write_fixture(&root, "backlog/drafts/draft-1 - Draft One.md", DRAFT);
        let draft_path = root.join("backlog/drafts/draft-1 - Draft One.md");
        let before = fs::read_to_string(&draft_path).expect("read draft");
        let create_lock = root.join("backlog/.locks/create");
        let result = promote_draft_with(&project, "1", &|| replace_lock(&create_lock));
        assert!(
            matches!(
                result,
                Err(LifecycleError::Lock(_))
                    | Err(LifecycleError::Mutation(MutationError::Lock(_)))
            ),
            "promote must fail closed on a lost create lock: {result:?}"
        );
        assert_eq!(
            fs::read_to_string(&draft_path).expect("read draft"),
            before,
            "the draft must remain the single valid copy"
        );
        assert!(
            markdown_files(&root.join("backlog/tasks")).is_empty(),
            "no task with a duplicate ID may remain"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_draft_fails_closed_without_moving_when_lock_is_replaced() {
        let (root, project) = temp_project("archive-draft-lock");
        write_fixture(&root, "backlog/drafts/draft-1 - Draft One.md", DRAFT);
        let lock_path = root.join("backlog/.locks/draft-draft-1");
        let result = archive_draft_with(&project, "1", &|| replace_lock(&lock_path));
        assert!(
            matches!(result, Err(LifecycleError::Lock(_))),
            "archive draft must fail closed on a lost lock: {result:?}"
        );
        assert!(root.join("backlog/drafts/draft-1 - Draft One.md").is_file());
        assert!(!root
            .join("backlog/archive/drafts/draft-1 - Draft One.md")
            .exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_task_fails_closed_without_moving_when_create_lock_is_replaced() {
        let (root, project) = temp_project("archive-task-lock");
        write_fixture(&root, "backlog/tasks/task-1 - Target.md", ACTIVE_TARGET);
        let create_lock = root.join("backlog/.locks/create");
        let result = archive_task_with(&project, "1", &|| replace_lock(&create_lock));
        assert!(
            matches!(result, Err(LifecycleError::Lock(_))),
            "archive task must fail closed on a lost lock: {result:?}"
        );
        assert!(root.join("backlog/tasks/task-1 - Target.md").is_file());
        assert!(!root
            .join("backlog/archive/tasks/task-1 - Target.md")
            .exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_task_fails_closed_without_moving_when_task_lock_is_replaced() {
        let (root, project) = temp_project("restore-task-lock");
        write_fixture(
            &root,
            "backlog/archive/tasks/task-1 - Target.md",
            ARCHIVED_TARGET,
        );
        let lock_path = root.join("backlog/.locks/task-task-1");
        let result = restore_task_with(&project, "1", &|| replace_lock(&lock_path));
        assert!(
            matches!(result, Err(LifecycleError::Lock(_))),
            "restore task must fail closed on a lost lock: {result:?}"
        );
        assert!(root
            .join("backlog/archive/tasks/task-1 - Target.md")
            .is_file());
        assert!(!root.join("backlog/tasks/task-1 - Target.md").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_and_verify_owner_rolls_back_when_ownership_is_lost_after_move() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "hodei-lifecycle-fencing-move-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create temp root");
        let from = root.join("from.md");
        let to = root.join("to.md");
        fs::write(&from, "record-bytes").expect("write source");
        let verify_owner = || {
            Err(LifecycleError::Lock(LockError::Create(
                "The create lock was lost before the task file could be written; retry when appropriate."
                    .to_string(),
            )))
        };
        let result = move_and_verify_owner(&from, &to, &verify_owner);
        assert!(
            matches!(result, Err(LifecycleError::Lock(_))),
            "moved record must fail closed when ownership is lost: {result:?}"
        );
        assert!(
            from.is_file(),
            "the moved record must be restored to its source"
        );
        assert!(!to.exists(), "no record may remain at the destination");
        assert_eq!(
            fs::read_to_string(&from).expect("read source"),
            "record-bytes"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
