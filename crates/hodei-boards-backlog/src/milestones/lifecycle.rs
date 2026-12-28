//! Milestone lifecycle operations: add, rename, remove, archive and
//! restore, plus the milestone list buckets. Shared write coordination
//! (identity-lock ownership checks and write-error mapping) stays in
//! the parent module.

use std::collections::HashSet;
use std::fs;

use super::assignment::{
    apply_removal_task_policy, build_alias_map, build_milestone_match_keys,
    build_milestone_record_match_keys, build_task_match_keys_for_milestone,
    canonicalize_milestone_value, collect_archived_milestone_keys, edit_task_milestone,
    find_active_by_alias, has_title_alias_collision, keys_intersect, local_active_tasks,
    milestone_key, milestone_task_allowed, normalize_milestone_name, rollback_task_milestones,
    task_matches_keys,
};
use super::dates::{normalize_optional_due_date, resolve_due_date_change};
use super::parse::{
    build_milestone_filename, list_active_milestones, list_archived_milestones, next_milestone_id,
    parse_milestone_content, rewrite_default_milestone_description, serialize_milestone_content,
};
use super::{
    io_error, milestone_changed_message, milestone_owner_check, milestone_write_error,
    restore_milestone_content, ArchiveOutcome, Milestone, MilestoneBucket, MilestoneError,
    RemoveOutcome, RenameMilestoneOptions, RenameOutcome, RestoreOutcome, TaskHandling,
    MILESTONE_LOCK_SCOPE,
};
use crate::locks::{
    acquire_content_record_lock, acquire_create_lock, ensure_session_checkout_current, sha256_hex,
};
use crate::mutate::{
    move_to_new_path, write_document_atomically, write_new_file_owned, AtomicWrite, MutationError,
};
use crate::project::ProjectContext;
use crate::task::load_all_tasks;

/// Creates a new milestone file with the next available ID.
pub fn add_milestone(
    project: &ProjectContext,
    name: &str,
    description: Option<&str>,
    due_date: Option<&str>,
) -> Result<Milestone, MilestoneError> {
    let name = normalize_milestone_name(name);
    if name.is_empty() {
        return Err(MilestoneError::Validation(
            "Milestone name cannot be empty.".to_string(),
        ));
    }
    let normalized_due = normalize_optional_due_date(due_date)?;
    let existing = list_active_milestones(project);
    let requested_keys = build_milestone_match_keys(&name, &existing);
    if let Some(duplicate) = existing.iter().find(|milestone| {
        keys_intersect(
            &requested_keys,
            &build_milestone_record_match_keys(milestone),
        )
    }) {
        return Err(MilestoneError::Validation(format!(
            "Milestone alias conflict: \"{name}\" matches existing milestone \"{}\" ({}).",
            duplicate.title, duplicate.id
        )));
    }
    let guard = acquire_create_lock(project)
        .map_err(|error| MilestoneError::Validation(error.to_string()))?;
    let milestones_dir = project.backlog_path.join("milestones");
    let archive_dir = project.backlog_path.join("archive").join("milestones");
    fs::create_dir_all(&milestones_dir).map_err(|error| io_error(&milestones_dir, error))?;
    fs::create_dir_all(&archive_dir).map_err(|error| io_error(&archive_dir, error))?;
    let next_id = next_milestone_id(project)?;
    let id = format!("m-{next_id}");
    let file_name = build_milestone_filename(&id, &name);
    let file_path = milestones_dir.join(&file_name);
    let raw_content = format!(
        "## Description\n\n{}",
        description
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Milestone: {name}"))
    );
    let content = serialize_milestone_content(&id, &name, &raw_content, normalized_due.as_deref());
    // A new milestone is created exclusively and only stays when the create
    // lock is still owned after the write.
    let verify_owner =
        || -> Result<(), MutationError> { guard.ensure_owned().map_err(MutationError::Lock) };
    verify_owner()?;
    write_new_file_owned(&file_path, &content, &verify_owner)?;
    parse_milestone_content(&content, &file_name, &file_path, false)
        .ok_or_else(|| MilestoneError::Validation("Failed to parse created milestone.".to_string()))
}

/// Renames a milestone and optionally updates its due date and task references.
pub fn rename_milestone(
    project: &ProjectContext,
    from: &str,
    to: &str,
    options: &RenameMilestoneOptions,
) -> Result<RenameOutcome, MilestoneError> {
    rename_milestone_filtered(project, from, to, options, None)
}

