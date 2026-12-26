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

use crate::locks::{
    acquire_content_record_lock, acquire_create_lock, ensure_session_checkout_current, sha256_hex,
    ContentRecordLockGuard, LockError,
};
use crate::mutate::{
    edit_task, move_to_new_path, write_document_atomically, write_new_file_owned, AtomicWrite,
    EditTaskInput, MutationError,
};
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

/// Lock scope of the per-milestone identity lock.
const MILESTONE_LOCK_SCOPE: &str = "milestone";

impl From<LockError> for MilestoneError {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Io { path, message } => MilestoneError::Io { path, message },
            other => MilestoneError::Validation(other.to_string()),
        }
    }
}

impl From<MutationError> for MilestoneError {
    fn from(error: MutationError) -> Self {
        match error {
            MutationError::Io { path, message } => MilestoneError::Io { path, message },
            MutationError::Lock(error) => error.into(),
            other => MilestoneError::Validation(other.to_string()),
        }
    }
}

/// Ownership check shared by every milestone write.
///
/// The write only commits while the milestone identity lock is still owned by
/// this process, so a writer whose lock was reclaimed fails closed instead of
/// overwriting a confirmed update.
fn milestone_owner_check(
    guard: Option<&ContentRecordLockGuard>,
) -> impl Fn() -> Result<(), MutationError> + '_ {
    move || {
        if let Some(guard) = guard {
            guard.ensure_owned().map_err(MutationError::Lock)?;
        }
        Ok(())
    }
}

/// Reports an atomic write failure against the milestone file the user
/// addressed, instead of the internal temporary path of the exchange.
fn milestone_write_error(path: &Path, error: MutationError) -> MilestoneError {
    match error {
        MutationError::Io { message, .. } => MilestoneError::Io {
            path: path.display().to_string(),
            message,
        },
        MutationError::Lock(error) => error.into(),
        other => MilestoneError::Validation(other.to_string()),
    }
}

/// Restores the original milestone content after a failed rename.
///
/// The rollback uses the same atomic exchange as the commit, so the record
/// keeps its original bytes and never lands truncated.
fn restore_milestone_content(
    source_path: &Path,
    target_path: &Path,
    original_content: &str,
    written_content: &str,
    verify_owner: &dyn Fn() -> Result<(), MutationError>,
    id: &str,
) -> Result<(), MutationError> {
    let written_preimage = sha256_hex(written_content.as_bytes());
    let changed = || MutationError::Validation(milestone_changed_message(id));
    let spec = AtomicWrite {
        expected_preimage: &written_preimage,
        verify_owner,
        changed: &changed,
    };
    write_document_atomically(target_path, source_path, original_content, &spec)
}

/// Message reported when the milestone file changed between the read and the
/// committed write.
fn milestone_changed_message(id: &str) -> String {
    format!(
        "Milestone {id} changed on disk before the write was committed; retry to apply the change."
    )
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
    /// Milestone snapshot as it was archived.
    pub milestone: Milestone,
}

/// Observable result of restoring an archived milestone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Restored milestone title.
    pub title: String,
    /// Restored milestone ID.
    pub id: String,
    /// Milestone snapshot as it was restored.
    pub milestone: Milestone,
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

