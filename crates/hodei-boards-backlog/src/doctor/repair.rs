//! Explicit repair: a preview that writes nothing and a transactional
//! application that rewrites only the records the preview named. The
//! diagnostic traversal never reaches this module; every write here
//! starts from an explicit `apply_repair` call.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    archived_task_moves, duplicate_groups, project_relative, read_task_records, unquote,
    ArchivedTaskMove, DoctorError, DoctorReport, DuplicateRepairChange, ReferenceReview,
    RepairOutcome, RepairPlan, TaskRecord,
};
use crate::lifecycle::{move_record, LifecycleError};
use crate::locks::{acquire_create_lock, acquire_task_lock, sha256_hex, TaskLockGuard};
use crate::mutate::{write_document_atomically, AtomicWrite, MutationError};
use crate::project::ProjectContext;
use crate::task::canonical_task_id;

/// Replaces the identity of a task frontmatter, keeping every other byte.
///
/// # Errors
///
/// Returns the reason why the identity could not be replaced safely.
fn replace_frontmatter_id(
    text: &str,
    expected_canonical: &str,
    new_id: &str,
    prefix: &str,
) -> Result<String, String> {
    let Some(offset) = text.find("\n---") else {
        return Err("Task file has no YAML frontmatter.".to_string());
    };
    let frontmatter_end = offset + 1;
    let mut id_range: Option<(usize, usize)> = None;
    let mut id_quote = String::new();
    let mut cursor = 0usize;
    for line in text[..frontmatter_end].split_inclusive('\n') {
        let trimmed = line.trim_end();
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim() == "id" {
                if id_range.is_some() {
                    return Err(
                        "Task frontmatter must contain exactly one top-level id field.".to_string(),
                    );
                }
                let raw_value = value.trim();
                let current = unquote(raw_value);
                if canonical_task_id(current, prefix) != expected_canonical {
                    return Err(format!(
                        "Task frontmatter id {current} does not match {expected_canonical}."
                    ));
                }
                let after_colon = &trimmed[name.len() + 1..];
                let leading = after_colon.len() - after_colon.trim_start().len();
                let value_start = name.len() + 1 + leading;
                let quoted = raw_value.len() >= 2
                    && matches!(raw_value.chars().next(), Some('\"') | Some('\''))
                    && raw_value.chars().next() == raw_value.chars().last();
                let value_end = if quoted {
                    trimmed.len() - 1
                } else {
                    trimmed.len()
                };
                id_range = Some((cursor + value_start, cursor + value_end));
                id_quote = if quoted {
                    raw_value[..1].to_string()
                } else {
                    String::new()
                };
            }
        }
        cursor += line.len();
    }
    let Some((start, end)) = id_range else {
        return Err("Task frontmatter must contain exactly one top-level id field.".to_string());
    };
    let mut next = String::with_capacity(text.len() + new_id.len());
    next.push_str(&text[..start]);
    next.push_str(&id_quote);
    next.push_str(new_id);
    next.push_str(&id_quote);
    next.push_str(&text[end..]);
    Ok(next)
}

/// The order in which the records of one duplicate group are renumbered.
///
/// The record on the board keeps its identity; among archived records the
/// one stored outside the archive folder comes next, because that folder
/// always reserved its identities. Within one priority, the record whose
/// identity already matches the configured padding keeps the contested ID.
fn group_order(record: &TaskRecord, zero_padded_ids: Option<i64>) -> (u8, u8, String) {
    let priority = if !record.archived {
        0
    } else if record.outside_archive {
        1
    } else {
        2
    };
    let padding_rank = if matches_id_padding(&record.id, zero_padded_ids) {
        0
    } else {
        1
    };
    (priority, padding_rank, record.relative_path.clone())
}

/// Whether an identity is already written with the configured padding.
fn matches_id_padding(task_id: &str, zero_padded_ids: Option<i64>) -> bool {
    let Some(body) = task_id.split_once('-').map(|(_, body)| body) else {
        return false;
    };
    let segments: Vec<&str> = body.split('.').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || !segment.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    match zero_padded_ids {
        Some(digits) if digits > 0 => segments.iter().enumerate().all(|(index, segment)| {
            let expected = if index == 0 { digits as usize } else { 2 };
            segment.len() == expected
        }),
        _ => segments.iter().all(|segment| {
            let stripped = segment.trim_start_matches('0');
            let stripped = if stripped.is_empty() { "0" } else { stripped };
            stripped == *segment
        }),
    }
}

