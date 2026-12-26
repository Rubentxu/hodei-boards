//! Backlog.md-compatible project decision records.
//!
//! Decisions live as flat Markdown files under backlog/decisions and move to
//! backlog/archive/decisions when archived. The store accepts explicit roots so
//! future workspace records reuse the same rules without copying them.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{decision_status_values, BacklogConfig, ConfigNumber};
use crate::decisions_sections::{
    assert_decision_section_input, build_decision_body, decision_section_value,
    update_decision_sections,
};
use crate::locks::{
    acquire_content_record_lock, acquire_create_lock_at, create_lock_path, sha256_hex,
    utc_now_timestamp, LockError,
};
use crate::mutate::{
    move_to_new_path, sanitize_filename, write_document_atomically, write_new_file_owned,
    yaml_scalar, AtomicWrite, MutationError,
};
use crate::project::{CheckoutIdentity, ProjectContext};
use crate::questions::TaskQuestion;
use crate::task::parse_task;

const DECISION_LOCK_SCOPE: &str = "decision";
const DECISION_PREFIX: &str = "decision-";

/// A reference from a decision to the task question that originated it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceQuestion {
    /// Originating task ID.
    pub task_id: String,
    /// 1-based question number.
    pub index: u32,
}

/// Formats a source question as TASK-1#q2.
#[must_use]
pub fn format_source_question(source: &SourceQuestion) -> String {
    format!("{}#q{}", source.task_id, source.index)
}

/// Parses a source question reference, refusing malformed values.
#[must_use]
pub fn parse_source_question(value: &str) -> Option<SourceQuestion> {
    let (task_id, number) = value.split_once("#q")?;
    if task_id.is_empty()
        || !task_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        || number.is_empty()
        || number.starts_with('0')
        || !number.chars().all(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    let index = number.parse::<u32>().ok()?;
    Some(SourceQuestion {
        task_id: task_id.to_string(),
        index,
    })
}

/// One project decision record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Decision identifier such as decision-1.
    pub id: String,
    /// Decision title.
    pub title: String,
    /// Creation date or timestamp as stored.
    pub date: String,
    /// Decision status.
    pub status: String,
    /// Last update timestamp when recorded.
    pub updated_date: Option<String>,
    /// Replacing decision ID when superseded.
    pub superseded_by: Option<String>,
    /// Context section body.
    pub context: String,
    /// Decision section body.
    pub decision: String,
    /// Consequences section body.
    pub consequences: String,
    /// Alternatives section body when present.
    pub alternatives: Option<String>,
    /// Originating task question for promoted decisions.
    pub source_question: Option<SourceQuestion>,
    /// Source project for workspace-scoped decisions.
    pub source_project: Option<String>,
    /// Source decision for workspace-scoped copies.
    pub source_decision_id: Option<String>,
    /// Promotion identity shared with the originating question.
    pub promotion_id: Option<String>,
    /// Markdown body without the frontmatter header.
    pub raw_content: String,
    /// True when the file lives under archive/decisions.
    pub archived: bool,
    /// File name inside the decisions or archive/decisions folder.
    pub path: String,
}

/// Input for creating a decision.
#[derive(Debug, Clone, Default)]
pub struct DecisionCreateInput {
    /// Decision title; must be non-empty after trimming.
    pub title: String,
    /// Requested status; defaults to proposed or the first configured status.
    pub status: Option<String>,
    /// Context body.
    pub context: Option<String>,
    /// Decision body.
    pub decision: Option<String>,
    /// Consequences body.
    pub consequences: Option<String>,
    /// Alternatives body when supplied.
    pub alternatives: Option<String>,
}

/// Input for updating a decision; absent fields keep their current value.
#[derive(Debug, Clone, Default)]
pub struct DecisionUpdateInput {
    /// Decision selector.
    pub id: String,
    /// Replacement title.
    pub title: Option<String>,
    /// Replacement status.
    pub status: Option<String>,
    /// Replacing decision ID; an empty string clears the link.
    pub superseded_by: Option<String>,
    /// Replacement Context body.
    pub context: Option<String>,
    /// Replacement Decision body.
    pub decision: Option<String>,
    /// Replacement Consequences body.
    pub consequences: Option<String>,
    /// Replacement Alternatives body.
    pub alternatives: Option<String>,
}

/// Result of archiving, restoring or deleting a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionChange {
    /// Canonical decision ID.
    pub id: String,
    /// Task and draft IDs whose documentation list still names a moved path.
    pub listed_as_documenting_by: Vec<String>,
}

/// Typed failures of the decision surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionError {
    /// No decision claims the ID.
    NotFound {
        /// Requested selector.
        id: String,
    },
    /// The decision is archived and therefore read-only.
    Archived {
        /// Decision ID.
        id: String,
    },
    /// Restore or delete needs an archived decision.
    NotArchived {
        /// Decision ID.
        id: String,
        /// Requested operation.
        operation: &'static str,
    },
    /// Several files claim one decision ID.
    Ambiguous {
        /// Canonical ID shown in the message.
        id: String,
        /// Conflicting project-relative paths.
        candidates: Vec<String>,
    },
    /// The destination path already holds another file.
    FileExists {
        /// Decision ID.
        id: String,
        /// archive or restore.
        operation: &'static str,
        /// Taken project-relative path.
        path: String,
    },
    /// Validation or frontmatter refusal.
    Validation(String),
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

impl fmt::Display for DecisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { id } => write!(f, "Decision {id} not found"),
            Self::Archived { id } => write!(
                f,
                "Decision {id} is archived. Archived decisions are read-only. Restore it first: backlog decision restore {id}"
            ),
            Self::NotArchived { id, operation } => {
                if *operation == "delete" {
                    write!(
                        f,
                        "Decision {id} is not archived. A decision must be archived before it can be deleted."
                    )
                } else {
                    write!(f, "Decision {id} is not archived, so there is nothing to restore.")
                }
            }
            Self::Ambiguous { id, candidates } => {
                let mut sorted = candidates.clone();
                sorted.sort();
                writeln!(f, "Decision ID {id} is ambiguous; {} files match:", sorted.len())?;
                for candidate in &sorted {
                    writeln!(f, "  - {candidate}")?;
                }
                f.write_str("Run 'backlog doctor' to review the conflicting files.")
            }
            Self::FileExists {
                id,
                operation,
                path,
            } => {
                if *operation == "archive" {
                    write!(
                        f,
                        "Decision {id} cannot be archived: the archive already has a file at {path}."
                    )
                } else {
                    write!(
                        f,
                        "Decision {id} cannot be restored: the decisions folder already has a file at {path}."
                    )
                }
            }
            Self::Validation(message) => f.write_str(message),
            Self::Lock(error) => error.fmt(f),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for DecisionError {}

impl From<LockError> for DecisionError {
    fn from(error: LockError) -> Self {
        Self::Lock(error)
    }
}

impl From<MutationError> for DecisionError {
    fn from(error: MutationError) -> Self {
        match error {
            MutationError::Validation(message)
            | MutationError::FrontmatterReference { message, .. } => Self::Validation(message),
            MutationError::TaskChanged { id } => Self::Validation(format!(
                "Decision {id} has changed. Refresh and discard your edits before saving."
            )),
            MutationError::Lock(error) => Self::Lock(error),
            MutationError::Io { path, message } => Self::Io { path, message },
            other => Self::Validation(other.to_string()),
        }
    }
}