/// Task-id membership for the hosted milestone filter: an id is
/// allowed only when the caller lists it (write decision already
/// taken by the caller); `None` allows every match (local profile).
fn milestone_task_allowed(task_id: &str, allowed_task_ids: Option<&[String]>) -> bool {
    allowed_task_ids.is_none_or(|allowed| {
        allowed
            .iter()
            .any(|candidate| crate::task::task_ids_equal(candidate, task_id, "task"))
    })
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

/// Task edits applied by a milestone removal, with the values needed to roll
/// them back when the removal does not commit.
#[derive(Debug)]
struct RemovalTaskUpdates {
    /// Identifiers of the tasks whose milestone changed.
    updated_task_ids: Vec<String>,
    /// Milestone of every edited task before the edit.
    previous: Vec<(String, Option<String>)>,
}

/// Applies the task policy of a milestone removal while the milestone identity
/// lock is held.
///
/// The ownership check runs before every edit, so a lock reclaimed while the
/// tasks are updated rolls those edits back and fails the removal instead of
/// leaving the corpus half-updated.
fn apply_removal_task_policy(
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    const CONFIG: &str = "project_name: \"Milestone Fencing\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n";
    const MILESTONE: &str =
        "---\nid: m-0\ntitle: \"Release Uno\"\n---\n\n## Description\n\nMilestone: Release Uno\n";

    fn temp_project(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "hodei-milestones-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        for dir in [
            "backlog/tasks",
            "backlog/milestones",
            "backlog/archive/milestones",
        ] {
            fs::create_dir_all(root.join(dir)).expect("create project dir");
        }
        fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
        root
    }

    fn rename_options() -> RenameMilestoneOptions {
        RenameMilestoneOptions {
            update_tasks: true,
            due_date: DueDateChange::Keep,
        }
    }

    #[test]
    fn rename_milestone_fails_closed_when_the_identity_lock_is_held() {
        let root = temp_project("lock-held");
        let path = root.join("backlog/milestones/m-0 - release-uno.md");
        fs::write(&path, MILESTONE).expect("write milestone");
        let before = fs::read(&path).expect("read milestone");
        let project = ProjectContext::open(&root).expect("open project");
        let lock = crate::locks::content_record_lock_path(
            &project.backlog_path,
            MILESTONE_LOCK_SCOPE,
            "m-0",
        );
        fs::create_dir_all(&lock).expect("hold the identity lock");
        let error = rename_milestone(&project, "Release Uno", "Release Dos", &rename_options())
            .expect_err("a held identity lock must block the rename");
        assert!(
            matches!(&error, MilestoneError::Validation(message) if message.contains("being modified by another process")),
            "unexpected error: {error:?}"
        );
        assert_eq!(
            fs::read(&path).expect("read milestone"),
            before,
            "the milestone file must stay untouched"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn milestone_identity_lock_is_released_after_a_rename() {
        let root = temp_project("lock-released");
        let path = root.join("backlog/milestones/m-0 - release-uno.md");
        fs::write(&path, MILESTONE).expect("write milestone");
        let project = ProjectContext::open(&root).expect("open project");
        rename_milestone(&project, "Release Uno", "Release Dos", &rename_options())
            .expect("rename milestone");
        let locks = project.backlog_path.join(".locks");
        let held: Vec<String> = fs::read_dir(&locks)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.starts_with("milestone-"))
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            held.is_empty(),
            "the identity lock must be released: {held:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    fn write_task(root: &Path, id: &str, title: &str) {
        let content = format!(
            "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\npriority: medium\nordinal: 1\nmilestone: m-0\n---\n\n## Description\n\n{title} body.\n"
        );
        fs::write(
            root.join(format!("backlog/tasks/{id} - {title}.md")),
            content,
        )
        .expect("write task");
    }

    #[test]
    fn removal_task_policy_rolls_back_the_edited_tasks_when_the_lock_is_lost() {
        let root = temp_project("lock-lost");
        fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
        write_task(&root, "TASK-1", "First");
        write_task(&root, "TASK-2", "Second");
        let project = ProjectContext::open(&root).expect("open project");
        let matches: Vec<crate::task::Task> = local_active_tasks(&project)
            .expect("load tasks")
            .into_iter()
            .filter(|task| task.milestone.as_deref() == Some("m-0"))
            .collect();
        assert_eq!(matches.len(), 2, "both tasks must reference the milestone");

        // The identity lock is reported as lost right before the second task
        // is edited, after the first one was already updated.
        let checks = std::cell::Cell::new(0usize);
        let verify_owner = || {
            checks.set(checks.get() + 1);
            if checks.get() == 2 {
                Err(MutationError::Lock(LockError::TaskContended {
                    task_id: "m-0".to_string(),
                }))
            } else {
                Ok(())
            }
        };
        let error = apply_removal_task_policy(
            &project,
            "Release Uno",
            &matches,
            TaskHandling::Clear,
            None,
            &verify_owner,
        )
        .expect_err("a lost identity lock must abort the removal");
        assert!(
            matches!(&error, MilestoneError::Validation(message) if message.contains("being modified by another process")),
            "unexpected error: {error:?}"
        );
        let first = fs::read_to_string(root.join("backlog/tasks/TASK-1 - First.md"))
            .expect("read first task");
        assert!(
            first.contains("milestone: m-0"),
            "the first task must keep its milestone: {first}"
        );
        let second = fs::read_to_string(root.join("backlog/tasks/TASK-2 - Second.md"))
            .expect("read second task");
        assert!(
            second.contains("milestone: m-0"),
            "the second task must keep its milestone: {second}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn removal_task_policy_edits_no_task_when_the_lock_is_already_lost() {
        let root = temp_project("lock-lost-up-front");
        fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
        write_task(&root, "TASK-1", "First");
        write_task(&root, "TASK-2", "Second");
        let project = ProjectContext::open(&root).expect("open project");
        let matches: Vec<crate::task::Task> = local_active_tasks(&project)
            .expect("load tasks")
            .into_iter()
            .filter(|task| task.milestone.as_deref() == Some("m-0"))
            .collect();
        assert_eq!(matches.len(), 2, "both tasks must reference the milestone");

        let verify_owner = || {
            Err(MutationError::Lock(LockError::TaskContended {
                task_id: "m-0".to_string(),
            }))
        };
        let error = apply_removal_task_policy(
            &project,
            "Release Uno",
            &matches,
            TaskHandling::Clear,
            None,
            &verify_owner,
        )
        .expect_err("a lost identity lock must abort the removal");
        assert!(
            matches!(&error, MilestoneError::Validation(message) if message.contains("being modified by another process")),
            "unexpected error: {error:?}"
        );
        for (id, title) in [("TASK-1", "First"), ("TASK-2", "Second")] {
            let content = fs::read_to_string(root.join(format!("backlog/tasks/{id} - {title}.md")))
                .expect("read task");
            assert!(
                content.contains("milestone: m-0"),
                "{id} must not be edited: {content}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }
}
