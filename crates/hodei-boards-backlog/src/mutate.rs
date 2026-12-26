//! Preserving task creation and editing with concurrency guarantees.
//!
//! Edits are minimal mutations of the Markdown document: owned frontmatter
//! fields are serialized in the upstream canonical order, unknown frontmatter
//! entries are preserved as raw source text, body sections that are not the
//! edit target keep their original bytes and line endings, and YAML anchors or
//! aliases that would break preserved fields are rejected before writing.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::{
    priority_options, project_values, task_type_values, BacklogConfig, ConfigNumber,
};
use crate::extension::render_extension_block;
use crate::locks::{
    acquire_content_record_lock, acquire_create_lock, acquire_task_lock,
    ensure_session_checkout_current, sha256_hex, utc_now_timestamp, ContentRecordLockGuard,
    LockError, TaskLockGuard, CREATE_LOCK_LOST_MESSAGE,
};
use crate::project::ProjectContext;
use crate::structured::{
    assert_section_input_has_no_marker_lines, assert_valid_checklist_marks,
    get_structured_sections, parse_all_checklist_items, parse_comments, update_checklist_content,
    update_comments_content, update_structured_sections, validate_comment_input, ChecklistKind,
    StructuredKey, StructuredSections, TaskComment,
};
use crate::task::{
    canonical_task_id, compare_task_ids, parse_task, task_ids_equal, ChecklistItem, Task, TaskError,
};
use hodei_boards_core::extension::{ExtensionDocument, EXTENSION_KEY};
use hodei_boards_fs::exchange_paths;

/// Hint appended to local task lookup failures.
pub const LOCAL_TASK_LOOKUP_HINT: &str =
    "Task lookups read only the local working copy; use 'backlog browser' to see tasks from other branches.";

const DEFAULT_ORDINAL_STEP: i64 = 1000;
const OWNED_KEYS: [&str; 21] = [
    "id",
    "title",
    "status",
    "assignee",
    "reporter",
    "created_date",
    "updated_date",
    "due_date",
    "labels",
    "milestone",
    "dependencies",
    "references",
    "documentation",
    "modified_files",
    "parent_task_id",
    "subtasks",
    "priority",
    "type",
    "project",
    "ordinal",
    "onStatusChange",
];

/// Owned keys always emitted by `serialize_owned_frontmatter`, even when the
/// parsed value is empty, so a top-level merge that supplies them without an
/// explicit field would be overwritten by a synthetic value.
const ALWAYS_SERIALIZED_OWNED_KEYS: [&str; 8] = [
    "id",
    "title",
    "status",
    "assignee",
    "created_date",
    "updated_date",
    "labels",
    "dependencies",
];

/// Typed failures of task creation and editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MutationError {
    /// No task in the working copy claims the requested ID.
    NotFound {
        /// Requested identifier.
        id: String,
    },
    /// More than one task claims the identifier.
    Ambiguous {
        /// Canonical identifier shown in the message.
        id: String,
        /// Conflicting task file paths.
        candidates: Vec<String>,
    },
    /// The requested identifier is not a valid task route.
    InvalidId {
        /// Requested identifier.
        id: String,
    },
    /// Task parsing failed.
    Parse(TaskError),
    /// A field value failed validation; the message matches the contract.
    Validation(String),
    /// A preserved YAML reference would be broken by the update.
    FrontmatterReference {
        /// Task identifier.
        id: String,
        /// Contract message.
        message: String,
    },
    /// The reread file revision differs from `expectedRevision`.
    TaskChanged {
        /// Task identifier.
        id: String,
    },
    /// A lock operation failed.
    Lock(LockError),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl fmt::Display for MutationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { id } => write!(f, "Task {id} not found. {LOCAL_TASK_LOOKUP_HINT}"),
            Self::Ambiguous { id, candidates } => {
                let sorted = {
                    let mut values = candidates.clone();
                    values.sort();
                    values
                };
                writeln!(
                    f,
                    "Task ID {id} is ambiguous; {} files match:",
                    sorted.len()
                )?;
                for candidate in &sorted {
                    writeln!(f, "  - {candidate}")?;
                }
                f.write_str("Run 'backlog doctor' to preview a safe repair.")
            }
            Self::InvalidId { id } => write!(f, "Task {id} not found. {LOCAL_TASK_LOOKUP_HINT}"),
            Self::Parse(error) => error.fmt(f),
            Self::Validation(message) | Self::FrontmatterReference { message, .. } => {
                f.write_str(message)
            }
            Self::TaskChanged { id } => write!(
                f,
                "Task {id} has changed. Refresh and discard your edits before saving."
            ),
            Self::Lock(error) => error.fmt(f),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for MutationError {}

impl From<TaskError> for MutationError {
    fn from(error: TaskError) -> Self {
        Self::Parse(error)
    }
}

impl From<LockError> for MutationError {
    fn from(error: LockError) -> Self {
        Self::Lock(error)
    }
}

/// Result of resolving a human-facing task route.
#[derive(Debug, Clone)]
pub enum TaskResolution<'a> {
    /// Exactly one task matches.
    Found(&'a Task),
    /// Several tasks match the same canonical identity.
    Ambiguous(Vec<&'a Task>),
    /// The route is not a valid task ID.
    Invalid,
    /// No task matches.
    NotFound,
}

/// Validates a route as a numeric or legacy task ID, mirroring upstream.
#[must_use]
pub fn is_valid_task_id(value: &str) -> bool {
    let trimmed = value.trim();
    is_numeric_task_id(trimmed) || is_legacy_task_id(trimmed)
}

fn is_numeric_task_id(value: &str) -> bool {
    let rest = match value.find('-') {
        Some(dash) => {
            let prefix = &value[..dash];
            if prefix.is_empty() || !prefix.chars().all(|ch| ch.is_ascii_alphabetic()) {
                return false;
            }
            &value[dash + 1..]
        }
        None => value,
    };
    if rest.is_empty() {
        return false;
    }
    rest.split('.')
        .all(|segment| !segment.is_empty() && segment.chars().all(|ch| ch.is_ascii_digit()))
}

fn is_legacy_task_id(value: &str) -> bool {
    let Some(dash) = value.find('-') else {
        return false;
    };
    let prefix = &value[..dash];
    let rest = &value[dash + 1..];
    if prefix.is_empty() || !prefix.chars().all(|ch| ch.is_ascii_alphabetic()) || rest.is_empty() {
        return false;
    }
    rest.split(['.', '_', '-'])
        .all(|segment| !segment.is_empty() && segment.chars().all(|ch| ch.is_ascii_alphanumeric()))
}

/// Resolves a task ID failing closed on ambiguity instead of picking a winner.
#[must_use]
pub fn resolve_task_strict<'a>(tasks: &'a [Task], input: &str, prefix: &str) -> TaskResolution<'a> {
    if !is_valid_task_id(input) {
        return TaskResolution::Invalid;
    }
    let matches: Vec<&Task> = tasks
        .iter()
        .filter(|task| task_ids_equal(input, &task.id, prefix))
        .collect();
    match matches.len() {
        0 => TaskResolution::NotFound,
        1 => TaskResolution::Found(matches[0]),
        _ => TaskResolution::Ambiguous(matches),
    }
}

/// Input accepted by task creation.
#[derive(Debug, Clone, Default)]
pub struct CreateTaskInput {
    /// Task title.
    pub title: String,
    /// Description body.
    pub description: Option<String>,
    /// Requested status.
    pub status: Option<String>,
    /// Explicit assignee list; `None` uses the configured default.
    pub assignee: Option<Vec<String>>,
    /// Labels.
    pub labels: Vec<String>,
    /// Priority.
    pub priority: Option<String>,
    /// Task type.
    pub task_type: Option<String>,
    /// Project.
    pub project: Option<String>,
    /// Due date in YYYY-MM-DD.
    pub due_date: Option<String>,
    /// Milestone identifier or title.
    pub milestone: Option<String>,
    /// Parent task ID for a subtask.
    pub parent: Option<String>,
    /// Dependencies.
    pub dependencies: Vec<String>,
    /// Reference URLs or paths.
    pub references: Vec<String>,
    /// Documentation links.
    pub documentation: Vec<String>,
    /// Modified files.
    pub modified_files: Vec<String>,
    /// Manual ordering ordinal.
    pub ordinal: Option<i64>,
    /// Single-line acceptance criteria to add.
    pub acceptance_criteria: Vec<String>,
    /// Acceptance criteria items with explicit checked state.
    pub acceptance_criteria_items: Vec<(String, bool)>,
    /// Definition of Done items to add.
    pub definition_of_done_add: Vec<String>,
    /// Disables configured Definition of Done defaults.
    pub disable_definition_of_done_defaults: bool,
    /// Implementation plan body.
    pub implementation_plan: Option<String>,
    /// Implementation notes body.
    pub implementation_notes: Option<String>,
    /// Final summary body.
    pub final_summary: Option<String>,
}

/// Replacement of the decision link fields on one task question.
#[derive(Debug, Clone)]
pub struct QuestionLinkInput {
    /// 1-based question number.
    pub index: u32,
    /// Final decision link: outer None keeps, Some(None) clears, Some(Some(id)) sets.
    pub decision_id: Option<Option<String>>,
    /// Pending decision link before publication: outer None keeps, Some(None) clears, Some(Some(id)) sets.
    pub pending_decision_id: Option<Option<String>>,
    /// Promotion identity recorded with the question when present.
    pub promotion_id: Option<String>,
}

/// One question to add to a task body.
#[derive(Debug, Clone)]
pub struct QuestionInput {
    /// Question body text.
    pub body: String,
    /// Optional author recorded with the question.
    pub author: Option<String>,
}

/// One answer to record on an existing task question.
#[derive(Debug, Clone)]
pub struct AnswerQuestionInput {
    /// 1-based question number.
    pub index: u32,
    /// Answer body text.
    pub body: String,
    /// Optional author recorded with the answer.
    pub author: Option<String>,
}

/// Input accepted by task editing; absent fields leave the current value.
#[derive(Debug, Clone, Default)]
pub struct EditTaskInput {
    /// Replacement title.
    pub title: Option<String>,
    /// Replacement description.
    pub description: Option<String>,
    /// Replacement status.
    pub status: Option<String>,
    /// Replacement assignee list (empty clears).
    pub assignee: Option<Vec<String>>,
    /// Replacement labels.
    pub labels: Option<Vec<String>>,
    /// Labels to add.
    pub add_labels: Vec<String>,
    /// Labels to remove.
    pub remove_labels: Vec<String>,
    /// Replacement priority.
    pub priority: Option<String>,
    /// Replacement type (empty clears).
    pub task_type: Option<String>,
    /// Replacement project (empty clears).
    pub project: Option<String>,
    /// Due date update; `Some(None)` clears.
    pub due_date: Option<Option<String>>,
    /// Milestone update; `Some(None)` clears.
    pub milestone: Option<Option<String>>,
    /// Replacement ordinal.
    pub ordinal: Option<i64>,
    /// Replacement dependencies.
    pub dependencies: Option<Vec<String>>,
    /// Dependencies to add.
    pub add_dependencies: Vec<String>,
    /// Dependencies to remove.
    pub remove_dependencies: Vec<String>,
    /// Replacement references.
    pub references: Option<Vec<String>>,
    /// References to add.
    pub add_references: Vec<String>,
    /// References to remove.
    pub remove_references: Vec<String>,
    /// Replacement documentation links.
    pub documentation: Option<Vec<String>>,
    /// Documentation links to add.
    pub add_documentation: Vec<String>,
    /// Documentation links to remove.
    pub remove_documentation: Vec<String>,
    /// Replacement modified files.
    pub modified_files: Option<Vec<String>>,
    /// Replacement acceptance criteria.
    pub acceptance_criteria_set: Option<Vec<String>>,
    /// Replacement acceptance criteria with explicit checked state.
    pub acceptance_criteria_items_set: Option<Vec<(String, bool)>>,
    /// Acceptance criteria to add.
    pub add_acceptance_criteria: Vec<String>,
    /// Acceptance criteria indexes to remove (1-based).
    pub remove_acceptance_criteria: Vec<usize>,
    /// Acceptance criteria indexes to check.
    pub check_acceptance_criteria: Vec<usize>,
    /// Acceptance criteria indexes to uncheck.
    pub uncheck_acceptance_criteria: Vec<usize>,
    /// Definition of Done items to add.
    pub add_definition_of_done: Vec<String>,
    /// Definition of Done indexes to remove.
    pub remove_definition_of_done: Vec<i64>,
    /// Definition of Done indexes to check.
    pub check_definition_of_done: Vec<i64>,
    /// Definition of Done indexes to uncheck.
    pub uncheck_definition_of_done: Vec<i64>,
    /// Replacement implementation plan.
    pub implementation_plan: Option<String>,
    /// Plan chunks to append.
    pub append_implementation_plan: Vec<String>,
    /// Clears the implementation plan.
    pub clear_implementation_plan: bool,
    /// Replacement implementation notes.
    pub implementation_notes: Option<String>,
    /// Notes chunks to append.
    pub append_implementation_notes: Vec<String>,
    /// Clears the implementation notes.
    pub clear_implementation_notes: bool,
    /// Replacement final summary.
    pub final_summary: Option<String>,
    /// Final summary chunks to append.
    pub append_final_summary: Vec<String>,
    /// Clears the final summary.
    pub clear_final_summary: bool,
    /// Comment bodies to append.
    pub comments_append: Vec<String>,
    /// Author recorded for appended comments.
    pub comment_author: Option<String>,
    /// Question to add to the task body.
    pub ask_question: Option<QuestionInput>,
    /// Answer to record on an existing question.
    pub answer_question: Option<AnswerQuestionInput>,
    /// Decision link fields to update on an existing question.
    pub question_link: Option<QuestionLinkInput>,
    /// Replacement portable extension document written under the `hodei` key.
    pub extension: Option<ExtensionDocument>,
    /// Expected SHA-256 of the full file, checked after rereading under lock.
    pub expected_revision: Option<String>,
    /// Fixed `updated_date` value used by preview so apply reproduces the
    /// proposed document byte for byte.
    pub frozen_updated_date: Option<String>,
}

/// Lock held for the record an edit wrote.
///
/// The guard stays alive with the result so the caller's commit and status
/// callback keep the same record ownership the oracle holds for the whole
/// read-modify-write-commit span.
#[derive(Debug, Clone)]
pub(crate) enum RecordLockGuard {
    Task(Arc<TaskLockGuard>),
    Draft(Arc<ContentRecordLockGuard>),
}

fn lock_owner(
    task: Option<TaskLockGuard>,
    draft: Option<ContentRecordLockGuard>,
) -> Option<RecordLockGuard> {
    task.map(|guard| RecordLockGuard::Task(Arc::new(guard)))
        .or_else(|| draft.map(|guard| RecordLockGuard::Draft(Arc::new(guard))))
}

/// Outcome of creating or editing a task.
#[derive(Debug, Clone)]
pub struct MutatedTask {
    /// Task parsed from the written document.
    pub task: Task,
    /// Absolute path of the relevant task file.
    pub file_path: PathBuf,
    /// Record lock retained until the caller finishes committing and reporting.
    pub(crate) lock_guard: Option<RecordLockGuard>,
}

/// Deterministic result of validating and computing one task edit
/// without acquiring locks, reserving claims or writing anything.
#[derive(Debug, Clone)]
pub struct PreviewedEdit {
    /// Proposed task parsed from the proposed document (or the original
    /// task when the edit changes nothing).
    pub task: Task,
    /// Absolute path of the task file the edit targets.
    pub file_path: PathBuf,
    /// Path the proposed document would be written to (title renames
    /// included).
    pub target_path: PathBuf,
    /// Exact original document content read from disk.
    pub original_content: String,
    /// SHA-256 of the original raw bytes.
    pub original_revision: String,
    /// Exact proposed document content, when the edit changes something.
    pub proposed_content: Option<String>,
    /// SHA-256 of the proposed document bytes.
    pub proposed_revision: Option<String>,
    /// Frontmatter/body fields the edit changes.
    pub changed_fields: Vec<String>,
    /// Whether the edit changes anything.
    pub mutated: bool,
}

pub(crate) enum EditOutput {
    Written(MutatedTask),
    Previewed(PreviewedEdit),
}

fn io_error(path: &Path, error: std::io::Error) -> MutationError {
    MutationError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

pub(crate) fn task_prefix(config: &BacklogConfig) -> String {
    config
        .task_prefix
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "task".to_string())
}

/// Trims each value, drops empties and deduplicates, preserving order.
/// Values are kept verbatim: a comma inside a value is part of that value.
/// Only the CLI layer splits comma-delimited input before calling the core,
/// and only dependencies are split here (see `split_csv_or_repeat`).
pub(crate) fn normalize_list(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        let candidate = trimmed.to_string();
        if !out.iter().any(|existing| existing == &candidate) {
            out.push(candidate);
        }
    }
    out
}

fn split_csv_or_repeat(values: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        for part in value.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

pub(crate) fn validate_status(
    value: &str,
    config: &BacklogConfig,
) -> Result<String, MutationError> {
    let trimmed = value.trim();
    if let Some(found) = config
        .statuses
        .iter()
        .find(|status| status.trim().eq_ignore_ascii_case(trimmed))
    {
        return Ok(found.clone());
    }
    Err(MutationError::Validation(format!(
        "Invalid status: {value}. Valid statuses are: {}",
        config.statuses.join(", ")
    )))
}

pub(crate) fn validate_priority(
    value: &str,
    config: &BacklogConfig,
) -> Result<String, MutationError> {
    let options = priority_options(config);
    let normalized = value.trim().to_lowercase();
    if let Some((_, canonical)) = options.iter().find(|(label, value)| {
        label.to_lowercase() == normalized || value.to_lowercase() == normalized
    }) {
        return Ok(canonical.clone());
    }
    let labels = options
        .iter()
        .map(|(label, _)| label.clone())
        .collect::<Vec<_>>()
        .join(", ");
    Err(MutationError::Validation(format!(
        "Invalid priority: {value}. Valid values are: {labels}"
    )))
}

pub(crate) fn validate_task_type(
    value: &str,
    config: &BacklogConfig,
) -> Result<Option<String>, MutationError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let configured = task_type_values(config);
    if let Some(found) = configured
        .iter()
        .find(|candidate| candidate.eq_ignore_ascii_case(trimmed))
    {
        return Ok(Some(found.clone()));
    }
    Err(MutationError::Validation(format!(
        "Invalid type: {value}. Valid types are: {}",
        configured.join(", ")
    )))
}

pub(crate) fn validate_project(
    value: &str,
    config: &BacklogConfig,
    config_path: &Path,
) -> Result<Option<String>, MutationError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let configured = project_values(config);
    if configured.is_empty() {
        return Err(MutationError::Validation(format!(
            "No projects are configured. Add a 'projects:' list to {}.",
            config_path.display()
        )));
    }
    if let Some(found) = configured
        .iter()
        .find(|candidate| candidate.eq_ignore_ascii_case(trimmed))
    {
        return Ok(Some(found.clone()));
    }
    Err(MutationError::Validation(format!(
        "Invalid project: {value}. Valid projects are: {}",
        configured.join(", ")
    )))
}

pub(crate) fn validate_due_date(value: &str) -> Result<String, MutationError> {
    crate::task::normalize_due_date_value(value).ok_or_else(|| {
        MutationError::Validation(
            "Due date must be a date in YYYY-MM-DD format (for example, 2026-08-10).".to_string(),
        )
    })
}