fn io_error(path: &Path, error: std::io::Error) -> DecisionError {
    DecisionError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Canonical lookup key for a decision ID, or None when it has no body.
#[must_use]
pub fn decision_id_key(id: &str) -> Option<String> {
    let body = decision_id_body(id);
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    if body.chars().all(|ch| ch.is_ascii_digit()) {
        let trimmed = body.trim_start_matches('0');
        let numeric = if trimmed.is_empty() { "0" } else { trimmed };
        return Some(format!("decision-{numeric}"));
    }
    Some(format!("decision-{}", body.to_lowercase()))
}

/// Adds the lowercase decision prefix if the value does not already carry it.
#[must_use]
pub fn normalize_decision_id(id: &str) -> String {
    format!("decision-{}", decision_id_body(id))
}

/// Compares two decision IDs by canonical identity.
#[must_use]
pub fn decision_ids_equal(left: &str, right: &str) -> bool {
    match (decision_id_key(left), decision_id_key(right)) {
        (Some(left_key), Some(right_key)) => left_key == right_key,
        _ => false,
    }
}

fn decision_id_body(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.len() >= DECISION_PREFIX.len()
        && trimmed[..DECISION_PREFIX.len()].eq_ignore_ascii_case(DECISION_PREFIX)
    {
        trimmed[DECISION_PREFIX.len()..].to_string()
    } else {
        trimmed.to_string()
    }
}

/// True when a decision points back to the same question and promotion identity.
#[must_use]
pub fn decision_matches_answer(
    decision: &Decision,
    task_id: &str,
    question: &TaskQuestion,
) -> bool {
    decision.promotion_id == question.promotion_id
        && decision.source_question.as_ref().is_some_and(|source| {
            source.index == question.index
                && source.task_id.trim().eq_ignore_ascii_case(task_id.trim())
        })
}

/// Why a promoted answer is not linked to any project decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromotedDecisionRejection {
    /// The question records no promoted decision id.
    NoPromotedId,
    /// No active or archived decision carries the promoted id.
    NotFound,
    /// More than one active or archived decision carries the id.
    Ambiguous,
    /// The single match does not point back to this question and
    /// promotion identity (for example a reused id).
    PromotionMismatch,
}

/// The single promotion-link criterion shared by every surface
/// that presents a promoted answer as linked to a project
/// decision (task views, dossier and capsule): the promoted id
/// resolves by canonical equality to exactly one decision among
/// the active and archived records supplied, and that decision
/// matches the answer (`decision_matches_answer`). Any other
/// outcome is not linked, with the rejection reason.
pub fn linked_promoted_decision<'a>(
    decisions: &'a [Decision],
    task_id: &str,
    question: &TaskQuestion,
) -> Result<&'a Decision, PromotedDecisionRejection> {
    let Some(decision_id) = question.decision_id.as_deref() else {
        return Err(PromotedDecisionRejection::NoPromotedId);
    };
    let matches: Vec<&Decision> = decisions
        .iter()
        .filter(|decision| decision_ids_equal(&decision.id, decision_id))
        .collect();
    match matches.len() {
        0 => Err(PromotedDecisionRejection::NotFound),
        1 if decision_matches_answer(matches[0], task_id, question) => Ok(matches[0]),
        1 => Err(PromotedDecisionRejection::PromotionMismatch),
        _ => Err(PromotedDecisionRejection::Ambiguous),
    }
}

/// Validated promoted-decision links of one task: question index
/// to the promoted decision id exactly as the question records
/// it, for every question `linked_promoted_decision` accepts.
/// Callers merging this into a task record keep the stored id
/// spelling, like the task views always did.
#[must_use]
pub fn validated_question_decision_links(
    task_id: &str,
    questions: &[TaskQuestion],
    decisions: &[Decision],
) -> std::collections::BTreeMap<u32, String> {
    let mut links = std::collections::BTreeMap::new();
    for question in questions {
        if linked_promoted_decision(decisions, task_id, question).is_ok() {
            if let Some(decision_id) = &question.decision_id {
                links.insert(question.index, decision_id.clone());
            }
        }
    }
    links
}

/// Parses one decision Markdown source into its record model.
pub fn parse_decision(source: &str) -> Result<Decision, DecisionError> {
    let cleaned = source.strip_prefix('\u{feff}').unwrap_or(source);
    let (fields, body) = split_decision_source(cleaned)?;
    let mut id = String::new();
    let mut title = String::new();
    let mut date = String::new();
    let mut status = String::from("proposed");
    let mut updated_date = None;
    let mut superseded_by = None;
    let mut source_question = None;
    let mut source_project = None;
    let mut source_decision_id = None;
    let mut promotion_id = None;
    for (key, value) in parse_header_fields(fields) {
        match key.as_str() {
            "id" => id = value.unwrap_or_default(),
            "title" => title = value.unwrap_or_default(),
            "date" => date = value.unwrap_or_default(),
            "status" => {
                status = value
                    .filter(|text| !text.is_empty())
                    .unwrap_or_else(|| "proposed".to_string())
            }
            "updated_date" => updated_date = value.filter(|text| !text.is_empty()),
            "superseded_by" => superseded_by = value.filter(|text| !text.is_empty()),
            "source_question" => {
                source_question = value.as_deref().and_then(parse_source_question);
            }
            "source_project" => source_project = value.filter(|text| !text.is_empty()),
            "source_decision" => source_decision_id = value.filter(|text| !text.is_empty()),
            "answer_promotion" => promotion_id = value.filter(|text| !text.is_empty()),
            _ => {}
        }
    }
    let trimmed_body = body.trim();
    let mut decision = Decision {
        id,
        title,
        date,
        status,
        updated_date,
        superseded_by,
        context: String::new(),
        decision: String::new(),
        consequences: String::new(),
        alternatives: None,
        source_question,
        source_project,
        source_decision_id,
        promotion_id,
        raw_content: trimmed_body.to_string(),
        archived: false,
        path: String::new(),
    };
    apply_parsed_sections(&mut decision, trimmed_body);
    Ok(decision)
}

fn apply_parsed_sections(decision: &mut Decision, body: &str) {
    use crate::decisions_sections::DecisionSectionKey;
    for key in DecisionSectionKey::ORDER {
        let value = decision_section_value(body, key);
        match key {
            DecisionSectionKey::Context => decision.context = value.unwrap_or_default(),
            DecisionSectionKey::Decision => decision.decision = value.unwrap_or_default(),
            DecisionSectionKey::Consequences => decision.consequences = value.unwrap_or_default(),
            DecisionSectionKey::Alternatives => {
                decision.alternatives = value.filter(|text| !text.is_empty())
            }
        }
    }
}

fn split_decision_source(source: &str) -> Result<(&str, &str), DecisionError> {
    let lines = crate::decisions_sections::scan_lines(source);
    let Some((first, first_line)) = lines.first() else {
        return Err(DecisionError::Validation(
            "Decision file is empty.".to_string(),
        ));
    };
    let opening = first_line.strip_prefix('\u{feff}').unwrap_or(first_line);
    if opening != "---" && !opening.starts_with("---") {
        return Err(DecisionError::Validation(
            "Decision Markdown must start with a YAML frontmatter header.".to_string(),
        ));
    }
    for (span, line) in lines.iter().skip(1) {
        if *line == "---" {
            let fields_start = first.next;
            let fields_end = span.start;
            let fields = if fields_end >= fields_start {
                &source[fields_start..fields_end]
            } else {
                ""
            };
            let body_start = span.next.min(source.len());
            return Ok((fields, &source[body_start..]));
        }
    }
    Err(DecisionError::Validation(
        "Decision frontmatter header is not closed.".to_string(),
    ))
}

fn split_quoted_comment(raw: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut previous_ws = true;
    for (index, ch) in raw.char_indices() {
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
            previous_ws = false;
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                previous_ws = false;
            }
            '#' if previous_ws => return raw[..index].trim_end(),
            _ => previous_ws = ch.is_whitespace(),
        }
    }
    raw.trim_end()
}

