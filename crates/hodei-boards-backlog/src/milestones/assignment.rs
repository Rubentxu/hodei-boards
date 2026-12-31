//! Milestone selector resolution and task assignment: canonical ID
//! keys, alias matching, task edits with rollback and the removal
//! task policy.

use std::collections::{BTreeSet, HashSet};

use super::{Milestone, MilestoneError, TaskHandling};
use crate::mutate::{edit_task, EditTaskInput, MutationError, Patch};
use crate::project::ProjectContext;
use crate::task::load_all_tasks;

/// Trims a milestone name the same way the oracle stores it.
#[must_use]
pub fn normalize_milestone_name(name: &str) -> String {
    name.trim().to_string()
}

/// Lowercase comparison key for milestone names and IDs.
#[must_use]
pub fn milestone_key(name: &str) -> String {
    normalize_milestone_name(name).to_lowercase()
}

fn canonical_decimal(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let stripped = trimmed.trim_start_matches('0');
    Some(if stripped.is_empty() { "0" } else { stripped }.to_string())
}

fn canonical_milestone_id_value(value: &str) -> Option<String> {
    let normalized = value.trim();
    if let Some(numeric) = canonical_decimal(normalized) {
        return Some(format!("m-{numeric}"));
    }
    let lower = normalized.to_lowercase();
    let rest = lower.strip_prefix("m-")?;
    let numeric = canonical_decimal(rest)?;
    Some(format!("m-{numeric}"))
}

fn milestone_lookup_keys(value: &str) -> Vec<String> {
    let normalized = normalize_milestone_name(value);
    let base = normalized.to_lowercase();
    if base.is_empty() {
        return Vec::new();
    }
    let mut keys = vec![base.clone()];
    let mut add = |key: String| {
        if !keys.contains(&key) {
            keys.push(key);
        }
    };
    if let Some(numeric) = canonical_decimal(&normalized) {
        add(numeric.clone());
        add(format!("m-{numeric}"));
        return keys;
    }
    if let Some(rest) = normalized.to_lowercase().strip_prefix("m-") {
        if let Some(numeric) = canonical_decimal(rest) {
            add(format!("m-{numeric}"));
            add(numeric);
        }
    }
    keys
}

fn milestone_id_alias_keys(id: &str) -> BTreeSet<String> {
    milestone_lookup_keys(id).into_iter().collect()
}

fn find_matching_milestone_id(name: &str, milestones: &[&Milestone]) -> Option<String> {
    let normalized = normalize_milestone_name(name);
    let input_key = normalized.to_lowercase();
    if let Some(milestone) = milestones
        .iter()
        .find(|milestone| milestone_key(&milestone.id) == input_key)
    {
        return Some(milestone.id.clone());
    }
    if let Some(canonical) = canonical_milestone_id_value(&normalized) {
        if let Some(milestone) = milestones
            .iter()
            .find(|milestone| milestone_key(&milestone.id) == canonical)
        {
            return Some(milestone.id.clone());
        }
    }
    let lookup: HashSet<String> = milestone_lookup_keys(&normalized).into_iter().collect();
    milestones
        .iter()
        .find(|milestone| {
            milestone_id_alias_keys(&milestone.id)
                .iter()
                .any(|key| lookup.contains(key))
        })
        .map(|milestone| milestone.id.clone())
}

/// Resolves a milestone selector to the stored milestone ID when it matches an
/// active or archived milestone record; otherwise returns the trimmed input.
#[must_use]
pub fn resolve_milestone_storage_value(
    name: &str,
    active: &[Milestone],
    archived: &[Milestone],
) -> String {
    let normalized = normalize_milestone_name(name);
    if normalized.is_empty() {
        return normalized;
    }
    let input_key = normalized.to_lowercase();
    let looks_like_id = normalized.chars().all(|ch| ch.is_ascii_digit())
        || normalized
            .to_lowercase()
            .strip_prefix("m-")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()));
    let active_refs: Vec<&Milestone> = active.iter().collect();
    let archived_refs: Vec<&Milestone> = archived.iter().collect();
    let resolve_by_alias = |milestones: &[&Milestone]| -> Option<String> {
        let id_match = find_matching_milestone_id(&normalized, milestones);
        let title_matches: Vec<&&Milestone> = milestones
            .iter()
            .filter(|milestone| milestone_key(&milestone.title) == input_key)
            .collect();
        let title_match = if title_matches.len() == 1 {
            Some(title_matches[0].id.clone())
        } else {
            None
        };
        if looks_like_id {
            id_match
        } else {
            title_match.or(id_match)
        }
    };
    let active_title_matches = active
        .iter()
        .filter(|milestone| milestone_key(&milestone.title) == input_key)
        .count();
    if looks_like_id {
        if let Some(id) = find_matching_milestone_id(&normalized, &active_refs) {
            return id;
        }
        if let Some(id) = find_matching_milestone_id(&normalized, &archived_refs) {
            return id;
        }
        if active_title_matches == 1 {
            if let Some(milestone) = active
                .iter()
                .find(|milestone| milestone_key(&milestone.title) == input_key)
            {
                return milestone.id.clone();
            }
        }
        if active_title_matches > 1 {
            return normalized;
        }
        let archived_title_matches: Vec<&Milestone> = archived
            .iter()
            .filter(|milestone| milestone_key(&milestone.title) == input_key)
            .collect();
        if archived_title_matches.len() == 1 {
            return archived_title_matches[0].id.clone();
        }
        return normalized;
    }
    if let Some(id) = resolve_by_alias(&active_refs) {
        return id;
    }
    if active_title_matches > 1 {
        return normalized;
    }
    resolve_by_alias(&archived_refs).unwrap_or(normalized)
}

