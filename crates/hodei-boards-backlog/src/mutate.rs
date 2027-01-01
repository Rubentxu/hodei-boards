//! Preserving task creation and editing with concurrency guarantees.
//!
//! Edits are minimal mutations of the Markdown document: owned frontmatter
//! fields are serialized in the upstream canonical order, unknown frontmatter
//! entries are preserved as raw source text, body sections that are not the
//! edit target keep their original bytes and line endings, and YAML anchors or
//! aliases that would break preserved fields are rejected before writing.
//!
//! # Create intent (idempotent task creation, HDB-346)
//!
//! A caller that may lose a creation response (the web transport after
//! HDB-345 never resends a write) can attach a [`CreateTaskIntent`] to
//! the creation: a client-generated key plus the resolved actor and
//! operation. The scoped digest of `(operation, actor, key)` and a
//! fingerprint of the normalized creation body are written as
//! unknown-frontmatter lines (`hodei_intent_digest`,
//! `hodei_intent_fingerprint`, `hodei_intent_operation`) inside the very
//! document whose exclusive creation confirms the task, so key and
//! result share one confirmation boundary: the `create_new` file write
//! under the project create lock. Their durability is therefore exactly
//! the task file's own (visible across a server restart; no stronger
//! sync promise than `write_new_file` makes). No second store exists.
//!
//! Scope is this project's corpus (title never identifies an intent):
//! the same key under another project, actor or operation is a
//! different intent, and the same scoped key with the same body
//! replays the original task, while the same key with a different
//! body fails with [`MutationError::IntentConflict`] and creates
//! nothing. Retention is the created record's lifetime in the project
//! corpus (tasks, archive/tasks, archive/drafts, completed and
//! drafts, across promotion and archiving);
//! there is no time-based expiry, and permanently deleting the
//! record forgets the key. Under a visibility gate
//! (`visible_ids = Some(..)`) a record the caller cannot see behaves
//! as nonexistent, matching the hosted no-oracle doctrine.
//!
//! A record whose digest line reached disk but that is incomplete
//! (missing fingerprint or operation, or unparseable because the
//! write tore) is never a different-body conflict and never
//! replays: creation fails with [`MutationError::IntentIncomplete`],
//! creates nothing and leaves the damaged file untouched, so the
//! key stays blocked until the record is deliberately repaired or
//! removed or a fresh key is used. The scan runs under the same
//! create lock as creation, so an in-flight writer is never
//! mistaken for a torn record (new files are written under that
//! lock; replacements publish by rename). A tear that never flushed
//! the digest line leaves no intent record to classify: that
//! attempt was never confirmed.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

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

mod write_set;
mod yaml_patch;

use hodei_boards_core::extension::{ExtensionDocument, EXTENSION_KEY};
pub(crate) use write_set::{
    io_error, is_existing_path_collision, move_to_new_path, write_document_atomically,
    write_new_file_owned, AtomicWrite,
};
pub(crate) use yaml_patch::{
    collect_unknown_frontmatter, collect_unknown_frontmatter_with, decode_yaml_key, is_owned_key,
    preserved_merge_conflict, preserved_merge_conflict_with, push_unique,
    replace_top_level_block, serialize_owned_frontmatter, split_document, top_level_key_of,
    validate_merged_owned_fields, validate_merged_owned_fields_with, validate_owned_yaml_fields,
    validate_owned_yaml_fields_with, validate_preserved_yaml, validate_preserved_yaml_with,
    yaml_list, yaml_scalar, DocumentSplit,
};

/// Hint appended to local task lookup failures.
pub const LOCAL_TASK_LOOKUP_HINT: &str =
    "Task lookups read only the local working copy; use 'backlog browser' to see tasks from other branches.";