fn decode_decision_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        if bytes[0] == b'\'' && bytes[trimmed.len() - 1] == b'\'' {
            return trimmed[1..trimmed.len() - 1].replace("''", "'");
        }
        if bytes[0] == b'"' && bytes[trimmed.len() - 1] == b'"' {
            if let Ok(value) = serde_json::from_str::<String>(trimmed) {
                return value;
            }
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

/// One entry of a YAML flow mapping, keeping the source text of key and value.
struct FlowEntry {
    /// Decoded key without its quotes.
    key: String,
    /// Source text of the key, quotes included.
    source_key: String,
    /// Source text of the value, trailing spaces included.
    source_value: String,
}

fn split_flow_mapping_parts(fields: &str) -> Option<Vec<String>> {
    let mut remainder = fields;
    loop {
        let trimmed = remainder.trim_start();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let newline = rest.find('\n')?;
            remainder = &rest[newline + 1..];
            continue;
        }
        if !trimmed.starts_with('{') {
            return None;
        }
        let close = trimmed.rfind('}')?;
        let inner = &trimmed[1..close];
        let mut current = String::new();
        let mut quote: Option<char> = None;
        let mut escaped = false;
        let mut parts: Vec<String> = Vec::new();
        for ch in inner.chars() {
            if let Some(active) = quote {
                current.push(ch);
                if active == '"' && escaped {
                    escaped = false;
                } else if active == '"' && ch == '\\' {
                    escaped = true;
                } else if ch == active {
                    quote = None;
                }
                continue;
            }
            match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    current.push(ch);
                }
                ',' => {
                    parts.push(std::mem::take(&mut current));
                }
                _ => current.push(ch),
            }
        }
        if !current.trim().is_empty() {
            parts.push(current);
        }
        return Some(parts);
    }
}

fn parse_flow_mapping(fields: &str) -> Option<Vec<(String, Option<String>)>> {
    let mut entries = Vec::new();
    for part in split_flow_mapping_parts(fields)? {
        let Some((key, value)) = part.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_matches('"').trim_matches('\'').to_string();
        let raw = value.trim();
        entries.push((key, Some(decode_decision_scalar(split_quoted_comment(raw)))));
    }
    Some(entries)
}

/// Parses a YAML flow mapping keeping the source text of every entry.
fn parse_flow_mapping_raw(fields: &str) -> Option<Vec<FlowEntry>> {
    let mut entries = Vec::new();
    for part in split_flow_mapping_parts(fields)? {
        let Some((key, value)) = part.split_once(':') else {
            continue;
        };
        let source_key = key.trim().to_string();
        entries.push(FlowEntry {
            key: source_key.trim_matches('"').trim_matches('\'').to_string(),
            source_key,
            source_value: value.trim_start().to_string(),
        });
    }
    Some(entries)
}

/// Reads the entries of a header written as one YAML flow mapping.
fn flow_header_entries(lines: &[String]) -> Option<Vec<FlowEntry>> {
    let body = lines.concat();
    if !body.trim_start().starts_with('{') {
        return None;
    }
    parse_flow_mapping_raw(&body)
}

/// Builds the placeholder record used for a decision file that cannot be parsed.
fn unparsable_decision(source: &str) -> Decision {
    Decision {
        id: String::new(),
        title: String::new(),
        date: String::new(),
        status: "proposed".to_string(),
        updated_date: None,
        superseded_by: None,
        context: String::new(),
        decision: String::new(),
        consequences: String::new(),
        alternatives: None,
        source_question: None,
        source_project: None,
        source_decision_id: None,
        promotion_id: None,
        raw_content: source.trim().to_string(),
        archived: false,
        path: String::new(),
    }
}