/// Builds the lookup keys that match a milestone name or ID.
#[must_use]
pub fn build_milestone_match_keys(name: &str, milestones: &[Milestone]) -> BTreeSet<String> {
    let normalized = normalize_milestone_name(name);
    let mut keys: BTreeSet<String> = milestone_lookup_keys(&normalized).into_iter().collect();
    let input_key = normalized.to_lowercase();
    if input_key.is_empty() {
        return keys;
    }
    let refs: Vec<&Milestone> = milestones.iter().collect();
    if find_matching_milestone_id(&normalized, &refs).is_some() {
        return keys;
    }
    let title_matches: Vec<&Milestone> = milestones
        .iter()
        .filter(|milestone| milestone_key(&milestone.title) == input_key)
        .collect();
    if title_matches.len() == 1 {
        for key in milestone_lookup_keys(&title_matches[0].id) {
            keys.insert(key);
        }
    }
    keys
}

pub(super) fn build_milestone_record_match_keys(milestone: &Milestone) -> BTreeSet<String> {
    let mut keys = build_milestone_match_keys(&milestone.id, std::slice::from_ref(milestone));
    let title_key = milestone_key(&milestone.title);
    if !title_key.is_empty() {
        keys.insert(title_key);
    }
    keys
}

pub(super) fn keys_intersect(left: &BTreeSet<String>, right: &BTreeSet<String>) -> bool {
    left.iter().any(|key| right.contains(key))
}

pub(super) fn has_title_alias_collision(source: &Milestone, candidates: &[Milestone]) -> bool {
    let source_id_key = milestone_key(&source.id);
    let source_title_key = milestone_key(&source.title);
    if source_title_key.is_empty() {
        return false;
    }
    candidates.iter().any(|candidate| {
        if milestone_key(&candidate.id) == source_id_key {
            return false;
        }
        build_milestone_record_match_keys(candidate).contains(&source_title_key)
    })
}

pub(super) fn build_task_match_keys_for_milestone(
    name: &str,
    milestone: Option<&Milestone>,
    include_title_match: bool,
) -> BTreeSet<String> {
    let Some(milestone) = milestone else {
        return build_milestone_match_keys(name, &[]);
    };
    let base = if include_title_match {
        name
    } else {
        milestone.id.as_str()
    };
    let mut keys = build_milestone_match_keys(base, std::slice::from_ref(milestone));
    for key in build_milestone_match_keys(&milestone.id, std::slice::from_ref(milestone)) {
        keys.insert(key);
    }
    let title_key = milestone_key(&milestone.title);
    if !title_key.is_empty() {
        if include_title_match {
            keys.insert(title_key);
        } else {
            keys.remove(&title_key);
        }
    }
    keys
}

pub(super) fn find_active_by_alias(name: &str, active: &[Milestone]) -> Option<Milestone> {
    let normalized = normalize_milestone_name(name);
    let key = milestone_key(&normalized);
    if key.is_empty() {
        return None;
    }
    let resolved = resolve_milestone_storage_value(&normalized, active, &[]);
    let resolved_key = milestone_key(&resolved);
    if let Some(found) = active
        .iter()
        .find(|milestone| milestone_key(&milestone.id) == resolved_key)
    {
        return Some(found.clone());
    }
    let title_matches: Vec<&Milestone> = active
        .iter()
        .filter(|milestone| milestone_key(&milestone.title) == key)
        .collect();
    if title_matches.len() == 1 {
        return Some(title_matches[0].clone());
    }
    None
}

