//! Locked planning assignment writer (HDB-40 / UX-02).
//!
//! Assigning team, work type or iteration edits only the
//! `hodei.planning` sub-block of the task file (see
//! [`crate::extension::apply_planning_patch`]): no status,
//! criterion, `updated_date` or foreign frontmatter byte is
//! rewritten, and an unchanged assignment writes nothing at all,
//! which makes single and bulk assignment idempotent.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_core::extension::PlanningFields;

use crate::extension::{
    apply_planning_patch, read_planning_fields, PlanningPatch, PlanningPatchError, PlanningRead,
};
use crate::locks::acquire_task_lock;
use crate::mutate::{resolve_task_strict, task_prefix, TaskResolution};
use crate::project::ProjectContext;
use crate::task::{self, Task};

/// Typed failures of a planning assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanningAssignError {
    /// No task answers to the requested identifier here.
    NotFound(String),
    /// The identifier matches several tasks; fail closed.
    Ambiguous(String),
    /// Archived tasks are read-only.
    Archived(String),
    /// The planning patch was refused (see
    /// [`PlanningPatchError`]); nothing was written.
    Patch(PlanningPatchError),
    /// The task lock could not be acquired.
    Lock(String),
    /// Reading or writing the task file failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system or decoding message.
        message: String,
    },
}

impl fmt::Display for PlanningAssignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "task {id} not found"),
            Self::Ambiguous(id) => {
                write!(f, "task identifier {id} is ambiguous; nothing was written")
            }
            Self::Archived(id) => write!(
                f,
                "task {id} is archived and read-only; restore it to the board before assigning planning fields"
            ),
            Self::Patch(error) => write!(f, "{error}"),
            Self::Lock(message) => write!(f, "cannot update planning: {message}"),
            Self::Io { path, message } => write!(f, "cannot update planning in {path}: {message}"),
        }
    }
}

impl std::error::Error for PlanningAssignError {}

/// Outcome of one planning assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanningAssignment {
    /// Canonical task identifier.
    pub task_id: String,
    /// Absolute path of the task file.
    pub file_path: PathBuf,
    /// Planning fields before the assignment (empty when the
    /// extension was absent).
    pub before: PlanningFields,
    /// Planning fields after the assignment.
    pub after: PlanningFields,
    /// Whether the file bytes changed.
    pub changed: bool,
}

fn known_fields(content: &str) -> PlanningFields {
    match read_planning_fields(content) {
        PlanningRead::Known(fields) => fields,
        _ => PlanningFields::default(),
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_atomically(path: &std::path::Path, content: &str) -> Result<(), PlanningAssignError> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("task.md");
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let temp = parent.join(format!(
        ".{name}.{}.{stamp}-{counter}.tmp",
        std::process::id()
    ));
    let io_error = |error: std::io::Error| PlanningAssignError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    };
    std::fs::write(&temp, content).map_err(io_error)?;
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(io_error(error));
    }
    Ok(())
}

/// Resolves the editable task for `task_id`, rejecting archived
/// and ambiguous targets exactly like the edit pipeline.
fn resolve_assignable<'a>(
    tasks: &'a [Task],
    task_id: &str,
    prefix: &str,
) -> Result<&'a Task, PlanningAssignError> {
    match resolve_task_strict(tasks, task_id, prefix) {
        TaskResolution::Found(task) => {
            if task.archived {
                return Err(PlanningAssignError::Archived(task.id.clone()));
            }
            Ok(task)
        }
        TaskResolution::Ambiguous(_) => Err(PlanningAssignError::Ambiguous(task_id.to_string())),
        TaskResolution::NotFound | TaskResolution::Invalid => {
            Err(PlanningAssignError::NotFound(task_id.to_string()))
        }
    }
}

/// Applies `patch` to one task under its task lock and writes
/// the file atomically only when the planning bytes change.
pub fn assign_planning(
    project: &ProjectContext,
    task_id: &str,
    patch: &PlanningPatch,
) -> Result<PlanningAssignment, PlanningAssignError> {
    let prefix = task_prefix(&project.config);
    let tasks = task::load_all_tasks(project).map_err(|error| PlanningAssignError::Io {
        path: project.backlog_path.display().to_string(),
        message: error.to_string(),
    })?;
    let resolved = resolve_assignable(&tasks, task_id, &prefix)?.clone();
    let file_path = resolved
        .file_path
        .clone()
        .ok_or_else(|| PlanningAssignError::Io {
            path: "<unknown>".to_string(),
            message: "task has no file path".to_string(),
        })?;
    let _lock = acquire_task_lock(project, &resolved.id, &file_path)
        .map_err(|error| PlanningAssignError::Lock(error.to_string()))?;
    let io_path = file_path.display().to_string();
    let bytes = std::fs::read(&file_path).map_err(|error| PlanningAssignError::Io {
        path: io_path.clone(),
        message: error.to_string(),
    })?;
    let content = String::from_utf8(bytes).map_err(|_| PlanningAssignError::Io {
        path: io_path.clone(),
        message: "task file is not valid UTF-8".to_string(),
    })?;
    let before = known_fields(&content);
    let patched = apply_planning_patch(&content, patch).map_err(PlanningAssignError::Patch)?;
    let changed = patched != content;
    if changed {
        write_atomically(&file_path, &patched)?;
    }
    Ok(PlanningAssignment {
        task_id: resolved.id.clone(),
        file_path,
        before,
        after: known_fields(&patched),
        changed,
    })
}
