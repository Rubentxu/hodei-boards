//! Milestone files and their planning operations.
//!
//! Milestones are Markdown records under \`backlog/milestones\` (and
//! \`backlog/archive/milestones\`) whose file name and frontmatter share one ID.
//! This module parses that representation, resolves task milestone selectors
//! to the stored ID, and applies the add/rename/remove/archive operations with
//! the same task-reference policy as the pinned upstream implementation.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::locks::acquire_create_lock;
use crate::mutate::{edit_task, EditTaskInput};
use crate::project::ProjectContext;
use crate::task::{compare_task_ids, load_all_tasks, normalize_due_date_value};

/// Typed failures of milestone operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MilestoneError {
    /// User input is not acceptable.
    Validation(String),
    /// The addressed milestone does not exist.
    NotFound(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl fmt::Display for MilestoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(message) | Self::NotFound(message) => f.write_str(message),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for MilestoneError {}

fn io_error(path: &Path, error: std::io::Error) -> MilestoneError {
    MilestoneError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

fn due_date_error() -> MilestoneError {
    MilestoneError::Validation(
        "Due date must be a date in YYYY-MM-DD format (for example, 2026-08-10).".to_string(),
    )
}

/// A milestone record read from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Milestone {
    /// Canonical identifier (for example m-0).
    pub id: String,
    /// Display title stored in frontmatter.
    pub title: String,
    /// Normalized day-only due date.
    pub due_date: Option<String>,
    /// Trimmed Description section body.
    pub description: String,
    /// Trimmed Markdown body after frontmatter.
    pub raw_content: String,
    /// File name inside the milestones directory.
    pub file_name: String,
    /// Absolute path of the milestone file.
    pub file_path: PathBuf,
    /// Whether the record lives in archive/milestones.
    pub archived: bool,
}

/// Task-reference policy used when a milestone is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskHandling {
    /// Clear the milestone from matching tasks.
    Clear,
    /// Keep task values unchanged.
    Keep,
    /// Point matching tasks at another active milestone.
    Reassign,
}

/// Due-date update requested by a milestone rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DueDateChange {
    /// Keep the current due date.
    Keep,
    /// Clear the due date.
    Clear,
    /// Set the due date to the provided value.
    Set(String),
}

/// Options for renaming a milestone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameMilestoneOptions {
    /// Update local task references; defaults to true.
    pub update_tasks: bool,
    /// Due-date policy.
    pub due_date: DueDateChange,
}

/// Observable result of a milestone rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameOutcome {
    /// Title before the rename.
    pub previous_title: String,
    /// Title after the rename.
    pub title: String,
    /// Milestone ID (unchanged).
    pub id: String,
    /// Whether the title changed.
    pub title_changed: bool,
    /// Whether the due date changed.
    pub due_date_changed: bool,
    /// Resulting due date.
    pub due_date: Option<String>,
    /// Matching task IDs updated.
    pub updated_task_ids: Vec<String>,
    /// Whether task updating was requested for a title change.
    pub updated_tasks: bool,
    /// Source file path.
    pub source_path: PathBuf,
    /// Target file path.
    pub target_path: PathBuf,
    /// Text printed for an unchanged rename.
    pub unchanged_message: Option<String>,
}

/// Observable result of a milestone removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveOutcome {
    /// Removed milestone title.
    pub title: String,
    /// Removed milestone ID.
    pub id: String,
    /// Applied task handling.
    pub handling: TaskHandling,
    /// Target milestone title when reassigning.
    pub reassign_title: Option<String>,
    /// Target milestone ID when reassigning.
    pub reassign_id: Option<String>,
    /// Matching task IDs updated.
    pub updated_task_ids: Vec<String>,
}

/// Observable result of archiving a milestone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveOutcome {
    /// Archived milestone title.
    pub title: String,
    /// Archived milestone ID.
    pub id: String,
}

/// One milestone bucket for \`milestone list\`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MilestoneBucket {
    /// Bucket milestone ID (None for tasks without milestone).
    pub id: Option<String>,
    /// Display label (entity title or ID).
    pub label: String,
    /// Whether this bucket collects tasks without a milestone.
    pub is_no_milestone: bool,
    /// Whether all tasks in the bucket are terminal.
    pub is_completed: bool,
    /// Number of terminal tasks.
    pub done_count: usize,
    /// Number of tasks in the bucket.
    pub total: usize,
    /// Due date shown for the milestone entity.
    pub due_date: Option<String>,
}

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