fn normalize_criteria(value: &str) -> Result<String, MutationError> {
    if value.contains('\n') || value.contains('\r') {
        return Err(MutationError::Validation(
            "Acceptance criteria must be a single line. Add separate criteria for separate items."
                .to_string(),
        ));
    }
    Ok(value.trim().to_string())
}

pub(crate) fn canonical_default_status(config: &BacklogConfig) -> String {
    config
        .default_status
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "To Do".to_string())
}

fn collect_task_dirs(project: &ProjectContext) -> Vec<(PathBuf, bool)> {
    vec![
        (project.tasks_dir(), false),
        (project.archived_tasks_dir(), true),
        (project.backlog_path.join("completed"), true),
    ]
}

pub(crate) fn generate_next_decimal(body: &str) -> String {
    let bytes = body.as_bytes();
    if bytes.is_empty() {
        return "1".to_string();
    }
    let mut digits: Vec<u8> = bytes.to_vec();
    let mut carry = true;
    for digit in digits.iter_mut().rev() {
        if !carry {
            break;
        }
        if *digit == b'9' {
            *digit = b'0';
        } else {
            *digit += 1;
            carry = false;
        }
    }
    if carry {
        digits.insert(0, b'1');
    }
    String::from_utf8(digits).unwrap_or_else(|_| "1".to_string())
}

pub(crate) fn compare_decimal_strings(left: &str, right: &str) -> std::cmp::Ordering {
    let left = left.trim_start_matches('0');
    let right = right.trim_start_matches('0');
    let left = if left.is_empty() { "0" } else { left };
    let right = if right.is_empty() { "0" } else { right };
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

pub(crate) fn pad_number(value: &str, width: Option<u32>) -> String {
    match width {
        Some(width) if width > 0 => {
            let target = width as usize;
            if value.len() >= target {
                value.to_string()
            } else {
                format!("{}{}", "0".repeat(target - value.len()), value)
            }
        }
        _ => value.to_string(),
    }
}

fn strip_prefix_case_insensitive<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let dash = format!("{prefix}-");
    if value.len() > dash.len()
        && value.is_char_boundary(dash.len())
        && value[..dash.len()].eq_ignore_ascii_case(&dash)
    {
        Some(&value[dash.len()..])
    } else {
        None
    }
}

fn canonical_status_for_mode(
    config: &BacklogConfig,
    draft: bool,
    value: &str,
) -> Result<String, MutationError> {
    if draft {
        if value.trim().eq_ignore_ascii_case("draft") {
            Ok("Draft".to_string())
        } else {
            Err(MutationError::Validation(format!(
                "Invalid status: {value}. Valid statuses are: Draft"
            )))
        }
    } else {
        validate_status(value, config)
    }
}

fn occupied_draft_ids(project: &ProjectContext) -> Result<Vec<String>, MutationError> {
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let directory = project.drafts_dir();
    let Ok(entries) = fs::read_dir(&directory) else {
        return Ok(Vec::new());
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    paths.sort();
    for path in paths {
        let raw_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if let Some(id) = extract_task_id_from_filename(raw_name) {
            if id
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("draft-"))
            {
                ids.insert(id);
            }
        }
        let content = fs::read_to_string(&path).map_err(|error| io_error(&path, error))?;
        if let Ok(task) = parse_task(&content, Some(&path)) {
            if !task.id.trim().is_empty() {
                ids.insert(task.id.trim().to_string());
            }
        }
    }
    Ok(ids.into_iter().collect())
}

pub(crate) fn occupied_ids(project: &ProjectContext) -> Result<Vec<String>, MutationError> {
    occupied_ids_with_port(project, &crate::git_port::LocalGitPort)
}

pub(crate) fn occupied_ids_with_port(
    project: &ProjectContext,
    port: &dyn crate::git_port::GitPort,
) -> Result<Vec<String>, MutationError> {
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let mut all_tasks: Vec<Task> = Vec::new();
    for (dir, archived) in collect_task_dirs(project) {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
            .collect();
        paths.sort();
        for path in paths {
            let raw_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if let Some(id) = extract_task_id_from_filename(raw_name) {
                ids.insert(id);
            }
            let content = fs::read_to_string(&path).map_err(|error| io_error(&path, error))?;
            if let Ok(mut task) = parse_task(&content, Some(&path)) {
                task.archived = archived;
                if !task.id.trim().is_empty() {
                    ids.insert(task.id.trim().to_string());
                }
                all_tasks.push(task);
            }
        }
    }
    for backlog_dir in crate::git_port::sibling_worktree_backlog_dirs(port, project) {
        for id in crate::git_port::worktree_task_file_ids(&backlog_dir) {
            ids.insert(id);
        }
    }
    Ok(ids.into_iter().collect())
}

pub(crate) fn extract_task_id_from_filename(filename: &str) -> Option<String> {
    let dash = filename.find('-')?;
    if dash == 0 {
        return None;
    }
    let prefix = &filename[..dash];
    if !prefix.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    let rest = &filename[dash + 1..];
    let end = rest.find(" -").unwrap_or(rest.len());
    let body = &rest[..end];
    if body.is_empty() {
        return None;
    }
    if !body
        .split(['.', '_', '-'])
        .all(|segment| !segment.is_empty() && segment.chars().all(|ch| ch.is_ascii_alphanumeric()))
    {
        return None;
    }
    Some(format!("{}-{}", prefix, body))
}

pub(crate) fn generate_next_task_id(
    ids: &[String],
    prefix: &str,
    padding: Option<u32>,
    parent: Option<&str>,
) -> String {
    let upper_prefix = prefix.to_uppercase();
    if let Some(parent_id) = parent {
        let normalized_parent = normalize_id_case(parent_id, prefix);
        let parent_body = strip_prefix_case_insensitive(&normalized_parent, prefix)
            .unwrap_or(&normalized_parent)
            .to_string();
        let parent_segments: Vec<String> = parent_body.split('.').map(str::to_string).collect();
        let canonicalize = |segments: &[String]| -> Option<Vec<String>> {
            if segments
                .iter()
                .all(|segment| !segment.is_empty() && segment.chars().all(|ch| ch.is_ascii_digit()))
            {
                Some(
                    segments
                        .iter()
                        .map(|segment| {
                            let stripped = segment.trim_start_matches('0');
                            if stripped.is_empty() {
                                "0".to_string()
                            } else {
                                stripped.to_string()
                            }
                        })
                        .collect(),
                )
            } else {
                None
            }
        };
        let canonical_parent = canonicalize(&parent_segments);
        let mut max = "0".to_string();
        for id in ids {
            let body = strip_prefix_case_insensitive(id.trim(), prefix).unwrap_or(id.trim());
            let segments: Vec<String> = body.split('.').map(str::to_string).collect();
            if segments.len() <= parent_segments.len() {
                continue;
            }
            let candidate_parent = &segments[..parent_segments.len()];
            let matches = match (&canonical_parent, canonicalize(candidate_parent)) {
                (Some(left), Some(right)) => left == &right,
                _ => candidate_parent
                    .join(".")
                    .eq_ignore_ascii_case(&parent_body),
            };
            if !matches {
                continue;
            }
            let first = &segments[parent_segments.len()];
            if !first.is_empty() && first.chars().all(|ch| ch.is_ascii_digit()) {
                if compare_decimal_strings(first, &max) == std::cmp::Ordering::Greater {
                    max = first.clone();
                }
            }
        }
        let next = generate_next_decimal(&max);
        let rendered = if padding.is_some_and(|value| value > 0) {
            pad_number(&next, Some(2))
        } else {
            next
        };
        return format!("{normalized_parent}.{rendered}");
    }
    let mut max = "0".to_string();
    for id in ids {
        let trimmed = id.trim();
        let Some(body) = strip_prefix_case_insensitive(trimmed, prefix) else {
            continue;
        };
        if body.contains('.') || body.is_empty() || !body.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        if compare_decimal_strings(body, &max) == std::cmp::Ordering::Greater {
            max = body.to_string();
        }
    }
    let next = generate_next_decimal(&max);
    format!("{upper_prefix}-{}", pad_number(&next, padding))
}

fn normalize_id_case(id: &str, prefix: &str) -> String {
    let trimmed = id.trim();
    let upper_prefix = prefix.to_uppercase();
    let body = strip_prefix_case_insensitive(trimmed, prefix).unwrap_or(trimmed);
    format!("{upper_prefix}-{}", body.to_uppercase())
}

pub(crate) fn sanitize_filename(title: &str) -> String {
    let mut sanitized = String::new();
    for ch in title.chars() {
        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            sanitized.push('-');
        } else if !matches!(
            ch,
            '\'' | '('
                | ')'
                | ','
                | '!'
                | '@'
                | '#'
                | '$'
                | '%'
                | '^'
                | '&'
                | '+'
                | '='
                | '['
                | ']'
                | '{'
                | '}'
                | ';'
        ) {
            sanitized.push(ch);
        }
    }
    let mut collapsed = String::new();
    let mut previous_dash = false;
    for ch in sanitized.chars() {
        if ch.is_whitespace() {
            if !previous_dash {
                collapsed.push('-');
                previous_dash = true;
            }
        } else if ch == '-' {
            if !previous_dash {
                collapsed.push('-');
                previous_dash = true;
            }
        } else {
            collapsed.push(ch);
            previous_dash = false;
        }
    }
    let trimmed = collapsed.trim_matches('-');
    if trimmed.is_empty() {
        "untitled".to_string()
    } else {
        trimmed.to_string()
    }
}

fn yaml_needs_quote(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    if value.trim() != value {
        return true;
    }
    if value
        .chars()
        .any(|ch| ch == '\n' || ch == '\r' || ch == '\t')
    {
        return true;
    }
    let first = value.chars().next().unwrap_or(' ');
    if matches!(
        first,
        '!' | '&'
            | '*'
            | '-'
            | '?'
            | '|'
            | '>'
            | '@'
            | '`'
            | '\''
            | '"'
            | '%'
            | '#'
            | '['
            | ']'
            | '{'
            | '}'
            | ','
            | ' '
    ) && !(first == '-' && value.len() > 1 && !value.starts_with("- "))
    {
        if first != '-' || value == "-" || value.starts_with("- ") {
            return true;
        }
    }
    if value.contains(": ") || value.ends_with(':') || value.contains(" #") {
        return true;
    }
    let lower = value.to_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off"
    ) {
        return true;
    }
    if value.parse::<i64>().is_ok() || value.parse::<f64>().is_ok() {
        return true;
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && value[0..4].chars().all(|ch| ch.is_ascii_digit())
        && value[5..7].chars().all(|ch| ch.is_ascii_digit())
        && value[8..10].chars().all(|ch| ch.is_ascii_digit())
    {
        return true;
    }
    if value.starts_with('[') || value.starts_with('{') {
        return true;
    }
    false
}

pub(crate) fn yaml_scalar(value: &str) -> String {
    if yaml_needs_quote(value) {
        format!("'{}'", value.replace('\'', "''"))
    } else {
        value.to_string()
    }
}

pub(crate) fn yaml_list(key: &str, items: &[String], eol: &str) -> String {
    if items.is_empty() {
        return format!("{key}: []{eol}");
    }
    let mut out = format!("{key}:{eol}");
    for item in items {
        out.push_str("  - ");
        out.push_str(&yaml_scalar(item));
        out.push_str(eol);
    }
    out
}

fn serialize_owned_frontmatter(task: &Task, eol: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("id: {}{eol}", yaml_scalar(&task.id)));
    out.push_str(&format!("title: {}{eol}", yaml_scalar(&task.title)));
    out.push_str(&format!("status: {}{eol}", yaml_scalar(&task.status)));
    out.push_str(&yaml_list("assignee", &task.assignee, eol));
    if let Some(reporter) = task.reporter.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("reporter: {}{eol}", yaml_scalar(reporter)));
    }
    out.push_str(&format!(
        "created_date: {}{eol}",
        yaml_scalar(&task.created_date)
    ));
    if let Some(updated) = task.updated_date.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("updated_date: {}{eol}", yaml_scalar(updated)));
    }
    if let Some(due) = task.due_date.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("due_date: {}{eol}", yaml_scalar(due)));
    }
    out.push_str(&yaml_list("labels", &task.labels, eol));
    if let Some(milestone) = task.milestone.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("milestone: {}{eol}", yaml_scalar(milestone)));
    }
    out.push_str(&yaml_list("dependencies", &task.dependencies, eol));
    if !task.references.is_empty() {
        out.push_str(&yaml_list("references", &task.references, eol));
    }
    if !task.documentation.is_empty() {
        out.push_str(&yaml_list("documentation", &task.documentation, eol));
    }
    if !task.modified_files.is_empty() {
        out.push_str(&yaml_list("modified_files", &task.modified_files, eol));
    }
    if let Some(parent) = task
        .parent_task_id
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("parent_task_id: {}{eol}", yaml_scalar(parent)));
    }
    if !task.subtasks.is_empty() {
        out.push_str(&yaml_list("subtasks", &task.subtasks, eol));
    }
    if let Some(priority) = task.priority.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("priority: {}{eol}", yaml_scalar(priority)));
    }
    if let Some(task_type) = task.task_type.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("type: {}{eol}", yaml_scalar(task_type)));
    }
    if let Some(project) = task.project.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("project: {}{eol}", yaml_scalar(project)));
    }
    if let Some(ordinal) = task.ordinal {
        out.push_str(&format!("ordinal: {ordinal}{eol}"));
    }
    if let Some(hook) = task
        .on_status_change
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("onStatusChange: {}{eol}", yaml_scalar(hook)));
    }
    out
}

pub(crate) struct DocumentSplit<'a> {
    pub(crate) bom: &'a str,
    pub(crate) header: &'a str,
    pub(crate) body: &'a str,
    pub(crate) eol: &'static str,
}

fn is_frontmatter_delimiter(line: &str) -> bool {
    let trimmed = line.trim_end_matches('\r').trim_end();
    !line.starts_with(' ') && !line.starts_with('\t') && trimmed == "---"
}

pub(crate) fn split_document(content: &str) -> Option<DocumentSplit<'_>> {
    let bom = if content.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let rest = &content[bom.len()..];
    let first_line_end = rest.find('\n')?;
    let first_line = rest[..first_line_end].trim_end_matches('\r');
    if !is_frontmatter_delimiter(first_line) {
        return None;
    }
    let opening_end = first_line_end + 1;
    let mut cursor = opening_end;
    while cursor <= rest.len() {
        let next_end = rest[cursor..].find('\n').map(|index| cursor + index);
        let line_end = next_end.unwrap_or(rest.len());
        let line = &rest[cursor..line_end];
        if is_frontmatter_delimiter(line) {
            let header = &rest[opening_end..cursor];
            let body_start = next_end.map(|index| index + 1).unwrap_or(rest.len());
            let body = &rest[body_start..];
            let eol = if rest[..opening_end].ends_with("\r\n") {
                "\r\n"
            } else if rest.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            return Some(DocumentSplit {
                bom,
                header,
                body,
                eol,
            });
        }
        match next_end {
            Some(index) => cursor = index + 1,
            None => break,
        }
    }
    None
}

fn strip_yaml_key_properties(mut raw: &str) -> &str {
    loop {
        raw = raw.trim_start();
        if let Some(rest) = raw.strip_prefix('&') {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if end == 0 {
                break;
            }
            raw = &rest[end..];
            continue;
        }
        if let Some(rest) = raw.strip_prefix("!<") {
            if let Some(end) = rest.find('>') {
                raw = &rest[end + 1..];
                continue;
            }
            break;
        }
        if let Some(rest) = raw.strip_prefix('!') {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            raw = &rest[end..];
            continue;
        }
        break;
    }
    raw.trim()
}

pub(crate) fn decode_yaml_key(raw: &str) -> String {
    let trimmed = strip_yaml_key_properties(raw.trim());
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        if bytes[0] == b'\'' && bytes[trimmed.len() - 1] == b'\'' {
            return trimmed[1..trimmed.len() - 1].replace("''", "'");
        }
        if bytes[0] == b'"' && bytes[trimmed.len() - 1] == b'"' {
            let inner = &trimmed[1..trimmed.len() - 1];
            if let Some(decoded) = decode_double_quoted_yaml(inner) {
                return decoded;
            }
            return inner.to_string();
        }
    }
    trimmed.to_string()
}