/// The next free identity for a repair, using the configured prefix.
fn next_repair_id(occupied: &[String], prefix: &str) -> String {
    let mut highest = 0u64;
    for id in occupied {
        let canonical = canonical_task_id(id, prefix);
        let body = canonical
            .split_once('-')
            .map(|(_, body)| body.to_string())
            .unwrap_or_default();
        if let Ok(number) = body.parse::<u64>() {
            highest = highest.max(number);
        }
    }
    format!("{}-{}", prefix.to_uppercase(), highest + 1)
}

/// The file name a record takes when its identity changes.
fn target_file_name(file_name: &str, new_id: &str) -> Option<String> {
    let separator = file_name.find(" - ")?;
    let head = &file_name[..separator];
    let digits: String = head
        .rsplit('-')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|character| character.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    let new_head = match new_id.split_once('-') {
        Some((prefix, body)) => format!("{}-{body}", prefix.to_lowercase()),
        None => new_id.to_string(),
    };
    Some(format!("{new_head}{}", &file_name[separator..]))
}

/// Whether a frontmatter line declares the record identity itself.
fn is_frontmatter_id_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("id") else {
        return false;
    };
    rest.trim_start_matches([' ', '\t']).starts_with(':')
}

/// Finds the textual references to the duplicated identities.
fn find_references(project: &ProjectContext, ids: &[String]) -> Vec<ReferenceReview> {
    let mut reviews = Vec::new();
    if ids.is_empty() {
        return reviews;
    }
    let mut files = Vec::new();
    collect_markdown_files(&project.backlog_path, &mut files);
    files.sort();
    for path in files {
        let relative_path = project_relative(project, &path);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut in_frontmatter = text.starts_with("---");
        for (index, line) in text.lines().enumerate() {
            if in_frontmatter && index > 0 && line.trim_end() == "---" {
                in_frontmatter = false;
                continue;
            }
            if in_frontmatter && is_frontmatter_id_line(line) {
                continue;
            }
            let mut found: Vec<String> = Vec::new();
            for token in line.split(|character: char| {
                !character.is_ascii_alphanumeric() && character != '.' && character != '-'
            }) {
                let token = token.trim_end_matches('.');
                if token.is_empty() {
                    continue;
                }
                let canonical = canonical_task_id(token, "task");
                if ids.contains(&canonical) && !found.contains(&canonical) {
                    found.push(canonical);
                }
            }
            if !found.is_empty() {
                reviews.push(ReferenceReview {
                    path: relative_path.clone(),
                    line: index + 1,
                    text: line.trim().chars().take(240).collect(),
                    ids: found,
                });
            }
        }
    }
    reviews
}

/// Collects every Markdown file under one directory.
fn collect_markdown_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_markdown_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "md") {
            files.push(path);
        }
    }
}

/// Builds the repair plan for the current corpus, without writing anything.
///
/// # Errors
///
/// Returns the typed error when the corpus cannot be read.
pub fn preview_repair(project: &ProjectContext) -> Result<RepairPlan, DoctorError> {
    let prefix = project.config.task_prefix.as_deref().unwrap_or("task");
    let mut report = DoctorReport::default();
    let records = read_task_records(project, prefix, &mut report)?;
    let groups = duplicate_groups(&records, prefix);
    let mut plan = RepairPlan::default();
    let mut occupied: Vec<String> = records
        .iter()
        .map(|record| record.canonical_id.clone())
        .collect();
    for group in &groups {
        let mut members: Vec<&TaskRecord> = records
            .iter()
            .filter(|record| record.canonical_id == group.id)
            .collect();
        let zero_padded_ids = match &project.config.zero_padded_ids {
            Some(crate::config::ConfigNumber::Int(digits)) => Some(*digits),
            _ => None,
        };
        members.sort_by_key(|record| group_order(record, zero_padded_ids));
        for record in members.iter().skip(1) {
            let Some(file_name) = record.path.file_name().and_then(|name| name.to_str()) else {
                plan.blocked_reasons.push(format!(
                    "{}: task file has no local file name.",
                    record.relative_path
                ));
                continue;
            };
            let new_id = next_repair_id(&occupied, prefix);
            let Some(target_name) = target_file_name(file_name, &new_id) else {
                plan.blocked_reasons.push(format!(
                    "{}: filename and frontmatter ID do not identify the same task.",
                    record.relative_path
                ));
                continue;
            };
            let target = record
                .path
                .parent()
                .map(|parent| parent.join(&target_name))
                .unwrap_or_default();
            let target_relative = project_relative(project, &target);
            if fs::symlink_metadata(&target).is_ok() {
                plan.blocked_reasons
                    .push(format!("{target_relative}: target file already exists."));
                continue;
            }
            if replace_frontmatter_id(&record.text, &group.id, &new_id, prefix).is_err() {
                plan.blocked_reasons.push(format!(
                    "{}: task file could not be prepared for repair.",
                    record.relative_path
                ));
                continue;
            }
            plan.changes.push(DuplicateRepairChange {
                source_path: record.relative_path.clone(),
                target_path: target_relative,
                old_id: group.id.clone(),
                new_id: new_id.clone(),
            });
            occupied.push(new_id);
        }
    }
    let ids: Vec<String> = groups.iter().map(|group| group.id.clone()).collect();
    plan.references = find_references(project, &ids);
    let (moves, blocked) = archived_task_moves(project, &records);
    plan.archived_moves = moves;
    plan.blocked_reasons.extend(blocked);
    plan.source_digests = plan_source_digests(project, &plan)?;
    plan.fingerprint = plan_fingerprint(&plan);
    Ok(plan)
}