/// Renames a milestone restricting task-reference updates to
/// `allowed_task_ids` when given (hosted profile: tasks without a
/// write decision keep their file byte-identical and are never
/// named in the outcome). `None` keeps the local behaviour.
pub fn rename_milestone_filtered(
    project: &ProjectContext,
    from: &str,
    to: &str,
    options: &RenameMilestoneOptions,
    allowed_task_ids: Option<&[String]>,
) -> Result<RenameOutcome, MilestoneError> {
    let from_name = normalize_milestone_name(from);
    let to_name = normalize_milestone_name(to);
    if from_name.is_empty() || to_name.is_empty() {
        return Err(MilestoneError::Validation(
            "Both 'from' and 'to' milestone names are required.".to_string(),
        ));
    }
    let file_milestones = list_active_milestones(project);
    let archived_milestones = list_archived_milestones(project);
    let source = find_active_by_alias(&from_name, &file_milestones)
        .ok_or_else(|| MilestoneError::NotFound(format!("Milestone not found: \"{from_name}\"")))?;
    let requested_due = resolve_due_date_change(&options.due_date, &source.due_date)?;
    let title_changed = to_name != source.title.trim();
    let due_date_changed = requested_due != source.due_date;
    if !title_changed && !due_date_changed {
        return Ok(RenameOutcome {
            previous_title: source.title.clone(),
            title: source.title.clone(),
            id: source.id.clone(),
            title_changed: false,
            due_date_changed: false,
            due_date: source.due_date.clone(),
            updated_task_ids: Vec::new(),
            updated_tasks: false,
            source_path: source.file_path.clone(),
            target_path: source.file_path.clone(),
            unchanged_message: Some(format!(
                "Milestone \"{}\" ({}) is already named \"{}\". No changes made.",
                source.title, source.id, source.title
            )),
        });
    }
    let mut combined = file_milestones.clone();
    combined.extend(archived_milestones.iter().cloned());
    let has_title_collision = has_title_alias_collision(&source, &combined);
    let target_keys = build_milestone_match_keys(&to_name, &file_milestones);
    if let Some(conflict) = file_milestones.iter().find(|milestone| {
        milestone_key(&milestone.id) != milestone_key(&source.id)
            && keys_intersect(&target_keys, &build_milestone_record_match_keys(milestone))
    }) {
        return Err(MilestoneError::Validation(format!(
            "Milestone alias conflict: \"{to_name}\" matches existing milestone \"{}\" ({}).",
            conflict.title, conflict.id
        )));
    }
    let should_update_tasks = title_changed && options.update_tasks;
    let task_keys =
        build_task_match_keys_for_milestone(&from_name, Some(&source), !has_title_collision);
    let tasks = if should_update_tasks {
        local_active_tasks(project)?
    } else {
        Vec::new()
    };
    let matches: Vec<crate::task::Task> = if should_update_tasks {
        tasks
            .into_iter()
            .filter(|task| task_matches_keys(task, &task_keys))
            .filter(|task| milestone_task_allowed(&task.id, allowed_task_ids))
            .collect()
    } else {
        Vec::new()
    };
    let milestones_dir = project.backlog_path.join("milestones");
    let target_file_name = build_milestone_filename(&source.id, &to_name);
    let source_path = source.file_path.clone();
    let target_path = milestones_dir.join(&target_file_name);
    if source_path != target_path && target_path.exists() {
        return Err(MilestoneError::Validation(format!(
            "Failed to rename milestone \"{}\".",
            source.title
        )));
    }
    // The rename runs under the identity lock of the milestone and only
    // commits while the file still holds the bytes the new content was
    // derived from, so a failed write leaves the record untouched.
    ensure_session_checkout_current(project)?;
    let guard =
        acquire_content_record_lock(&project.backlog_path, MILESTONE_LOCK_SCOPE, &source.id)?;
    let verify_owner = milestone_owner_check(Some(&guard));
    let original_content =
        fs::read_to_string(&source_path).map_err(|error| io_error(&source_path, error))?;
    let current =
        parse_milestone_content(&original_content, &source.file_name, &source_path, false)
            .ok_or_else(|| {
                MilestoneError::Validation(format!(
                    "Failed to read milestone \"{}\" before renaming it.",
                    source.title
                ))
            })?;
    if current.id != source.id
        || current.title != source.title
        || current.due_date != source.due_date
    {
        return Err(MilestoneError::Validation(format!(
            "Milestone \"{}\" changed on disk; retry the rename.",
            source.title
        )));
    }
    let next_raw =
        rewrite_default_milestone_description(&current.raw_content, &current.title, &to_name);
    let next_content =
        serialize_milestone_content(&current.id, &to_name, &next_raw, requested_due.as_deref());
    let expected_preimage = sha256_hex(original_content.as_bytes());
    let changed = || MutationError::Validation(milestone_changed_message(&source.id));
    let spec = AtomicWrite {
        expected_preimage: &expected_preimage,
        verify_owner: &verify_owner,
        changed: &changed,
    };
    write_document_atomically(&source_path, &target_path, &next_content, &spec)
        .map_err(|error| milestone_write_error(&target_path, error))?;
    let mut previous: Vec<(String, Option<String>)> = Vec::new();
    let mut updated_task_ids: Vec<String> = Vec::new();
    if should_update_tasks {
        for task in &matches {
            previous.push((task.id.clone(), task.milestone.clone()));
            if let Err(error) = edit_task_milestone(project, &task.id, Some(&source.id)) {
                let failed_rollback = rollback_task_milestones(project, &previous);
                let _ = restore_milestone_content(
                    &source_path,
                    &target_path,
                    &original_content,
                    &next_content,
                    &verify_owner,
                    &source.id,
                );
                let detail = if failed_rollback.is_empty() {
                    String::new()
                } else {
                    format!(
                        " (failed to rollback task milestones for: {})",
                        failed_rollback.join(", ")
                    )
                };
                return Err(MilestoneError::Validation(format!(
                    "Failed to update task milestones after renaming \"{}\"{detail}: {error}",
                    source.title
                )));
            }
            updated_task_ids.push(task.id.clone());
        }
        updated_task_ids.sort();
    }
    Ok(RenameOutcome {
        previous_title: source.title.clone(),
        title: to_name,
        id: source.id.clone(),
        title_changed,
        due_date_changed,
        due_date: requested_due,
        updated_task_ids,
        updated_tasks: should_update_tasks,
        source_path,
        target_path,
        unchanged_message: None,
    })
}

