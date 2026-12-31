//! Draft identity and reading: draft file discovery, filename and loose
//! ID matching, resolution and listing, plus the draft operations that
//! promote, edit and create records through the shared paths.

use std::fs;
use std::path::{Path, PathBuf};

use super::{
    acquire_draft_record_lock, config_task_prefix, io_error, rewrite_identity_document,
    rollback_created_file, zero_padding, LifecycleError,
};
use crate::locks::{acquire_create_lock, ensure_session_checkout_current, LockError};
use crate::mutate::{
    extract_task_id_from_filename, generate_next_task_id, occupied_ids, occupied_task_records,
    sanitize_filename, write_new_file_owned, CreateTaskInput, MutationError,
};
use crate::project::ProjectContext;
use crate::task::{compare_task_ids, parse_task, Task};

pub(super) fn allocate_draft_id(project: &ProjectContext) -> Result<String, LifecycleError> {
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

/// Promotes one draft into a task with a fresh task ID, preserving metadata and body.
pub fn promote_draft(project: &ProjectContext, requested: &str) -> Result<Task, LifecycleError> {
    promote_draft_with(project, requested, &|| {})
}

pub(super) fn promote_draft_with(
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
    // Promotion itself is the observed transition when the promoted
    // status is terminal (or retires the draft's stamp when it is not).
    crate::task::apply_completion_transition(
        &mut promoted,
        &draft.status,
        &project.config,
        &crate::locks::utc_now_timestamp(),
    );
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