/// The digest of every source a plan touches, in the order the plan applies them.
fn plan_source_digests(
    project: &ProjectContext,
    plan: &RepairPlan,
) -> Result<Vec<(String, String)>, DoctorError> {
    let mut digests = Vec::new();
    for change in &plan.changes {
        digests.push((
            change.source_path.clone(),
            file_digest(project, &change.source_path)?,
        ));
    }
    for movement in &plan.archived_moves {
        digests.push((
            movement.source_path.clone(),
            file_digest(project, &movement.source_path)?,
        ));
    }
    Ok(digests)
}

/// The digest of one corpus file.
fn file_digest(project: &ProjectContext, relative_path: &str) -> Result<String, DoctorError> {
    let bytes = fs::read(project.root.join(relative_path)).map_err(|error| DoctorError::Io {
        path: relative_path.to_string(),
        message: error.to_string(),
    })?;
    Ok(sha256_hex(&bytes))
}

/// The digest of the whole plan, so a corpus change that would alter any
/// rename the preview showed (a taken target, a newly occupied identity that
/// shifts the assigned ones) changes the fingerprint, like the groups,
/// changes and reference scan the oracle hashes.
fn plan_fingerprint(plan: &RepairPlan) -> String {
    let mut text = String::new();
    for change in &plan.changes {
        text.push_str(&format!(
            "change\t{}\t{}\t{}\t{}\n",
            change.source_path, change.target_path, change.old_id, change.new_id
        ));
    }
    for movement in &plan.archived_moves {
        text.push_str(&format!(
            "move\t{}\t{}\n",
            movement.source_path, movement.target_path
        ));
    }
    for (path, digest) in &plan.source_digests {
        text.push_str(path);
        text.push(':');
        text.push_str(digest);
        text.push('\n');
    }
    for reference in &plan.references {
        text.push_str(&format!(
            "reference\t{}\t{}\t{}\t{}\n",
            reference.path,
            reference.line,
            reference.text,
            reference.ids.join(",")
        ));
    }
    for reason in &plan.blocked_reasons {
        text.push_str(&format!("blocked\t{reason}\n"));
    }
    sha256_hex(text.as_bytes())
}

/// The first source whose bytes are not the ones the plan was built from.
fn changed_source(recorded: &[(String, String)], current: &[(String, String)]) -> String {
    for (path, digest) in current {
        let recorded_digest = recorded
            .iter()
            .find(|(recorded_path, _)| recorded_path == path)
            .map(|(_, recorded_digest)| recorded_digest.as_str());
        if recorded_digest != Some(digest.as_str()) {
            return path.clone();
        }
    }
    "<corpus>".to_string()
}