/// Removes a milestone and applies the requested task policy: an
/// active milestone moves to the archive, while an already archived
/// one is deleted permanently.
pub fn remove_milestone(
    project: &ProjectContext,
    name: &str,
    handling: TaskHandling,
    reassign_to: Option<&str>,
) -> Result<RemoveOutcome, MilestoneError> {
    remove_milestone_filtered(project, name, handling, reassign_to, None)
}

/// Removes a milestone restricting task-reference updates to
/// `allowed_task_ids` when given (hosted profile, as in
/// [`rename_milestone_filtered`]). `None` keeps the local behaviour.
pub fn remove_milestone_filtered(
    project: &ProjectContext,
    name: &str,
    handling: TaskHandling,
    reassign_to: Option<&str>,
    allowed_task_ids: Option<&[String]>,
) -> Result<RemoveOutcome, MilestoneError> {
    let name = normalize_milestone_name(name);
    if name.is_empty() {
        return Err(MilestoneError::Validation(
            "Milestone name cannot be empty.".to_string(),
        ));
    }
    let file_milestones = list_active_milestones(project);
    let archived_milestones = list_archived_milestones(project);
    let (source, permanently_delete) = match find_active_by_alias(&name, &file_milestones) {
        Some(source) => (source, false),
        None => match find_active_by_alias(&name, &archived_milestones) {
            Some(source) => (source, true),
            None => {
                return Err(MilestoneError::NotFound(format!(
                    "Milestone not found: \"{name}\""
                )))
            }
        },
    };
    // The removal runs under the identity lock of the milestone, so the move
    // to the archive cannot race another writer of the same record.
    ensure_session_checkout_current(project)?;
    let guard =
        acquire_content_record_lock(&project.backlog_path, MILESTONE_LOCK_SCOPE, &source.id)?;
    let mut combined = file_milestones.clone();
    combined.extend(archived_milestones.iter().cloned());
    let has_title_collision = has_title_alias_collision(&source, &combined);
    let remove_keys =
        build_task_match_keys_for_milestone(&name, Some(&source), !has_title_collision);
    let reassign_name = normalize_milestone_name(reassign_to.unwrap_or(""));
    let target = if handling == TaskHandling::Reassign {
        if reassign_name.is_empty() {
            return Err(MilestoneError::Validation(
                "reassignTo is required when taskHandling is reassign.".to_string(),
            ));
        }
        Some(
            find_active_by_alias(&reassign_name, &file_milestones).ok_or_else(|| {
                MilestoneError::Validation(format!(
                    "Target milestone not found: \"{reassign_name}\""
                ))
            })?,
        )
    } else {
        None
    };
    if let Some(target) = &target {
        if milestone_key(&target.id) == milestone_key(&source.id) {
            return Err(MilestoneError::Validation(
                "reassignTo must be different from the removed milestone.".to_string(),
            ));
        }
    }
    let tasks = if handling != TaskHandling::Keep {
        local_active_tasks(project)?
    } else {
        Vec::new()
    };
    let matches: Vec<crate::task::Task> = if handling != TaskHandling::Keep {
        tasks
            .into_iter()
            .filter(|task| task_matches_keys(task, &remove_keys))
            .filter(|task| milestone_task_allowed(&task.id, allowed_task_ids))
            .collect()
    } else {
        Vec::new()
    };
    // The identity lock must still be owned before the first task edit, so a
    // lock reclaimed meanwhile never leaves the corpus half-updated.
    let verify_owner = milestone_owner_check(Some(&guard));
    let updates = apply_removal_task_policy(
        project,
        &source.title,
        &matches,
        handling,
        target.as_ref(),
        &verify_owner,
    )?;
    let updated_task_ids = updates.updated_task_ids;
    let previous = updates.previous;
    let archive_dir = project.backlog_path.join("archive").join("milestones");
    fs::create_dir_all(&archive_dir).map_err(|error| io_error(&archive_dir, error))?;
    let target_path = archive_dir.join(&source.file_name);
    // The lock is checked again before the record leaves the active directory:
    // a lock lost while the tasks were edited rolls those edits back.
    if let Err(error) = guard.ensure_owned() {
        if handling != TaskHandling::Keep {
            let _ = rollback_task_milestones(project, &previous);
        }
        return Err(MutationError::Lock(error).into());
    }
    let moved = if permanently_delete {
        fs::remove_file(&source.file_path).is_ok()
    } else {
        move_to_new_path(&source.file_path, &target_path).is_ok()
    };
    if !moved {
        if handling != TaskHandling::Keep {
            let _ = rollback_task_milestones(project, &previous);
        }
        return Err(MilestoneError::Validation(format!(
            "Failed to archive milestone \"{}\" before removal.",
            source.title
        )));
    }
    Ok(RemoveOutcome {
        title: source.title.clone(),
        id: source.id.clone(),
        handling,
        reassign_title: target.as_ref().map(|milestone| milestone.title.clone()),
        reassign_id: target.as_ref().map(|milestone| milestone.id.clone()),
        updated_task_ids,
    })
}