pub(super) fn local_active_tasks(
    project: &ProjectContext,
) -> Result<Vec<crate::task::Task>, MilestoneError> {
    load_all_tasks(project)
        .map(|tasks| tasks.into_iter().filter(|task| !task.archived).collect())
        .map_err(|error| MilestoneError::Validation(error.to_string()))
}

pub(super) fn task_matches_keys(task: &crate::task::Task, keys: &BTreeSet<String>) -> bool {
    let Some(milestone) = task.milestone.as_deref() else {
        return false;
    };
    keys.contains(&milestone_key(milestone))
}

pub(super) fn edit_task_milestone(
    project: &ProjectContext,
    task_id: &str,
    milestone: Option<&str>,
) -> Result<(), MilestoneError> {
    edit_task(
        project,
        task_id,
        EditTaskInput {
            milestone: Patch::from(Some(milestone.map(str::to_string))),
            ..EditTaskInput::default()
        },
    )
    .map(|_| ())
    .map_err(|error| MilestoneError::Validation(error.to_string()))
}

pub(super) fn rollback_task_milestones(
    project: &ProjectContext,
    previous: &[(String, Option<String>)],
) -> Vec<String> {
    let mut failed = Vec::new();
    for (task_id, milestone) in previous {
        if edit_task_milestone(project, task_id, milestone.as_deref()).is_err() {
            failed.push(task_id.clone());
        }
    }
    failed.sort();
    failed
}

fn format_task_id_list(task_ids: &[String]) -> String {
    const LIMIT: usize = 20;
    if task_ids.is_empty() {
        return String::new();
    }
    let shown = &task_ids[..task_ids.len().min(LIMIT)];
    let suffix = if task_ids.len() > LIMIT {
        format!(" (and {} more)", task_ids.len() - LIMIT)
    } else {
        String::new()
    };
    format!("{}{}", shown.join(", "), suffix)
}

/// Task-id membership for the hosted milestone filter: an id is
/// allowed only when the caller lists it (write decision already
/// taken by the caller); `None` allows every match (local profile).
pub(super) fn milestone_task_allowed(task_id: &str, allowed_task_ids: Option<&[String]>) -> bool {
    allowed_task_ids.is_none_or(|allowed| {
        allowed
            .iter()
            .any(|candidate| crate::task::task_ids_equal(candidate, task_id, "task"))
    })
}

/// Task edits applied by a milestone removal, with the values needed to roll
/// them back when the removal does not commit.
#[derive(Debug)]
pub(super) struct RemovalTaskUpdates {
    /// Identifiers of the tasks whose milestone changed.
    pub(super) updated_task_ids: Vec<String>,
    /// Milestone of every edited task before the edit.
    pub(super) previous: Vec<(String, Option<String>)>,
}

/// Applies the task policy of a milestone removal while the milestone identity
/// lock is held.
///
/// The ownership check runs before every edit, so a lock reclaimed while the
/// tasks are updated rolls those edits back and fails the removal instead of
/// leaving the corpus half-updated.
pub(super) fn apply_removal_task_policy(
    project: &ProjectContext,
    source_title: &str,
    matches: &[crate::task::Task],
    handling: TaskHandling,
    target: Option<&Milestone>,
    verify_owner: &dyn Fn() -> Result<(), MutationError>,
) -> Result<RemovalTaskUpdates, MilestoneError> {
    let mut previous: Vec<(String, Option<String>)> = Vec::new();
    let mut updated_task_ids: Vec<String> = Vec::new();
    for task in matches {
        if let Err(error) = verify_owner() {
            let failed_rollback = rollback_task_milestones(project, &previous);
            let detail = if failed_rollback.is_empty() {
                String::new()
            } else {
                format!(" (failed rollback for: {})", failed_rollback.join(", "))
            };
            return Err(MilestoneError::Validation(format!(
                "Failed while updating tasks for milestone removal \"{source_title}\"{detail}: {error}"
            )));
        }
        previous.push((task.id.clone(), task.milestone.clone()));
        let value = match handling {
            TaskHandling::Reassign => Some(target.expect("target").id.as_str()),
            _ => None,
        };
        if let Err(error) = edit_task_milestone(project, &task.id, value) {
            let failed_rollback = rollback_task_milestones(project, &previous);
            let detail = if failed_rollback.is_empty() {
                String::new()
            } else {
                format!(" (failed rollback for: {})", failed_rollback.join(", "))
            };
            return Err(MilestoneError::Validation(format!(
                "Failed while updating tasks for milestone removal \"{source_title}\"{detail}: {error}"
            )));
        }
        updated_task_ids.push(task.id.clone());
    }
    updated_task_ids.sort();
    Ok(RemovalTaskUpdates {
        updated_task_ids,
        previous,
    })
}