fn decode_double_quoted_yaml(inner: &str) -> Option<String> {
    let chars: Vec<char> = inner.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        index += 1;
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let escaped = *chars.get(index)?;
        index += 1;
        match escaped {
            '0' => out.push('\0'),
            'a' => out.push('\u{7}'),
            'b' => out.push('\u{8}'),
            't' | '\t' => out.push('\t'),
            'n' => out.push('\n'),
            'v' => out.push('\u{b}'),
            'f' => out.push('\u{c}'),
            'r' => out.push('\r'),
            'e' => out.push('\u{1b}'),
            ' ' => out.push(' '),
            '"' => out.push('"'),
            '/' => out.push('/'),
            '\\' => out.push('\\'),
            'N' => out.push('\u{85}'),
            '_' => out.push('\u{a0}'),
            'L' => out.push('\u{2028}'),
            'P' => out.push('\u{2029}'),
            'x' => {
                let value = decode_hex_escape(&chars, &mut index, 2)?;
                out.push(char::from_u32(value)?);
            }
            'u' => {
                let value = decode_hex_escape(&chars, &mut index, 4)?;
                out.push(char::from_u32(value)?);
            }
            'U' => {
                let value = decode_hex_escape(&chars, &mut index, 8)?;
                out.push(char::from_u32(value)?);
            }
            '\n' => {
                while matches!(chars.get(index).copied(), Some(' ' | '\t')) {
                    index += 1;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

fn decode_hex_escape(chars: &[char], index: &mut usize, digits: usize) -> Option<u32> {
    if *index + digits > chars.len() {
        return None;
    }
    let mut value = 0u32;
    for _ in 0..digits {
        let digit = chars[*index].to_digit(16)?;
        value = value.checked_mul(16)?.checked_add(digit)?;
        *index += 1;
    }
    Some(value)
}

fn split_mapping_key_value(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut in_tag_uri = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if active == b'"' && escaped {
                escaped = false;
                index += 1;
                continue;
            }
            if active == b'"' && byte == b'\\' {
                escaped = true;
                index += 1;
                continue;
            }
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if in_tag_uri {
            if byte == b'>' {
                in_tag_uri = false;
            }
            index += 1;
            continue;
        }
        match byte {
            b'\'' | b'"' => quote = Some(byte),
            b'!' if bytes.get(index + 1) == Some(&b'<') => {
                in_tag_uri = true;
                index += 1;
            }
            b':' => return Some((&line[..index], &line[index + 1..])),
            _ => {}
        }
        index += 1;
    }
    None
}

fn merge_key_value(line: &str) -> Option<String> {
    let cleaned = strip_yaml_comment(line.trim_end_matches('\r'));
    let trimmed = cleaned.trim();
    if trimmed.starts_with('?') {
        return None;
    }
    let (key_part, value_part) = split_mapping_key_value(trimmed)?;
    if decode_yaml_key(key_part) == "<<" {
        Some(value_part.trim().to_string())
    } else {
        None
    }
}

pub(crate) fn is_owned_key(key: &str) -> bool {
    OWNED_KEYS.contains(&key)
}

fn split_raw_lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

fn line_without_eol(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

pub(crate) fn top_level_key_of(line: &str) -> Option<String> {
    let raw = line_without_eol(line);
    if raw.is_empty() || raw.starts_with(' ') || raw.starts_with('\t') {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (raw_key, _) = split_mapping_key_value(raw)?;
    let key = decode_yaml_key(raw_key);
    if key.is_empty() {
        None
    } else {
        Some(key)
    }
}

pub(crate) fn collect_unknown_frontmatter(header: &str, eol: &str) -> String {
    collect_unknown_frontmatter_with(header, eol, &OWNED_KEYS)
}

pub(crate) fn collect_unknown_frontmatter_with(
    header: &str,
    eol: &str,
    owned_keys: &[&str],
) -> String {
    let lines = split_raw_lines(header);
    let mut key_lines: Vec<(usize, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(key) = top_level_key_of(line) {
            key_lines.push((index, key));
        }
    }
    if key_lines.is_empty() {
        if header.trim().is_empty() {
            return String::new();
        }
        let mut out = header.to_string();
        if !out.ends_with('\n') {
            out.push_str(eol);
        }
        return out;
    }
    let mut starts: Vec<usize> = Vec::with_capacity(key_lines.len());
    for (position, (index, _)) in key_lines.iter().enumerate() {
        let previous_key = if position == 0 {
            0
        } else {
            key_lines[position - 1].0 + 1
        };
        let mut start = *index;
        while start > previous_key {
            let candidate = line_without_eol(lines[start - 1]);
            let trimmed = candidate.trim();
            if trimmed.is_empty() || (!candidate.starts_with(' ') && trimmed.starts_with('#')) {
                start -= 1;
            } else {
                break;
            }
        }
        starts.push(start);
    }
    let mut out = String::new();
    let first_start = starts.first().copied().unwrap_or(0);
    if first_start > 0 {
        let prefix = &lines[..first_start];
        let has_comment = prefix
            .iter()
            .any(|line| line_without_eol(line).trim_start().starts_with('#'));
        if has_comment {
            for line in prefix {
                out.push_str(line);
                if !line.ends_with('\n') {
                    out.push_str(eol);
                }
            }
        }
    }
    for (position, (index, key)) in key_lines.iter().enumerate() {
        if owned_keys.contains(&key.as_str()) {
            continue;
        }
        let start = starts[position];
        let end = if position + 1 < starts.len() {
            starts[position + 1]
        } else {
            lines.len()
        };
        let _ = index;
        for line in &lines[start..end] {
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str(eol);
            }
        }
    }
    out
}

fn replace_top_level_block(unknown: &str, key: &str, block: &str, eol: &str) -> String {
    let block_lines: Vec<String> = block.lines().map(|line| format!("{line}{eol}")).collect();
    let replacement = block_lines.concat();
    if unknown.is_empty() {
        return replacement;
    }
    let lines = split_raw_lines(unknown);
    let start = lines
        .iter()
        .position(|line| top_level_key_of(line).as_deref() == Some(key));
    let Some(start) = start else {
        let mut out = unknown.to_string();
        if !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(&replacement);
        return out;
    };
    let mut end = lines.len();
    for (index, line) in lines.iter().enumerate().skip(start + 1) {
        if top_level_key_of(line).is_some() {
            end = index;
            break;
        }
        let raw = line_without_eol(line);
        if !raw.starts_with(' ') && !raw.starts_with('\t') && raw.trim_start().starts_with('#') {
            end = index;
            break;
        }
    }
    let mut out = String::new();
    for line in &lines[..start] {
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str(eol);
        }
    }
    out.push_str(&replacement);
    for line in &lines[end..] {
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str(eol);
        }
    }
    out
}

#[derive(Default)]
struct YamlRefs {
    anchors: BTreeSet<String>,
    aliases: BTreeSet<String>,
    top_level_merge_aliases: Vec<String>,
    anchor_mapping_keys: BTreeMap<String, BTreeSet<String>>,
    anchor_merge_aliases: BTreeMap<String, Vec<String>>,
    ambiguous_keys: bool,
}

fn key_is_ambiguous(raw_key: &str) -> bool {
    let stripped = strip_yaml_key_properties(raw_key.trim());
    stripped.starts_with('*') || stripped.starts_with('[') || stripped.starts_with('{')
}

fn aliases_in_merge_value(value: &str) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '*' {
            let mut end = index + 1;
            while end < chars.len()
                && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '_' | '-'))
            {
                end += 1;
            }
            if end > index + 1 {
                let name: String = chars[index + 1..end].iter().collect();
                if !out.contains(&name) {
                    out.push(name);
                }
                index = end;
                continue;
            }
        }
        index += 1;
    }
    out
}

fn flow_collection_delta(text: &str) -> i32 {
    let cleaned = strip_yaml_comment(text);
    let mut delta = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in cleaned.chars() {
        if let Some(active) = quote {
            if active == '"' && escaped {
                escaped = false;
                continue;
            }
            if active == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '[' | '{' => delta += 1,
            ']' | '}' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn merge_aliases_in_lines(
    lines: &[&str],
    line_index: usize,
    indent: usize,
    head_value: &str,
) -> Vec<String> {
    let mut out = aliases_in_merge_value(head_value);
    let mut cursor = line_index + 1;
    let mut flow_depth = flow_collection_delta(head_value);
    while flow_depth > 0 && cursor < lines.len() {
        let candidate = lines[cursor].trim_end_matches('\r');
        let cleaned = strip_yaml_comment(candidate);
        for name in aliases_in_merge_value(cleaned) {
            if !out.iter().any(|existing| existing == &name) {
                out.push(name);
            }
        }
        flow_depth += flow_collection_delta(cleaned);
        cursor += 1;
    }
    while cursor < lines.len() {
        let candidate = lines[cursor].trim_end_matches('\r');
        let trimmed = candidate.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            cursor += 1;
            continue;
        }
        let candidate_indent = candidate.len() - candidate.trim_start().len();
        if candidate_indent < indent {
            break;
        }
        let content = candidate.trim_start();
        // YAML allows block sequences at the same indentation as their mapping key.
        let Some(item) = content.strip_prefix('-') else {
            break;
        };
        for name in aliases_in_merge_value(item) {
            if !out.iter().any(|existing| existing == &name) {
                out.push(name);
            }
        }
        cursor += 1;
    }
    out
}

fn resolved_merge_keys(preserved: &YamlRefs, alias: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut stack = vec![alias.to_string()];
    while let Some(current) = stack.pop() {
        if !seen.insert(current.clone()) {
            continue;
        }
        if let Some(mapped) = preserved.anchor_mapping_keys.get(&current) {
            for key in mapped {
                if key != "<<" {
                    keys.insert(key.clone());
                }
            }
        }
        if let Some(targets) = preserved.anchor_merge_aliases.get(&current) {
            for target in targets {
                stack.push(target.clone());
            }
        }
    }
    keys
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut previous_whitespace = true;
    for (index, ch) in line.char_indices() {
        if let Some(active) = quote {
            if active == '"' && escaped {
                escaped = false;
                continue;
            }
            if active == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                previous_whitespace = false;
            }
            '#' if previous_whitespace => return &line[..index],
            _ => {
                previous_whitespace = ch == ' ' || ch == '\t';
            }
        }
    }
    line
}

fn is_block_scalar_header(line: &str) -> bool {
    let Some((_, value)) = split_mapping_key_value(line) else {
        return false;
    };
    let value = value.trim();
    let Some(first) = value.chars().next() else {
        return false;
    };
    if first != '|' && first != '>' {
        return false;
    }
    value
        .chars()
        .skip(1)
        .all(|ch| ch.is_ascii_digit() || ch == '+' || ch == '-')
}

fn sanitize_yaml_for_refs(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut cleaned: Vec<String> = Vec::with_capacity(lines.len());
    let mut block_indent: Option<usize> = None;
    for raw_line in &lines {
        let line = raw_line.trim_end_matches('\r');
        let indent = line.len() - line.trim_start().len();
        if let Some(header_indent) = block_indent {
            if line.trim().is_empty() {
                cleaned.push(String::new());
                continue;
            }
            if indent > header_indent {
                cleaned.push(String::new());
                continue;
            }
            block_indent = None;
        }
        let uncommented = strip_yaml_comment(line);
        if is_block_scalar_header(uncommented) {
            block_indent = Some(indent);
        }
        cleaned.push(uncommented.to_string());
    }
    cleaned.join("\n")
}

#[derive(Default)]
struct FlowMappingScan {
    body: String,
    depth: i32,
    started: bool,
    done: bool,
    quote: Option<char>,
    escaped: bool,
}

impl FlowMappingScan {
    fn feed(&mut self, text: &str) {
        for ch in text.chars() {
            if self.done {
                return;
            }
            if let Some(active) = self.quote {
                if active == '"' && self.escaped {
                    self.escaped = false;
                    self.body.push(ch);
                    continue;
                }
                if active == '"' && ch == '\\' {
                    self.escaped = true;
                    self.body.push(ch);
                    continue;
                }
                if ch == active {
                    self.quote = None;
                }
                if self.started {
                    self.body.push(ch);
                }
                continue;
            }
            match ch {
                '\'' | '"' => {
                    self.quote = Some(ch);
                    if self.started {
                        self.body.push(ch);
                    }
                }
                '{' => {
                    self.depth += 1;
                    if self.started {
                        self.body.push(ch);
                    } else {
                        self.started = true;
                    }
                }
                '}' => {
                    self.depth -= 1;
                    if self.depth <= 0 {
                        self.done = self.started;
                        return;
                    }
                    self.body.push(ch);
                }
                _ => {
                    if self.started && self.depth > 0 {
                        self.body.push(ch);
                    }
                }
            }
        }
        if self.started && !self.done {
            self.body.push('\n');
        }
    }
}

fn multiline_flow_mapping_body(
    rest: &str,
    flow_start: usize,
    lines: &[&str],
    line_index: usize,
) -> String {
    let mut scan = FlowMappingScan::default();
    scan.feed(&rest[flow_start..]);
    let mut cursor = line_index + 1;
    while !scan.done && cursor < lines.len() {
        let candidate = lines[cursor].trim_end_matches('\r');
        let cleaned = strip_yaml_comment(candidate);
        scan.feed(cleaned);
        cursor += 1;
    }
    scan.body
}

fn split_flow_mapping_pairs(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut in_tag_uri = false;
    let mut depth = 0i32;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if active == b'"' && escaped {
                escaped = false;
                index += 1;
                continue;
            }
            if active == b'"' && byte == b'\\' {
                escaped = true;
                index += 1;
                continue;
            }
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if in_tag_uri {
            if byte == b'>' {
                in_tag_uri = false;
            }
            index += 1;
            continue;
        }
        match byte {
            b'\'' | b'"' => quote = Some(byte),
            b'!' if bytes.get(index + 1) == Some(&b'<') => {
                in_tag_uri = true;
                index += 1;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b',' | b'\n' if depth <= 0 => {
                out.push(&body[start..index]);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    if start < body.len() {
        out.push(&body[start..]);
    }
    out
}

fn record_flow_mapping_pairs(body: &str, refs: &mut YamlRefs, anchor: &str) {
    for pair in split_flow_mapping_pairs(body) {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        if let Some((key, value)) = split_mapping_key_value(pair) {
            let raw_key = key.trim();
            let raw_key = raw_key
                .strip_prefix('?')
                .map(str::trim_start)
                .unwrap_or(raw_key);
            if key_is_ambiguous(raw_key) {
                refs.ambiguous_keys = true;
            }
            let key = decode_yaml_key(raw_key);
            if key == "<<" {
                let targets = aliases_in_merge_value(value);
                if !targets.is_empty() {
                    refs.anchor_merge_aliases
                        .entry(anchor.to_string())
                        .or_default()
                        .extend(targets);
                }
            } else if !key.is_empty() {
                refs.anchor_mapping_keys
                    .entry(anchor.to_string())
                    .or_default()
                    .insert(key);
            }
        }
    }
}

fn collect_yaml_refs(text: &str) -> YamlRefs {
    let cleaned = sanitize_yaml_for_refs(text);
    let mut refs = YamlRefs::default();
    let chars: Vec<char> = cleaned.chars().collect();
    let mut index = 0usize;
    let mut quote: Option<char> = None;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            if active == '"' && ch == '\\' {
                index += 2;
                continue;
            }
            if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            index += 1;
            continue;
        }
        let boundary = index == 0
            || matches!(
                chars[index - 1],
                ' ' | '\t' | '\n' | '\r' | ':' | '-' | '[' | '{' | ','
            );
        if (ch == '&' || ch == '*') && boundary {
            let mut end = index + 1;
            while end < chars.len()
                && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '_' | '-'))
            {
                end += 1;
            }
            if end > index + 1 {
                let name: String = chars[index + 1..end].iter().collect();
                if ch == '&' {
                    refs.anchors.insert(name);
                } else {
                    refs.aliases.insert(name);
                }
                index = end;
                continue;
            }
        }
        index += 1;
    }
    let lines: Vec<&str> = cleaned.split('\n').collect();
    for (line_index, raw_line) in lines.iter().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if let Some((key, _)) = split_mapping_key_value(line) {
                if key_is_ambiguous(key) {
                    refs.ambiguous_keys = true;
                }
            }
            if let Some(value) = merge_key_value(line) {
                for name in merge_aliases_in_lines(&lines, line_index, 0, &value) {
                    if !refs.top_level_merge_aliases.contains(&name) {
                        refs.top_level_merge_aliases.push(name);
                    }
                }
            }
        }
        if let Some(anchor_pos) = line.find('&') {
            let after = &line[anchor_pos + 1..];
            let name_end = after
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'))
                .unwrap_or(after.len());
            let name = after[..name_end].to_string();
            if !name.is_empty() {
                let indent = line.len() - line.trim_start().len();
                let rest = after[name_end..].trim();
                if let Some(flow_start) = rest.find('{') {
                    let body = multiline_flow_mapping_body(rest, flow_start, &lines, line_index);
                    record_flow_mapping_pairs(&body, &mut refs, &name);
                } else {
                    let mut flow_depth = flow_collection_delta(rest);
                    let mut rest_aliases = aliases_in_merge_value(rest);
                    let mut rest_cursor = line_index + 1;
                    while flow_depth > 0 && rest_cursor < lines.len() {
                        let cleaned = strip_yaml_comment(lines[rest_cursor].trim_end_matches('\r'));
                        for target in aliases_in_merge_value(cleaned) {
                            if !rest_aliases.contains(&target) {
                                rest_aliases.push(target);
                            }
                        }
                        flow_depth += flow_collection_delta(cleaned);
                        rest_cursor += 1;
                    }
                    for target in rest_aliases {
                        refs.anchor_merge_aliases
                            .entry(name.clone())
                            .or_default()
                            .push(target);
                    }
                    for (following_index, following) in
                        lines.iter().enumerate().skip(line_index + 1)
                    {
                        let candidate = following.trim_end_matches('\r');
                        if candidate.trim().is_empty() || candidate.trim().starts_with('#') {
                            continue;
                        }
                        let following_indent = candidate.len() - candidate.trim_start().len();
                        if following_indent <= indent {
                            break;
                        }
                        let content = candidate.trim_start();
                        let effective = content
                            .strip_prefix('-')
                            .map(str::trim_start)
                            .unwrap_or(content);
                        if effective.starts_with('{') {
                            let flow_start = content.find('{').unwrap_or(0);
                            let body = multiline_flow_mapping_body(
                                content,
                                flow_start,
                                &lines,
                                following_index,
                            );
                            record_flow_mapping_pairs(&body, &mut refs, &name);
                            continue;
                        }
                        if split_mapping_key_value(effective).is_none() {
                            if let Some(alias_text) = effective.strip_prefix('*') {
                                let target: String = alias_text
                                    .chars()
                                    .take_while(|ch| {
                                        ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '-'
                                    })
                                    .collect();
                                if !target.is_empty() {
                                    refs.anchor_merge_aliases
                                        .entry(name.clone())
                                        .or_default()
                                        .push(target);
                                }
                                continue;
                            }
                        }
                        if let Some((key, value)) = split_mapping_key_value(effective) {
                            if key_is_ambiguous(key) {
                                refs.ambiguous_keys = true;
                            }
                            let key = decode_yaml_key(key.trim());
                            if key == "<<" {
                                let targets = merge_aliases_in_lines(
                                    &lines,
                                    following_index,
                                    following_indent,
                                    value.trim(),
                                );
                                if !targets.is_empty() {
                                    refs.anchor_merge_aliases
                                        .entry(name.clone())
                                        .or_default()
                                        .extend(targets);
                                }
                            } else if !key.is_empty() {
                                refs.anchor_mapping_keys
                                    .entry(name.clone())
                                    .or_default()
                                    .insert(key);
                            }
                        }
                    }
                }
            }
        }
    }
    refs
}

fn owned_frontmatter_subset_with(header: &str, owned_keys: &[&str]) -> String {
    let mut out = String::new();
    let mut owned = false;
    for raw_line in header.split_inclusive('\n') {
        if let Some(key) = top_level_key_of(raw_line) {
            owned = owned_keys.contains(&key.as_str());
        }
        if owned {
            out.push_str(line_without_eol(raw_line));
            out.push('\n');
        }
    }
    out
}

fn has_explicit_yaml_key(text: &str) -> bool {
    sanitize_yaml_for_refs(text).lines().any(|raw| {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        trimmed == "?"
            || trimmed.starts_with("? ")
            || trimmed.starts_with("?\t")
            || trimmed == ":"
            || trimmed.starts_with(": ")
            || trimmed.starts_with(":\t")
    })
}

pub(crate) fn validate_owned_yaml_fields(task_id: &str, header: &str) -> Result<(), MutationError> {
    validate_owned_yaml_fields_with(task_id, header, &OWNED_KEYS)
}

pub(crate) fn validate_owned_yaml_fields_with(
    task_id: &str,
    header: &str,
    owned_keys: &[&str],
) -> Result<(), MutationError> {
    if has_explicit_yaml_key(header) {
        return Err(MutationError::FrontmatterReference {
            id: task_id.to_string(),
            message: format!(
                "Cannot save {task_id}: preserved frontmatter uses an explicit YAML key that cannot be preserved safely. Rewrite it as a regular mapping key, then try again."
            ),
        });
    }
    let owned_text = owned_frontmatter_subset_with(header, owned_keys);
    let refs = collect_yaml_refs(&owned_text);
    let has_merge = owned_text
        .lines()
        .any(|line| merge_key_value(line.trim_end_matches('\r')).is_some());
    if !refs.anchors.is_empty() || !refs.aliases.is_empty() || has_merge {
        return Err(MutationError::FrontmatterReference {
            id: task_id.to_string(),
            message: format!(
                "Cannot save {task_id}: an owned frontmatter field uses a YAML anchor, alias or merge that cannot be preserved safely. Remove the reference from the field, then try again."
            ),
        });
    }
    Ok(())
}

fn ambiguous_yaml_key_error(task_id: &str) -> MutationError {
    MutationError::FrontmatterReference {
        id: task_id.to_string(),
        message: format!(
            "Cannot save {task_id}: preserved frontmatter uses an ambiguous YAML mapping key that cannot be preserved safely. Rewrite it with a plain key, then try again."
        ),
    }
}

pub(crate) fn validate_merged_owned_fields(
    task_id: &str,
    header: &str,
    unknown: &str,
) -> Result<(), MutationError> {
    validate_merged_owned_fields_with(
        task_id,
        header,
        unknown,
        &OWNED_KEYS,
        &ALWAYS_SERIALIZED_OWNED_KEYS,
    )
}