const DEFAULT_ORDINAL_STEP: i64 = 1000;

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
    /// A create intent key was reused with a different body.
    IntentConflict {
        /// Operation the intent was scoped to.
        operation: String,
    },
    /// A create intent record exists for the scoped key but is
    /// incomplete or unreadable (a torn write); nothing was created
    /// and the damaged record was left unchanged.
    IntentIncomplete {
        /// Operation the intent was scoped to.
        operation: String,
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
            Self::IntentConflict { operation } => write!(
                f,
                "Create intent for operation {operation} was already used with a different body; nothing was created. Use a new intent identifier for a different creation."
            ),
            Self::IntentIncomplete { operation } => write!(
                f,
                "Create intent for operation {operation} was recorded incompletely; nothing was created and the incomplete record was left unchanged. Repair or remove the damaged record deliberately, or use a new intent identifier for a different creation."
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

/// Tri-state update of one optional field (HDB-351): keep the
/// current value, set a replacement, or clear it. A contradictory
/// set-and-clear combination is unrepresentable in this type;
/// surfaces that receive the legacy value-plus-clear-flag pair
/// convert it once at their border and reject the contradiction
/// there instead of silently picking a precedence.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Patch<T> {
    /// Leave the current value untouched.
    #[default]
    Keep,
    /// Replace the current value.
    Set(T),
    /// Remove the current value.
    Clear,
}

impl<T> Patch<T> {
    /// Whether this patch leaves the field untouched.
    #[must_use]
    pub fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }
}

impl<T> From<Option<Option<T>>> for Patch<T> {
    /// Maps the legacy double-option spelling onto the patch:
    /// outer `None` keeps, `Some(None)` clears, `Some(Some(value))`
    /// sets.
    fn from(value: Option<Option<T>>) -> Self {
        match value {
            None => Self::Keep,
            Some(None) => Self::Clear,
            Some(Some(value)) => Self::Set(value),
        }
    }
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
    /// Due date update as a tri-state patch.
    pub due_date: Patch<String>,
    /// Milestone update as a tri-state patch.
    pub milestone: Patch<String>,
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
    /// Fixed update and comment creation time so apply reproduces the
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
    /// True when a create intent replay returned the task an earlier
    /// confirmed creation produced instead of creating a new one.
    pub intent_replayed: bool,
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
            // An ambiguous reference (HDB-318) is reported as
            // ambiguous by resolution below; guessing that it names
            // the target would misreport a bare number shared by
            // several projects as a self-dependency.
            TaskResolution::Ambiguous(_) => false,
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
    let mut ambiguous: Vec<String> = Vec::new();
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
            TaskResolution::Ambiguous(matches) => {
                // HDB-318: a destination that does not name exactly
                // one task fails closed and says so, instead of
                // reading as merely missing. Candidate ids are the
                // caller's visible corpus, so naming them leaks
                // nothing the gated filter withheld.
                let mut candidates: Vec<String> =
                    matches.iter().map(|task| task.id.clone()).collect();
                candidates.sort_by(|left, right| compare_task_ids(left, right));
                // Keep the multiplicity of each candidate id: two
                // files sharing ND-101 must not collapse into a
                // single match in the refusal message.
                let mut counted: Vec<String> = Vec::new();
                let mut index = 0;
                while index < candidates.len() {
                    let mut count = 1;
                    while index + count < candidates.len()
                        && candidates[index + count] == candidates[index]
                    {
                        count += 1;
                    }
                    if count > 1 {
                        counted.push(format!("{} ({count} files)", candidates[index]));
                    } else {
                        counted.push(candidates[index].clone());
                    }
                    index += count;
                }
                ambiguous.push(format!(
                    "\"{trimmed}\" is ambiguous: it matches {}",
                    counted.join(", ")
                ));
            }
            _ => invalid.push(trimmed.to_string()),
        }
    }
    if !ambiguous.is_empty() {
        return Err(MutationError::Validation(format!(
            "The following dependencies are ambiguous: {}. Use a full task ID that names exactly one task.",
            ambiguous.join("; ")
        )));
    }
    if !invalid.is_empty() {
        return Err(format_missing_dependency_message(&invalid));
    }
    Ok(valid)
}

#[cfg(test)]
mod dependency_resolution_tests {
    use super::*;

    fn task_with_id(id: &str) -> Task {
        Task {
            id: id.into(),
            ..Task::default()
        }
    }

