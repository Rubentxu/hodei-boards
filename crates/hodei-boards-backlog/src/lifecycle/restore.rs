//! Restoring moves an archived task file back to the board folder,
//! recording the restoration as a lifecycle stamp on the moved document.

use super::{find_task, move_record, stamp_moved_record, LifecycleError};
use crate::locks::{acquire_create_lock, acquire_task_lock};
use crate::project::ProjectContext;
use crate::task::Task;

/// Moves an archived task file back to the board folder and stamps the restoration on it.
pub fn restore_task(project: &ProjectContext, requested: &str) -> Result<Task, LifecycleError> {
    restore_task_with(project, requested, &|| {})
}

pub(super) fn restore_task_with(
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
    let current = find_task(project, &initial.id)?;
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
    // Restoration is recorded on the document once it lands back on the
    // board; the archive stamp stays as the last archiving fact.
    let stamp = crate::task::LifecycleStamp::shared_write(&crate::locks::utc_now_timestamp());
    let stamped = stamp_moved_record(
        &from,
        &target,
        &[("restored_at", Some(&stamp))],
        &verify_owner,
    )?;
    Ok(stamped)
}