pub(crate) fn validate_merged_owned_fields_with(
    task_id: &str,
    header: &str,
    unknown: &str,
    owned_keys: &[&str],
    always_serialized: &[&str],
) -> Result<(), MutationError> {
    let preserved = collect_yaml_refs(unknown);
    if preserved.ambiguous_keys {
        return Err(ambiguous_yaml_key_error(task_id));
    }
    let explicit: BTreeSet<String> = header
        .split_inclusive('\n')
        .filter_map(top_level_key_of)
        .collect();
    for alias in &preserved.top_level_merge_aliases {
        for key in resolved_merge_keys(&preserved, alias) {
            if !owned_keys.contains(&key.as_str()) || explicit.contains(&key) {
                continue;
            }
            if always_serialized.contains(&key.as_str()) {
                return Err(MutationError::FrontmatterReference {
                    id: task_id.to_string(),
                    message: format!(
                        "Cannot save {task_id}: a preserved YAML merge supplies \"{key}\" without an explicit field, and the edit cannot preserve it. Declare the field explicitly or remove the merge reference, then try again."
                    ),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_preserved_yaml(
    task_id: &str,
    unknown: &str,
    changed_keys: &[String],
) -> Result<(), MutationError> {
    validate_preserved_yaml_with(task_id, unknown, changed_keys, &OWNED_KEYS)
}

pub(crate) fn validate_preserved_yaml_with(
    task_id: &str,
    unknown: &str,
    changed_keys: &[String],
    owned_keys: &[&str],
) -> Result<(), MutationError> {
    let preserved = collect_yaml_refs(unknown);
    if preserved.ambiguous_keys {
        return Err(ambiguous_yaml_key_error(task_id));
    }
    for alias in &preserved.aliases {
        if !preserved.anchors.contains(alias) {
            return Err(MutationError::FrontmatterReference {
                id: task_id.to_string(),
                message: format!(
                    "Cannot save {task_id}: the update would break a YAML reference in preserved frontmatter. Edit the reference or its anchor in the file, then try again."
                ),
            });
        }
    }
    for alias in &preserved.top_level_merge_aliases {
        for key in resolved_merge_keys(&preserved, alias) {
            if owned_keys.contains(&key.as_str())
                && changed_keys.iter().any(|changed| changed == &key)
            {
                return Err(MutationError::FrontmatterReference {
                    id: task_id.to_string(),
                    message: format!(
                        "Cannot save {task_id}: a preserved YAML reference prevents applying the requested change to \"{key}\". Edit the reference or its anchor in the file, then try again."
                    ),
                });
            }
        }
    }
    Ok(())
}

fn push_unique(values: &mut Vec<String>, value: &str) {
    if !values.iter().any(|existing| existing == value) {
        values.push(value.to_string());
    }
}

fn preserved_merge_conflict(unknown: &str, requested_keys: &[String]) -> Option<String> {
    preserved_merge_conflict_with(unknown, requested_keys, &OWNED_KEYS)
}

pub(crate) fn preserved_merge_conflict_with(
    unknown: &str,
    requested_keys: &[String],
    owned_keys: &[&str],
) -> Option<String> {
    let preserved = collect_yaml_refs(unknown);
    for alias in &preserved.top_level_merge_aliases {
        for key in resolved_merge_keys(&preserved, alias) {
            if owned_keys.contains(&key.as_str())
                && requested_keys.iter().any(|requested| requested == &key)
            {
                return Some(key);
            }
        }
    }
    None
}

pub(crate) fn build_document(
    task: &Task,
    original_body: &str,
    unknown: &str,
    eol: &str,
    bom: &str,
) -> String {
    let mut body = original_body.to_string();
    if body.is_empty() {
        // The upstream serializer keeps the blank line after the closing
        // delimiter even when the task has no body content.
        body.push_str(eol);
        body.push_str(eol);
    } else {
        // Match upstream serializer: one blank line between frontmatter and body
        // (its regex fails to match when preserved frontmatter lines contain CR),
        // and a trailing newline for non-empty content.
        if !unknown.contains('\r') && !body.starts_with(eol) && !body.starts_with('\n') {
            body.insert_str(0, eol);
        }
        if !body.ends_with('\n') {
            body.push_str(eol);
        }
    }
    let mut out = String::new();
    out.push_str(bom);
    out.push_str("---");
    out.push_str(eol);
    out.push_str(&serialize_owned_frontmatter(task, eol));
    out.push_str(unknown);
    out.push_str("---");
    out.push_str(eol);
    out.push_str(&body);
    out
}

pub(crate) fn section_lines(text: &str, eol: &str) -> Vec<String> {
    let trimmed = text.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed
        .split('\n')
        .map(|line| format!("{}{}", line.trim_end_matches('\r'), eol))
        .collect()
}

fn line_text(line: &str) -> &str {
    line_without_eol(line)
}

fn find_section(lines: &[String], titles: &[&str]) -> Option<(usize, usize)> {
    let mut start = None;
    for (index, line) in lines.iter().enumerate() {
        let text = line_text(line);
        if let Some(rest) = text.strip_prefix("## ") {
            if start.is_some() {
                return start.map(|start_index| (start_index, index));
            }
            let heading = rest.trim();
            if titles
                .iter()
                .any(|title| heading.eq_ignore_ascii_case(title))
            {
                start = Some(index);
            }
        } else if text.starts_with("# ") && start.is_some() {
            return start.map(|start_index| (start_index, index));
        }
    }
    start.map(|start_index| (start_index, lines.len()))
}

fn write_section(
    body: &mut String,
    titles: &[&str],
    canonical_title: &str,
    marker: &str,
    content: Option<Vec<String>>,
    blank_after_heading: bool,
    eol: &str,
) {
    let mut lines: Vec<String> = body.split_inclusive('\n').map(str::to_string).collect();
    if body.is_empty() {
        lines.clear();
    }
    let begin_marker = format!("<!-- {marker}:BEGIN -->");
    let end_marker = format!("<!-- {marker}:END -->");
    let existing = find_section(&lines, titles);
    match (existing, content) {
        (Some((heading, end)), Some(content_lines)) => {
            let mut begin_index = None;
            let mut end_index = None;
            for index in heading + 1..end {
                let trimmed = line_text(&lines[index]).trim();
                if trimmed == begin_marker {
                    begin_index = Some(index);
                } else if trimmed == end_marker && begin_index.is_some() {
                    end_index = Some(index);
                    break;
                }
            }
            if let (Some(begin), Some(end_marker_index)) = (begin_index, end_index) {
                let mut replacement: Vec<String> = Vec::new();
                for line in content_lines {
                    replacement.push(line);
                }
                lines.splice(begin + 1..end_marker_index, replacement);
            } else {
                let mut replacement: Vec<String> = Vec::new();
                if blank_after_heading {
                    replacement.push(eol.to_string());
                }
                replacement.push(format!("{begin_marker}{eol}"));
                replacement.extend(content_lines);
                replacement.push(format!("{end_marker}{eol}"));
                lines.splice(heading + 1..end, replacement);
            }
        }
        (Some((heading, end)), None) => {
            let mut start = heading;
            if start > 0 && line_text(&lines[start - 1]).trim().is_empty() {
                start -= 1;
            }
            lines.drain(start..end);
        }
        (None, Some(content_lines)) => {
            if content_lines.is_empty() {
                return;
            }
            if !lines.is_empty()
                && !line_text(lines.last().map(String::as_str).unwrap_or(""))
                    .trim()
                    .is_empty()
            {
                lines.push(eol.to_string());
            }
            lines.push(format!("## {canonical_title}{eol}"));
            if blank_after_heading {
                lines.push(eol.to_string());
            }
            lines.push(format!("{begin_marker}{eol}"));
            lines.extend(content_lines);
            lines.push(format!("{end_marker}{eol}"));
        }
        (None, None) => {}
    }
    let mut rebuilt = lines.concat();
    if !rebuilt.is_empty() && !rebuilt.ends_with('\n') {
        rebuilt.push_str(eol);
    }
    *body = rebuilt;
}

pub(crate) fn checklist_lines(items: &[ChecklistItem], eol: &str) -> Vec<String> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let text = item.text.trim();
            let stripped = text
                .strip_prefix('#')
                .and_then(|rest| {
                    let digits = rest.chars().take_while(char::is_ascii_digit).count();
                    if digits > 0 {
                        rest[digits..].strip_prefix(' ').map(str::to_string)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| text.to_string());
            format!(
                "- [{}] #{} {}{eol}",
                if item.checked { "x" } else { " " },
                index + 1,
                stripped
            )
        })
        .collect()
}

fn reindex(items: &mut [ChecklistItem]) {
    for (index, item) in items.iter_mut().enumerate() {
        item.index = index as u32 + 1;
    }
}

fn validate_index(index: usize, len: usize, label: &str) -> Result<(), MutationError> {
    if index == 0 || index > len {
        return Err(MutationError::Validation(format!(
            "Invalid index: {index}. {label} index {index} not found."
        )));
    }
    Ok(())
}

pub(crate) fn parse_checklist_items(items: &[String]) -> Vec<ChecklistItem> {
    items
        .iter()
        .enumerate()
        .map(|(index, text)| ChecklistItem {
            index: index as u32 + 1,
            text: text.trim().to_string(),
            checked: false,
        })
        .collect()
}

fn format_missing_dependency_message(dependencies: &[String]) -> MutationError {
    MutationError::Validation(format!(
        "The following dependencies do not exist: {}. Please create these tasks first or verify the IDs. {LOCAL_TASK_LOOKUP_HINT}",
        dependencies.join(", ")
    ))
}

/// Resolves one dependency reference to the canonical ID of the record it names.
fn dependency_target_id(dependency: &str, tasks: &[Task], prefix: &str) -> Option<String> {
    match resolve_task_strict(tasks, dependency, prefix) {
        TaskResolution::Found(task) => Some(task.id.clone()),
        _ => None,
    }
}

/// Rejects self-dependencies and dependency cycles like the oracle core does.
fn validate_dependency_target(
    target_id: &str,
    proposed: &[String],
    raw_inputs: &[String],
    tasks: &[Task],
    prefix: &str,
) -> Result<(), MutationError> {
    for raw in raw_inputs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let names_target = match resolve_task_strict(tasks, trimmed, prefix) {
            TaskResolution::Found(task) => task_ids_equal(&task.id, target_id, prefix),
            _ => task_ids_equal(trimmed, target_id, prefix),
        };
        if names_target {
            return Err(MutationError::Validation(format!(
                "Task {target_id} cannot depend on itself (\"{trimmed}\" names this task)."
            )));
        }
    }
    if proposed.is_empty() {
        return Ok(());
    }
    let mut adjacency: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for task in tasks {
        if task_ids_equal(&task.id, target_id, prefix) {
            continue;
        }
        let mut edges: Vec<String> = task
            .dependencies
            .iter()
            .filter_map(|dependency| dependency_target_id(dependency, tasks, prefix))
            .collect();
        edges.sort_by(|left, right| compare_task_ids(left, right));
        adjacency.insert(task.id.clone(), edges);
    }
    let mut proposed_edges: Vec<String> = proposed.to_vec();
    proposed_edges.sort_by(|left, right| compare_task_ids(left, right));
    let mut parents: BTreeMap<String, String> = BTreeMap::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    queue.push_back(target_id.to_string());
    while let Some(current) = queue.pop_front() {
        let edges: Vec<String> = if task_ids_equal(&current, target_id, prefix) {
            proposed_edges.clone()
        } else {
            adjacency.get(&current).cloned().unwrap_or_default()
        };
        for next in edges {
            if task_ids_equal(&next, target_id, prefix) {
                if task_ids_equal(&current, target_id, prefix) {
                    continue;
                }
                let mut path = vec![current.clone()];
                let mut cursor = current.clone();
                while !task_ids_equal(&cursor, target_id, prefix) {
                    let Some(parent) = parents.get(&cursor) else {
                        break;
                    };
                    cursor = parent.clone();
                    path.push(cursor.clone());
                }
                path.reverse();
                if !path
                    .last()
                    .is_some_and(|last| task_ids_equal(last, target_id, prefix))
                {
                    path.push(target_id.to_string());
                }
                return Err(MutationError::Validation(format!(
                    "These dependencies would create a cycle: {}",
                    path.join(" -> ")
                )));
            }
            if visited.contains(&next) {
                continue;
            }
            visited.insert(next.clone());
            parents.insert(next.clone(), current.clone());
            queue.push_back(next);
        }
    }
    Ok(())
}

/// Restricts a task corpus to the caller-visible ids when a hosted
/// gate is active. `None` returns the corpus unchanged, keeping the
/// local profile byte-identical. Reference validation (parent,
/// dependencies, self and cycle checks) runs over this corpus, so a
/// withheld task is indistinguishable from a missing one: same
/// status, same generic error text naming only the caller-supplied
/// id, and cycles through withheld nodes are never detected or
/// revealed. Id allocation and ordinal assignment keep the full
/// corpus and are unaffected.
fn visible_task_records(tasks: &[Task], visible_ids: Option<&BTreeSet<String>>) -> Vec<Task> {
    match visible_ids {
        None => tasks.to_vec(),
        Some(ids) => tasks
            .iter()
            .filter(|task| ids.contains(&task.id))
            .cloned()
            .collect(),
    }
}

pub(crate) fn resolve_dependencies(
    requested: &[String],
    tasks: &[Task],
    prefix: &str,
) -> Result<Vec<String>, MutationError> {
    let mut valid = Vec::new();
    let mut invalid = Vec::new();
    for dependency in requested {
        let trimmed = dependency.trim();
        if trimmed.is_empty() {
            continue;
        }
        match resolve_task_strict(tasks, trimmed, prefix) {
            TaskResolution::Found(task) => {
                if !valid.iter().any(|existing| existing == &task.id) {
                    valid.push(task.id.clone());
                }
            }
            _ => invalid.push(trimmed.to_string()),
        }
    }
    if !invalid.is_empty() {
        return Err(format_missing_dependency_message(&invalid));
    }
    Ok(valid)
}

fn milestone_refs_in_dir(dir: &Path) -> Vec<(String, String)> {
    crate::milestones::milestone_ref_pairs(dir)
}

fn milestone_alias_keys(value: &str) -> BTreeSet<String> {
    let normalized = value.trim();
    let mut keys = BTreeSet::new();
    let base_key = normalized.to_lowercase();
    if base_key.is_empty() {
        return keys;
    }
    keys.insert(base_key);
    if !normalized.is_empty() && normalized.chars().all(|ch| ch.is_ascii_digit()) {
        let numeric = canonical_decimal_string(normalized);
        keys.insert(numeric.clone());
        keys.insert(format!("m-{numeric}"));
        return keys;
    }
    let lower = normalized.to_lowercase();
    if let Some(rest) = lower.strip_prefix("m-") {
        if !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()) {
            let numeric = canonical_decimal_string(rest);
            keys.insert(numeric.clone());
            keys.insert(format!("m-{numeric}"));
        }
    }
    keys
}

fn canonical_decimal_string(value: &str) -> String {
    let stripped = value.trim_start_matches('0');
    if stripped.is_empty() {
        "0".to_string()
    } else {
        stripped.to_string()
    }
}

fn canonical_milestone_alias(value: &str) -> Option<String> {
    let normalized = value.trim();
    if !normalized.is_empty() && normalized.chars().all(|ch| ch.is_ascii_digit()) {
        return Some(format!("m-{}", canonical_decimal_string(normalized)));
    }
    let lower = normalized.to_lowercase();
    if let Some(rest) = lower.strip_prefix("m-") {
        if !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()) {
            return Some(format!("m-{}", canonical_decimal_string(rest)));
        }
    }
    None
}

fn find_milestone_id_match(
    input: &str,
    milestones: &[(String, String)],
    alias_keys: &BTreeSet<String>,
) -> Option<String> {
    let input_key = input.trim().to_lowercase();
    if let Some((id, _)) = milestones
        .iter()
        .find(|(id, _)| id.trim().to_lowercase() == input_key)
    {
        return Some(id.clone());
    }
    if let Some(canonical) = canonical_milestone_alias(input) {
        if let Some((id, _)) = milestones
            .iter()
            .find(|(id, _)| id.trim().to_lowercase() == canonical)
        {
            return Some(id.clone());
        }
    }
    for (id, _) in milestones {
        let keys = milestone_alias_keys(id);
        if keys.iter().any(|key| alias_keys.contains(key)) {
            return Some(id.clone());
        }
    }
    None
}

fn find_milestone_unique_title(input: &str, milestones: &[(String, String)]) -> Option<String> {
    let input_key = input.trim().to_lowercase();
    let matches: Vec<&(String, String)> = milestones
        .iter()
        .filter(|(_, title)| title.trim().to_lowercase() == input_key)
        .collect();
    if matches.len() == 1 {
        matches[0].0.clone().into()
    } else {
        None
    }
}

pub(crate) fn resolve_milestone_input(project: &ProjectContext, milestone: &str) -> String {
    let normalized = milestone.trim();
    if normalized.is_empty() {
        return normalized.to_string();
    }
    let active = milestone_refs_in_dir(&project.backlog_path.join("milestones"));
    let archived = milestone_refs_in_dir(&project.backlog_path.join("archive").join("milestones"));
    let alias_keys = milestone_alias_keys(normalized);
    let looks_like_id = !normalized.is_empty()
        && (normalized.chars().all(|ch| ch.is_ascii_digit()) || {
            let lower = normalized.to_lowercase();
            lower
                .strip_prefix("m-")
                .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()))
        });
    let resolve_by_alias = |milestones: &[(String, String)]| -> Option<String> {
        let id_match = find_milestone_id_match(normalized, milestones, &alias_keys);
        let title_match = find_milestone_unique_title(normalized, milestones);
        if looks_like_id {
            id_match
        } else {
            title_match.or(id_match)
        }
    };
    let input_key = normalized.to_lowercase();
    let active_title_matches = active
        .iter()
        .filter(|(_, title)| title.trim().to_lowercase() == input_key)
        .count();
    let ambiguous_active_title = active_title_matches > 1;
    if looks_like_id {
        if let Some(id) = find_milestone_id_match(normalized, &active, &alias_keys) {
            return id;
        }
        if let Some(id) = find_milestone_id_match(normalized, &archived, &alias_keys) {
            return id;
        }
        if active_title_matches == 1 {
            if let Some((id, _)) = active
                .iter()
                .find(|(_, title)| title.trim().to_lowercase() == input_key)
            {
                return id.clone();
            }
        }
        if ambiguous_active_title {
            return normalized.to_string();
        }
        if let Some(id) = find_milestone_unique_title(normalized, &archived) {
            return id;
        }
        return normalized.to_string();
    }
    if let Some(id) = resolve_by_alias(&active) {
        return id;
    }
    if ambiguous_active_title {
        return normalized.to_string();
    }
    resolve_by_alias(&archived).unwrap_or_else(|| normalized.to_string())
}