fn parse_header_fields(fields: &str) -> Vec<(String, Option<String>)> {
    if let Some(entries) = parse_flow_mapping(fields) {
        return entries;
    }
    let lines: Vec<&str> = fields.lines().collect();
    let mut result = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index].trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') || line.trim().is_empty() {
            index += 1;
            continue;
        }
        if line.trim_start().starts_with('#') {
            index += 1;
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            index += 1;
            continue;
        };
        let key = key.trim().trim_matches('"').trim_matches('\'').to_string();
        let raw = rest.trim();
        let mut value = decode_decision_scalar(split_quoted_comment(raw));
        if raw.starts_with('|') || raw.starts_with('>') {
            let folded = raw.starts_with('>');
            let mut block: Vec<String> = Vec::new();
            index += 1;
            while index < lines.len() {
                let candidate = lines[index].trim_end_matches('\r');
                if candidate.starts_with(' ') || candidate.starts_with('\t') {
                    block.push(candidate.trim().to_string());
                    index += 1;
                } else if candidate.trim().is_empty() {
                    let mut lookahead = index + 1;
                    while lookahead < lines.len() && lines[lookahead].trim().is_empty() {
                        lookahead += 1;
                    }
                    let continues = lookahead < lines.len()
                        && (lines[lookahead].starts_with(' ')
                            || lines[lookahead].starts_with('\t'));
                    if continues {
                        block.push(String::new());
                        index += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            let joined = if folded {
                let mut out = String::new();
                let mut pending_blank = 0usize;
                for line in block {
                    if line.is_empty() {
                        pending_blank += 1;
                        continue;
                    }
                    if !out.is_empty() {
                        if pending_blank > 0 {
                            out.push_str(&"\n".repeat(pending_blank));
                        } else {
                            out.push(' ');
                        }
                    }
                    out.push_str(&line);
                    pending_blank = 0;
                }
                out
            } else {
                block.join("\n")
            };
            value = joined.trim().to_string();
        } else {
            index += 1;
        }
        result.push((key, Some(value)));
    }
    result
}

/// Decision record port bound to explicit filesystem roots.
#[derive(Debug, Clone)]
pub struct DecisionStore {
    project_root: PathBuf,
    backlog_path: PathBuf,
    create_lock_dir: PathBuf,
    zero_padded_ids: Option<u32>,
    decision_statuses: Vec<String>,
    checkout_pin: Option<CheckoutIdentity>,
}

impl DecisionStore {
    /// Binds decision rules to an opened local project.
    #[must_use]
    pub fn from_project(project: &ProjectContext) -> Self {
        let zero_padded_ids = match project.config.zero_padded_ids {
            Some(ConfigNumber::Int(width)) if width > 0 => Some(width as u32),
            _ => None,
        };
        Self {
            project_root: project.root.clone(),
            backlog_path: project.backlog_path.clone(),
            create_lock_dir: create_lock_path(project),
            zero_padded_ids,
            decision_statuses: decision_status_values(&project.config),
            checkout_pin: project.checkout.clone(),
        }
    }

    /// Binds decision rules to explicit roots for future workspace records.
    #[must_use]
    pub fn from_roots(project_root: &Path, _backlog_dir_name: &str, backlog_path: &Path) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            backlog_path: backlog_path.to_path_buf(),
            create_lock_dir: backlog_path.join(".locks").join("create"),
            zero_padded_ids: None,
            decision_statuses: crate::config::DEFAULT_DECISION_STATUSES
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            checkout_pin: None,
        }
    }

    /// Sets the decision statuses accepted by this store.
    #[must_use]
    pub fn with_decision_statuses(mut self, statuses: Vec<String>) -> Self {
        if !statuses.is_empty() {
            self.decision_statuses = statuses;
        }
        self
    }

    /// Sets the zero-padding width used when allocating decision IDs.
    #[must_use]
    pub fn with_zero_padding(mut self, width: Option<u32>) -> Self {
        self.zero_padded_ids = width.filter(|value| *value > 0);
        self
    }

    /// Builds a store from the project config.
    #[must_use]
    pub fn with_config(mut self, config: &BacklogConfig) -> Self {
        let statuses = decision_status_values(config);
        if !statuses.is_empty() {
            self.decision_statuses = statuses;
        }
        self
    }

    /// Project root used for project-relative messages.
    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Absolute backlog directory path.
    #[must_use]
    pub fn backlog_path(&self) -> &Path {
        &self.backlog_path
    }

    /// Absolute active decisions directory.
    #[must_use]
    pub fn decisions_dir(&self) -> PathBuf {
        self.backlog_path.join("decisions")
    }

    /// Absolute archived decisions directory.
    #[must_use]
    pub fn archive_decisions_dir(&self) -> PathBuf {
        self.backlog_path.join("archive").join("decisions")
    }

    /// Filesystem path of a decision according to its archived flag.
    #[must_use]
    pub fn file_path(&self, decision: &Decision) -> PathBuf {
        let root = if decision.archived {
            self.archive_decisions_dir()
        } else {
            self.decisions_dir()
        };
        root.join(&decision.path)
    }

    /// Project-relative path with forward slashes for messages.
    #[must_use]
    pub fn content_record_project_path(&self, decision: &Decision) -> String {
        let absolute = self.file_path(decision);
        match absolute.strip_prefix(&self.project_root) {
            Ok(relative) => relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
            Err(_) => absolute.to_string_lossy().replace('\\', "/"),
        }
    }

    fn load_decisions_from(
        &self,
        directory: &Path,
        archived: bool,
    ) -> Result<Vec<Decision>, DecisionError> {
        if !directory.is_dir() {
            return Ok(Vec::new());
        }
        let mut decisions = Vec::new();
        let mut names: Vec<String> = fs::read_dir(directory)
            .map_err(|error| io_error(directory, error))?
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.to_lowercase().ends_with(".md"))
            .collect();
        // The reference reader keeps the directory order and only sorts by ID, so
        // files claiming the same ID stay in the order the directory reports them.
        for name in names {
            let path = directory.join(&name);
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let source = String::from_utf8_lossy(&bytes).into_owned();
            let mut decision = match parse_decision(&source) {
                Ok(decision) => decision,
                // A malformed file keeps its slot in the list and its name still
                // reserves the ID, so no other record can take it over.
                Err(_) => unparsable_decision(&source),
            };
            decision.path = name;
            decision.archived = archived;
            decisions.push(decision);
        }
        decisions.sort_by(decision_order);
        Ok(decisions)
    }

    /// Lists active decisions ordered by decision ID.
    pub fn list_decisions(&self) -> Result<Vec<Decision>, DecisionError> {
        self.load_decisions_from(&self.decisions_dir(), false)
    }

    /// Lists archived decisions ordered by decision ID.
    pub fn list_archived_decisions(&self) -> Result<Vec<Decision>, DecisionError> {
        self.load_decisions_from(&self.archive_decisions_dir(), true)
    }

    /// Resolves a decision ID across the decisions folder and the archive.
    pub fn get_decision(&self, id: &str) -> Result<Option<Decision>, DecisionError> {
        let mut decisions = self.list_decisions()?;
        decisions.extend(self.list_archived_decisions()?);
        let matches: Vec<&Decision> = decisions
            .iter()
            .filter(|decision| decision_ids_equal(id, &decision.id))
            .collect();
        if matches.len() > 1 {
            let mut candidates: Vec<String> = matches
                .iter()
                .map(|decision| self.content_record_project_path(decision))
                .collect();
            candidates.sort();
            return Err(DecisionError::Ambiguous {
                id: normalize_decision_id(id),
                candidates,
            });
        }
        Ok(matches.first().map(|decision| (*decision).clone()))
    }

    /// Revalidates the session checkout pinned by `from_project`
    /// before a write (HDB-69); explicit-root stores carry no pin.
    fn ensure_checkout_current(&self) -> Result<(), DecisionError> {
        match &self.checkout_pin {
            None => Ok(()),
            Some(pin) => pin.ensure_current_at(&self.project_root).map_err(|error| {
                DecisionError::Lock(crate::locks::LockError::CheckoutChanged {
                    detail: match error {
                        crate::project::ProjectError::CheckoutChanged { message } => message,
                        other => other.to_string(),
                    },
                })
            }),
        }
    }

    /// Acquires the project create lock for a multi-step decision operation.
    pub fn lock_create(&self) -> Result<crate::locks::CreateLockGuard, DecisionError> {
        self.ensure_checkout_current()?;
        Ok(acquire_create_lock_at(&self.create_lock_dir)?)
    }

    /// Allocates the next free decision ID; callers hold the project create lock.
    pub fn allocate_next_id(&self) -> Result<String, DecisionError> {
        self.generate_next_decision_id()
    }

    /// Resolves the write status for a new or updated decision.
    pub fn write_status(&self, status: Option<&str>) -> Result<String, DecisionError> {
        self.resolve_write_status(status)
    }

    /// Writes a new decision file while the caller holds the project create lock.
    pub fn save_new_with_guard(
        &self,
        decision: Decision,
        guard: &crate::locks::CreateLockGuard,
    ) -> Result<Decision, DecisionError> {
        guard.ensure_owned()?;
        self.save_new_decision(decision, guard)
    }

    fn generate_next_decision_id(&self) -> Result<String, DecisionError> {
        let mut ids: Vec<String> = Vec::new();
        for decision in self
            .list_decisions()?
            .into_iter()
            .chain(self.list_archived_decisions()?.into_iter())
        {
            ids.push(decision.id.clone());
            if let Some(id) = extract_decision_id_from_filename(&decision.path) {
                ids.push(id);
            }
        }
        let mut max: u128 = 0;
        for id in &ids {
            let lower = id.to_lowercase();
            let Some(rest) = lower.strip_prefix("decision-") else {
                continue;
            };
            if rest.is_empty() || !rest.chars().all(|ch| ch.is_ascii_digit()) {
                continue;
            }
            if let Ok(value) = rest.parse::<u128>() {
                if value > max {
                    max = value;
                }
            }
        }
        let next = max + 1;
        let formatted = match self.zero_padded_ids {
            Some(width) if width > 0 => format!("{:0width$}", next, width = width as usize),
            _ => next.to_string(),
        };
        Ok(format!("decision-{formatted}"))
    }

    fn resolve_write_status(&self, status: Option<&str>) -> Result<String, DecisionError> {
        let statuses = if self.decision_statuses.is_empty() {
            crate::config::DEFAULT_DECISION_STATUSES
                .iter()
                .map(|value| (*value).to_string())
                .collect::<Vec<_>>()
        } else {
            self.decision_statuses.clone()
        };
        let compact = |value: &str| -> String {
            value
                .chars()
                .filter(|ch| ch.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        };
        let canonical = |wanted: &str| -> Option<String> {
            let wanted_key = compact(wanted);
            statuses
                .iter()
                .find(|candidate| compact(candidate) == wanted_key)
                .cloned()
        };
        match status {
            Some(value) => match canonical(value) {
                Some(found) => Ok(found),
                None => Err(DecisionError::Validation(format!(
                    "Invalid status: {value}. Valid statuses are: {}",
                    statuses.join(", ")
                ))),
            },
            None => Ok(canonical("proposed")
                .or_else(|| statuses.first().cloned())
                .unwrap_or_else(|| "proposed".to_string())),
        }
    }

    /// Creates one decision with a fresh ID under the project create lock.
    pub fn create_decision(&self, input: DecisionCreateInput) -> Result<Decision, DecisionError> {
        let title = input.title.trim().to_string();
        if title.is_empty() {
            return Err(DecisionError::Validation(
                "Decision title cannot be empty.".to_string(),
            ));
        }
        assert_decision_section_input(input.context.as_deref(), "Context")?;
        assert_decision_section_input(input.decision.as_deref(), "Decision")?;
        assert_decision_section_input(input.consequences.as_deref(), "Consequences")?;
        assert_decision_section_input(input.alternatives.as_deref(), "Alternatives")?;
        let status = self.resolve_write_status(input.status.as_deref())?;
        self.ensure_checkout_current()?;
        let guard = acquire_create_lock_at(&self.create_lock_dir)?;
        let id = self.generate_next_decision_id()?;
        let decision = Decision {
            id: normalize_decision_id(&id),
            title,
            date: utc_now_timestamp(),
            status,
            updated_date: None,
            superseded_by: None,
            context: input.context.unwrap_or_default(),
            decision: input.decision.unwrap_or_default(),
            consequences: input.consequences.unwrap_or_default(),
            alternatives: input.alternatives,
            source_question: None,
            source_project: None,
            source_decision_id: None,
            promotion_id: None,
            raw_content: String::new(),
            archived: false,
            path: String::new(),
        };
        guard.ensure_owned()?;
        self.save_new_decision(decision, &guard)
    }

    fn save_new_decision(
        &self,
        mut decision: Decision,
        guard: &crate::locks::CreateLockGuard,
    ) -> Result<Decision, DecisionError> {
        decision.id = normalize_decision_id(&decision.id);
        let serialized = serialize_decision(&decision, None)?;
        let filename = format!(
            "{} - {}.md",
            decision.id,
            sanitize_filename(&decision.title)
        );
        decision.path = filename.clone();
        let directory = self.decisions_dir();
        fs::create_dir_all(&directory).map_err(|error| io_error(&directory, error))?;
        let target = directory.join(&filename);
        if fs::symlink_metadata(&target).is_ok() {
            return Err(DecisionError::Validation(format!(
                "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
                target.display()
            )));
        }
        let verify_owner =
            || -> Result<(), MutationError> { guard.ensure_owned().map_err(MutationError::Lock) };
        write_new_file_owned(&target, &serialized, &verify_owner)?;
        Ok(decision)
    }

    /// Updates a decision under its record lock.
    pub fn update_decision(&self, input: DecisionUpdateInput) -> Result<Decision, DecisionError> {
        self.ensure_checkout_current()?;
        let _create_guard = if input.superseded_by.is_some() {
            Some(acquire_create_lock_at(&self.create_lock_dir)?)
        } else {
            None
        };
        let guard = match decision_id_key(&input.id) {
            Some(key) => Some(acquire_content_record_lock(
                &self.backlog_path,
                DECISION_LOCK_SCOPE,
                &key,
            )?),
            None => None,
        };
        let existing = self
            .get_decision(&input.id)?
            .ok_or_else(|| DecisionError::NotFound {
                id: input.id.clone(),
            })?;
        if existing.archived {
            return Err(DecisionError::Archived {
                id: existing.id.clone(),
            });
        }
        if let Some(title) = input.title.as_deref() {
            if title.trim().is_empty() {
                return Err(DecisionError::Validation(
                    "Decision title cannot be empty.".to_string(),
                ));
            }
        }
        for (value, title) in [
            (input.context.as_deref(), "Context"),
            (input.decision.as_deref(), "Decision"),
            (input.consequences.as_deref(), "Consequences"),
            (input.alternatives.as_deref(), "Alternatives"),
        ] {
            assert_decision_section_input(value, title)?;
        }
        let mut updated = existing.clone();
        if let Some(title) = input.title.as_deref() {
            updated.title = title.trim().to_string();
        }
        if let Some(status) = input.status.as_deref() {
            updated.status = self.resolve_write_status(Some(status))?;
        }
        if let Some(superseded) = input.superseded_by.as_deref() {
            if superseded.is_empty() {
                updated.superseded_by = None;
            } else {
                let replacement = self.get_decision(superseded)?.ok_or_else(|| {
                    DecisionError::Validation(format!(
                        "Replacement decision {superseded} not found."
                    ))
                })?;
                if let (Some(left), Some(right)) = (
                    decision_id_key(&replacement.id),
                    decision_id_key(&existing.id),
                ) {
                    if left == right {
                        return Err(DecisionError::Validation(
                            "A decision cannot supersede itself.".to_string(),
                        ));
                    }
                }
                updated.superseded_by = Some(
                    decision_id_key(&replacement.id).unwrap_or_else(|| replacement.id.clone()),
                );
            }
        }
        if let Some(value) = input.context {
            updated.context = value;
        }
        if let Some(value) = input.decision {
            updated.decision = value;
        }
        if let Some(value) = input.consequences {
            updated.consequences = value;
        }
        if let Some(value) = input.alternatives {
            updated.alternatives = Some(value);
        }
        let old_path = self.file_path(&existing);
        let original_bytes = fs::read(&old_path).map_err(|error| io_error(&old_path, error))?;
        let original = String::from_utf8(original_bytes).map_err(|_| {
            DecisionError::Validation(format!(
                "Cannot save {}: its file is not valid UTF-8 text.",
                existing.id
            ))
        })?;
        let initial = serialize_decision(&updated, Some(&original))?;
        if initial == original {
            return Ok(existing);
        }
        updated.date = existing.date.clone();
        updated.updated_date = Some(utc_now_timestamp());
        let serialized = serialize_decision(&updated, Some(&original))?;
        let filename = format!(
            "{} - {}.md",
            normalize_decision_id(&updated.id),
            sanitize_filename(&updated.title)
        );
        validate_flat_filename(&filename)?;
        updated.id = normalize_decision_id(&updated.id);
        updated.path = filename;
        let target = self.decisions_dir().join(&updated.path);
        let expected_preimage = sha256_hex(original.as_bytes());
        let verify_owner = || -> Result<(), MutationError> {
            if let Some(guard) = guard.as_ref() {
                guard.ensure_owned().map_err(MutationError::Lock)?;
            }
            Ok(())
        };
        let changed = || MutationError::TaskChanged {
            id: existing.id.clone(),
        };
        let spec = AtomicWrite {
            expected_preimage: &expected_preimage,
            verify_owner: &verify_owner,
            changed: &changed,
        };
        write_document_atomically(&old_path, &target, &serialized, &spec)?;
        self.get_decision(&updated.id)?
            .ok_or_else(|| DecisionError::NotFound {
                id: updated.id.clone(),
            })
    }

    /// Archives a decision by moving its file unchanged to archive/decisions.
    pub fn archive_decision(&self, id: &str) -> Result<Option<DecisionChange>, DecisionError> {
        self.move_decision(id, "archive")
    }

    /// Restores an archived decision to the decisions folder.
    pub fn restore_decision(&self, id: &str) -> Result<Option<DecisionChange>, DecisionError> {
        self.move_decision(id, "restore")
    }

    fn move_decision(
        &self,
        id: &str,
        direction: &'static str,
    ) -> Result<Option<DecisionChange>, DecisionError> {
        self.ensure_checkout_current()?;
        let guard = match decision_id_key(id) {
            Some(key) => Some(acquire_content_record_lock(
                &self.backlog_path,
                DECISION_LOCK_SCOPE,
                &key,
            )?),
            None => None,
        };
        let Some(record) = self.get_decision(id)? else {
            return Ok(None);
        };
        if direction == "archive" && record.archived {
            return Err(DecisionError::Archived { id: record.id });
        }
        if direction != "archive" && !record.archived {
            return Err(DecisionError::NotArchived {
                id: record.id,
                operation: "restore",
            });
        }
        let from_path = self.file_path(&record);
        let listed_as_documenting_by =
            self.list_records_documenting(&[self.content_record_project_path(&record)]);
        let mut moved = record.clone();
        moved.archived = direction == "archive";
        let to_path = self.file_path(&moved);
        if fs::symlink_metadata(&to_path).is_ok() {
            return Err(DecisionError::FileExists {
                id: record.id,
                operation: direction,
                path: self.content_record_project_path(&moved),
            });
        }
        if let Some(parent) = to_path.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        if let Some(guard) = guard.as_ref() {
            guard.ensure_owned()?;
        }
        match move_to_new_path(&from_path, &to_path) {
            Ok(()) => {}
            Err(MutationError::Validation(_)) => {
                return Err(DecisionError::FileExists {
                    id: record.id,
                    operation: direction,
                    path: self.content_record_project_path(&moved),
                });
            }
            Err(error) => return Err(error.into()),
        }
        Ok(Some(DecisionChange {
            id: record.id,
            listed_as_documenting_by,
        }))
    }

    /// Permanently deletes an archived decision file, releasing its ID.
    pub fn delete_decision(&self, id: &str) -> Result<Option<DecisionChange>, DecisionError> {
        self.ensure_checkout_current()?;
        let guard = match decision_id_key(id) {
            Some(key) => Some(acquire_content_record_lock(
                &self.backlog_path,
                DECISION_LOCK_SCOPE,
                &key,
            )?),
            None => None,
        };
        let Some(record) = self.get_decision(id)? else {
            return Ok(None);
        };
        if !record.archived {
            return Err(DecisionError::NotArchived {
                id: record.id,
                operation: "delete",
            });
        }
        let archived_path = self.file_path(&record);
        let project_path = self.content_record_project_path(&record);
        let mut active = record.clone();
        active.archived = false;
        let active_project_path = self.content_record_project_path(&active);
        let listed_as_documenting_by =
            self.list_records_documenting(&[project_path.clone(), active_project_path]);
        let content = fs::read_to_string(&archived_path).map_err(|_| {
            DecisionError::Validation(format!(
                "The file of decision {} was not removed: {project_path} cannot be read as a decision.",
                record.id
            ))
        })?;
        let stored = parse_decision(&content).map_err(|_| {
            DecisionError::Validation(format!(
                "The file of decision {} was not removed: {project_path} cannot be read as a decision.",
                record.id
            ))
        })?;
        if !decision_ids_equal(&stored.id, &record.id) {
            return Err(DecisionError::Validation(format!(
                "The file of decision {} was not removed: {project_path} is the file of {}.",
                record.id, stored.id
            )));
        }
        if let Some(guard) = guard.as_ref() {
            guard.ensure_owned()?;
        }
        fs::remove_file(&archived_path).map_err(|error| io_error(&archived_path, error))?;
        Ok(Some(DecisionChange {
            id: record.id,
            listed_as_documenting_by,
        }))
    }

    fn list_records_documenting(&self, project_paths: &[String]) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        let directories = [
            self.backlog_path.join("tasks"),
            self.backlog_path.join("archive").join("tasks"),
            self.backlog_path.join("drafts"),
        ];
        for directory in directories {
            for path in walk_markdown_files(&directory) {
                let Ok(content) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(task) = parse_task(&content, Some(&path)) else {
                    continue;
                };
                if task.documentation.iter().any(|entry| {
                    project_paths
                        .iter()
                        .any(|project_path| documentation_entry_names_file(entry, project_path))
                }) && !ids.contains(&task.id)
                {
                    ids.push(task.id);
                }
            }
        }
        ids
    }
}