/// Applies a repair plan transactionally.
///
/// Every rename and move already applied is registered alongside the task
/// locks held for the transaction; the first candidate that fails rolls the
/// registry back in reverse order (restoring each renamed source from its
/// original bytes and moving each archived record back) and returns the
/// failure as an error, so a repair either renames everything the preview
/// showed or nothing at all.
///
/// # Errors
///
/// Returns the typed error when the corpus changed after the preview, cannot
/// be locked, or a candidate cannot be written (after rolling back).
pub fn apply_repair(
    project: &ProjectContext,
    plan: &RepairPlan,
) -> Result<RepairOutcome, DoctorError> {
    let prefix = project.config.task_prefix.as_deref().unwrap_or("task");
    let current_sources = plan_source_digests(project, plan)?;
    if current_sources != plan.source_digests {
        return Err(DoctorError::Changed {
            path: changed_source(&plan.source_digests, &current_sources),
        });
    }
    if !plan.fingerprint.is_empty() {
        let current_plan = preview_repair(project)?;
        if current_plan.fingerprint != plan.fingerprint {
            return Err(DoctorError::Changed {
                path: "<corpus>".to_string(),
            });
        }
    }
    let create_guard = acquire_create_lock(project).map_err(|error| DoctorError::Lock { error })?;
    let mut outcome = RepairOutcome::default();
    // Everything applied so far, in application order. One task lock per
    // identity is held for the whole transaction (group members share the
    // contested identity, so they share its lock too), which keeps both the
    // writes and their rollback fenced.
    let mut applied_changes: Vec<(DuplicateRepairChange, Vec<u8>)> = Vec::new();
    let mut applied_moves: Vec<(ArchivedTaskMove, String)> = Vec::new();
    let mut held_locks: HashMap<String, TaskLockGuard> = HashMap::new();
    for change in &plan.changes {
        let source = project.root.join(&change.source_path);
        let target = project.root.join(&change.target_path);
        if !held_locks.contains_key(&change.old_id) {
            match acquire_task_lock(project, &change.old_id, &source) {
                Ok(guard) => {
                    held_locks.insert(change.old_id.clone(), guard);
                }
                Err(error) => {
                    return Err(repair_failure(
                        project,
                        &applied_changes,
                        &applied_moves,
                        &held_locks,
                        change.source_path.clone(),
                        error.to_string(),
                    ));
                }
            }
        }
        let guard = held_locks
            .get(&change.old_id)
            .expect("the lock for this identity was just acquired");
        let step = (|| -> Result<Vec<u8>, String> {
            let bytes = fs::read(&source).map_err(|error| error.to_string())?;
            let text = String::from_utf8(bytes.clone())
                .map_err(|_| "the file is not valid UTF-8".to_string())?;
            let next_text = replace_frontmatter_id(&text, &change.old_id, &change.new_id, prefix)?;
            let preimage = sha256_hex(&bytes);
            let verify_owner = || -> Result<(), MutationError> {
                guard.ensure_owned().map_err(MutationError::Lock)?;
                create_guard.ensure_owned().map_err(MutationError::Lock)?;
                Ok(())
            };
            let changed = || MutationError::TaskChanged {
                id: change.old_id.clone(),
            };
            let spec = AtomicWrite {
                expected_preimage: &preimage,
                verify_owner: &verify_owner,
                changed: &changed,
            };
            write_document_atomically(&source, &target, &next_text, &spec)
                .map_err(|error| error.to_string())?;
            Ok(bytes)
        })();
        match step {
            Ok(bytes) => {
                outcome.repaired.push(change.clone());
                applied_changes.push((change.clone(), bytes));
            }
            Err(reason) => {
                return Err(repair_failure(
                    project,
                    &applied_changes,
                    &applied_moves,
                    &held_locks,
                    change.source_path.clone(),
                    reason,
                ));
            }
        }
    }
    for movement in &plan.archived_moves {
        let source = project.root.join(&movement.source_path);
        let target = project.root.join(&movement.target_path);
        let task_id = source
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.split(" - ").next().unwrap_or(stem).to_string())
            .unwrap_or_default();
        if !held_locks.contains_key(&task_id) {
            match acquire_task_lock(project, &task_id, &source) {
                Ok(guard) => {
                    held_locks.insert(task_id.clone(), guard);
                }
                Err(error) => {
                    return Err(repair_failure(
                        project,
                        &applied_changes,
                        &applied_moves,
                        &held_locks,
                        movement.source_path.clone(),
                        error.to_string(),
                    ));
                }
            }
        }
        let guard = held_locks
            .get(&task_id)
            .expect("the lock for this identity was just acquired");
        let step = (|| -> Result<(), String> {
            let bytes = fs::read(&source).map_err(|error| error.to_string())?;
            if String::from_utf8(bytes).is_err() {
                return Err("the file is not valid UTF-8".to_string());
            }
            let verify_owner = || -> Result<(), LifecycleError> {
                guard.ensure_owned()?;
                create_guard.ensure_owned()?;
                Ok(())
            };
            let file_name = movement
                .target_path
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_string();
            move_record(
                &source,
                &target,
                || LifecycleError::FileExists {
                    id: task_id.clone(),
                    operation: "archive",
                    file_name: file_name.clone(),
                },
                &verify_owner,
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        })();
        match step {
            Ok(()) => {
                outcome.moved.push(movement.clone());
                applied_moves.push((movement.clone(), task_id.clone()));
            }
            Err(reason) => {
                return Err(repair_failure(
                    project,
                    &applied_changes,
                    &applied_moves,
                    &held_locks,
                    movement.source_path.clone(),
                    reason,
                ));
            }
        }
    }
    outcome.blocked_reasons = plan.blocked_reasons.clone();
    Ok(outcome)
}