fn default_definition_of_done(config: &BacklogConfig) -> Vec<String> {
    config
        .definition_of_done
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

/// Creates a task atomically under the project create lock.
///
/// The ID is allocated inside the lock from the occupied task namespace, the
/// file is created with exclusive creation semantics, and all metadata is
/// serialized in the upstream document layout.
pub fn create_task(
    project: &ProjectContext,
    input: CreateTaskInput,
) -> Result<MutatedTask, MutationError> {
    create_task_with_visible_ids(project, input, None)
}

/// Creates a task, optionally restricting parent and dependency
/// validation to a caller-visible task-id set (hosted gate). With
/// `Some(ids)`, a reference to a task outside the set fails exactly
/// like a reference to a missing task. `None` is the local profile.
pub fn create_task_with_visible_ids(
    project: &ProjectContext,
    input: CreateTaskInput,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<MutatedTask, MutationError> {
    let title = input.title.trim().to_string();
    if title.is_empty() {
        return Err(MutationError::Validation(
            "Title is required to create a task.".to_string(),
        ));
    }
    let config = &project.config;
    let prefix = task_prefix(config);
    let is_draft = input
        .status
        .as_deref()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("draft"));
    let status = if is_draft {
        "Draft".to_string()
    } else {
        match input.status.as_deref() {
            Some(value) => validate_status(value, config)?,
            None => canonical_default_status(config),
        }
    };
    let priority = match input.priority.as_deref() {
        Some(value) if !value.trim().is_empty() => Some(validate_priority(value, config)?),
        _ => None,
    };
    let task_type = match input.task_type.as_deref() {
        Some(value) => validate_task_type(value, config)?,
        None => None,
    };
    let project_value = match input.project.as_deref() {
        Some(value) => validate_project(value, config, &project.config_path)?,
        None => None,
    };
    let due_date = match input.due_date.as_deref() {
        Some(value) if !value.trim().is_empty() => Some(validate_due_date(value)?),
        _ => None,
    };
    let milestone = input
        .milestone
        .as_deref()
        .map(|value| resolve_milestone_input(project, value))
        .filter(|value| !value.is_empty());
    if let Some(ordinal) = input.ordinal {
        if ordinal < 0 {
            return Err(MutationError::Validation(
                "Ordinal must be a non-negative number.".to_string(),
            ));
        }
    }
    assert_section_input_has_no_marker_lines(
        input.description.as_deref(),
        StructuredKey::Description,
    )
    .map_err(MutationError::Validation)?;
    assert_section_input_has_no_marker_lines(
        input.implementation_plan.as_deref(),
        StructuredKey::ImplementationPlan,
    )
    .map_err(MutationError::Validation)?;
    assert_section_input_has_no_marker_lines(
        input.implementation_notes.as_deref(),
        StructuredKey::ImplementationNotes,
    )
    .map_err(MutationError::Validation)?;
    assert_section_input_has_no_marker_lines(
        input.final_summary.as_deref(),
        StructuredKey::FinalSummary,
    )
    .map_err(MutationError::Validation)?;
    let assignee = match input.assignee.as_ref() {
        Some(values) => normalize_list(values),
        None => config
            .default_assignee
            .clone()
            .map(|values| normalize_list(&values))
            .unwrap_or_default(),
    };
    let labels = normalize_list(&input.labels);
    let references = normalize_list(&input.references);
    let documentation = normalize_list(&input.documentation);
    let modified_files = normalize_list(&input.modified_files);
    let mut criteria: Vec<(String, bool)> = Vec::new();
    for criterion in &input.acceptance_criteria {
        let normalized = normalize_criteria(criterion)?;
        if !normalized.is_empty() {
            criteria.push((normalized, false));
        }
    }
    for (criterion, checked) in &input.acceptance_criteria_items {
        let normalized = normalize_criteria(criterion)?;
        if !normalized.is_empty() {
            criteria.push((normalized, *checked));
        }
    }
    let mut dod_items = if input.disable_definition_of_done_defaults {
        Vec::new()
    } else {
        default_definition_of_done(config)
    };
    for item in &input.definition_of_done_add {
        let normalized = normalize_criteria(item)?;
        if !normalized.is_empty() && !dod_items.contains(&normalized) {
            dod_items.push(normalized);
        }
    }
    let description = input
        .description
        .clone()
        .filter(|value| !value.trim().is_empty());
    let plan = input
        .implementation_plan
        .clone()
        .filter(|value| !value.trim().is_empty());
    let notes = input
        .implementation_notes
        .clone()
        .filter(|value| !value.trim().is_empty());
    let final_summary = input
        .final_summary
        .clone()
        .filter(|value| !value.trim().is_empty());

    let guard = acquire_create_lock(project)?;
    let occupied = if is_draft {
        occupied_draft_ids(project)?
    } else {
        occupied_ids(project)?
    };
    let prefix_for_ids = if is_draft { "draft" } else { prefix.as_str() };
    let parent_id = match input.parent.as_deref() {
        Some(parent) => {
            let all_tasks = occupied_task_records(project)?;
            let validation_tasks = visible_task_records(&all_tasks, visible_ids);
            match resolve_task_strict(&validation_tasks, parent, &prefix) {
                TaskResolution::Found(task) => Some(task.id.clone()),
                TaskResolution::Ambiguous(items) => {
                    return Err(MutationError::Ambiguous {
                        id: canonical_task_id(parent, prefix_for_ids),
                        candidates: items
                            .iter()
                            .filter_map(|task| task.file_path.as_ref())
                            .map(|path| path.display().to_string())
                            .collect(),
                    });
                }
                _ => {
                    return Err(MutationError::Validation(format!(
                        "Parent task {} not found. {LOCAL_TASK_LOOKUP_HINT} Use an existing task ID with --parent; use --milestone to assign a task to a milestone.",
                        canonical_task_id(parent, prefix_for_ids)
                    )));
                }
            }
        }
        None => None,
    };
    let padding = config.zero_padded_ids.and_then(|value| match value {
        ConfigNumber::Int(digits) if digits > 0 => u32::try_from(digits).ok(),
        _ => None,
    });
    let id = generate_next_task_id(
        &occupied,
        prefix_for_ids,
        padding,
        if is_draft { None } else { parent_id.as_deref() },
    );
    let all_tasks = occupied_task_records(project)?;
    // Dependencies are the one list the shared contract parses as
    // comma-delimited, on create as on edit.
    let requested_dependencies = split_csv_or_repeat(&input.dependencies);
    let validation_tasks = visible_task_records(&all_tasks, visible_ids);
    validate_dependency_target(
        &id,
        &[],
        &requested_dependencies,
        &validation_tasks,
        &prefix,
    )?;
    let dependencies = resolve_dependencies(&requested_dependencies, &validation_tasks, &prefix)?;
    validate_dependency_target(&id, &dependencies, &[], &validation_tasks, &prefix)?;
    let active_ordinals: Vec<i64> = all_tasks
        .iter()
        .filter(|task| !task.archived)
        .filter_map(|task| task.ordinal)
        .collect();
    let ordinal = match input.ordinal {
        Some(value) => Some(value),
        None if is_draft => None,
        None => {
            if active_ordinals.is_empty() {
                if all_tasks.iter().all(|task| task.archived) {
                    Some(DEFAULT_ORDINAL_STEP)
                } else {
                    None
                }
            } else {
                Some(active_ordinals.iter().copied().max().unwrap_or(0) + DEFAULT_ORDINAL_STEP)
            }
        }
    };
    let created_date = utc_now_timestamp();
    let task = Task {
        id: id.clone(),
        title: title.clone(),
        status,
        assignee,
        reporter: None,
        created_date: created_date.clone(),
        updated_date: None,
        due_date,
        labels,
        milestone,
        dependencies,
        references,
        documentation,
        modified_files,
        description: description.clone().unwrap_or_default(),
        implementation_plan: plan.clone(),
        implementation_notes: notes.clone(),
        final_summary: final_summary.clone(),
        comments: Vec::new(),
        questions: Vec::new(),
        question_decision_links: BTreeMap::new(),
        acceptance_criteria_items: criteria
            .into_iter()
            .enumerate()
            .map(|(index, (text, checked))| ChecklistItem {
                index: index as u32 + 1,
                text,
                checked,
            })
            .collect(),
        definition_of_done_items: parse_checklist_items(&dod_items),
        parent_task_id: parent_id,
        subtasks: Vec::new(),
        priority,
        task_type,
        project: project_value,
        ordinal,
        on_status_change: None,
        unknown_fields: BTreeMap::new(),
        archived: false,
        file_path: None,
        raw_content: String::new(),
    };
    let body = build_create_body(
        &task,
        description.as_deref(),
        plan.as_deref(),
        notes.as_deref(),
        final_summary.as_deref(),
    );
    let eol = "\n";
    let document = build_document(&task, &body, "", eol, "");
    let file_name = format!("{} - {}.md", id.to_lowercase(), sanitize_filename(&title));
    let target_dir = if is_draft {
        project.drafts_dir()
    } else {
        project.tasks_dir()
    };
    fs::create_dir_all(&target_dir).map_err(|error| io_error(&target_dir, error))?;
    let path = target_dir.join(file_name);
    guard.ensure_owned()?;
    let verify_owner = || guard.ensure_owned().map_err(MutationError::Lock);
    if let Err(error) = write_new_file_owned(&path, &document, &verify_owner) {
        if is_existing_path_collision(&error) {
            return Err(MutationError::Lock(LockError::Create(
                CREATE_LOCK_LOST_MESSAGE.to_string(),
            )));
        }
        return Err(error);
    }
    let mut saved = parse_task(&document, Some(&path))?;
    saved.file_path = Some(path.clone());
    Ok(MutatedTask {
        task: saved,
        file_path: path,
        lock_guard: None,
    })
}

pub(crate) fn occupied_task_records(project: &ProjectContext) -> Result<Vec<Task>, MutationError> {
    let mut tasks = Vec::new();
    for (dir, archived) in collect_task_dirs(project) {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io_error(&dir, error)),
        };
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| io_error(&dir, error))?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            let content = fs::read_to_string(&path).map_err(|error| io_error(&path, error))?;
            // A file that cannot be parsed does not occupy the board: the reference
            // reader skips it, so every lookup answers that the task is missing.
            let Ok(mut task) = parse_task(&content, Some(&path)) else {
                continue;
            };
            task.archived = archived;
            tasks.push(task);
        }
    }
    Ok(tasks)
}

pub(crate) fn build_create_body(
    task: &Task,
    description: Option<&str>,
    plan: Option<&str>,
    notes: Option<&str>,
    final_summary: Option<&str>,
) -> String {
    let eol = "\n";
    let mut body = String::new();
    let mut push_section = |block: String| {
        if block.is_empty() {
            return;
        }
        if !body.is_empty() {
            body.push_str(eol);
            body.push_str(eol);
        }
        body.push_str(&block);
    };
    if let Some(text) = description {
        if !text.trim().is_empty() {
            let content = section_lines(text, eol).concat();
            push_section(format!(
                "## Description{eol}{eol}<!-- SECTION:DESCRIPTION:BEGIN -->{eol}{content}<!-- SECTION:DESCRIPTION:END -->"
            ));
        }
    }
    if !task.acceptance_criteria_items.is_empty() {
        let content = checklist_lines(&task.acceptance_criteria_items, eol).concat();
        push_section(format!(
            "## Acceptance Criteria{eol}<!-- AC:BEGIN -->{eol}{content}<!-- AC:END -->"
        ));
    }
    if !task.definition_of_done_items.is_empty() {
        let content = checklist_lines(&task.definition_of_done_items, eol).concat();
        push_section(format!(
            "## Definition of Done{eol}<!-- DOD:BEGIN -->{eol}{content}<!-- DOD:END -->"
        ));
    }
    if let Some(text) = plan {
        if !text.trim().is_empty() {
            let content = section_lines(text, eol).concat();
            push_section(format!(
                "## Implementation Plan{eol}{eol}<!-- SECTION:PLAN:BEGIN -->{eol}{content}<!-- SECTION:PLAN:END -->"
            ));
        }
    }
    if let Some(text) = notes {
        if !text.trim().is_empty() {
            let content = section_lines(text, eol).concat();
            push_section(format!(
                "## Implementation Notes{eol}{eol}<!-- SECTION:NOTES:BEGIN -->{eol}{content}<!-- SECTION:NOTES:END -->"
            ));
        }
    }
    if let Some(text) = final_summary {
        if !text.trim().is_empty() {
            let content = section_lines(text, eol).concat();
            push_section(format!(
                "## Final Summary{eol}{eol}<!-- SECTION:FINAL_SUMMARY:BEGIN -->{eol}{content}<!-- SECTION:FINAL_SUMMARY:END -->"
            ));
        }
    }
    if body.is_empty() {
        format!("{eol}{eol}")
    } else {
        format!("{eol}{body}{eol}")
    }
}

pub(crate) fn write_new_file(path: &Path, content: &str) -> Result<(), MutationError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    match options.open(path) {
        Ok(mut file) => {
            if let Err(error) = file.write_all(content.as_bytes()) {
                drop(file);
                let _ = fs::remove_file(path);
                return Err(io_error(path, error));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(MutationError::Validation(format!(
                "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
                path.display()
            )))
        }
        Err(error) => Err(io_error(path, error)),
    }
}

fn temporary_path(target: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let name = target
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("task.md");
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".{name}.{}.{stamp}.tmp", std::process::id()))
}

/// Expected preimage and failure builders for one atomic replacement.
///
/// The preimage is the SHA-256 of the exact bytes the new document was
/// computed from. It is checked before touching the target and again against
/// the content displaced by the atomic exchange, so a writer whose lock was
/// reclaimed while suspended detects the foreign update and restores it
/// instead of overwriting it.
pub(crate) struct AtomicWrite<'a> {
    pub(crate) expected_preimage: &'a str,
    pub(crate) verify_owner: &'a dyn Fn() -> Result<(), MutationError>,
    pub(crate) changed: &'a dyn Fn() -> MutationError,
}

impl AtomicWrite<'_> {
    fn preflight(&self, path: &Path) -> Result<(), MutationError> {
        (self.verify_owner)()?;
        let bytes = fs::read(path).map_err(|error| io_error(path, error))?;
        if sha256_hex(&bytes) != self.expected_preimage {
            return Err((self.changed)());
        }
        Ok(())
    }
}

fn conflict_path(real_path: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let name = real_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("task.md");
    let parent = real_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".{name}.{}.{stamp}.conflict", std::process::id()))
}

fn preserve_conflict_file(real_path: &Path, temp: &Path) -> PathBuf {
    let recovery = conflict_path(real_path);
    if fs::rename(temp, &recovery).is_ok() {
        recovery
    } else {
        temp.to_path_buf()
    }
}

fn write_existing_file_atomically(
    real_path: &Path,
    content: &str,
    spec: &AtomicWrite<'_>,
) -> Result<(), MutationError> {
    write_existing_file_atomically_with(real_path, content, spec, &|| {})
}

fn write_existing_file_atomically_with(
    real_path: &Path,
    content: &str,
    spec: &AtomicWrite<'_>,
    before_exchange: &dyn Fn(),
) -> Result<(), MutationError> {
    let temp = temporary_path(real_path);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options
        .open(&temp)
        .map_err(|error| io_error(&temp, error))?;
    if let Err(error) = file.write_all(content.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&temp);
        return Err(io_error(&temp, error));
    }
    drop(file);
    if let Ok(metadata) = fs::metadata(real_path) {
        let _ = fs::set_permissions(&temp, metadata.permissions());
    }
    if let Err(error) = spec.preflight(real_path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    before_exchange();
    // Atomic exchange: the target now holds the new content and the temporary
    // path holds the exact bytes displaced by the swap, so a concurrent
    // confirmed update is never unlinked.
    if let Err(error) = exchange_paths(&temp, real_path) {
        let _ = fs::remove_file(&temp);
        return Err(io_error(real_path, error));
    }
    let displaced_matches = fs::read(&temp)
        .ok()
        .is_some_and(|bytes| sha256_hex(&bytes) == spec.expected_preimage);
    let ownership = (spec.verify_owner)();
    if displaced_matches && ownership.is_ok() {
        // The displaced bytes were exactly the approved preimage and the lock
        // is still ours: committing replaced nothing that another writer
        // confirmed.
        let _ = fs::remove_file(&temp);
        return Ok(());
    }
    // Restore the displaced entry atomically before failing closed.
    if let Err(restore_error) = exchange_paths(&temp, real_path) {
        let preserved = preserve_conflict_file(real_path, &temp);
        return Err(MutationError::Io {
            path: real_path.display().to_string(),
            message: format!(
                "conflicting write could not be rolled back ({restore_error}); displaced content preserved at {}",
                preserved.display()
            ),
        });
    }
    let our_hash = sha256_hex(content.as_bytes());
    let restored_our_own = fs::read(&temp)
        .ok()
        .is_some_and(|bytes| sha256_hex(&bytes) == our_hash);
    if !restored_our_own {
        let preserved = preserve_conflict_file(real_path, &temp);
        return Err(MutationError::Io {
            path: real_path.display().to_string(),
            message: format!(
                "a concurrent write was displaced during rollback and preserved at {}",
                preserved.display()
            ),
        });
    }
    let _ = fs::remove_file(&temp);
    if !displaced_matches {
        return Err((spec.changed)());
    }
    match ownership {
        Err(error) => Err(error),
        Ok(()) => Err((spec.changed)()),
    }
}

/// Writes a brand-new file and proves the create lock is still held after
/// the write. If the lock was reclaimed while the creator was suspended, the
/// file just created is removed only when it is still the exact inode and
/// bytes this call wrote; a duplicate ID cannot be left behind silently.
pub(crate) fn write_new_file_owned(
    path: &Path,
    content: &str,
    verify_owner: &dyn Fn() -> Result<(), MutationError>,
) -> Result<(), MutationError> {
    write_new_file(path, content)?;
    let identity = path_identity(path);
    if let Err(error) = verify_owner() {
        let same_identity = matches!(
            (identity, path_identity(path)),
            (Some(expected), Some(current)) if expected == current
        );
        let same_bytes = fs::read(path).is_ok_and(|bytes| bytes == content.as_bytes());
        if same_identity && same_bytes {
            if let Err(cleanup) = fs::remove_file(path) {
                return Err(MutationError::Io {
                    path: path.display().to_string(),
                    message: format!(
                        "create lock was lost after writing and the new file could not be removed: {cleanup}"
                    ),
                });
            }
        } else {
            return Err(MutationError::Io {
                path: path.display().to_string(),
                message: "create lock was lost after writing and the file no longer matches the created content; left in place".to_string(),
            });
        }
        return Err(error);
    }
    Ok(())
}

fn is_existing_path_collision(error: &MutationError) -> bool {
    matches!(
        error,
        MutationError::Validation(message)
            if message.contains("another file already exists at that path")
    )
}

type PathIdentity = Option<(u64, u64)>;

fn path_identity(path: &Path) -> PathIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

pub(crate) fn move_to_new_path(from: &Path, to: &Path) -> Result<(), MutationError> {
    match fs::hard_link(from, to) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(MutationError::Validation(format!(
                "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
                to.display()
            )));
        }
        Err(error) => return Err(io_error(to, error)),
    }
    if let Err(error) = fs::remove_file(from) {
        let from_identity = path_identity(from);
        if from_identity.is_some() && path_identity(to) == from_identity {
            let _ = fs::remove_file(to);
        }
        return Err(io_error(from, error));
    }
    Ok(())
}

/// Rolls a rename back only while ownership and path identity still hold.
fn rollback_renamed_path(
    from: &Path,
    to: &Path,
    expected: PathIdentity,
    verify: &dyn Fn() -> Result<(), MutationError>,
) -> bool {
    if verify().is_err() {
        return false;
    }
    match (expected, path_identity(from)) {
        (Some(expected), Some(current)) if expected == current => {}
        _ => return false,
    }
    if fs::symlink_metadata(to).is_ok() {
        return false;
    }
    move_to_new_path(from, to).is_ok()
}