/// Archives one active milestone file without touching tasks.
pub fn archive_milestone(
    project: &ProjectContext,
    name: &str,
) -> Result<ArchiveOutcome, MilestoneError> {
    let name = normalize_milestone_name(name);
    if name.is_empty() {
        return Err(MilestoneError::Validation(
            "Milestone name cannot be empty.".to_string(),
        ));
    }
    let active = list_active_milestones(project);
    let source = find_active_by_alias(&name, &active)
        .ok_or_else(|| MilestoneError::NotFound(format!("Milestone not found: \"{name}\"")))?;
    // The archive runs under the identity lock of the milestone.
    ensure_session_checkout_current(project)?;
    let guard =
        acquire_content_record_lock(&project.backlog_path, MILESTONE_LOCK_SCOPE, &source.id)?;
    let archive_dir = project.backlog_path.join("archive").join("milestones");
    fs::create_dir_all(&archive_dir).map_err(|error| io_error(&archive_dir, error))?;
    let target_path = archive_dir.join(&source.file_name);
    guard.ensure_owned().map_err(MutationError::Lock)?;
    move_to_new_path(&source.file_path, &target_path)
        .map_err(|_| MilestoneError::Validation(format!("Milestone not found: \"{name}\"")))?;
    Ok(ArchiveOutcome {
        title: source.title.clone(),
        id: source.id.clone(),
        milestone: source,
    })
}