fn validate_flat_filename(name: &str) -> Result<(), DecisionError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(DecisionError::Validation(format!(
            "Decision path must be one file name in its folder: {name}"
        )));
    }
    Ok(())
}

fn decision_order(left: &Decision, right: &Decision) -> std::cmp::Ordering {
    let left_key = decision_id_key(&left.id).unwrap_or_else(|| left.id.clone());
    let right_key = decision_id_key(&right.id).unwrap_or_else(|| right.id.clone());
    let number = |key: &str| -> Option<u128> {
        key.strip_prefix("decision-")
            .and_then(|rest| rest.parse::<u128>().ok())
    };
    match (number(&left_key), number(&right_key)) {
        (Some(left_n), Some(right_n)) => left_n.cmp(&right_n).then_with(|| left.id.cmp(&right.id)),
        _ => left_key.cmp(&right_key),
    }
}

fn extract_decision_id_from_filename(filename: &str) -> Option<String> {
    let lower = filename.to_lowercase();
    let rest = lower.strip_prefix("decision-")?;
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(format!("decision-{digits}"))
    }
}

fn walk_markdown_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![directory.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                files.push(path);
            }
        }
    }
    files
}

fn documentation_entry_names_file(entry: &str, project_path: &str) -> bool {
    let normalize = |value: &str| {
        value
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_lowercase()
    };
    normalize(entry) == normalize(project_path)
}

