//! Reference cleanup for a vacated task ID: collecting the records that
//! link to it, holding their locks, and rewriting them without those
//! links so a reused ID cannot rebind stale references.

use std::fs;
use std::path::{Path, PathBuf};

use super::draft::healthy_drafts;
use super::{acquire_draft_record_lock, io_error, LifecycleError};
use crate::locks::{
    acquire_task_lock, ensure_session_checkout_current, sha256_hex, utc_now_timestamp,
    ContentRecordLockGuard, LockError, TaskLockGuard,
};
use crate::mutate::{
    build_document, collect_unknown_frontmatter, occupied_task_records, sanitize_filename,
    split_document, validate_merged_owned_fields, validate_owned_yaml_fields,
    validate_preserved_yaml, write_document_atomically, AtomicWrite, MutationError,
};
use crate::project::ProjectContext;
use crate::task::{compare_task_ids, extract_any_prefix, parse_task, task_ids_equal, Task};

pub(super) fn is_exact_task_reference(reference: &str, task_id: &str, prefix: &str) -> bool {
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

pub(super) fn without_vacated_links(
    task: &Task,
    vacated_task_id: &str,
    prefix: &str,
) -> Option<Task> {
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

pub(super) fn direct_subtasks(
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

pub(super) struct HeldCleanup {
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

pub(super) fn prepare_vacated_cleanup(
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

pub(super) fn apply_vacated_cleanup(
    project: &ProjectContext,
    held: &HeldCleanup,
    vacated_task_id: &str,
    prefix: &str,
) -> Result<Vec<String>, LifecycleError> {
    apply_vacated_cleanup_with(project, held, vacated_task_id, prefix, &|_| {})
}

pub(super) fn apply_vacated_cleanup_with(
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