pub(crate) fn write_document_atomically(
    old_path: &Path,
    target_path: &Path,
    content: &str,
    spec: &AtomicWrite<'_>,
) -> Result<(), MutationError> {
    let verify_owner = spec.verify_owner;
    let old_is_symlink = fs::symlink_metadata(old_path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    if old_is_symlink {
        let real_target = fs::canonicalize(old_path).map_err(|error| io_error(old_path, error))?;
        let renamed_link = old_path != target_path;
        let mut moved_identity = None;
        if renamed_link {
            if fs::symlink_metadata(target_path).is_ok() {
                return Err(MutationError::Validation(format!(
                    "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
                    target_path.display()
                )));
            }
            if let Err(error) = spec.preflight(old_path) {
                return Err(error);
            }
            moved_identity = path_identity(old_path);
            move_to_new_path(old_path, target_path)?;
        }
        let result = write_existing_file_atomically(&real_target, content, spec);
        if result.is_err() && renamed_link {
            let _ = rollback_renamed_path(target_path, old_path, moved_identity, verify_owner);
        }
        return result;
    }
    if old_path == target_path {
        return write_existing_file_atomically(old_path, content, spec);
    }
    if target_path.exists() || fs::symlink_metadata(target_path).is_ok() {
        return Err(MutationError::Validation(format!(
            "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
            target_path.display()
        )));
    }
    if let Err(error) = spec.preflight(old_path) {
        return Err(error);
    }
    let moved_identity = path_identity(old_path);
    move_to_new_path(old_path, target_path)?;
    if let Err(error) = write_existing_file_atomically(target_path, content, spec) {
        let _ = rollback_renamed_path(target_path, old_path, moved_identity, verify_owner);
        return Err(error);
    }
    Ok(())
}

fn normalize_remove_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

fn apply_list_changes(
    current: &[String],
    replacement: Option<&Vec<String>>,
    add: &[String],
    remove: &[String],
    case_insensitive: bool,
) -> Vec<String> {
    let equals = |left: &str, right: &str| {
        if case_insensitive {
            left.eq_ignore_ascii_case(right)
        } else {
            left == right
        }
    };
    let mut result: Vec<String> = match replacement {
        Some(values) => normalize_list(values),
        None => current.to_vec(),
    };
    for value in normalize_list(add) {
        if !result.iter().any(|existing| equals(existing, &value)) {
            result.push(value);
        }
    }
    let removals = normalize_remove_list(remove);
    if !removals.is_empty() {
        result.retain(|existing| !removals.iter().any(|removal| equals(existing, removal)));
    }
    result
}

fn format_available_index_hint(items: &[ChecklistItem], empty_message: &str) -> String {
    if items.is_empty() {
        return empty_message.to_string();
    }
    let mut indexes: Vec<u32> = items.iter().map(|item| item.index).collect();
    indexes.sort_unstable();
    let first = indexes.first().copied().unwrap_or(1);
    let last = indexes.last().copied().unwrap_or(first);
    let range = if first == last {
        format!("#{first}")
    } else {
        format!("#{first}-#{last}")
    };
    format!("Available indexes: {range}.")
}

fn checklist_error_label(kind: ChecklistKind) -> &'static str {
    match kind {
        ChecklistKind::AcceptanceCriteria => "Acceptance criterion",
        ChecklistKind::DefinitionOfDone => "Definition of Done item",
    }
}

fn checklist_empty_hint(kind: ChecklistKind) -> &'static str {
    match kind {
        ChecklistKind::AcceptanceCriteria => "No acceptance criteria are defined.",
        ChecklistKind::DefinitionOfDone => "No Definition of Done items are defined.",
    }
}

fn normalize_checklist_text(value: &str, kind: ChecklistKind) -> Result<String, MutationError> {
    match kind {
        ChecklistKind::AcceptanceCriteria => normalize_criteria(value),
        ChecklistKind::DefinitionOfDone => Ok(value.trim().to_string()),
    }
}

fn apply_checklist_replacement(
    items: &mut Vec<ChecklistItem>,
    values: &[String],
    kind: ChecklistKind,
) -> Result<bool, MutationError> {
    let mut unmatched = items.clone();
    let mut result = Vec::new();
    for value in values {
        let normalized = normalize_checklist_text(value, kind)?;
        if normalized.is_empty() {
            continue;
        }
        let mut checked = false;
        if let Some(position) = unmatched
            .iter()
            .position(|previous| previous.text.trim() == normalized)
        {
            checked = unmatched.remove(position).checked;
        }
        result.push(ChecklistItem {
            index: result.len() as u32 + 1,
            text: normalized,
            checked,
        });
    }
    let changed = *items != result;
    *items = result;
    Ok(changed)
}

fn apply_checklist_replacement_items(
    items: &mut Vec<ChecklistItem>,
    values: &[(String, bool)],
    kind: ChecklistKind,
) -> Result<bool, MutationError> {
    let mut result = Vec::new();
    for (value, checked) in values {
        let normalized = normalize_checklist_text(value, kind)?;
        if normalized.is_empty() {
            continue;
        }
        result.push(ChecklistItem {
            index: result.len() as u32 + 1,
            text: normalized,
            checked: *checked,
        });
    }
    let changed = *items != result;
    *items = result;
    Ok(changed)
}

fn apply_checklist_add(
    items: &mut Vec<ChecklistItem>,
    values: &[String],
    kind: ChecklistKind,
) -> Result<bool, MutationError> {
    let mut changed = false;
    let mut next_index = items.iter().map(|item| item.index).max().unwrap_or(0) + 1;
    for value in values {
        let normalized = normalize_checklist_text(value, kind)?;
        if normalized.is_empty() {
            continue;
        }
        items.push(ChecklistItem {
            index: next_index,
            text: normalized,
            checked: false,
        });
        next_index += 1;
        changed = true;
    }
    Ok(changed)
}

fn apply_checklist_remove(
    items: &mut Vec<ChecklistItem>,
    indexes: &[i64],
    kind: ChecklistKind,
) -> Result<bool, MutationError> {
    if indexes.is_empty() {
        return Ok(false);
    }
    let mut removals: Vec<i64> = Vec::new();
    for &index in indexes {
        if !removals.contains(&index) {
            removals.push(index);
        }
    }
    let before_len = items.len();
    items.retain(|item| !removals.contains(&i64::from(item.index)));
    if items.len() == before_len {
        let label = removals
            .iter()
            .map(|index| format!("#{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(MutationError::Validation(format!(
            "{} {} not found. {}",
            checklist_error_label(kind),
            label,
            format_available_index_hint(items, checklist_empty_hint(kind))
        )));
    }
    for (position, item) in items.iter_mut().enumerate() {
        item.index = position as u32 + 1;
    }
    Ok(true)
}

fn apply_checklist_toggle(
    items: &mut [ChecklistItem],
    indexes: &[i64],
    checked: bool,
    kind: ChecklistKind,
) -> Result<bool, MutationError> {
    if indexes.is_empty() {
        return Ok(false);
    }
    let mut changed = false;
    let mut missing: Vec<i64> = Vec::new();
    for &index in indexes {
        match items.iter_mut().find(|item| i64::from(item.index) == index) {
            Some(item) => {
                if item.checked != checked {
                    item.checked = checked;
                    changed = true;
                }
            }
            None => missing.push(index),
        }
    }
    if !missing.is_empty() {
        let label = missing
            .iter()
            .map(|index| format!("#{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(MutationError::Validation(format!(
            "{} {} not found. {}",
            checklist_error_label(kind),
            label,
            format_available_index_hint(items, checklist_empty_hint(kind))
        )));
    }
    Ok(changed)
}

fn apply_checklist_ops(
    items: &mut Vec<ChecklistItem>,
    kind: ChecklistKind,
    replacement: Option<&Vec<String>>,
    replacement_items: Option<&Vec<(String, bool)>>,
    add: &[String],
    remove: &[i64],
    check: &[i64],
    uncheck: &[i64],
) -> Result<bool, MutationError> {
    let mut changed = false;
    if let Some(values) = replacement_items {
        if apply_checklist_replacement_items(items, values, kind)? {
            changed = true;
        }
    } else if let Some(values) = replacement {
        if apply_checklist_replacement(items, values, kind)? {
            changed = true;
        }
    }
    if apply_checklist_add(items, add, kind)? {
        changed = true;
    }
    match kind {
        ChecklistKind::AcceptanceCriteria => {
            if apply_checklist_remove(items, remove, kind)? {
                changed = true;
            }
            if apply_checklist_toggle(items, check, true, kind)? {
                changed = true;
            }
            if apply_checklist_toggle(items, uncheck, false, kind)? {
                changed = true;
            }
        }
        ChecklistKind::DefinitionOfDone => {
            if apply_checklist_toggle(items, check, true, kind)? {
                changed = true;
            }
            if apply_checklist_toggle(items, uncheck, false, kind)? {
                changed = true;
            }
            if apply_checklist_remove(items, remove, kind)? {
                changed = true;
            }
        }
    }
    Ok(changed)
}

fn assert_edit_section_inputs(input: &EditTaskInput) -> Result<(), MutationError> {
    let reject = |message: String| MutationError::Validation(message);
    assert_section_input_has_no_marker_lines(
        input.description.as_deref(),
        StructuredKey::Description,
    )
    .map_err(reject)?;
    assert_section_input_has_no_marker_lines(
        input.implementation_plan.as_deref(),
        StructuredKey::ImplementationPlan,
    )
    .map_err(reject)?;
    assert_section_input_has_no_marker_lines(
        input.implementation_notes.as_deref(),
        StructuredKey::ImplementationNotes,
    )
    .map_err(reject)?;
    assert_section_input_has_no_marker_lines(
        input.final_summary.as_deref(),
        StructuredKey::FinalSummary,
    )
    .map_err(reject)?;
    for value in &input.append_implementation_plan {
        assert_section_input_has_no_marker_lines(
            Some(value.as_str()),
            StructuredKey::ImplementationPlan,
        )
        .map_err(reject)?;
    }
    for value in &input.append_implementation_notes {
        assert_section_input_has_no_marker_lines(
            Some(value.as_str()),
            StructuredKey::ImplementationNotes,
        )
        .map_err(reject)?;
    }
    for value in &input.append_final_summary {
        assert_section_input_has_no_marker_lines(Some(value.as_str()), StructuredKey::FinalSummary)
            .map_err(reject)?;
    }
    Ok(())
}

fn append_chunks(current: Option<&str>, chunks: &[String]) -> Option<String> {
    let cleaned: Vec<String> = chunks
        .iter()
        .map(|chunk| chunk.replace("\r\n", "\n").trim().to_string())
        .filter(|chunk| !chunk.is_empty())
        .collect();
    if cleaned.is_empty() {
        return current.map(str::to_string);
    }
    let joined = cleaned.join("\n\n");
    match current.map(str::trim).filter(|value| !value.is_empty()) {
        Some(existing) => Some(format!("{existing}\n\n{joined}")),
        None => Some(joined),
    }
}

fn apply_question_input(task: &mut Task, input: &EditTaskInput) -> Result<bool, MutationError> {
    if input.ask_question.is_some() && input.answer_question.is_some() {
        return Err(MutationError::Validation(
            "Ask or answer one question at a time.".to_string(),
        ));
    }
    if let Some(link) = &input.question_link {
        let question = task
            .questions
            .iter_mut()
            .find(|question| question.index == link.index)
            .ok_or_else(|| {
                MutationError::Validation(format!(
                    "Question Q{} not found on {}.",
                    link.index, task.id
                ))
            })?;
        if let Some(decision_id) = &link.decision_id {
            question.decision_id = decision_id.clone();
        }
        if let Some(pending) = &link.pending_decision_id {
            question.pending_decision_id = pending.clone();
        }
        if let Some(promotion) = &link.promotion_id {
            question.promotion_id = Some(promotion.clone());
        }
        return Ok(true);
    }
    if input.ask_question.is_none() && input.answer_question.is_none() {
        return Ok(false);
    }
    let entry = if let Some(question) = &input.ask_question {
        (None, &question.body, question.author.as_deref())
    } else {
        let answer = input.answer_question.as_ref().expect("answer checked");
        (Some(answer.index), &answer.body, answer.author.as_deref())
    };
    let normalized_body = entry.1.replace("\r\n", "\n").replace('\r', "\n");
    let body_text = normalized_body.trim().to_string();
    if body_text.is_empty() {
        return Err(MutationError::Validation(
            "A task question or answer cannot be empty.".to_string(),
        ));
    }
    let author = entry
        .2
        .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|value| !value.is_empty());
    let message = crate::questions::TaskQuestionMessage {
        body: body_text,
        created_date: crate::locks::utc_now_timestamp(),
        author,
    };
    if let Some(index) = entry.0 {
        let question = task
            .questions
            .iter()
            .find(|question| question.index == index)
            .cloned()
            .ok_or_else(|| {
                MutationError::Validation(format!("Question Q{index} not found on {}.", task.id))
            })?;
        if question.answer.is_some() {
            return Err(MutationError::Validation(format!(
                "Question Q{index} already has an answer."
            )));
        }
        for existing in &mut task.questions {
            if existing.index == index {
                existing.answer = Some(message.clone());
            }
        }
    } else {
        let next = task
            .questions
            .iter()
            .map(|question| question.index)
            .max()
            .unwrap_or(0)
            + 1;
        task.questions.push(crate::questions::TaskQuestion {
            index: next,
            body: message.body,
            created_date: message.created_date,
            author: message.author,
            answer: None,
            decision_id: None,
            pending_decision_id: None,
            promotion_id: None,
        });
    }
    Ok(true)
}

fn changed_field_names(original: &Task, updated: &Task) -> Vec<String> {
    let mut changed = Vec::new();
    if original.title != updated.title {
        changed.push("title".to_string());
    }
    if original.status != updated.status {
        changed.push("status".to_string());
    }
    if original.assignee != updated.assignee {
        changed.push("assignee".to_string());
    }
    if original.reporter != updated.reporter {
        changed.push("reporter".to_string());
    }
    if original.due_date != updated.due_date {
        changed.push("due_date".to_string());
    }
    if original.labels != updated.labels {
        changed.push("labels".to_string());
    }
    if original.milestone != updated.milestone {
        changed.push("milestone".to_string());
    }
    if original.dependencies != updated.dependencies {
        changed.push("dependencies".to_string());
    }
    if original.references != updated.references {
        changed.push("references".to_string());
    }
    if original.documentation != updated.documentation {
        changed.push("documentation".to_string());
    }
    if original.modified_files != updated.modified_files {
        changed.push("modified_files".to_string());
    }
    if original.parent_task_id != updated.parent_task_id {
        changed.push("parent_task_id".to_string());
    }
    if original.subtasks != updated.subtasks {
        changed.push("subtasks".to_string());
    }
    if original.priority != updated.priority {
        changed.push("priority".to_string());
    }
    if original.task_type != updated.task_type {
        changed.push("type".to_string());
    }
    if original.project != updated.project {
        changed.push("project".to_string());
    }
    if original.ordinal != updated.ordinal {
        changed.push("ordinal".to_string());
    }
    if original.on_status_change != updated.on_status_change {
        changed.push("onStatusChange".to_string());
    }
    changed
}

/// Edits one task by ID under the per-task lock.
///
/// The document is re-read inside the lock, `expectedRevision` is verified
/// against the SHA-256 of the full file bytes, and any external change even in
/// unknown metadata rejects the stale edit before writing.
pub fn edit_task(
    project: &ProjectContext,
    task_id: &str,
    input: EditTaskInput,
) -> Result<MutatedTask, MutationError> {
    edit_task_with_visible_ids(project, task_id, input, None)
}

/// Bounded re-scan budget for edit-target resolution and task-lock
/// acquisition. An atomic commit by another process replaces the task
/// file by renaming a fully written temporary over it; on some
/// filesystems a concurrent directory scan can transiently observe
/// neither the old nor the new entry while that rename is in flight,
/// so a task that exists immediately before and after the commit can
/// look missing for a few microseconds. Re-scanning briefly turns
/// that transient into the lock-contention outcome the edit contract
/// already specifies, while a genuinely missing or moved task still
/// fails closed with the same error once the budget is exhausted.
const RESOLVE_RETRY_ATTEMPTS: usize = 25;
const RESOLVE_RETRY_DELAY: Duration = Duration::from_millis(10);

/// Re-runs `attempt` while it reports a transiently missing task,
/// up to `attempts` invocations spaced by `delay`. Every other
/// outcome (success or any other error) is returned immediately.
fn retry_transient_not_found<T>(
    attempts: usize,
    delay: Duration,
    mut attempt: impl FnMut() -> Result<T, MutationError>,
) -> Result<T, MutationError> {
    let mut tries = 0usize;
    loop {
        match attempt() {
            Err(MutationError::NotFound { .. }) if tries + 1 < attempts => {
                tries += 1;
                std::thread::sleep(delay);
            }
            result => return result,
        }
    }
}

/// Acquires the task lock, briefly re-checking while the task file is
/// transiently absent for the same rename-observability reason as
/// [`retry_transient_not_found`]. A file that stays absent (genuinely
/// moved or removed) still yields the moved-or-removed error, and an
/// existing lock directory still yields contention on the first try.
fn acquire_task_lock_with_transient_retry(
    project: &ProjectContext,
    task_id: &str,
    file_path: &Path,
) -> Result<TaskLockGuard, MutationError> {
    let mut tries = 0usize;
    loop {
        match acquire_task_lock(project, task_id, file_path) {
            Err(LockError::TaskMoved { .. }) if tries + 1 < RESOLVE_RETRY_ATTEMPTS => {
                tries += 1;
                std::thread::sleep(RESOLVE_RETRY_DELAY);
            }
            result => return result.map_err(MutationError::from),
        }
    }
}

/// Resolves one editable task and the corpus used for dependency
/// validation, rejecting archived targets exactly like apply.
fn resolve_edit_target(
    project: &ProjectContext,
    task_id: &str,
) -> Result<(Task, Vec<Task>, PathBuf), MutationError> {
    retry_transient_not_found(RESOLVE_RETRY_ATTEMPTS, RESOLVE_RETRY_DELAY, || {
        resolve_edit_target_once(project, task_id)
    })
}

fn resolve_edit_target_once(
    project: &ProjectContext,
    task_id: &str,
) -> Result<(Task, Vec<Task>, PathBuf), MutationError> {
    let config = &project.config;
    let prefix = task_prefix(config);
    let tasks = occupied_task_records(project)?;
    let resolved = match resolve_task_strict(&tasks, task_id, &prefix) {
        TaskResolution::Found(task) => task.clone(),
        TaskResolution::Ambiguous(items) => {
            return Err(MutationError::Ambiguous {
                id: canonical_task_id(task_id, &prefix),
                candidates: items
                    .iter()
                    .filter_map(|task| task.file_path.as_ref())
                    .map(|path| path.display().to_string())
                    .collect(),
            });
        }
        TaskResolution::Invalid => {
            return Err(MutationError::NotFound {
                id: task_id.to_string(),
            });
        }
        TaskResolution::NotFound => {
            return Err(MutationError::NotFound {
                id: task_id.to_string(),
            });
        }
    };
    if resolved.archived {
        return Err(MutationError::Validation(format!(
            "Task {} is archived. Archived tasks are read-only. Restore it to the board first: backlog task restore {}",
            resolved.id, resolved.id
        )));
    }
    let loaded_path = resolved
        .file_path
        .clone()
        .ok_or_else(|| MutationError::Io {
            path: "<unknown>".to_string(),
            message: "task has no file path".to_string(),
        })?;
    Ok((resolved, tasks, loaded_path))
}