/// Strips structural marker lines from a decision body for plain display.
#[must_use]
pub fn strip_decision_section_markers(content: &str) -> String {
    crate::decisions_sections::strip_decision_section_markers(content)
}

/// Formats the human-readable decision view.
#[must_use]
pub fn format_decision_plain_text(decision: &Decision) -> String {
    let mut lines = vec![format!("{} - {}", decision.id, decision.title)];
    if decision.archived {
        lines.push("Archived — read-only. Restore before editing.".to_string());
    }
    lines.push(format!("Date: {}", decision.date));
    lines.push(format!("Status: {}", decision.status));
    if let Some(source) = &decision.source_question {
        let project = decision
            .source_project
            .as_deref()
            .map(|value| format!("{value}/"))
            .unwrap_or_default();
        lines.push(format!(
            "Source question: {project}{}",
            format_source_question(source)
        ));
    }
    if let Some(replacement) = &decision.superseded_by {
        lines.push(format!("Superseded by: {replacement}"));
    }
    if let Some(updated) = &decision.updated_date {
        lines.push(format!("Updated: {updated}"));
    }
    format!(
        "{}\n\n{}",
        lines.join("\n"),
        strip_decision_section_markers(&decision.raw_content)
    )
}

/// Builds one decision Markdown source from the model.
pub fn serialize_decision(
    decision: &Decision,
    original: Option<&str>,
) -> Result<String, DecisionError> {
    if let Some(original) = original {
        return serialize_decision_update(decision, original);
    }
    let body = build_decision_body(decision)?;
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", yaml_scalar(&decision.id)));
    out.push_str(&format!("title: {}\n", yaml_scalar(&decision.title)));
    out.push_str(&format!("date: {}\n", yaml_scalar(&decision.date)));
    out.push_str(&format!("status: {}\n", yaml_scalar(&decision.status)));
    if let Some(updated) = decision
        .updated_date
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("updated_date: {}\n", yaml_scalar(updated)));
    }
    if let Some(replacement) = decision
        .superseded_by
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("superseded_by: {}\n", yaml_scalar(replacement)));
    }
    if let Some(source) = &decision.source_question {
        out.push_str(&format!(
            "source_question: {}\n",
            yaml_scalar(&format_source_question(source))
        ));
    }
    if let Some(project) = decision
        .source_project
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("source_project: {}\n", yaml_scalar(project)));
    }
    if let Some(source) = decision
        .source_decision_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("source_decision: {}\n", yaml_scalar(source)));
    }
    if let Some(promotion) = decision
        .promotion_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("answer_promotion: {}\n", yaml_scalar(promotion)));
    }
    out.push_str("---\n");
    out.push_str(&body);
    Ok(out)
}