/// Restores one archived milestone file to the active folder without
/// touching tasks or rewriting its bytes.
pub fn restore_milestone(
    project: &ProjectContext,
    name: &str,
) -> Result<RestoreOutcome, MilestoneError> {
    let name = normalize_milestone_name(name);
    if name.is_empty() {
        return Err(MilestoneError::Validation(
            "Milestone name cannot be empty.".to_string(),
        ));
    }
    let archived = list_archived_milestones(project);
    let Some(source) = find_active_by_alias(&name, &archived) else {
        if let Some(active) = find_active_by_alias(&name, &list_active_milestones(project)) {
            return Err(MilestoneError::Validation(format!(
                "Milestone {} is not archived, so there is nothing to restore.",
                active.id
            )));
        }
        return Err(MilestoneError::NotFound(format!(
            "Milestone not found: \"{name}\""
        )));
    };
    // The restore runs under the identity lock of the milestone.
    ensure_session_checkout_current(project)?;
    let guard =
        acquire_content_record_lock(&project.backlog_path, MILESTONE_LOCK_SCOPE, &source.id)?;
    let milestones_dir = project.backlog_path.join("milestones");
    fs::create_dir_all(&milestones_dir).map_err(|error| io_error(&milestones_dir, error))?;
    let target_path = milestones_dir.join(&source.file_name);
    if fs::symlink_metadata(&target_path).is_ok() {
        return Err(MilestoneError::Validation(format!(
            "Milestone {} cannot be restored because {} already exists in the milestones folder.",
            source.id, source.file_name
        )));
    }
    guard.ensure_owned().map_err(MutationError::Lock)?;
    move_to_new_path(&source.file_path, &target_path).map_err(MilestoneError::from)?;
    let mut restored = source.clone();
    restored.file_path = target_path;
    restored.archived = false;
    Ok(RestoreOutcome {
        title: source.title.clone(),
        id: source.id.clone(),
        milestone: restored,
    })
}

/// Builds the milestone list buckets (no-milestone bucket included) from local tasks.
pub fn build_milestone_buckets(project: &ProjectContext) -> Vec<MilestoneBucket> {
    let active = list_active_milestones(project);
    let archived = list_archived_milestones(project);
    let alias_map = build_alias_map(&active, &archived);
    let archived_keys = collect_archived_milestone_keys(&archived, &active);
    let tasks = load_all_tasks(project).unwrap_or_default();
    let local_tasks: Vec<crate::task::Task> =
        tasks.into_iter().filter(|task| !task.archived).collect();

    let canonical_tasks: Vec<(String, String)> = local_tasks
        .iter()
        .map(|task| {
            let canonical = canonicalize_milestone_value(task.milestone.as_deref(), &alias_map);
            let key = milestone_key(&canonical);
            let milestone = if !key.is_empty() && archived_keys.contains(&key) {
                String::new()
            } else {
                canonical
            };
            (milestone, task.status.clone())
        })
        .collect();

    let filtered_milestones: Vec<Milestone> = active
        .iter()
        .filter(|milestone| !archived_keys.contains(&milestone_key(&milestone.id)))
        .cloned()
        .collect();

    let statuses = &project.config.statuses;
    let terminal = statuses
        .last()
        .map(|status| status.trim().to_lowercase())
        .filter(|status| !status.is_empty());
    let done_count_for = |tasks: &[(String, String)]| -> (usize, usize) {
        let total = tasks.len();
        let done = tasks
            .iter()
            .filter(|(_, status)| {
                terminal
                    .as_deref()
                    .is_some_and(|terminal| status.trim().to_lowercase() == terminal)
            })
            .count();
        (done, total)
    };

    let mut buckets: Vec<MilestoneBucket> = Vec::new();
    let no_milestone_tasks: Vec<(String, String)> = canonical_tasks
        .iter()
        .filter(|(milestone, _)| milestone.trim().is_empty())
        .cloned()
        .collect();
    let (done, total) = done_count_for(&no_milestone_tasks);
    buckets.push(MilestoneBucket {
        id: None,
        label: "Tasks without milestone".to_string(),
        is_no_milestone: true,
        is_completed: total > 0 && done == total,
        done_count: done,
        total,
        due_date: None,
    });

    let mut milestone_ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for milestone in &filtered_milestones {
        let normalized = normalize_milestone_name(&milestone.id);
        let key = milestone_key(&normalized);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        milestone_ids.push(normalized);
    }
    for (milestone, _) in &canonical_tasks {
        let normalized = normalize_milestone_name(milestone);
        let key = milestone_key(&normalized);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        milestone_ids.push(normalized);
    }

    for milestone_id in milestone_ids {
        let bucket_key = milestone_key(&milestone_id);
        let bucket_tasks: Vec<(String, String)> = canonical_tasks
            .iter()
            .filter(|(milestone, _)| {
                !milestone.is_empty() && milestone_key(milestone) == bucket_key
            })
            .cloned()
            .collect();
        let (done, total) = done_count_for(&bucket_tasks);
        let entity = active
            .iter()
            .chain(archived.iter())
            .find(|milestone| milestone_key(&milestone.id) == bucket_key);
        let label = entity
            .map(|milestone| milestone.title.clone())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| milestone_id.clone());
        buckets.push(MilestoneBucket {
            id: Some(milestone_id),
            label,
            is_no_milestone: false,
            is_completed: total > 0 && done == total,
            done_count: done,
            total,
            due_date: entity.and_then(|milestone| milestone.due_date.clone()),
        });
    }
    buckets
}