/// Edits a task, optionally restricting dependency validation to a
/// caller-visible task-id set (hosted gate). `None` is local.
pub fn edit_task_with_visible_ids(
    project: &ProjectContext,
    task_id: &str,
    input: EditTaskInput,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<MutatedTask, MutationError> {
    let (resolved, tasks, loaded_path) = resolve_edit_target(project, task_id)?;
    match edit_record_mode(
        project,
        resolved.id.clone(),
        loaded_path,
        tasks,
        input,
        false,
        visible_ids,
        false,
    )? {
        EditOutput::Written(result) => Ok(result),
        EditOutput::Previewed(_) => unreachable!("write mode never previews"),
    }
}

/// Validates and computes a task edit without acquiring locks, reserving
/// claims or writing anything (HDB-34 / AG-04). The validation and scope
/// are the same code path as `edit_task_with_visible_ids`; a fixed
/// `frozen_updated_date` makes the proposed document deterministic.
pub fn preview_edit_task_with_visible_ids(
    project: &ProjectContext,
    task_id: &str,
    input: EditTaskInput,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<PreviewedEdit, MutationError> {
    let (resolved, tasks, loaded_path) = resolve_edit_target(project, task_id)?;
    match edit_record_mode(
        project,
        resolved.id.clone(),
        loaded_path,
        tasks,
        input,
        false,
        visible_ids,
        true,
    )? {
        EditOutput::Previewed(preview) => Ok(preview),
        EditOutput::Written(_) => unreachable!("preview mode never writes"),
    }
}

/// Renders the updated document for `task` over `original_content`,
/// rewriting only the body sections that differ from the original
/// task. Extracted from the shared edit pipeline tail so merged
/// documents (HDB-75 / DIST-SYN3) render through the exact same
/// structured-section, checklist and comment writers.
fn render_updated_document(
    original_content: &str,
    loaded_path: &Path,
    task: &Task,
    unknown: &str,
) -> Result<String, MutationError> {
    let split = split_document(original_content).unwrap_or(DocumentSplit {
        bom: "",
        header: "",
        body: original_content,
        eol: "\n",
    });
    let eol = split.eol;
    let original_body = split.body.to_string();
    let mut body = original_body.clone();
    let original_body_task = parse_task(&original_content, Some(&loaded_path))?;
    let normalize_optional = |value: Option<&str>| -> String {
        value
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("")
            .to_string()
    };
    if normalize_optional(Some(&original_body_task.description))
        != normalize_optional(Some(&task.description))
    {
        let current = get_structured_sections(&body);
        let sections = StructuredSections {
            description: Some(task.description.clone()),
            implementation_plan: current.implementation_plan,
            implementation_notes: current.implementation_notes,
            final_summary: current.final_summary,
        };
        body = update_structured_sections(&body, &sections).map_err(MutationError::Validation)?;
    }
    let original_criteria =
        parse_all_checklist_items(&original_body, ChecklistKind::AcceptanceCriteria);
    if task.acceptance_criteria_items.is_empty()
        || original_criteria != task.acceptance_criteria_items
    {
        body = update_checklist_content(
            &body,
            &task.acceptance_criteria_items,
            ChecklistKind::AcceptanceCriteria,
        )
        .map_err(MutationError::Validation)?;
    }
    let original_definition_of_done =
        parse_all_checklist_items(&original_body, ChecklistKind::DefinitionOfDone);
    if task.definition_of_done_items.is_empty()
        || original_definition_of_done != task.definition_of_done_items
    {
        body = update_checklist_content(
            &body,
            &task.definition_of_done_items,
            ChecklistKind::DefinitionOfDone,
        )
        .map_err(MutationError::Validation)?;
    }
    if normalize_optional(original_body_task.implementation_plan.as_deref())
        != normalize_optional(task.implementation_plan.as_deref())
    {
        let current = get_structured_sections(&body);
        let sections = StructuredSections {
            description: current.description,
            implementation_plan: task.implementation_plan.clone(),
            implementation_notes: current.implementation_notes,
            final_summary: current.final_summary,
        };
        body = update_structured_sections(&body, &sections).map_err(MutationError::Validation)?;
    }
    if normalize_optional(original_body_task.implementation_notes.as_deref())
        != normalize_optional(task.implementation_notes.as_deref())
    {
        let current = get_structured_sections(&body);
        let sections = StructuredSections {
            description: current.description,
            implementation_plan: current.implementation_plan,
            implementation_notes: task.implementation_notes.clone(),
            final_summary: current.final_summary,
        };
        body = update_structured_sections(&body, &sections).map_err(MutationError::Validation)?;
    }
    let original_comments = parse_comments(&original_body);
    let has_existing_comments = !original_comments.is_empty();
    if (!task.comments.is_empty() || has_existing_comments) && original_comments != task.comments {
        body = update_comments_content(&body, &task.comments).map_err(MutationError::Validation)?;
    }
    if original_body_task.questions != task.questions {
        let updated_questions = crate::questions::write_questions(body.trim(), &task.questions)
            .map_err(MutationError::Validation)?;
        body = updated_questions;
    }
    if normalize_optional(original_body_task.final_summary.as_deref())
        != normalize_optional(task.final_summary.as_deref())
    {
        let current = get_structured_sections(&body);
        let sections = StructuredSections {
            description: current.description,
            implementation_plan: current.implementation_plan,
            implementation_notes: current.implementation_notes,
            final_summary: task.final_summary.clone(),
        };
        body = update_structured_sections(&body, &sections).map_err(MutationError::Validation)?;
    }
    Ok(build_document(task, &body, unknown, eol, split.bom))
}

/// Renders a complete task document from `task` over an existing
/// document, preserving its unknown frontmatter verbatim (HDB-75 /
/// DIST-SYN3). The caller owns the field values (for example a
/// three-way merged task) and the `updated_date` it stamps; this
/// helper only renders, through the same writers the edit pipeline
/// uses, so comment authorship and stamps survive a merge.
pub fn render_task_document(original_content: &str, task: &Task) -> Result<String, String> {
    let unknown = match split_document(original_content) {
        Some(split) => collect_unknown_frontmatter(split.header, split.eol),
        None => String::new(),
    };
    render_updated_document(original_content, Path::new(""), task, &unknown)
        .map_err(|error| error.to_string())
}

/// Conditionally writes an already-rendered task document (HDB-75 /
/// DIST-SYN3): under the per-task lock, only when the file still
/// hashes to `expected_revision`. A moved file fails with
/// `TaskChanged` before anything is written, mirroring the edit
/// pipeline's CAS. Dependency targets are revalidated like an
/// edit, so a merged cycle cannot land through this path either.
pub fn publish_task_document(
    project: &ProjectContext,
    task_id: &str,
    task: &Task,
    document: &str,
    expected_revision: &str,
) -> Result<PathBuf, MutationError> {
    let (resolved, tasks, loaded_path) = resolve_edit_target(project, task_id)?;
    let prefix = task_prefix(&project.config);
    validate_dependency_target(&task.id, &task.dependencies, &[], &tasks, &prefix)?;
    let guard = acquire_task_lock_with_transient_retry(project, &resolved.id, &loaded_path)?;
    let raw_bytes = fs::read(&loaded_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            MutationError::Lock(LockError::TaskMoved {
                task_id: resolved.id.clone(),
            })
        } else {
            io_error(&loaded_path, error)
        }
    })?;
    if sha256_hex(&raw_bytes) != expected_revision {
        return Err(MutationError::TaskChanged {
            id: resolved.id.clone(),
        });
    }
    let target_path = resolve_target_path(&loaded_path, task, resolved.title != task.title)?;
    let verify_owner = || -> Result<(), MutationError> {
        guard.ensure_owned()?;
        Ok(())
    };
    let changed = || MutationError::TaskChanged {
        id: resolved.id.clone(),
    };
    let spec = AtomicWrite {
        expected_preimage: expected_revision,
        verify_owner: &verify_owner,
        changed: &changed,
    };
    write_document_atomically(&loaded_path, &target_path, document, &spec)?;
    Ok(target_path)
}

/// Applies an edit to one already resolved record (task or draft) under its lock.
pub(crate) fn edit_record(
    project: &ProjectContext,
    log_id: String,
    loaded_path: PathBuf,
    tasks: Vec<Task>,
    input: EditTaskInput,
    draft: bool,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<MutatedTask, MutationError> {
    match edit_record_mode(
        project,
        log_id,
        loaded_path,
        tasks,
        input,
        draft,
        visible_ids,
        false,
    )? {
        EditOutput::Written(result) => Ok(result),
        EditOutput::Previewed(_) => unreachable!("write mode never previews"),
    }
}

/// Shared edit pipeline. In preview mode it performs every validation
/// and computes the proposed document without acquiring locks or
/// writing; in write mode it additionally locks and writes atomically.
#[allow(clippy::too_many_arguments)]
pub(crate) fn edit_record_mode(
    project: &ProjectContext,
    log_id: String,
    loaded_path: PathBuf,
    tasks: Vec<Task>,
    input: EditTaskInput,
    draft: bool,
    visible_ids: Option<&BTreeSet<String>>,
    preview: bool,
) -> Result<EditOutput, MutationError> {
    let config = &project.config;
    let prefix = task_prefix(config);
    if let Some(extension) = &input.extension {
        extension
            .validate_for_storage()
            .map_err(|error| MutationError::Validation(error.to_string()))?;
    }
    if let Some(status) = input.status.as_deref() {
        canonical_status_for_mode(config, draft, status)?;
    }
    if let Some(priority) = input
        .priority
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        validate_priority(priority, config)?;
    }
    if let Some(task_type) = input.task_type.as_deref() {
        validate_task_type(task_type, config)?;
    }
    if let Some(project_value) = input.project.as_deref() {
        validate_project(project_value, config, &project.config_path)?;
    }
    if let Some(Some(value)) = input.due_date.as_ref() {
        validate_due_date(value)?;
    }
    if let Some(ordinal) = input.ordinal {
        if ordinal < 0 {
            return Err(MutationError::Validation(
                "Ordinal must be a non-negative number.".to_string(),
            ));
        }
    }
    let mut requested_keys: Vec<String> = Vec::new();
    if input
        .title
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        push_unique(&mut requested_keys, "title");
    }
    if input.status.is_some() {
        push_unique(&mut requested_keys, "status");
    }
    if input.assignee.is_some() {
        push_unique(&mut requested_keys, "assignee");
    }
    if input
        .priority
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        push_unique(&mut requested_keys, "priority");
    }
    if input.task_type.is_some() {
        push_unique(&mut requested_keys, "type");
    }
    if input.project.is_some() {
        push_unique(&mut requested_keys, "project");
    }
    if input.due_date.is_some() {
        push_unique(&mut requested_keys, "due_date");
    }
    if input.milestone.is_some() {
        push_unique(&mut requested_keys, "milestone");
    }
    if input.ordinal.is_some() {
        push_unique(&mut requested_keys, "ordinal");
    }
    if input.labels.is_some() || !input.add_labels.is_empty() || !input.remove_labels.is_empty() {
        push_unique(&mut requested_keys, "labels");
    }
    if input.dependencies.is_some()
        || !input.add_dependencies.is_empty()
        || !input.remove_dependencies.is_empty()
    {
        push_unique(&mut requested_keys, "dependencies");
    }
    if input.references.is_some()
        || !input.add_references.is_empty()
        || !input.remove_references.is_empty()
    {
        push_unique(&mut requested_keys, "references");
    }
    if input.documentation.is_some()
        || !input.add_documentation.is_empty()
        || !input.remove_documentation.is_empty()
    {
        push_unique(&mut requested_keys, "documentation");
    }
    if input.modified_files.is_some() {
        push_unique(&mut requested_keys, "modified_files");
    }
    // Reject YAML reference conflicts before acquiring the task lock so a
    // rejected edit leaves the project tree untouched, including not creating
    // `backlog/.locks`. The locked reread validates again below.
    if let Ok(pre_content) = fs::read_to_string(&loaded_path) {
        if let Some(pre_split) = split_document(&pre_content) {
            let pre_unknown = collect_unknown_frontmatter(pre_split.header, pre_split.eol);
            validate_preserved_yaml(&log_id, &pre_unknown, &requested_keys)?;
            validate_owned_yaml_fields(&log_id, pre_split.header)?;
            validate_merged_owned_fields(&log_id, pre_split.header, &pre_unknown)?;
        }
    }
    let mut _task_guard;
    let mut _draft_guard;
    if preview {
        // Preview reserves nothing: no task/draft lock and no lock files.
        _task_guard = None;
        _draft_guard = None;
    } else if draft {
        // The draft branch takes no task/create lock, so revalidate
        // the pinned checkout (HDB-69) before creating the draft
        // lock in this tree.
        ensure_session_checkout_current(project)?;
        _draft_guard = Some(acquire_content_record_lock(
            &project.backlog_path,
            "draft",
            &log_id,
        )?);
        _task_guard = None;
    } else {
        _task_guard = Some(acquire_task_lock_with_transient_retry(
            project,
            &log_id,
            &loaded_path,
        )?);
        _draft_guard = None;
    }
    let raw_bytes = fs::read(&loaded_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            MutationError::Lock(LockError::TaskMoved {
                task_id: log_id.clone(),
            })
        } else {
            io_error(&loaded_path, error)
        }
    })?;
    let revision = sha256_hex(&raw_bytes);
    if let Some(expected) = input.expected_revision.as_deref() {
        if expected != revision {
            return Err(MutationError::TaskChanged { id: log_id });
        }
    }
    let original_content = String::from_utf8(raw_bytes).map_err(|error| MutationError::Io {
        path: loaded_path.display().to_string(),
        message: format!("file is not valid UTF-8: {error}"),
    })?;
    let original_task = parse_task(&original_content, Some(&loaded_path))?;
    let mut task = original_task.clone();
    let mut body_changed = false;
    let mut changed_keys: Vec<String> = Vec::new();
    assert_edit_section_inputs(&input)?;
    if input.acceptance_criteria_set.is_some()
        || input.acceptance_criteria_items_set.is_some()
        || !input.remove_acceptance_criteria.is_empty()
        || !input.check_acceptance_criteria.is_empty()
        || !input.uncheck_acceptance_criteria.is_empty()
    {
        assert_valid_checklist_marks(
            &original_task.raw_content,
            ChecklistKind::AcceptanceCriteria,
        )
        .map_err(MutationError::Validation)?;
    }
    if !input.remove_definition_of_done.is_empty()
        || !input.check_definition_of_done.is_empty()
        || !input.uncheck_definition_of_done.is_empty()
    {
        assert_valid_checklist_marks(&original_task.raw_content, ChecklistKind::DefinitionOfDone)
            .map_err(MutationError::Validation)?;
    }

    if let Some(new_title) = input.title.as_deref() {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            return Err(MutationError::Validation(
                "Title cannot be empty.".to_string(),
            ));
        }
        if trimmed != task.title {
            task.title = trimmed.to_string();
            changed_keys.push("title".to_string());
        }
    }
    if let Some(description) = input.description.as_deref() {
        if description != task.description {
            task.description = description.to_string();
            body_changed = true;
        }
    }
    if let Some(status) = input.status.as_deref() {
        let canonical = canonical_status_for_mode(config, draft, status)?;
        if canonical != task.status {
            task.status = canonical;
            changed_keys.push("status".to_string());
        }
    }
    if let Some(assignee) = input.assignee.as_ref() {
        let normalized = normalize_list(assignee);
        if normalized != task.assignee {
            task.assignee = normalized;
            changed_keys.push("assignee".to_string());
        }
    }
    if let Some(priority) = input
        .priority
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        let normalized = validate_priority(priority, config)?;
        if task.priority.as_deref() != Some(normalized.as_str()) {
            task.priority = Some(normalized);
            changed_keys.push("priority".to_string());
        }
    }
    if let Some(task_type) = input.task_type.as_deref() {
        let normalized = validate_task_type(task_type, config)?;
        if task.task_type != normalized {
            task.task_type = normalized;
            changed_keys.push("type".to_string());
        }
    }
    if let Some(project_value) = input.project.as_deref() {
        let normalized = validate_project(project_value, config, &project.config_path)?;
        if task.project != normalized {
            task.project = normalized;
            changed_keys.push("project".to_string());
        }
    }
    if let Some(due) = input.due_date.as_ref() {
        let normalized = match due {
            Some(value) => Some(validate_due_date(value)?),
            None => None,
        };
        if task.due_date != normalized {
            task.due_date = normalized;
            changed_keys.push("due_date".to_string());
        }
    }
    if let Some(milestone) = input.milestone.as_ref() {
        let normalized = milestone
            .as_deref()
            .map(|value| resolve_milestone_input(project, value))
            .filter(|value| !value.is_empty());
        if task.milestone != normalized {
            task.milestone = normalized;
            changed_keys.push("milestone".to_string());
        }
    }
    if let Some(ordinal) = input.ordinal {
        if ordinal < 0 {
            return Err(MutationError::Validation(
                "Ordinal must be a non-negative number.".to_string(),
            ));
        }
        if task.ordinal != Some(ordinal) {
            task.ordinal = Some(ordinal);
            changed_keys.push("ordinal".to_string());
        }
    }
    if input.labels.is_some() || !input.add_labels.is_empty() || !input.remove_labels.is_empty() {
        let next = apply_list_changes(
            &task.labels,
            input.labels.as_ref(),
            &input.add_labels,
            &input.remove_labels,
            true,
        );
        if next != task.labels {
            task.labels = next;
            changed_keys.push("labels".to_string());
        }
    }
    if input.dependencies.is_some()
        || !input.add_dependencies.is_empty()
        || !input.remove_dependencies.is_empty()
    {
        let requested = input
            .dependencies
            .as_ref()
            .map(|values| split_csv_or_repeat(values))
            .unwrap_or_default();
        let extra = split_csv_or_repeat(&input.add_dependencies);
        let mut raw_inputs = requested.clone();
        raw_inputs.extend(extra.iter().cloned());
        let validation_tasks = visible_task_records(&tasks, visible_ids);
        validate_dependency_target(&task.id, &[], &raw_inputs, &validation_tasks, &prefix)?;
        let mut next = match input.dependencies.as_ref() {
            Some(_) => resolve_dependencies(&requested, &validation_tasks, &prefix)?,
            None => task.dependencies.clone(),
        };
        if !input.add_dependencies.is_empty() {
            let valid = resolve_dependencies(&extra, &validation_tasks, &prefix)?;
            for dependency in valid {
                if !next
                    .iter()
                    .any(|existing| task_ids_equal(existing, &dependency, &prefix))
                {
                    next.push(dependency);
                }
            }
        }
        for removal in split_csv_or_repeat(&input.remove_dependencies) {
            next.retain(|dep| !task_ids_equal(&removal, dep, &prefix));
        }
        validate_dependency_target(&task.id, &next, &[], &validation_tasks, &prefix)?;
        if next != task.dependencies {
            task.dependencies = next;
            changed_keys.push("dependencies".to_string());
        }
    }
    if input.references.is_some()
        || !input.add_references.is_empty()
        || !input.remove_references.is_empty()
    {
        let next = apply_list_changes(
            &task.references,
            input.references.as_ref(),
            &input.add_references,
            &input.remove_references,
            false,
        );
        if next != task.references {
            task.references = next;
            changed_keys.push("references".to_string());
        }
    }
    if input.documentation.is_some()
        || !input.add_documentation.is_empty()
        || !input.remove_documentation.is_empty()
    {
        let next = apply_list_changes(
            &task.documentation,
            input.documentation.as_ref(),
            &input.add_documentation,
            &input.remove_documentation,
            false,
        );
        if next != task.documentation {
            task.documentation = next;
            changed_keys.push("documentation".to_string());
        }
    }
    if let Some(modified_files) = input.modified_files.as_ref() {
        let next = normalize_list(modified_files);
        if next != task.modified_files {
            task.modified_files = next;
            changed_keys.push("modified_files".to_string());
        }
    }

    let remove_ac: Vec<i64> = input
        .remove_acceptance_criteria
        .iter()
        .map(|value| *value as i64)
        .collect();
    let check_ac: Vec<i64> = input
        .check_acceptance_criteria
        .iter()
        .map(|value| *value as i64)
        .collect();
    let uncheck_ac: Vec<i64> = input
        .uncheck_acceptance_criteria
        .iter()
        .map(|value| *value as i64)
        .collect();
    let ac_changed = apply_checklist_ops(
        &mut task.acceptance_criteria_items,
        ChecklistKind::AcceptanceCriteria,
        input.acceptance_criteria_set.as_ref(),
        input.acceptance_criteria_items_set.as_ref(),
        &input.add_acceptance_criteria,
        &remove_ac,
        &check_ac,
        &uncheck_ac,
    )?;
    if ac_changed {
        body_changed = true;
    }
    let dod_changed = apply_checklist_ops(
        &mut task.definition_of_done_items,
        ChecklistKind::DefinitionOfDone,
        None,
        None,
        &input.add_definition_of_done,
        &input.remove_definition_of_done,
        &input.check_definition_of_done,
        &input.uncheck_definition_of_done,
    )?;
    if dod_changed {
        body_changed = true;
    }
    if !input.comments_append.is_empty() {
        let created_date = utc_now_timestamp();
        let mut next_index = task
            .comments
            .iter()
            .map(|comment| comment.index)
            .max()
            .unwrap_or(0)
            + 1;
        let mut changed_comments = false;
        for raw in &input.comments_append {
            let (comment_body, author, created) =
                validate_comment_input(raw, input.comment_author.as_deref(), Some(&created_date))
                    .map_err(MutationError::Validation)?;
            if comment_body.is_empty() {
                continue;
            }
            task.comments.push(TaskComment {
                index: next_index,
                body: comment_body,
                created_date: created.unwrap_or_else(|| created_date.clone()),
                author,
            });
            next_index += 1;
            changed_comments = true;
        }
        if changed_comments {
            body_changed = true;
        }
    }
    if let Some(plan) = input.implementation_plan.as_deref() {
        if task.implementation_plan.as_deref().unwrap_or("") != plan {
            task.implementation_plan = if plan.trim().is_empty() {
                None
            } else {
                Some(plan.to_string())
            };
            body_changed = true;
        }
    }
    if !input.append_implementation_plan.is_empty() {
        let next = append_chunks(
            task.implementation_plan.as_deref(),
            &input.append_implementation_plan,
        );
        if next != task.implementation_plan {
            task.implementation_plan = next;
            body_changed = true;
        }
    }
    if input.clear_implementation_plan && task.implementation_plan.is_some() {
        task.implementation_plan = None;
        body_changed = true;
    }
    if let Some(notes) = input.implementation_notes.as_deref() {
        if task.implementation_notes.as_deref().unwrap_or("") != notes {
            task.implementation_notes = if notes.trim().is_empty() {
                None
            } else {
                Some(notes.to_string())
            };
            body_changed = true;
        }
    }
    if !input.append_implementation_notes.is_empty() {
        let next = append_chunks(
            task.implementation_notes.as_deref(),
            &input.append_implementation_notes,
        );
        if next != task.implementation_notes {
            task.implementation_notes = next;
            body_changed = true;
        }
    }
    if input.clear_implementation_notes && task.implementation_notes.is_some() {
        task.implementation_notes = None;
        body_changed = true;
    }
    if let Some(summary) = input.final_summary.as_deref() {
        if task.final_summary.as_deref().unwrap_or("") != summary {
            task.final_summary = if summary.trim().is_empty() {
                None
            } else {
                Some(summary.to_string())
            };
            body_changed = true;
        }
    }
    if !input.append_final_summary.is_empty() {
        let next = append_chunks(task.final_summary.as_deref(), &input.append_final_summary);
        if next != task.final_summary {
            task.final_summary = next;
            body_changed = true;
        }
    }
    if input.clear_final_summary && task.final_summary.is_some() {
        task.final_summary = None;
        body_changed = true;
    }

    if apply_question_input(&mut task, &input)? {
        body_changed = true;
    }
    let field_changes = changed_field_names(&original_task, &task);
    for key in &field_changes {
        if !changed_keys.contains(key) {
            changed_keys.push(key.clone());
        }
    }
    let split = split_document(&original_content).unwrap_or(DocumentSplit {
        bom: "",
        header: "",
        body: &original_content,
        eol: "\n",
    });
    let eol = split.eol;
    let mut unknown = collect_unknown_frontmatter(split.header, eol);
    let mut extension_changed = false;
    if let Some(extension) = &input.extension {
        let block = render_extension_block(extension);
        let next = replace_top_level_block(&unknown, EXTENSION_KEY, &block, eol);
        if next != unknown {
            unknown = next;
            extension_changed = true;
        }
    }
    let mutated = !changed_keys.is_empty() || body_changed || extension_changed;
    if !mutated {
        if let Some(key) = preserved_merge_conflict(&unknown, &requested_keys) {
            return Err(MutationError::FrontmatterReference {
                id: task.id.clone(),
                message: format!(
                    "Cannot save {}: a preserved YAML reference prevents applying the requested change to \"{key}\". Edit the reference or its anchor in the file, then try again.",
                    task.id
                ),
            });
        }
        if preview {
            return Ok(EditOutput::Previewed(PreviewedEdit {
                task: original_task,
                file_path: loaded_path.clone(),
                target_path: loaded_path,
                original_content,
                original_revision: revision,
                proposed_content: None,
                proposed_revision: None,
                changed_fields: Vec::new(),
                mutated: false,
            }));
        }
        let lock_guard = lock_owner(_task_guard.take(), _draft_guard.take());
        return Ok(EditOutput::Written(MutatedTask {
            task: original_task,
            file_path: loaded_path,
            lock_guard,
        }));
    }
    task.updated_date = Some(
        input
            .frozen_updated_date
            .clone()
            .unwrap_or_else(utc_now_timestamp),
    );
    validate_preserved_yaml(&task.id, &unknown, &changed_keys)?;
    validate_owned_yaml_fields(&task.id, split.header)?;
    validate_merged_owned_fields(&task.id, split.header, &unknown)?;
    let original_body_task = parse_task(&original_content, Some(&loaded_path))?;
    let document = render_updated_document(&original_content, &loaded_path, &task, &unknown)?;
    let target_path = if draft {
        resolve_draft_target_path(project, &task)
    } else {
        resolve_target_path(&loaded_path, &task, original_body_task.title != task.title)?
    };
    if preview {
        let proposed_revision = sha256_hex(document.as_bytes());
        let mut proposed_task = parse_task(&document, Some(&target_path))?;
        proposed_task.file_path = Some(target_path.clone());
        return Ok(EditOutput::Previewed(PreviewedEdit {
            task: proposed_task,
            file_path: loaded_path,
            target_path,
            original_content,
            original_revision: revision,
            proposed_content: Some(document),
            proposed_revision: Some(proposed_revision),
            changed_fields: changed_keys,
            mutated: true,
        }));
    }
    {
        let verify_owner = || -> Result<(), MutationError> {
            if let Some(guard) = &_task_guard {
                guard.ensure_owned()?;
            }
            if let Some(guard) = &_draft_guard {
                guard.ensure_owned()?;
            }
            Ok(())
        };
        let changed = || MutationError::TaskChanged { id: log_id.clone() };
        let spec = AtomicWrite {
            expected_preimage: &revision,
            verify_owner: &verify_owner,
            changed: &changed,
        };
        write_document_atomically(&loaded_path, &target_path, &document, &spec)?;
    }
    let lock_guard = lock_owner(_task_guard.take(), _draft_guard.take());
    let mut saved = parse_task(&document, Some(&target_path))?;
    saved.file_path = Some(target_path.clone());
    Ok(EditOutput::Written(MutatedTask {
        task: saved,
        file_path: target_path,
        lock_guard,
    }))
}