    #[test]
    fn ambiguous_destination_keeps_duplicate_file_count() {
        // HDB-318: two files sharing ND-101 must not collapse into
        // a single match in the refusal; the destination still
        // fails closed.
        let tasks = vec![
            task_with_id("ND-101"),
            task_with_id("ND-101"),
            task_with_id("HOD-101"),
        ];
        let error = resolve_dependencies(&["ND-101".to_string()], &tasks, "HOD")
            .expect_err("an ambiguous destination must fail closed");
        let message = error.to_string();
        assert!(
            message.contains("\"ND-101\" is ambiguous: it matches ND-101 (2 files)"),
            "{message}"
        );
    }

    #[test]
    fn ambiguous_bare_number_lists_each_candidate_once() {
        let tasks = vec![
            task_with_id("HOD-101"),
            task_with_id("ND-101"),
            task_with_id("PK-101"),
        ];
        let error = resolve_dependencies(&["101".to_string()], &tasks, "HOD")
            .expect_err("an ambiguous bare number must fail closed");
        let message = error.to_string();
        assert!(
            message.contains("it matches HOD-101, ND-101, PK-101"),
            "{message}"
        );
        assert!(!message.contains("(2 files)"), "{message}");
    }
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

/// Operation scope for task creation intents (HDB-346).
pub const TASK_CREATE_INTENT_OPERATION: &str = "task.create";

pub(crate) const INTENT_DIGEST_KEY: &str = "hodei_intent_digest";
pub(crate) const INTENT_FINGERPRINT_KEY: &str = "hodei_intent_fingerprint";
pub(crate) const INTENT_OPERATION_KEY: &str = "hodei_intent_operation";

/// Client-generated identity of one creation attempt (HDB-346).
///
/// The key is minted by the sending surface when the attempt starts
/// and reused only when that same attempt is retried (for example
/// after its response was lost); a deliberate new creation mints a
/// fresh key. `actor` is the acting principal resolved by the
/// surface (the verified subject where authentication exists, the
/// local sentinel otherwise) and `operation` names the creation
/// being attempted. Together with the project corpus they scope the
/// intent: the same key under another actor or operation is a
/// different intent, and the title never identifies an intent. See
/// the module documentation for retention and confirmation rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateTaskIntent {
    /// Opaque attempt key generated by the sending surface.
    pub key: String,
    /// Acting principal resolved by the surface.
    pub actor: String,
    /// Operation being attempted (for example `task.create`).
    pub operation: String,
}

impl CreateTaskIntent {
    /// Builds an intent from its already-resolved parts.
    pub fn new(
        key: impl Into<String>,
        actor: impl Into<String>,
        operation: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            actor: actor.into(),
            operation: operation.into(),
        }
    }
}

struct ValidatedIntent {
    operation: String,
    digest: String,
}

fn validate_create_intent(intent: &CreateTaskIntent) -> Result<ValidatedIntent, MutationError> {
    let key = intent.key.trim();
    if key.chars().count() < 8
        || key.chars().count() > 128
        || key.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(MutationError::Validation(
            "Invalid create intent key: expected 8 to 128 characters without whitespace."
                .to_string(),
        ));
    }
    let actor = intent.actor.trim();
    if actor.is_empty() || actor.chars().count() > 200 || actor.chars().any(|c| c.is_control()) {
        return Err(MutationError::Validation(
            "Invalid create intent actor: expected a non-empty principal without control characters."
                .to_string(),
        ));
    }
    let operation = intent.operation.trim();
    if operation.is_empty()
        || operation.len() > 64
        || !operation
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(MutationError::Validation(
            "Invalid create intent operation: expected 1 to 64 letters, digits, '.', '_' or '-'."
                .to_string(),
        ));
    }
    let digest = sha256_hex(
        format!("hodei-create-intent-v1\0{operation}\0{actor}\0{key}").as_bytes(),
    );
    Ok(ValidatedIntent {
        operation: operation.to_string(),
        digest,
    })
}

fn render_create_intent_frontmatter(
    digest: &str,
    fingerprint: &str,
    operation: &str,
    eol: &str,
) -> String {
    format!(
        "{INTENT_DIGEST_KEY}: {}{eol}{INTENT_FINGERPRINT_KEY}: {}{eol}{INTENT_OPERATION_KEY}: {}{eol}",
        yaml_scalar(digest),
        yaml_scalar(fingerprint),
        yaml_scalar(operation),
    )
}