fn build_milestone_match_keys(name: &str, milestones: &[Milestone]) -> BTreeSet<String> {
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

fn build_milestone_record_match_keys(milestone: &Milestone) -> BTreeSet<String> {
    let mut keys = build_milestone_match_keys(&milestone.id, std::slice::from_ref(milestone));
    let title_key = milestone_key(&milestone.title);
    if !title_key.is_empty() {
        keys.insert(title_key);
    }
    keys
}

fn keys_intersect(left: &BTreeSet<String>, right: &BTreeSet<String>) -> bool {
    left.iter().any(|key| right.contains(key))
}

fn has_title_alias_collision(source: &Milestone, candidates: &[Milestone]) -> bool {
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

fn build_task_match_keys_for_milestone(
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

fn escape_title(title: &str) -> String {
    title.replace('\\', "\\\\").replace('"', "\\\"")
}

fn decode_double_quoted(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn decode_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        if trimmed.starts_with('\'') && trimmed.ends_with('\'') {
            return trimmed[1..trimmed.len() - 1].replace("''", "'");
        }
        if trimmed.starts_with('"') && trimmed.ends_with('"') {
            return decode_double_quoted(&trimmed[1..trimmed.len() - 1]);
        }
    }
    trimmed.to_string()
}

fn parse_milestone_content(
    content: &str,
    file_name: &str,
    file_path: &Path,
    archived: bool,
) -> Option<Milestone> {
    let split = crate::mutate::split_document(content)?;
    let mut id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut due_raw: Option<String> = None;
    for raw_line in split.header.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = crate::mutate::decode_yaml_key(&line[..colon]);
        let value = &line[colon + 1..];
        match key.as_str() {
            "id" => id = Some(decode_scalar(value)),
            "title" => title = Some(decode_scalar(value)),
            "due_date" => due_raw = Some(decode_scalar(value)),
            _ => {}
        }
    }
    let due_date = match due_raw.as_deref() {
        None => None,
        Some(value) if value.trim().is_empty() => None,
        Some(value) => {
            let normalized = normalize_due_date_value(value)?;
            Some(normalized)
        }
    };
    let raw_content = split.body.trim().to_string();
    let description = extract_description(&raw_content);
    Some(Milestone {
        id: id.unwrap_or_default(),
        title: title.unwrap_or_default(),
        due_date,
        description,
        raw_content,
        file_name: file_name.to_string(),
        file_path: file_path.to_path_buf(),
        archived,
    })
}

fn extract_description(body: &str) -> String {
    let mut in_section = false;
    let mut lines: Vec<&str> = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim_end_matches('\r');
        if let Some(rest) = trimmed.strip_prefix("## ") {
            if in_section {
                break;
            }
            if rest.trim().eq_ignore_ascii_case("Description") {
                in_section = true;
                continue;
            }
        }
        if in_section {
            lines.push(trimmed);
        }
    }
    if !in_section {
        return String::new();
    }
    lines.join("\n").trim().to_string()
}

fn list_milestones_in_dir(dir: &Path, archived: bool) -> Vec<Milestone> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut milestones: Vec<Milestone> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if file_name.eq_ignore_ascii_case("readme.md") {
            continue;
        }
        if !file_name.starts_with("m-") || !file_name.ends_with(".md") {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(milestone) = parse_milestone_content(&content, file_name, &path, archived) {
            milestones.push(milestone);
        }
    }
    milestones.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    milestones
}

/// Lists active milestone files ordered by ID.
#[must_use]
pub fn list_active_milestones(project: &ProjectContext) -> Vec<Milestone> {
    list_milestones_in_dir(&project.backlog_path.join("milestones"), false)
}

/// Lists archived milestone files ordered by ID.
#[must_use]
pub fn list_archived_milestones(project: &ProjectContext) -> Vec<Milestone> {
    list_milestones_in_dir(
        &project.backlog_path.join("archive").join("milestones"),
        true,
    )
}

/// Reads milestone ID/title pairs for task-selector resolution.
pub(crate) fn milestone_ref_pairs(dir: &Path) -> Vec<(String, String)> {
    list_milestones_in_dir(dir, false)
        .into_iter()
        .filter(|milestone| !milestone.id.is_empty() && !milestone.title.is_empty())
        .map(|milestone| (milestone.id, milestone.title))
        .collect()
}