fn serialize_decision_update(decision: &Decision, original: &str) -> Result<String, DecisionError> {
    let previous = parse_decision(original)?;
    let header_split = split_header_text(original)?;
    let newline = header_split.newline;
    let body = update_decision_sections(header_split.body, decision, newline)?;
    let metadata: [(&str, Option<String>, Option<String>); 6] = [
        (
            "id",
            if decision.id != previous.id {
                Some(decision.id.clone())
            } else {
                None
            },
            None,
        ),
        (
            "title",
            if decision.title != previous.title {
                Some(decision.title.clone())
            } else {
                None
            },
            None,
        ),
        (
            "date",
            if decision.date != previous.date {
                Some(decision.date.clone())
            } else {
                None
            },
            None,
        ),
        (
            "status",
            if decision.status != previous.status {
                Some(decision.status.clone())
            } else {
                None
            },
            None,
        ),
        (
            "updated_date",
            if decision.updated_date != previous.updated_date {
                decision.updated_date.clone()
            } else {
                None
            },
            None,
        ),
        (
            "superseded_by",
            if decision.superseded_by != previous.superseded_by {
                decision.superseded_by.clone()
            } else {
                None
            },
            None,
        ),
    ];
    let mut header = header_split.header.to_string();
    for (key, new_value, _) in metadata {
        let changed = match key {
            "id" => decision.id != previous.id,
            "title" => decision.title != previous.title,
            "date" => decision.date != previous.date,
            "status" => decision.status != previous.status,
            "updated_date" => decision.updated_date != previous.updated_date,
            "superseded_by" => decision.superseded_by != previous.superseded_by,
            _ => false,
        };
        if !changed {
            continue;
        }
        header = apply_decision_header_change(
            &header,
            key,
            new_value.as_deref(),
            newline,
            &decision.id,
        )?;
    }
    Ok(format!("{header}{body}"))
}

struct HeaderSplit<'a> {
    header: &'a str,
    body: &'a str,
    newline: &'static str,
}

fn split_header_text(source: &str) -> Result<HeaderSplit<'_>, DecisionError> {
    let bom = if source.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let bytes = source.as_bytes();
    let pos = bom;
    let first_end = bytes[pos..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|offset| pos + offset)
        .unwrap_or(bytes.len());
    let opening = source[pos..first_end].trim_end_matches('\r');
    if !opening.starts_with("---") {
        return Err(DecisionError::Validation(
            "Decision Markdown must start with a YAML frontmatter header.".to_string(),
        ));
    }
    let mut cursor = if first_end < bytes.len() {
        first_end + 1
    } else {
        first_end
    };
    while cursor <= bytes.len() {
        let line_end = bytes[cursor..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| cursor + offset)
            .unwrap_or(bytes.len());
        let line = source[cursor..line_end].trim_end_matches('\r');
        if line == "---" {
            let next = if line_end < bytes.len() {
                line_end + 1
            } else {
                line_end
            };
            let newline = if source[..next].contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            return Ok(HeaderSplit {
                header: &source[..next],
                body: &source[next..],
                newline,
            });
        }
        if line_end >= bytes.len() {
            break;
        }
        cursor = line_end + 1;
    }
    Err(DecisionError::Validation(
        "Decision frontmatter header is not closed.".to_string(),
    ))
}

/// The refusal reported when a metadata entry cannot be changed in place.
fn decision_header_change_refused(decision_id: &str, key: &str) -> DecisionError {
    DecisionError::Validation(format!(
        "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
    ))
}

fn apply_decision_header_change(
    header: &str,
    key: &str,
    value: Option<&str>,
    newline: &str,
    decision_id: &str,
) -> Result<String, DecisionError> {
    let mut lines: Vec<String> = Vec::new();
    let mut start = 0usize;
    let bytes = header.as_bytes();
    while start < bytes.len() {
        let end = bytes[start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| start + offset + 1)
            .unwrap_or(bytes.len());
        lines.push(header[start..end].to_string());
        start = end;
    }
    if lines.len() < 2 {
        return Err(DecisionError::Validation(format!(
            "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
        )));
    }
    let closing_index = lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, line)| line.trim_end_matches(['\r', '\n']) == "---")
        .map(|(index, _)| index)
        .ok_or_else(|| {
            DecisionError::Validation(format!(
                "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
            ))
        })?;
    // A YAML flow mapping keeps every key on one line: rewrite the whole header as
    // block entries, the way the reference writer does, before changing a key.
    if let Some(entries) = flow_header_entries(&lines[1..closing_index]) {
        if key == "status" {
            return Err(decision_header_change_refused(decision_id, key));
        }
        let mut block: Vec<String> = Vec::with_capacity(entries.len() + 1);
        if let Some(value) = value {
            block.push(format!("{key}: {}{}", yaml_scalar(value), newline));
        }
        for entry in &entries {
            if entry.key == key {
                continue;
            }
            block.push(format!(
                "{}: {}{}",
                entry.source_key, entry.source_value, newline
            ));
        }
        let mut rewritten: Vec<String> = vec![lines[0].clone()];
        rewritten.extend(block);
        rewritten.extend(lines[closing_index..].iter().cloned());
        return Ok(rewritten.concat());
    }
    if key == "status" {
        if let Some(entry_index) = (1..closing_index).find(|index| {
            let line = lines[*index].trim_end_matches(['\r', '\n']);
            !line.starts_with(' ')
                && !line.starts_with('\t')
                && line.trim_start().starts_with("status")
                && line.contains(':')
        }) {
            let line = lines[entry_index].trim_end_matches(['\r', '\n']);
            let trimmed = line;
            let after = trimmed.strip_prefix("status").unwrap_or("");
            let after_trim = after.trim_start_matches(' ');
            if !after_trim.starts_with(':') {
                return Err(DecisionError::Validation(format!(
                    "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
                )));
            }
            let prefix_len = line.len() - after_trim.len() + 1;
            let bytes_line = line.as_bytes();
            let mut end = prefix_len;
            while end < bytes_line.len() && (bytes_line[end] == b' ' || bytes_line[end] == b'\t') {
                end += 1;
            }
            let prefix = &line[..end];
            let mut entry_end = entry_index + 1;
            let mut saw_blank_inside = false;
            while entry_end < closing_index {
                let candidate = lines[entry_end].trim_end_matches(['\r', '\n']);
                if candidate.starts_with(' ') || candidate.starts_with('\t') {
                    entry_end += 1;
                } else if candidate.is_empty() {
                    // A blank line between indented continuation lines belongs to a block value.
                    let next_indented = lines
                        .get(entry_end + 1)
                        .map(|next| next.starts_with(' ') || next.starts_with('\t'))
                        .unwrap_or(false);
                    if next_indented {
                        saw_blank_inside = true;
                        entry_end += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            if saw_blank_inside {
                return Err(DecisionError::Validation(format!(
                    "Cannot save {decision_id}: the update would change preserved metadata or break a YAML reference. Edit the reference or its anchor in the file, then try again."
                )));
            }
            match value {
                Some(value) => {
                    let replacement = format!("{prefix}{}{newline}", yaml_scalar(value));
                    lines.splice(entry_index..entry_end, [replacement]);
                }
                None => {
                    lines.drain(entry_index..entry_end);
                }
            }
            return Ok(lines.concat());
        }
        return Err(DecisionError::Validation(format!(
            "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
        )));
    }
    // Remove any existing top-level entry for this key.
    let mut filtered: Vec<String> = vec![lines[0].clone()];
    let mut index = 1usize;
    while index < closing_index {
        let line = lines[index].trim_end_matches(['\r', '\n']);
        let matches_key = !line.starts_with(' ')
            && !line.starts_with('\t')
            && line
                .split_once(':')
                .map(|(candidate, _)| candidate.trim() == key)
                .unwrap_or(false);
        if matches_key {
            index += 1;
            while index < closing_index {
                let next = lines[index].trim_end_matches(['\r', '\n']);
                if next.starts_with(' ') || next.starts_with('\t') {
                    index += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        filtered.push(lines[index].clone());
        index += 1;
    }
    if let Some(value) = value {
        let entry = format!("{key}: {}{newline}", yaml_scalar(value));
        let mut insert_position = 1usize;
        while insert_position < filtered.len() {
            let trimmed = filtered[insert_position].trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                insert_position += 1;
            } else {
                break;
            }
        }
        filtered.insert(insert_position, entry);
    }
    for line in &lines[closing_index..] {
        filtered.push(line.clone());
    }
    Ok(filtered.concat())
}

/// Renders the versioned JSON view of one decision.
#[must_use]
pub fn render_decision_view_json(decision: &Decision) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"schemaVersion\": 1,\n");
    out.push_str("  \"kind\": \"decision-view\",\n");
    out.push_str("  \"decision\": {\n");
    out.push_str(&format!("    \"id\": {},\n", json_string(&decision.id)));
    out.push_str(&format!(
        "    \"title\": {},\n",
        json_string(&decision.title)
    ));
    out.push_str(&format!(
        "    \"status\": {},\n",
        json_string(&decision.status)
    ));
    out.push_str(&format!(
        "    \"date\": {},\n",
        json_nullable(&decision.date)
    ));
    out.push_str(&format!(
        "    \"supersededBy\": {},\n",
        json_nullable_option(decision.superseded_by.as_deref())
    ));
    if let Some(project) = decision
        .source_project
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!(
            "    \"sourceProject\": {},\n",
            json_string(project)
        ));
    }
    if let Some(source) = decision
        .source_decision_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!(
            "    \"sourceDecisionId\": {},\n",
            json_string(source)
        ));
    }
    if let Some(source) = &decision.source_question {
        out.push_str("    \"sourceQuestion\": {\n");
        out.push_str(&format!(
            "      \"taskId\": {},\n",
            json_string(&source.task_id)
        ));
        out.push_str(&format!("      \"index\": {}\n", source.index));
        out.push_str("    },\n");
    }
    out.push_str(&format!(
        "    \"updatedAt\": {},\n",
        json_nullable_option(decision.updated_date.as_deref())
    ));
    out.push_str(&format!(
        "    \"archived\": {},\n",
        if decision.archived { "true" } else { "false" }
    ));
    out.push_str(&format!(
        "    \"content\": {}\n",
        json_string(&decision.raw_content)
    ));
    out.push_str("  }\n");
    out.push_str("}\n");
    out
}

