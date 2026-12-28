//! Archiving moves: task and draft files into the archive folder without
//! rewriting their bytes. A task ID stays reserved and no other record
//! is changed.

use std::fs;

use super::draft::resolve_draft_path;
use super::{
    acquire_draft_record_lock, find_task, io_error, move_and_verify_owner, move_record,
    LifecycleError,
};
use crate::locks::{acquire_create_lock, acquire_task_lock};
use crate::project::ProjectContext;
use crate::task::Task;

/// Moves an active task file into the archive folder without rewriting its bytes.
///
/// The ID stays reserved and no other record is changed.
pub fn archive_task(project: &ProjectContext, requested: &str) -> Result<Task, LifecycleError> {
    archive_task_with(project, requested, &|| {})
}

pub(super) fn archive_task_with(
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

/// Archives one draft by moving its file to archive/drafts without rewriting it.
pub fn archive_draft(project: &ProjectContext, requested: &str) -> Result<String, LifecycleError> {
    archive_draft_with(project, requested, &|| {})
}

pub(super) fn archive_draft_with(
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