fn build_milestone_filename(id: &str, title: &str) -> String {
    let filtered: String = title
        .chars()
        .filter(|ch| !matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();
    let mut collapsed = String::new();
    let mut in_space = false;
    for ch in filtered.chars() {
        if ch.is_whitespace() {
            if !in_space {
                collapsed.push('-');
                in_space = true;
            }
        } else {
            collapsed.push(ch);
            in_space = false;
        }
    }
    let safe: String = collapsed.to_lowercase().chars().take(50).collect();
    format!("{id} - {safe}.md")
}

fn serialize_milestone_content(
    id: &str,
    title: &str,
    raw_content: &str,
    due_date: Option<&str>,
) -> String {
    let mut out = format!("---\nid: {id}\ntitle: \"{}\"\n", escape_title(title));
    if let Some(due) = due_date {
        out.push_str(&format!("due_date: \"{due}\"\n"));
    }
    out.push_str("---\n\n");
    out.push_str(raw_content.trim());
    out.push('\n');
    out
}

fn rewrite_default_milestone_description(
    raw_content: &str,
    previous_title: &str,
    next_title: &str,
) -> String {
    let default_description = format!("Milestone: {previous_title}");
    let lines: Vec<&str> = raw_content.split('\n').collect();
    let mut heading_index: Option<usize> = None;
    let mut heading_end: Option<usize> = None;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_end_matches('\r');
        if let Some(rest) = trimmed.strip_prefix("## ") {
            let heading = rest.trim();
            if heading.eq_ignore_ascii_case("Description") {
                heading_index = Some(index);
                heading_end = Some(index + 1);
                break;
            }
        }
    }
    let (Some(_heading), Some(mut body_start)) = (heading_index, heading_end) else {
        return raw_content.to_string();
    };
    while body_start < lines.len() && lines[body_start].trim().is_empty() {
        body_start += 1;
    }
    let mut body_end = lines.len();
    for (index, line) in lines.iter().enumerate().skip(body_start) {
        if line.trim_end_matches('\r').starts_with("## ") {
            body_end = index;
            break;
        }
    }
    let body = lines[body_start..body_end].join("\n");
    let trimmed_body = body.trim();
    if trimmed_body != default_description {
        return raw_content.to_string();
    }
    let trailing_ws = body[body.trim_end().len()..].to_string();
    let mut output: Vec<String> = Vec::new();
    output.extend(lines[..body_start].iter().map(|line| line.to_string()));
    output.push(format!("Milestone: {next_title}{trailing_ws}"));
    output.extend(lines[body_end..].iter().map(|line| line.to_string()));
    output.join("\n")
}