/// Renders the versioned JSON list of active decisions.
#[must_use]
pub fn render_decision_list_json(
    decisions: &[Decision],
    total_cut: Option<(usize, Option<usize>)>,
) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"schemaVersion\": 1,\n");
    out.push_str("  \"kind\": \"decision-list\",\n");
    out.push_str("  \"decisions\": [");
    for (position, decision) in decisions.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        out.push_str("\n    {\n");
        out.push_str(&format!("      \"id\": {},\n", json_string(&decision.id)));
        out.push_str(&format!(
            "      \"title\": {},\n",
            json_string(&decision.title)
        ));
        out.push_str(&format!(
            "      \"status\": {},\n",
            json_string(&decision.status)
        ));
        out.push_str(&format!(
            "      \"date\": {},\n",
            json_nullable(&decision.date)
        ));
        out.push_str(&format!(
            "      \"supersededBy\": {}",
            json_nullable_option(decision.superseded_by.as_deref())
        ));
        if let Some(project) = decision
            .source_project
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            out.push_str(&format!(
                ",\n      \"sourceProject\": {}",
                json_string(project)
            ));
        }
        if let Some(source) = decision
            .source_decision_id
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            out.push_str(&format!(
                ",\n      \"sourceDecisionId\": {}",
                json_string(source)
            ));
        }
        out.push_str("\n    }");
    }
    if !decisions.is_empty() {
        out.push_str("\n  ]");
    } else {
        out.push_str("]");
    }
    if let Some((total, next)) = total_cut {
        out.push_str(&format!(",\n  \"total\": {total}"));
        match next {
            Some(next) => out.push_str(&format!(",\n  \"nextSkip\": {next}")),
            None => out.push_str(",\n  \"nextSkip\": null"),
        }
    }
    out.push_str("\n}\n");
    out
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn json_nullable(value: &str) -> String {
    if value.is_empty() {
        "null".to_string()
    } else {
        json_string(value)
    }
}

fn json_nullable_option(value: Option<&str>) -> String {
    match value.filter(|text| !text.is_empty()) {
        Some(text) => json_string(text),
        None => "null".to_string(),
    }
}

#[cfg(test)]
mod promoted_link_tests {
    use super::*;

    fn question(decision_id: Option<&str>, promotion_id: Option<&str>) -> TaskQuestion {
        TaskQuestion {
            index: 1,
            body: "Which store?".to_string(),
            created_date: "2026-01-01T00:00:00Z".to_string(),
            author: None,
            answer: None,
            decision_id: decision_id.map(str::to_string),
            pending_decision_id: None,
            promotion_id: promotion_id.map(str::to_string),
        }
    }

    fn decision(source_task: &str, promotion_id: Option<&str>, archived: bool) -> Decision {
        Decision {
            id: "decision-1".to_string(),
            title: "Shared store".to_string(),
            date: "2026-01-02T00:00:00Z".to_string(),
            status: "accepted".to_string(),
            updated_date: None,
            superseded_by: None,
            context: String::new(),
            decision: String::new(),
            consequences: String::new(),
            alternatives: None,
            source_question: Some(SourceQuestion {
                task_id: source_task.to_string(),
                index: 1,
            }),
            source_project: None,
            source_decision_id: None,
            promotion_id: promotion_id.map(str::to_string),
            raw_content: String::new(),
            archived,
            path: format!("decision-1-{archived:?}.md"),
        }
    }

    #[test]
    fn linked_only_for_the_single_matching_promotion() {
        let question = question(Some("decision-1"), Some("promo-1"));
        let decisions = vec![decision("TASK-1", Some("promo-1"), false)];
        let linked = linked_promoted_decision(&decisions, "TASK-1", &question)
            .expect("valid promotion links");
        assert_eq!(linked.id, "decision-1");
        assert_eq!(
            validated_question_decision_links("TASK-1", &[question.clone()], &decisions)
                .get(&1)
                .map(String::as_str),
            Some("decision-1")
        );

        let reused = vec![decision("TASK-2", Some("promo-other"), false)];
        assert_eq!(
            linked_promoted_decision(&reused, "TASK-1", &question),
            Err(PromotedDecisionRejection::PromotionMismatch)
        );

        let ambiguous = vec![
            decision("TASK-1", Some("promo-1"), false),
            decision("TASK-1", Some("promo-1"), true),
        ];
        assert_eq!(
            linked_promoted_decision(&ambiguous, "TASK-1", &question),
            Err(PromotedDecisionRejection::Ambiguous)
        );
        assert!(validated_question_decision_links("TASK-1", &[question], &ambiguous).is_empty());
    }

    #[test]
    fn unpromoted_and_missing_ids_link_nothing() {
        let decisions = vec![decision("TASK-1", Some("promo-1"), false)];
        assert_eq!(
            linked_promoted_decision(&decisions, "TASK-1", &question(None, None)),
            Err(PromotedDecisionRejection::NoPromotedId)
        );
        assert_eq!(
            linked_promoted_decision(
                &decisions,
                "TASK-1",
                &question(Some("decision-9"), Some("promo-9"))
            ),
            Err(PromotedDecisionRejection::NotFound)
        );
    }
}