/// Rolls back everything a failed repair already applied and builds the error
/// that reports the failure, naming any rollback step that could not finish
/// instead of hiding the files it left behind.
fn repair_failure(
    project: &ProjectContext,
    applied_changes: &[(DuplicateRepairChange, Vec<u8>)],
    applied_moves: &[(ArchivedTaskMove, String)],
    held_locks: &HashMap<String, TaskLockGuard>,
    path: String,
    reason: String,
) -> DoctorError {
    let mut issues = Vec::new();
    for (movement, task_id) in applied_moves.iter().rev() {
        match held_locks.get(task_id) {
            Some(guard) => {
                if let Err(issue) = rollback_move(project, movement, guard) {
                    issues.push(issue);
                }
            }
            None => issues.push(format!(
                "the lock for {task_id} is no longer held; moved file {} was left in place",
                movement.target_path
            )),
        }
    }
    for (change, bytes) in applied_changes.iter().rev() {
        match held_locks.get(&change.old_id) {
            Some(guard) => {
                if let Err(issue) = rollback_change(project, change, bytes, guard) {
                    issues.push(issue);
                }
            }
            None => issues.push(format!(
                "the lock for {} is no longer held; repaired target {} was left in place",
                change.old_id, change.target_path
            )),
        }
    }
    let message = if issues.is_empty() {
        reason
    } else {
        format!(
            "{reason}\nRollback could not fully restore the corpus:\n- {}",
            issues.join("\n- ")
        )
    };
    DoctorError::Io { path, message }
}

/// Restores one renamed record from its original bytes and removes the
/// repaired target, refusing to overwrite a source recreated meanwhile.
fn rollback_change(
    project: &ProjectContext,
    change: &DuplicateRepairChange,
    bytes: &[u8],
    guard: &TaskLockGuard,
) -> Result<(), String> {
    guard.ensure_owned().map_err(|error| error.to_string())?;
    let source = project.root.join(&change.source_path);
    let target = project.root.join(&change.target_path);
    if fs::symlink_metadata(&source).is_ok() {
        return Err(format!(
            "source {} was recreated during repair; target {} was left in place",
            change.source_path, change.target_path
        ));
    }
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let temp = source
        .parent()
        .map(|parent| parent.join(format!(".hodei-boards-rollback-{file_name}")))
        .unwrap_or_else(|| source.clone());
    let restore = fs::write(&temp, bytes).and_then(|()| fs::rename(&temp, &source));
    if let Err(error) = restore {
        let _ = fs::remove_file(&temp);
        return Err(format!("could not restore {}: {error}", change.source_path));
    }
    fs::remove_file(&target).map_err(|error| {
        format!(
            "restored {} but could not remove repaired target {}: {error}",
            change.source_path, change.target_path
        )
    })
}

/// Moves one archived record back to its source path, refusing to overwrite
/// a source recreated meanwhile.
fn rollback_move(
    project: &ProjectContext,
    movement: &ArchivedTaskMove,
    guard: &TaskLockGuard,
) -> Result<(), String> {
    guard.ensure_owned().map_err(|error| error.to_string())?;
    let source = project.root.join(&movement.source_path);
    let target = project.root.join(&movement.target_path);
    if fs::symlink_metadata(&source).is_ok() {
        return Err(format!(
            "source {} was recreated during repair; moved file {} was left in place",
            movement.source_path, movement.target_path
        ));
    }
    fs::rename(&target, &source).map_err(|error| {
        format!(
            "could not move {} back to {}: {error}",
            movement.target_path, movement.source_path
        )
    })
}