/// Draft saves always name the file after the draft's ID and title, even when the
/// title did not change, matching the oracle's saveDraft.
fn resolve_draft_target_path(project: &ProjectContext, task: &Task) -> PathBuf {
    project.drafts_dir().join(format!(
        "{} - {}.md",
        task.id.to_lowercase(),
        sanitize_filename(&task.title)
    ))
}

fn resolve_target_path(
    loaded_path: &Path,
    task: &Task,
    title_changed: bool,
) -> Result<PathBuf, MutationError> {
    let Some(file_name) = loaded_path.file_name().and_then(|value| value.to_str()) else {
        return Ok(loaded_path.to_path_buf());
    };
    let filename_id = extract_task_id_from_filename(file_name);
    let directory = loaded_path.parent().unwrap_or_else(|| Path::new("."));
    let prefix = task.id.split('-').next().unwrap_or("task");
    let matches = filename_id
        .as_deref()
        .is_some_and(|id| task_ids_equal(id, &task.id, prefix));
    if !matches {
        return Ok(loaded_path.to_path_buf());
    }
    let name_id = filename_id.unwrap_or_else(|| task.id.to_lowercase());
    let target = directory.join(format!(
        "{} - {}.md",
        name_id.to_lowercase(),
        sanitize_filename(&task.title)
    ));
    if !title_changed {
        return Ok(loaded_path.to_path_buf());
    }
    Ok(target)
}

#[cfg(test)]
mod rollback_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static ROLLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let counter = ROLLBACK_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "hodei-rollback-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create temp root");
        root
    }

    #[test]
    fn transient_not_found_retry_recovers_when_task_reappears() {
        let mut calls = 0usize;
        let result = retry_transient_not_found(5, Duration::ZERO, || {
            calls += 1;
            if calls < 3 {
                Err(MutationError::NotFound {
                    id: "TASK-1".to_string(),
                })
            } else {
                Ok(calls)
            }
        });
        assert_eq!(result.expect("transient miss must recover"), 3);
        assert_eq!(calls, 3);
    }

    #[test]
    fn transient_not_found_retry_fails_closed_when_task_stays_missing() {
        let mut calls = 0usize;
        let result: Result<(), MutationError> =
            retry_transient_not_found(4, Duration::ZERO, || {
                calls += 1;
                Err(MutationError::NotFound {
                    id: "TASK-99".to_string(),
                })
            });
        assert_eq!(calls, 4, "budget must bound the re-scans");
        assert!(matches!(
            result,
            Err(MutationError::NotFound { id }) if id == "TASK-99"
        ));
    }

    #[test]
    fn transient_not_found_retry_does_not_retry_other_errors() {
        let mut calls = 0usize;
        let result: Result<(), MutationError> =
            retry_transient_not_found(5, Duration::ZERO, || {
                calls += 1;
                Err(MutationError::Validation("nope".to_string()))
            });
        assert_eq!(calls, 1, "non-transient errors must fail immediately");
        assert!(matches!(result, Err(MutationError::Validation(_))));
    }

    #[test]
    fn rollback_refuses_when_ownership_check_fails() {
        let root = temp_root("lost");
        let renamed = root.join("renamed.md");
        let original = root.join("original.md");
        fs::write(&renamed, "content").expect("write renamed path");
        let identity = path_identity(&renamed);
        let restored = rollback_renamed_path(&renamed, &original, identity, &|| {
            Err(MutationError::TaskChanged {
                id: "TASK-1".to_string(),
            })
        });
        assert!(!restored, "rollback must not run without ownership");
        assert!(renamed.exists(), "renamed path stays untouched");
        assert!(!original.exists(), "original path is not recreated");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_refuses_when_path_identity_changed() {
        let root = temp_root("identity");
        let renamed = root.join("renamed.md");
        let original = root.join("original.md");
        fs::write(&renamed, "content").expect("write renamed path");
        let expected = path_identity(&renamed);
        let foreign = root.join("foreign.md");
        fs::write(&foreign, "foreign").expect("write foreign path");
        fs::rename(&foreign, &renamed).expect("replace renamed path");
        let restored = rollback_renamed_path(&renamed, &original, expected, &|| Ok(()));
        assert!(!restored, "rollback must not move a foreign file");
        assert!(renamed.exists(), "foreign path stays untouched");
        assert!(!original.exists(), "original path is not recreated");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_refuses_when_original_path_is_occupied() {
        let root = temp_root("occupied");
        let renamed = root.join("renamed.md");
        let original = root.join("original.md");
        fs::write(&renamed, "content").expect("write renamed path");
        let identity = path_identity(&renamed);
        fs::write(&original, "concurrent").expect("write original path");
        let restored = rollback_renamed_path(&renamed, &original, identity, &|| Ok(()));
        assert!(!restored, "rollback must not overwrite a concurrent file");
        assert_eq!(
            fs::read_to_string(&original).expect("read original path"),
            "concurrent"
        );
        assert!(renamed.exists(), "renamed path stays in place");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_restores_owned_path_with_matching_identity() {
        let root = temp_root("restore");
        let renamed = root.join("renamed.md");
        let original = root.join("original.md");
        fs::write(&renamed, "content").expect("write renamed path");
        let identity = path_identity(&renamed);
        let restored = rollback_renamed_path(&renamed, &original, identity, &|| Ok(()));
        assert!(restored, "owned matching path is restored");
        assert!(!renamed.exists(), "renamed path is moved back");
        assert_eq!(
            fs::read_to_string(&original).expect("read original path"),
            "content"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_to_new_path_refuses_existing_destination() {
        let root = temp_root("move-existing");
        let source = root.join("source.md");
        let destination = root.join("destination.md");
        fs::write(&source, "source").expect("write source");
        fs::write(&destination, "destination").expect("write destination");
        let error = move_to_new_path(&source, &destination).expect_err("collision must fail");
        assert!(
            matches!(&error, MutationError::Validation(message) if message.contains("another file already exists")),
            "{error:?}"
        );
        assert_eq!(fs::read_to_string(&source).expect("read source"), "source");
        assert_eq!(
            fs::read_to_string(&destination).expect("read destination"),
            "destination"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_to_new_path_moves_regular_file() {
        let root = temp_root("move-file");
        let source = root.join("source.md");
        let destination = root.join("destination.md");
        fs::write(&source, "moved").expect("write source");
        move_to_new_path(&source, &destination).expect("move file");
        assert!(!source.exists(), "source path is removed");
        assert_eq!(
            fs::read_to_string(&destination).expect("read destination"),
            "moved"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn move_to_new_path_preserves_symlink() {
        use std::os::unix::fs::symlink;
        let root = temp_root("move-symlink");
        let target = root.join("target.md");
        fs::write(&target, "content").expect("write target");
        let source = root.join("source-link.md");
        symlink("target.md", &source).expect("create symlink");
        let destination = root.join("destination-link.md");
        move_to_new_path(&source, &destination).expect("move symlink");
        assert!(!source.exists(), "source link is removed");
        assert!(fs::symlink_metadata(&destination)
            .expect("destination meta")
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read_link(&destination).expect("read link"),
            PathBuf::from("target.md")
        );
        assert_eq!(fs::read_to_string(&target).expect("read target"), "content");
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod fencing_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "hodei-fencing-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create temp root");
        root
    }

    fn entries(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(root)
            .expect("read temp root")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn suspended_writer_cannot_overwrite_confirmed_foreign_update() {
        let root = temp_root("foreign-update");
        let target = root.join("task.md");
        fs::write(&target, "preimage-bytes").expect("write preimage");
        let preimage = sha256_hex(b"preimage-bytes");
        let verify_owner = || Ok(());
        let changed = || MutationError::TaskChanged {
            id: "TASK-1".to_string(),
        };
        let spec = AtomicWrite {
            expected_preimage: &preimage,
            verify_owner: &verify_owner,
            changed: &changed,
        };
        let hook_target = target.clone();
        let result =
            write_existing_file_atomically_with(&target, "stale-writer-content", &spec, &|| {
                // The writer is suspended after its preflight check while the
                // lock is reclaimed and another writer confirms an update.
                fs::write(&hook_target, "confirmed-foreign-update")
                    .expect("foreign confirmed update");
            });
        assert!(
            matches!(&result, Err(MutationError::TaskChanged { id }) if id == "TASK-1"),
            "stale writer must fail closed: {result:?}"
        );
        assert_eq!(
            fs::read_to_string(&target).expect("read target"),
            "confirmed-foreign-update",
            "the confirmed foreign update must be restored at the target"
        );
        assert_eq!(entries(&root), vec!["task.md".to_string()]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn writer_that_lost_ownership_restores_preimage_and_fails_closed() {
        let root = temp_root("lost-lock");
        let target = root.join("task.md");
        fs::write(&target, "approved-preimage").expect("write preimage");
        let preimage = sha256_hex(b"approved-preimage");
        let owned = AtomicBool::new(true);
        let verify_owner = || {
            if owned.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(MutationError::Lock(LockError::TaskContended {
                    task_id: "TASK-1".to_string(),
                }))
            }
        };
        let changed = || MutationError::TaskChanged {
            id: "TASK-1".to_string(),
        };
        let spec = AtomicWrite {
            expected_preimage: &preimage,
            verify_owner: &verify_owner,
            changed: &changed,
        };
        let result =
            write_existing_file_atomically_with(&target, "stale-writer-content", &spec, &|| {
                owned.store(false, Ordering::SeqCst)
            });
        assert!(
            matches!(
                &result,
                Err(MutationError::Lock(LockError::TaskContended { .. }))
            ),
            "lost ownership must fail closed: {result:?}"
        );
        assert_eq!(
            fs::read_to_string(&target).expect("read target"),
            "approved-preimage",
            "unchanged preimage must be restored when ownership is lost"
        );
        assert_eq!(entries(&root), vec!["task.md".to_string()]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn writer_commits_only_when_preimage_and_ownership_still_hold() {
        let root = temp_root("commit");
        let target = root.join("task.md");
        fs::write(&target, "approved-preimage").expect("write preimage");
        let preimage = sha256_hex(b"approved-preimage");
        let verify_owner = || Ok(());
        let changed = || MutationError::TaskChanged {
            id: "TASK-1".to_string(),
        };
        let spec = AtomicWrite {
            expected_preimage: &preimage,
            verify_owner: &verify_owner,
            changed: &changed,
        };
        write_existing_file_atomically(&target, "next-content", &spec).expect("commit write");
        assert_eq!(
            fs::read_to_string(&target).expect("read target"),
            "next-content"
        );
        assert_eq!(entries(&root), vec!["task.md".to_string()]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_writer_removes_its_file_when_lock_is_lost_after_write() {
        let root = temp_root("create-lost-lock");
        let path = root.join("task-9 - Created.md");
        let verify_owner = || {
            Err(MutationError::Lock(LockError::Create(
                "The create lock was lost before the task file could be written; retry when appropriate."
                    .to_string(),
            )))
        };
        let result = write_new_file_owned(&path, "created-content", &verify_owner);
        assert!(
            matches!(&result, Err(MutationError::Lock(LockError::Create(_)))),
            "lost create lock must fail closed: {result:?}"
        );
        assert!(
            !path.exists(),
            "the stale creator must remove the file it wrote"
        );
        assert!(entries(&root).is_empty(), "no residue may remain");
        let _ = fs::remove_dir_all(&root);
    }
}