fn fingerprint_push(buf: &mut Vec<u8>, value: &str) {
    buf.extend_from_slice(&(value.len() as u64).to_be_bytes());
    buf.extend_from_slice(value.as_bytes());
}

fn fingerprint_push_opt(buf: &mut Vec<u8>, value: Option<&str>) {
    match value {
        Some(value) => {
            fingerprint_push(buf, "1");
            fingerprint_push(buf, value);
        }
        None => fingerprint_push(buf, "0"),
    }
}

fn fingerprint_push_list(buf: &mut Vec<u8>, values: &[String]) {
    fingerprint_push(buf, &values.len().to_string());
    for value in values {
        fingerprint_push(buf, value);
    }
}

fn draft_intent_records_in(directory: &Path, archived: bool) -> Result<Vec<Task>, MutationError> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error(directory, error)),
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| io_error(directory, error))?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "md") {
            paths.push(path);
        }
    }
    paths.sort();
    let mut tasks = Vec::new();
    for path in paths {
        let content = fs::read_to_string(&path).map_err(|error| io_error(&path, error))?;
        let Ok(mut task) = parse_task(&content, Some(&path)) else {
            continue;
        };
        task.archived = archived;
        tasks.push(task);
    }
    Ok(tasks)
}

fn find_create_intent_matches(
    project: &ProjectContext,
    digest: &str,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<Vec<Task>, MutationError> {
    let mut records = occupied_task_records(project)?;
    records.extend(draft_intent_records_in(&project.drafts_dir(), false)?);
    records.extend(draft_intent_records_in(
        &project.archived_drafts_dir(),
        true,
    )?);
    Ok(records
        .into_iter()
        .filter(|task| {
            task.unknown_fields
                .get(INTENT_DIGEST_KEY)
                .is_some_and(|value| value == digest)
        })
        .filter(|task| visible_ids.is_none_or(|ids| ids.contains(&task.id)))
        .collect())
}

fn intent_corpus_dirs(project: &ProjectContext) -> Vec<PathBuf> {
    vec![
        project.tasks_dir(),
        project.archived_tasks_dir(),
        project.backlog_path.join("completed"),
        project.drafts_dir(),
        project.archived_drafts_dir(),
    ]
}

fn intent_record_is_complete(task: &Task, operation: &str) -> bool {
    task.unknown_fields
        .get(INTENT_FINGERPRINT_KEY)
        .is_some_and(|value| !value.is_empty())
        && task
            .unknown_fields
            .get(INTENT_OPERATION_KEY)
            .is_some_and(|value| value == operation)
}

/// Reads the leading frontmatter's top-level scalar lines without
/// requiring the document to parse, so a torn record (missing
/// closing delimiter, truncated value, unparseable earlier field)
/// still yields its intent lines. Returns the values and whether
/// the closing delimiter was seen.
fn raw_intent_head(content: &str) -> Option<(BTreeMap<String, String>, bool)> {
    let mut lines = content.lines();
    let first = lines.next()?;
    let first = first.strip_prefix('\u{feff}').unwrap_or(first).trim_end();
    if !first.starts_with("---") || first.as_bytes().get(3) == Some(&b'-') {
        return None;
    }
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    let mut closed = false;
    for line in lines {
        if line.trim() == "---" {
            closed = true;
            break;
        }
        if line.starts_with(|c: char| c.is_whitespace()) || line.trim_start().starts_with('#') {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = line[..colon].trim().to_string();
        let value = line[colon + 1..]
            .trim()
            .trim_matches(|c| c == '\'' || c == '"')
            .trim()
            .to_string();
        values.insert(key, value);
    }
    Some((values, closed))
}

/// True when a visible intent-corpus record carries this digest but
/// is not a complete parseable intent record: a torn write (digest
/// line flushed, fingerprint/operation or the closing delimiter
/// never landed, possibly the digest value itself cut mid-line) or
/// an unparseable file whose head still names the digest. Runs
/// under the create lock held by the caller. Under a visibility
/// gate an unparseable record only counts when its raw id is
/// visible; an unknown id stays invisible, so existence is never
/// oracle-disclosed.
fn has_incomplete_intent_record(
    project: &ProjectContext,
    digest: &str,
    operation: &str,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<bool, MutationError> {
    for directory in intent_corpus_dirs(project) {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io_error(&directory, error)),
        };
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| io_error(&directory, error))?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            let bytes = fs::read(&path).map_err(|error| io_error(&path, error))?;
            let content = String::from_utf8_lossy(&bytes).into_owned();
            let Some((values, closed)) = raw_intent_head(&content) else {
                continue;
            };
            let Some(raw_digest) = values.get(INTENT_DIGEST_KEY) else {
                continue;
            };
            let torn_digest = !closed
                && raw_digest.len() >= 8
                && raw_digest.len() < digest.len()
                && digest.starts_with(raw_digest.as_str());
            if raw_digest != digest && !torn_digest {
                continue;
            }
            if !torn_digest {
                if let Ok(task) = parse_task(&content, Some(&path)) {
                    if intent_record_is_complete(&task, operation) {
                        continue;
                    }
                    if visible_ids.is_none_or(|ids| ids.contains(&task.id)) {
                        return Ok(true);
                    }
                    continue;
                }
            }
            let raw_visible = match visible_ids {
                None => true,
                Some(ids) => values
                    .get("id")
                    .is_some_and(|id| ids.contains(id) || ids.contains(&id.to_lowercase())),
            };
            if raw_visible {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

struct CreateIntentLookup {
    matches: Vec<Task>,
    incomplete: bool,
}

fn lookup_create_intent(
    project: &ProjectContext,
    digest: &str,
    operation: &str,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<CreateIntentLookup, MutationError> {
    let matches = find_create_intent_matches(project, digest, visible_ids)?;
    let parsed_incomplete = matches
        .iter()
        .any(|task| !intent_record_is_complete(task, operation));
    let incomplete =
        parsed_incomplete || has_incomplete_intent_record(project, digest, operation, visible_ids)?;
    Ok(CreateIntentLookup {
        matches,
        incomplete,
    })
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
    create_task_with_extra_corpus(project, input, visible_ids, &[])
}

/// Creates a task whose dependency validation corpus additionally
/// carries `extra_tasks` (HDB-318: workspace siblings, loaded by
/// the API layer). Id allocation, ordinals and parent resolution
/// keep the owning project's corpus untouched.
pub fn create_task_with_extra_corpus(
    project: &ProjectContext,
    input: CreateTaskInput,
    visible_ids: Option<&BTreeSet<String>>,
    extra_tasks: &[Task],
) -> Result<MutatedTask, MutationError> {
    create_task_with_extra_corpus_and_intent(project, input, visible_ids, extra_tasks, None)
}

/// Creates a task with an optional client-generated create intent
/// (HDB-346). With `Some(intent)`, a replay of the same scoped key
/// and body returns the originally created task instead of
/// duplicating it, and the same key with a different body fails
/// with [`MutationError::IntentConflict`]; a damaged, incompletely
/// recorded intent fails with [`MutationError::IntentIncomplete`]
/// instead. With `None` the creation
/// behaves exactly as before: every call creates a new task.
pub fn create_task_with_intent(
    project: &ProjectContext,
    input: CreateTaskInput,
    visible_ids: Option<&BTreeSet<String>>,
    extra_tasks: &[Task],
    intent: Option<&CreateTaskIntent>,
) -> Result<MutatedTask, MutationError> {
    create_task_with_extra_corpus_and_intent(project, input, visible_ids, extra_tasks, intent)
}

fn create_task_with_extra_corpus_and_intent(
    project: &ProjectContext,
    input: CreateTaskInput,
    visible_ids: Option<&BTreeSet<String>>,
    extra_tasks: &[Task],
    intent: Option<&CreateTaskIntent>,
) -> Result<MutatedTask, MutationError> {
    let title = input.title.trim().to_string();
    if title.is_empty() {
        return Err(MutationError::Validation(
            "Title is required to create a task.".to_string(),
        ));
    }
    let intent_state = intent.map(validate_create_intent).transpose()?;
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

    let intent_fingerprint: Option<String> = intent_state.as_ref().map(|_| {
        let mut buf: Vec<u8> = Vec::new();
        fingerprint_push(&mut buf, &title);
        fingerprint_push(&mut buf, &status);
        fingerprint_push_opt(&mut buf, priority.as_deref());
        fingerprint_push_opt(&mut buf, task_type.as_deref());
        fingerprint_push_opt(&mut buf, project_value.as_deref());
        fingerprint_push_opt(&mut buf, due_date.as_deref());
        fingerprint_push_opt(&mut buf, milestone.as_deref());
        fingerprint_push_opt(&mut buf, input.parent.as_deref().map(str::trim));
        fingerprint_push_list(&mut buf, &split_csv_or_repeat(&input.dependencies));
        fingerprint_push_list(&mut buf, &references);
        fingerprint_push_list(&mut buf, &documentation);
        fingerprint_push_list(&mut buf, &modified_files);
        fingerprint_push_list(&mut buf, &labels);
        fingerprint_push_list(&mut buf, &assignee);
        fingerprint_push(&mut buf, &criteria.len().to_string());
        for (text, checked) in &criteria {
            fingerprint_push(&mut buf, text);
            fingerprint_push(&mut buf, if *checked { "1" } else { "0" });
        }
        fingerprint_push_list(&mut buf, &dod_items);
        fingerprint_push(
            &mut buf,
            if input.disable_definition_of_done_defaults {
                "1"
            } else {
                "0"
            },
        );
        fingerprint_push_opt(&mut buf, description.as_deref());
        fingerprint_push_opt(&mut buf, plan.as_deref());
        fingerprint_push_opt(&mut buf, notes.as_deref());
        fingerprint_push_opt(&mut buf, final_summary.as_deref());
        fingerprint_push_opt(
            &mut buf,
            input.ordinal.map(|value| value.to_string()).as_deref(),
        );
        sha256_hex(&buf)
    });

    let guard = acquire_create_lock(project)?;
    if let (Some(state), Some(fingerprint)) = (&intent_state, &intent_fingerprint) {
        let lookup = lookup_create_intent(project, &state.digest, &state.operation, visible_ids)?;
        if lookup.incomplete {
            return Err(MutationError::IntentIncomplete {
                operation: state.operation.clone(),
            });
        }
        let mut matches = lookup.matches;
        if !matches.is_empty() {
            if matches
                .iter()
                .any(|task| task.unknown_fields.get(INTENT_FINGERPRINT_KEY) != Some(fingerprint))
            {
                return Err(MutationError::IntentConflict {
                    operation: state.operation.clone(),
                });
            }
            let task = matches.remove(0);
            let file_path = task.file_path.clone().unwrap_or_default();
            return Ok(MutatedTask {
                task,
                file_path,
                lock_guard: None,
                intent_replayed: true,
            });
        }
    }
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
    let mut dependency_corpus = all_tasks.clone();
    dependency_corpus.extend(extra_tasks.iter().cloned());
    let validation_tasks = visible_task_records(&dependency_corpus, visible_ids);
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
    // A task created directly in the terminal status is born completed:
    // the creation itself is the reliable evidence of that transition.
    let completed_at = if !is_draft && crate::task::is_terminal_status(&status, config) {
        Some(crate::task::LifecycleStamp::shared_write(&created_date))
    } else {
        None
    };
    let task = Task {
        id: id.clone(),
        title: title.clone(),
        status,
        assignee,
        reporter: None,
        created_date: created_date.clone(),
        updated_date: None,
        due_date,
        completed_at,
        archived_at: None,
        restored_at: None,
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
        origin: crate::task::TaskOrigin::Local,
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
    let intent_frontmatter = match (&intent_state, &intent_fingerprint) {
        (Some(state), Some(fingerprint)) => {
            render_create_intent_frontmatter(&state.digest, fingerprint, &state.operation, eol)
        }
        _ => String::new(),
    };
    let document = build_document(&task, &body, &intent_frontmatter, eol, "");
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
        intent_replayed: false,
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
        ChecklistKind::AcceptanceCriteria | ChecklistKind::DefinitionOfDone => {
            normalize_criteria(value)
        }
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
    edit_task_with_extra_corpus(project, task_id, input, visible_ids, Vec::new())
}

/// Edits a task whose dependency validation corpus additionally
/// carries `extra_tasks` (HDB-318: the sibling projects of a
/// workspace, loaded by the API layer). The target still resolves
/// in the owning project only; extras participate solely in
/// dependency resolution, self-dependency and cycle checks, and
/// the hosted visibility filter still applies over the union, so
/// a gated caller gains nothing here. Single-project callers
/// (CLI, MCP) pass no extras and keep the original corpus.
pub fn edit_task_with_extra_corpus(
    project: &ProjectContext,
    task_id: &str,
    input: EditTaskInput,
    visible_ids: Option<&BTreeSet<String>>,
    extra_tasks: Vec<Task>,
) -> Result<MutatedTask, MutationError> {
    let (resolved, mut tasks, loaded_path) = resolve_edit_target(project, task_id)?;
    tasks.extend(extra_tasks);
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

/// Recreates a task document that was removed remotely while a local
/// candidate was preserved (DOC-5 delete-versus-edit resolution).
/// Writes a brand-new file at the canonical board path under the
/// create lock; an existing file at that path fails closed as
/// `TaskChanged` so a stale resolution never overwrites newer state.
pub fn restore_task_document(
    project: &ProjectContext,
    task_id: &str,
    document: &str,
) -> Result<PathBuf, MutationError> {
    let parsed = parse_task(document, None)?;
    let prefix = task_prefix(&project.config);
    if !task_ids_equal(&parsed.id, task_id, &prefix) {
        return Err(MutationError::Validation(format!(
            "document id {} does not match task {task_id}",
            parsed.id
        )));
    }
    let target_dir = project.tasks_dir();
    fs::create_dir_all(&target_dir).map_err(|error| io_error(&target_dir, error))?;
    let file_name = format!(
        "{} - {}.md",
        parsed.id.to_lowercase(),
        sanitize_filename(&parsed.title)
    );
    let path = target_dir.join(file_name);
    let guard = acquire_create_lock(project)?;
    if path.exists() {
        return Err(MutationError::TaskChanged {
            id: task_id.to_string(),
        });
    }
    let verify_owner = || guard.ensure_owned().map_err(MutationError::Lock);
    if let Err(error) = write_new_file_owned(&path, document, &verify_owner) {
        if is_existing_path_collision(&error) {
            return Err(MutationError::TaskChanged {
                id: task_id.to_string(),
            });
        }
        return Err(error);
    }
    Ok(path)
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
    if let Patch::Set(value) = &input.due_date {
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
    if !input.due_date.is_keep() {
        push_unique(&mut requested_keys, "due_date");
    }
    if !input.milestone.is_keep() {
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
    let previous_status = original_task.status.clone();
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
    match &input.due_date {
        Patch::Keep => {}
        Patch::Set(value) => {
            let normalized = Some(validate_due_date(value)?);
            if task.due_date != normalized {
                task.due_date = normalized;
                changed_keys.push("due_date".to_string());
            }
        }
        Patch::Clear => {
            if task.due_date.is_some() {
                task.due_date = None;
                changed_keys.push("due_date".to_string());
            }
        }
    }
    match &input.milestone {
        Patch::Keep => {}
        Patch::Set(value) => {
            let normalized = Some(resolve_milestone_input(project, value))
                .filter(|resolved| !resolved.is_empty());
            if task.milestone != normalized {
                task.milestone = normalized;
                changed_keys.push("milestone".to_string());
            }
        }
        Patch::Clear => {
            if task.milestone.is_some() {
                task.milestone = None;
                changed_keys.push("milestone".to_string());
            }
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
        let created_date = input
            .frozen_updated_date
            .clone()
            .unwrap_or_else(utc_now_timestamp);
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
            intent_replayed: false,
        }));
    }
    let stamp_time = input
        .frozen_updated_date
        .clone()
        .unwrap_or_else(utc_now_timestamp);
    // The completion stamp moves only on an observed terminal-status
    // transition, at the same instant this edit stamps updated_date;
    // every other edit preserves it exactly as recorded.
    crate::task::apply_completion_transition(&mut task, &previous_status, config, &stamp_time);
    task.updated_date = Some(stamp_time);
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
        intent_replayed: false,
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
    use super::write_set::{path_identity, rollback_renamed_path};
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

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
    use super::write_set::{write_existing_file_atomically, write_existing_file_atomically_with};
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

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