pub(super) fn build_alias_map(
    active: &[Milestone],
    archived: &[Milestone],
) -> std::collections::HashMap<String, String> {
    let mut alias_map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut reserved_id_keys: HashSet<String> = HashSet::new();
    for milestone in active.iter().chain(archived.iter()) {
        for key in milestone_lookup_keys(&milestone.id) {
            reserved_id_keys.insert(key);
        }
    }
    for milestone in active {
        let normalized_id = normalize_milestone_name(&milestone.id);
        if normalized_id.is_empty() {
            continue;
        }
        let id_key = milestone_key(&normalized_id);
        alias_map
            .entry(id_key)
            .or_insert_with(|| normalized_id.clone());
        for key in milestone_lookup_keys(&normalized_id) {
            alias_map
                .entry(key)
                .or_insert_with(|| normalized_id.clone());
        }
    }
    let mut active_title_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for milestone in active {
        let key = milestone_key(&milestone.title);
        if !key.is_empty() {
            *active_title_counts.entry(key).or_insert(0) += 1;
        }
    }
    for milestone in active {
        let title_key = milestone_key(&milestone.title);
        if title_key.is_empty()
            || reserved_id_keys.contains(&title_key)
            || active_title_counts.get(&title_key).copied().unwrap_or(0) != 1
        {
            continue;
        }
        alias_map
            .entry(title_key)
            .or_insert_with(|| normalize_milestone_name(&milestone.id));
    }
    let mut archived_title_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for milestone in archived {
        let key = milestone_key(&milestone.title);
        if key.is_empty() || active_title_counts.contains_key(&key) {
            continue;
        }
        *archived_title_counts.entry(key).or_insert(0) += 1;
    }
    for milestone in archived {
        let normalized_id = normalize_milestone_name(&milestone.id);
        if normalized_id.is_empty() {
            continue;
        }
        let id_key = milestone_key(&normalized_id);
        alias_map
            .entry(id_key)
            .or_insert_with(|| normalized_id.clone());
        for key in milestone_lookup_keys(&normalized_id) {
            alias_map
                .entry(key)
                .or_insert_with(|| normalized_id.clone());
        }
        let title_key = milestone_key(&milestone.title);
        if title_key.is_empty()
            || active_title_counts.contains_key(&title_key)
            || reserved_id_keys.contains(&title_key)
        {
            continue;
        }
        if archived_title_counts.get(&title_key).copied().unwrap_or(0) == 1 {
            alias_map
                .entry(title_key)
                .or_insert_with(|| normalized_id.clone());
        }
    }
    alias_map
}

pub(super) fn canonicalize_milestone_value(
    value: Option<&str>,
    alias_map: &std::collections::HashMap<String, String>,
) -> String {
    let normalized = normalize_milestone_name(value.unwrap_or(""));
    if normalized.is_empty() {
        return String::new();
    }
    let key = milestone_key(&normalized);
    if let Some(found) = alias_map.get(&key) {
        return found.clone();
    }
    if let Some(canonical) = canonical_milestone_id_value(&normalized) {
        if let Some(found) = alias_map.get(&canonical) {
            return found.clone();
        }
        let numeric = canonical.trim_start_matches("m-");
        if let Some(found) = alias_map.get(numeric) {
            return found.clone();
        }
    }
    if let Some(numeric) = canonical_decimal(&normalized) {
        if let Some(found) = alias_map.get(&format!("m-{numeric}")) {
            return found.clone();
        }
        if let Some(found) = alias_map.get(&numeric) {
            return found.clone();
        }
    }
    normalized
}

/// Collects the lookup keys that only archived milestones own, mirroring
/// the snapshot `collectArchivedMilestoneKeys` rule.
#[must_use]
pub fn collect_archived_milestone_keys(
    archived: &[Milestone],
    active: &[Milestone],
) -> HashSet<String> {
    let active_titles: HashSet<String> = active
        .iter()
        .map(|milestone| milestone_key(&milestone.title))
        .filter(|key| !key.is_empty())
        .collect();
    let mut keys = HashSet::new();
    for milestone in archived {
        let id_key = milestone_key(&milestone.id);
        if !id_key.is_empty() {
            keys.insert(id_key);
        }
        let title_key = milestone_key(&milestone.title);
        if !title_key.is_empty() && !active_titles.contains(&title_key) {
            keys.insert(title_key);
        }
    }
    keys
}

/// Formats the task ID list shown in rename/remove summaries.
#[must_use]
pub fn format_task_id_summary(task_ids: &[String]) -> String {
    format_task_id_list(task_ids)
}