fn find_active_by_alias(name: &str, active: &[Milestone]) -> Option<Milestone> {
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

fn local_active_tasks(project: &ProjectContext) -> Result<Vec<crate::task::Task>, MilestoneError> {
    load_all_tasks(project)
        .map(|tasks| tasks.into_iter().filter(|task| !task.archived).collect())
        .map_err(|error| MilestoneError::Validation(error.to_string()))
}

fn task_matches_keys(task: &crate::task::Task, keys: &BTreeSet<String>) -> bool {
    let Some(milestone) = task.milestone.as_deref() else {
        return false;
    };
    keys.contains(&milestone_key(milestone))
}

fn edit_task_milestone(
    project: &ProjectContext,
    task_id: &str,
    milestone: Option<&str>,
) -> Result<(), MilestoneError> {
    edit_task(
        project,
        task_id,
        EditTaskInput {
            milestone: Some(milestone.map(str::to_string)),
            ..EditTaskInput::default()
        },
    )
    .map(|_| ())
    .map_err(|error| MilestoneError::Validation(error.to_string()))
}

fn rollback_task_milestones(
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

fn next_milestone_id(project: &ProjectContext) -> Result<u64, MilestoneError> {
    let mut existing: Vec<u64> = Vec::new();
    for dir in [
        project.backlog_path.join("milestones"),
        project.backlog_path.join("archive").join("milestones"),
    ] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if file_name.eq_ignore_ascii_case("readme.md") {
                continue;
            }
            let mut parsed: Option<u64> = None;
            if let Ok(content) = fs::read_to_string(&path) {
                if let Some(split) = crate::mutate::split_document(&content) {
                    for raw_line in split.header.lines() {
                        let line = raw_line.trim_end_matches('\r');
                        if let Some(rest) = line.strip_prefix("id:") {
                            let id = decode_scalar(rest);
                            let lower = id.to_lowercase();
                            if let Some(rest) = lower.strip_prefix("m-") {
                                if rest.chars().all(|ch| ch.is_ascii_digit()) {
                                    parsed = rest.parse::<u64>().ok();
                                }
                            }
                            break;
                        }
                    }
                }
            }
            if parsed.is_none() {
                let lower = file_name.to_lowercase();
                if let Some(rest) = lower.strip_prefix("m-") {
                    let digits: String =
                        rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
                    if !digits.is_empty() {
                        parsed = digits.parse::<u64>().ok();
                    }
                }
            }
            if let Some(number) = parsed {
                existing.push(number);
            }
        }
    }
    Ok(existing.into_iter().max().map_or(0, |max| max + 1))
}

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
    let normalized_due = match due_date {
        None => None,
        Some(value) if value.trim().is_empty() => None,
        Some(value) => Some(normalize_due_date_value(value).ok_or_else(due_date_error)?),
    };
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
    let _guard = acquire_create_lock(project)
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
    fs::write(&file_path, &content).map_err(|error| io_error(&file_path, error))?;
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
    let requested_due = match &options.due_date {
        DueDateChange::Keep => source.due_date.clone(),
        DueDateChange::Clear => None,
        DueDateChange::Set(value) => {
            Some(normalize_due_date_value(value).ok_or_else(due_date_error)?)
        }
    };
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
    let next_raw =
        rewrite_default_milestone_description(&source.raw_content, &source.title, &to_name);
    let next_content =
        serialize_milestone_content(&source.id, &to_name, &next_raw, requested_due.as_deref());
    if source_path != target_path {
        fs::rename(&source_path, &target_path).map_err(|_| {
            MilestoneError::Validation(format!("Failed to rename milestone \"{}\".", source.title))
        })?;
    }
    if let Err(error) = fs::write(&target_path, &next_content) {
        if source_path != target_path {
            let _ = fs::rename(&target_path, &source_path);
        }
        return Err(io_error(&target_path, error));
    }
    let mut previous: Vec<(String, Option<String>)> = Vec::new();
    let mut updated_task_ids: Vec<String> = Vec::new();
    if should_update_tasks {
        for task in &matches {
            previous.push((task.id.clone(), task.milestone.clone()));
            if let Err(error) = edit_task_milestone(project, &task.id, Some(&source.id)) {
                let failed_rollback = rollback_task_milestones(project, &previous);
                let _ = fs::rename(&target_path, &source_path);
                let _ = fs::write(
                    &source_path,
                    serialize_milestone_content(
                        &source.id,
                        &source.title,
                        &source.raw_content,
                        source.due_date.as_deref(),
                    ),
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

/// Removes a milestone by moving it to the archive and applying the requested task policy.
pub fn remove_milestone(
    project: &ProjectContext,
    name: &str,
    handling: TaskHandling,
    reassign_to: Option<&str>,
) -> Result<RemoveOutcome, MilestoneError> {
    let name = normalize_milestone_name(name);
    if name.is_empty() {
        return Err(MilestoneError::Validation(
            "Milestone name cannot be empty.".to_string(),
        ));
    }
    let file_milestones = list_active_milestones(project);
    let archived_milestones = list_archived_milestones(project);
    let source = find_active_by_alias(&name, &file_milestones)
        .ok_or_else(|| MilestoneError::NotFound(format!("Milestone not found: \"{name}\"")))?;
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
            .collect()
    } else {
        Vec::new()
    };
    let mut previous: Vec<(String, Option<String>)> = Vec::new();
    let mut updated_task_ids: Vec<String> = Vec::new();
    if handling != TaskHandling::Keep {
        for task in &matches {
            previous.push((task.id.clone(), task.milestone.clone()));
            let value = match handling {
                TaskHandling::Reassign => Some(target.as_ref().expect("target").id.as_str()),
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
                    "Failed while updating tasks for milestone removal \"{}\"{detail}: {error}",
                    source.title
                )));
            }
            updated_task_ids.push(task.id.clone());
        }
        updated_task_ids.sort();
    }
    let archive_dir = project.backlog_path.join("archive").join("milestones");
    fs::create_dir_all(&archive_dir).map_err(|error| io_error(&archive_dir, error))?;
    let target_path = archive_dir.join(&source.file_name);
    if fs::rename(&source.file_path, &target_path).is_err() {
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
    let archive_dir = project.backlog_path.join("archive").join("milestones");
    fs::create_dir_all(&archive_dir).map_err(|error| io_error(&archive_dir, error))?;
    let target_path = archive_dir.join(&source.file_name);
    fs::rename(&source.file_path, &target_path)
        .map_err(|_| MilestoneError::Validation(format!("Milestone not found: \"{name}\"")))?;
    Ok(ArchiveOutcome {
        title: source.title,
        id: source.id,
    })
}

fn build_alias_map(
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

fn canonicalize_milestone_value(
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

fn collect_archived_milestone_keys(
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

/// Formats the task ID list shown in rename/remove summaries.
#[must_use]
pub fn format_task_id_summary(task_ids: &[String]) -> String {
    format_task_id_list(task_ids)
}

/// Escapes and serializes a milestone document (used by tests and diagnostics).
#[must_use]
pub fn render_milestone_document(
    id: &str,
    title: &str,
    raw_content: &str,
    due_date: Option<&str>,
) -> String {
    serialize_milestone_content(id, title, raw_content, due_date)
}
