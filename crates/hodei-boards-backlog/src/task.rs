//! Backlog.md task Markdown reading and normalized task model.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use crate::config::BacklogConfig;
use crate::project::ProjectContext;

/// Typed task reading failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    /// The task frontmatter opening line is not a YAML header.
    Frontmatter {
        /// Task file path.
        path: String,
        /// Explanation of the rejected opening.
        message: String,
    },
    /// A dependency entry is a mapping or nested list.
    Dependencies {
        /// Task ID or placeholder.
        task_id: String,
        /// Entry index when known.
        entry_index: Option<usize>,
    },
    /// The managed Questions & answers section is malformed.
    Questions {
        /// Explanation of the rejected section.
        message: String,
    },
    /// A filesystem operation failed while reading tasks.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Frontmatter { path, message } => {
                write!(f, "Failed to parse task {path}: {message}")
            }
            Self::Dependencies {
                task_id,
                entry_index,
            } => {
                let location = match entry_index {
                    Some(index) => format!("entry {}", index + 1),
                    None => "the field".to_string(),
                };
                write!(
                    f,
                    "Invalid dependencies in task {}: {} contains a mapping or nested list. Use a list of task IDs in the task Markdown.",
                    if task_id.is_empty() { "(missing id)" } else { task_id.as_str() },
                    location
                )
            }
            Self::Questions { message } => write!(f, "Invalid task questions: {message}"),
            Self::Io { path, message } => write!(f, "Cannot read {path}: {message}"),
        }
    }
}

impl std::error::Error for TaskError {}

/// A parsed checklist item (acceptance criterion or Definition of Done item).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistItem {
    /// 1-based display index.
    pub index: u32,
    /// Criterion text.
    pub text: String,
    /// Whether the item is checked.
    pub checked: bool,
}

/// A task read from the local working copy.
#[derive(Debug, Clone, Default)]
pub struct Task {
    /// Task identifier (for example TASK-1).
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task status as written in frontmatter.
    pub status: String,
    /// Assignees without a leading @ added.
    pub assignee: Vec<String>,
    /// Optional reporter.
    pub reporter: Option<String>,
    /// Normalized creation date.
    pub created_date: String,
    /// Normalized update date.
    pub updated_date: Option<String>,
    /// Normalized due date.
    pub due_date: Option<String>,
    /// Labels.
    pub labels: Vec<String>,
    /// Milestone identifier or title.
    pub milestone: Option<String>,
    /// Direct dependency IDs.
    pub dependencies: Vec<String>,
    /// Reference URLs or paths.
    pub references: Vec<String>,
    /// Linked documentation entries.
    pub documentation: Vec<String>,
    /// Modified files recorded on the task.
    pub modified_files: Vec<String>,
    /// Description body.
    pub description: String,
    /// Implementation plan body.
    pub implementation_plan: Option<String>,
    /// Implementation notes body.
    pub implementation_notes: Option<String>,
    /// Final summary body.
    pub final_summary: Option<String>,
    /// Parsed task comments from the managed Comments section.
    pub comments: Vec<crate::structured::TaskComment>,
    /// Parsed task questions and answers from the managed section.
    pub questions: Vec<crate::questions::TaskQuestion>,
    /// Decision IDs linked to their questions after validating the current record.
    pub question_decision_links: BTreeMap<u32, String>,
    /// Acceptance criteria checklist.
    pub acceptance_criteria_items: Vec<ChecklistItem>,
    /// Definition of Done checklist.
    pub definition_of_done_items: Vec<ChecklistItem>,
    /// Parent task ID.
    pub parent_task_id: Option<String>,
    /// Subtask IDs.
    pub subtasks: Vec<String>,
    /// Normalized priority value.
    pub priority: Option<String>,
    /// Task type value.
    pub task_type: Option<String>,
    /// Project name.
    pub project: Option<String>,
    /// Ordering ordinal.
    pub ordinal: Option<i64>,
    /// Status-change hook configured on the task.
    pub on_status_change: Option<String>,
    /// Unknown frontmatter fields preserved as raw scalar values.
    pub unknown_fields: BTreeMap<String, String>,
    /// Skips status handling when true.
    pub archived: bool,
    /// Absolute path to the task file when loaded from disk.
    pub file_path: Option<PathBuf>,
    /// Raw Markdown body without frontmatter.
    pub raw_content: String,
}

#[derive(Clone, PartialEq, Eq)]
enum ListEntry {
    Scalar(String),
    Structured,
}

enum FrontValue {
    Scalar(String),
    List(Vec<ListEntry>),
    Mapping,
    Null,
}

fn strip_bom(content: &str) -> &str {
    content.strip_prefix('\u{feff}').unwrap_or(content)
}

fn split_comment(raw: &str) -> String {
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
            '#' if previous_ws => return raw[..index].trim_end().to_string(),
            _ => previous_ws = ch.is_whitespace(),
        }
    }
    raw.trim_end().to_string()
}

fn decode_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[trimmed.len() - 1];
        if first == b'\'' && last == b'\'' {
            return trimmed[1..trimmed.len() - 1].replace("''", "'");
        }
        if first == b'"' && last == b'"' {
            if let Ok(value) = serde_json::from_str::<String>(trimmed) {
                return value;
            }
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

fn is_structured_list_item(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix('-') {
        if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
            return true;
        }
    }
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        return false;
    }
    let mut quote: Option<char> = None;
    let mut chars = trimmed.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            ':' => {
                let next = chars.peek().map(|(_, next_ch)| *next_ch);
                if next.is_none() || next == Some(' ') || next == Some('\t') {
                    return true;
                }
                let _ = index;
            }
            _ => {}
        }
    }
    false
}

fn parse_flow_items(body: &str) -> Result<Vec<ListEntry>, &'static str> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in body.chars() {
        if let Some(active) = quote {
            current.push(ch);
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
            '"' | '\'' => {
                quote = Some(ch);
                current.push(ch);
            }
            ',' => {
                if !current.trim().is_empty() {
                    items.push(if is_structured_list_item(&current) {
                        ListEntry::Structured
                    } else {
                        ListEntry::Scalar(decode_scalar(&current))
                    });
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if quote.is_some() {
        return Err("YAML Parse error: Unexpected EOF.");
    }
    if !current.trim().is_empty() {
        items.push(if is_structured_list_item(&current) {
            ListEntry::Structured
        } else {
            ListEntry::Scalar(decode_scalar(&current))
        });
    }
    Ok(items)
}

fn list_scalars(items: &[ListEntry]) -> Vec<String> {
    items
        .iter()
        .filter_map(|entry| match entry {
            ListEntry::Scalar(value) => Some(value.clone()),
            ListEntry::Structured => None,
        })
        .collect()
}

#[derive(Clone, Copy)]
struct BlockScalarHeader {
    folded: bool,
    chomping: i8,
    indent_indicator: Option<usize>,
}

fn parse_block_header(text: &str) -> Option<BlockScalarHeader> {
    let mut chars = text.chars();
    let indicator = chars.next()?;
    let folded = match indicator {
        '>' => true,
        '|' => false,
        _ => return None,
    };
    let mut chomping = 0i8;
    let mut indent_indicator = None;
    for ch in chars {
        match ch {
            '-' => {
                if chomping != 0 {
                    return None;
                }
                chomping = -1;
            }
            '+' => {
                if chomping != 0 {
                    return None;
                }
                chomping = 1;
            }
            digit if digit.is_ascii_digit() && digit != '0' => {
                if indent_indicator.is_some() {
                    return None;
                }
                indent_indicator = Some(digit as usize - '0' as usize);
            }
            _ => return None,
        }
    }
    Some(BlockScalarHeader {
        folded,
        chomping,
        indent_indicator,
    })
}

fn fold_block_lines(lines: &[String]) -> String {
    let mut output = String::new();
    let mut pending_empty = 0usize;
    let mut previous_more_indented = false;
    let mut has_content = false;
    for line in lines {
        if line.trim().is_empty() {
            pending_empty += 1;
            continue;
        }
        let more_indented = line.starts_with(' ') || line.starts_with('\t');
        if has_content {
            if pending_empty > 0 {
                for _ in 0..pending_empty {
                    output.push('\n');
                }
            } else if more_indented || previous_more_indented {
                output.push('\n');
            } else {
                output.push(' ');
            }
        } else if pending_empty > 0 {
            for _ in 0..pending_empty {
                output.push('\n');
            }
        }
        output.push_str(line);
        pending_empty = 0;
        previous_more_indented = more_indented;
        has_content = true;
    }
    output
}

fn apply_block_chomping(mut text: String, chomping: i8) -> String {
    if chomping < 0 || text.is_empty() {
        return text;
    }
    text.push('\n');
    text
}

fn read_block_scalar(
    lines: &[&str],
    index: usize,
    header_indent: usize,
    header: BlockScalarHeader,
) -> (String, usize) {
    let mut raw_content: Vec<&str> = Vec::new();
    let mut cursor = index + 1;
    let mut last_nonblank = index;
    let mut base_indent = header.indent_indicator.map(|n| header_indent + n);
    while cursor < lines.len() {
        let line = lines[cursor];
        if line.trim().is_empty() {
            raw_content.push(line);
            cursor += 1;
            continue;
        }
        let line_indent = line.len() - line.trim_start().len();
        if line_indent <= header_indent {
            break;
        }
        if base_indent.is_none() {
            base_indent = Some(line_indent);
        }
        raw_content.push(line);
        last_nonblank = cursor;
        cursor += 1;
    }
    while raw_content
        .last()
        .is_some_and(|line| line.trim().is_empty())
    {
        raw_content.pop();
    }
    let base = base_indent.unwrap_or(header_indent + 1);
    let stripped: Vec<String> = raw_content
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else if line.len() > base {
                line[base..].to_string()
            } else {
                line.trim_start().to_string()
            }
        })
        .collect();
    let text = if header.folded {
        fold_block_lines(&stripped)
    } else {
        stripped.join("\n")
    };
    (apply_block_chomping(text, header.chomping), last_nonblank)
}

fn normalize_opening(content: &str) -> Result<String, String> {
    const MESSAGE: &str =
        "Markdown frontmatter must use YAML. Use a plain --- opening line and YAML fields.";
    let stripped = strip_bom(content);
    if stripped.starts_with("---\n") || stripped.starts_with("---\r\n") {
        return Ok(stripped.to_string());
    }
    if stripped.starts_with("---") && !stripped.starts_with("----") {
        let line_end = stripped.find('\n').unwrap_or(stripped.len());
        let label = stripped[3..line_end]
            .trim_end_matches('\r')
            .trim()
            .to_lowercase();
        if !label.is_empty() && label != "yaml" && label != "yml" {
            return Err(MESSAGE.to_string());
        }
        if line_end >= stripped.len() {
            return Ok("---".to_string());
        }
        return Ok(format!("---\n{}", &stripped[line_end + 1..]));
    }
    Ok(stripped.to_string())
}

struct Frontmatter {
    values: BTreeMap<String, FrontValue>,
    body: String,
}

fn parse_frontmatter(content: &str) -> Result<Frontmatter, String> {
    let normalized = normalize_opening(content)?;
    let normalized = normalized.replace("\r\n", "\n");
    if !normalized.starts_with("---") || normalized.as_bytes().get(3) == Some(&b'-') {
        return Ok(Frontmatter {
            values: BTreeMap::new(),
            body: normalized.trim().to_string(),
        });
    }
    let after_open = &normalized[3..];
    let (matter, body) = match after_open.find("\n---") {
        Some(close_index) => {
            let matter = &after_open[..close_index];
            let mut rest = &after_open[close_index + 4..];
            if let Some(stripped) = rest.strip_prefix('\r') {
                rest = stripped;
            }
            if let Some(stripped) = rest.strip_prefix('\n') {
                rest = stripped;
            }
            (matter, rest.trim())
        }
        None => (after_open, ""),
    };
    let has_content = matter.split('\n').any(|line| {
        let trimmed = line.trim();
        !trimmed.is_empty() && !trimmed.starts_with('#')
    });
    if !has_content {
        return Ok(Frontmatter {
            values: BTreeMap::new(),
            body: body.to_string(),
        });
    }
    let header_lines: Vec<&str> = matter.split('\n').collect();
    let mut values: BTreeMap<String, FrontValue> = BTreeMap::new();
    let mut index = 0;
    while index < header_lines.len() {
        let line = header_lines[index];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            index += 1;
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent > 0 {
            index += 1;
            continue;
        }
        let Some(colon) = line.find(':') else {
            return Err("YAML Parse error: Unexpected token.".to_string());
        };
        let key = decode_scalar(&line[..colon]);
        let raw_rest = line[colon + 1..].trim_start();
        let clean_rest = split_comment(raw_rest);
        let value_trimmed = clean_rest.trim();
        if value_trimmed.starts_with('[') {
            let mut combined = value_trimmed.to_string();
            let mut closed = value_trimmed.ends_with(']');
            let mut lookahead = index + 1;
            while !closed && lookahead < header_lines.len() {
                let next_line = header_lines[lookahead];
                let next_indent = next_line.len() - next_line.trim_start().len();
                let segment = split_comment(next_line.trim());
                let segment_trimmed = segment.trim();
                if next_indent == 0
                    && !segment_trimmed.is_empty()
                    && !segment_trimmed.starts_with(']')
                {
                    break;
                }
                combined.push_str(segment_trimmed);
                if segment_trimmed.ends_with(']') {
                    closed = true;
                    index = lookahead;
                    break;
                }
                lookahead += 1;
            }
            if !closed {
                return Err("YAML Parse error: Unexpected token.".to_string());
            }
            let open = combined.find('[').unwrap_or(0);
            let close = combined.rfind(']').unwrap_or(combined.len());
            if close <= open {
                return Err("YAML Parse error: Unexpected token.".to_string());
            }
            let items = parse_flow_items(&combined[open + 1..close])?;
            values.insert(key, FrontValue::List(items));
        } else if value_trimmed.is_empty() {
            let mut items = Vec::new();
            let mut lookahead = index + 1;
            let mut consumed_until = index;
            let mut mapping_field = false;
            while lookahead < header_lines.len() {
                let candidate = header_lines[lookahead];
                let candidate_trimmed = candidate.trim();
                if candidate_trimmed.is_empty() || candidate_trimmed.starts_with('#') {
                    lookahead += 1;
                    continue;
                }
                let candidate_indent = candidate.len() - candidate.trim_start().len();
                let is_sequence_item = candidate_trimmed.strip_prefix('-').is_some_and(|rest| {
                    rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')
                });
                if candidate_indent == 0 && !is_sequence_item {
                    break;
                }
                if let Some(item) = candidate_trimmed.strip_prefix('-') {
                    if !(item.is_empty() || item.starts_with(' ') || item.starts_with('\t')) {
                        break;
                    }
                    let item_clean = split_comment(item);
                    let item_trimmed = item_clean.trim();
                    if let Some(header) = parse_block_header(item_trimmed) {
                        let (text, block_end) =
                            read_block_scalar(&header_lines, lookahead, candidate_indent, header);
                        items.push(ListEntry::Scalar(text));
                        consumed_until = block_end;
                        lookahead = block_end + 1;
                    } else if is_structured_list_item(item_trimmed) {
                        items.push(ListEntry::Structured);
                        consumed_until = lookahead;
                        lookahead += 1;
                    } else {
                        items.push(ListEntry::Scalar(decode_scalar(item_trimmed)));
                        consumed_until = lookahead;
                        lookahead += 1;
                    }
                } else {
                    mapping_field = true;
                    break;
                }
            }
            if mapping_field && items.is_empty() {
                values.insert(key, FrontValue::Mapping);
            } else if consumed_until > index {
                index = consumed_until;
                values.insert(key, FrontValue::List(items));
            } else {
                values.insert(key, FrontValue::Null);
            }
        } else if value_trimmed.starts_with('{') {
            values.insert(key, FrontValue::Mapping);
        } else if let Some(header) = parse_block_header(value_trimmed) {
            let (text, consumed_until) = read_block_scalar(&header_lines, index, indent, header);
            index = consumed_until;
            values.insert(key, FrontValue::Scalar(text));
        } else {
            values.insert(key, FrontValue::Scalar(decode_scalar(value_trimmed)));
        }
        index += 1;
    }
    Ok(Frontmatter {
        values,
        body: body.to_string(),
    })
}

fn scalar_of(values: &BTreeMap<String, FrontValue>, key: &str) -> Option<String> {
    match values.get(key) {
        Some(FrontValue::Scalar(value)) => Some(value.clone()),
        Some(FrontValue::Null) => None,
        _ => None,
    }
}

fn list_of(values: &BTreeMap<String, FrontValue>, key: &str) -> Vec<String> {
    match values.get(key) {
        Some(FrontValue::List(items)) => list_scalars(items),
        _ => Vec::new(),
    }
}

fn is_date_only(value: &str, pattern: &[usize]) -> Option<Vec<String>> {
    let parts: Vec<&str> = value.split(['-', '/', '.']).collect();
    if parts.len() != pattern.len() {
        return None;
    }
    for (part, width) in parts.iter().zip(pattern.iter()) {
        if part.len() != *width || !part.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
    }
    Some(parts.into_iter().map(str::to_string).collect())
}

/// Validates and normalizes a user-supplied due date for HTTP and CLI input.
///
/// Returns the calendar day (`YYYY-MM-DD`) or the contract error message when
/// the value is not a string-shaped date with a real calendar day.
///
/// # Errors
///
/// Returns the validation message used by the browser server and CLI when the
/// value cannot be normalized.
pub fn normalize_due_date(value: &str) -> Result<String, String> {
    normalize_due_date_value(value).ok_or_else(|| {
        "Due date must be a date in YYYY-MM-DD format (for example, 2026-08-10).".to_string()
    })
}

/// Normalizes a due date source value to its day (YYYY-MM-DD).
///
/// The pinned implementation accepts an optional trailing time and offset in
/// stored records but keeps only the calendar day; values that do not match the
/// accepted shape or a real calendar day return None.
#[must_use]
pub(crate) fn normalize_due_date_value(value: &str) -> Option<String> {
    let input = value
        .trim()
        .trim_matches(|ch| ch == '\'' || ch == '"')
        .trim();
    if input.is_empty() {
        return None;
    }
    let bytes = input.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i32 = input.get(0..4)?.parse().ok()?;
    let month: u32 = input.get(5..7)?.parse().ok()?;
    let day: u32 = input.get(8..10)?.parse().ok()?;
    if !input[..4].chars().all(|ch| ch.is_ascii_digit())
        || !input[5..7].chars().all(|ch| ch.is_ascii_digit())
        || !input[8..10].chars().all(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    if !(1..=12).contains(&month) {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    if day == 0 || day > max_day {
        return None;
    }
    if input.len() > 10 {
        let rest = &input[10..];
        let separation = rest.as_bytes().first().copied()?;
        if separation != b'T' && separation != b' ' {
            return None;
        }
        let time_and_zone = &rest[1..];
        let (time, zone) = match time_and_zone.find(['Z', 'z', '+', '-']) {
            Some(index) => (&time_and_zone[..index], Some(&time_and_zone[index..])),
            None => (time_and_zone, None),
        };
        let parts: Vec<&str> = time.split(':').collect();
        if parts.len() < 2 || parts.len() > 3 {
            return None;
        }
        if parts[0].len() != 2
            || parts[1].len() != 2
            || !parts[0].chars().all(|ch| ch.is_ascii_digit())
            || !parts[1].chars().all(|ch| ch.is_ascii_digit())
        {
            return None;
        }
        let hours: u32 = parts[0].parse().ok()?;
        let minutes: u32 = parts[1].parse().ok()?;
        if hours > 23 || minutes > 59 {
            return None;
        }
        if let Some(seconds) = parts.get(2) {
            let (digits, fraction) = match seconds.split_once('.') {
                Some((digits, fraction)) => (digits, Some(fraction)),
                None => (*seconds, None),
            };
            if digits.len() != 2 || !digits.chars().all(|ch| ch.is_ascii_digit()) {
                return None;
            }
            let seconds_value: u32 = digits.parse().ok()?;
            if seconds_value > 59 {
                return None;
            }
            if let Some(fraction) = fraction {
                if fraction.is_empty()
                    || fraction.len() > 9
                    || !fraction.chars().all(|ch| ch.is_ascii_digit())
                {
                    return None;
                }
            }
        }
        if let Some(zone) = zone {
            let lower = zone.to_lowercase();
            if lower == "z" {
                // UTC marker accepted as-is.
            } else {
                let sign = zone.as_bytes()[0] as char;
                if sign != '+' && sign != '-' {
                    return None;
                }
                let offset = &zone[1..];
                let (hours_text, minutes_text) = if let Some((h, m)) = offset.split_once(':') {
                    (h, Some(m))
                } else if offset.len() == 4 {
                    (&offset[..2], Some(&offset[2..]))
                } else {
                    (offset, None)
                };
                if hours_text.len() != 2 || !hours_text.chars().all(|ch| ch.is_ascii_digit()) {
                    return None;
                }
                let offset_hours: u32 = hours_text.parse().ok()?;
                if offset_hours > 14 {
                    return None;
                }
                if let Some(minutes_text) = minutes_text {
                    if minutes_text.len() != 2
                        || !minutes_text.chars().all(|ch| ch.is_ascii_digit())
                    {
                        return None;
                    }
                    let offset_minutes: u32 = minutes_text.parse().ok()?;
                    if offset_minutes > 59 || (offset_hours == 14 && offset_minutes != 0) {
                        return None;
                    }
                }
            }
        }
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

fn normalize_date(value: Option<&str>) -> String {
    let Some(raw) = value else {
        return String::new();
    };
    let trimmed = raw.trim().trim_matches(|c| c == '\'' || c == '"').trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(parts) = is_date_only(trimmed, &[4, 2, 2]) {
        return format!("{}-{}-{}", parts[0], parts[1], parts[2]);
    }
    if let Some(parts) = is_date_only(trimmed, &[2, 2, 2]) {
        return format!("20{}-{}-{}", parts[2], parts[1], parts[0]);
    }
    trimmed.to_string()
}

fn normalize_priority(value: Option<&str>) -> Option<String> {
    let normalized = value
        .unwrap_or("")
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn extract_marked_or_section(body: &str, title: &str, marker: &str) -> Option<String> {
    let lines: Vec<&str> = body.split('\n').collect();
    let mut section_lines: Vec<&str> = Vec::new();
    let mut in_section = false;
    for line in &lines {
        if let Some(rest) = line.strip_prefix("## ") {
            let heading = rest.trim();
            if in_section {
                break;
            }
            if heading == title {
                in_section = true;
                continue;
            }
        } else if line.starts_with("# ") && in_section {
            break;
        }
        if in_section {
            section_lines.push(line);
        }
    }
    if !in_section {
        return None;
    }
    let begin = format!("<!-- SECTION:{marker}:BEGIN -->");
    let end = format!("<!-- SECTION:{marker}:END -->");
    let begin_index = section_lines.iter().position(|line| line.trim() == begin);
    if let Some(begin_index) = begin_index {
        let end_index = section_lines
            .iter()
            .skip(begin_index + 1)
            .position(|line| line.trim() == end)
            .map(|offset| begin_index + 1 + offset)
            .unwrap_or(section_lines.len());
        let content = section_lines[begin_index + 1..end_index].join("\n");
        let trimmed = content.trim();
        return Some(trimmed.to_string());
    }
    Some(section_lines.join("\n").trim().to_string())
}

fn extract_section_any(body: &str, titles: &[&str], marker: &str) -> Option<String> {
    for title in titles {
        if let Some(content) = extract_marked_or_section(body, title, marker) {
            return Some(content);
        }
    }
    None
}

fn strip_checklist_number(text: &str) -> &str {
    let Some(rest) = text.strip_prefix('#') else {
        return text;
    };
    let digits_len = rest.chars().take_while(char::is_ascii_digit).count();
    if digits_len == 0 {
        return text;
    }
    match rest[digits_len..].strip_prefix(' ') {
        Some(after) => after,
        None => text,
    }
}

fn parse_checklist_line(line: &str, marked: bool) -> Option<(bool, String)> {
    let (checked, rest) = if let Some(rest) = line.strip_prefix("- [ ] ") {
        (false, rest)
    } else if let Some(rest) = line.strip_prefix("- [x] ") {
        (true, rest)
    } else {
        return None;
    };
    let text = if marked {
        strip_checklist_number(rest)
    } else {
        rest
    };
    if text.is_empty() {
        return None;
    }
    Some((checked, text.to_string()))
}

fn parse_checklist(body: &str, titles: &[&str], marker: &str) -> Vec<ChecklistItem> {
    let begin = format!("<!-- {marker}:BEGIN -->");
    let end = format!("<!-- {marker}:END -->");
    let lines: Vec<&str> = body.split('\n').collect();
    let mut items = Vec::new();
    let mut line_index = 0usize;
    while line_index < lines.len() {
        let line = lines[line_index];
        let Some(rest) = line.strip_prefix("## ") else {
            line_index += 1;
            continue;
        };
        let heading = rest.trim();
        if !titles.iter().any(|title| *title == heading) {
            line_index += 1;
            continue;
        }
        let section_start = line_index + 1;
        let mut section_end = section_start;
        while section_end < lines.len() && !lines[section_end].starts_with("## ") {
            section_end += 1;
        }
        let section_lines = &lines[section_start..section_end];
        let mut bodies: Vec<Vec<&str>> = Vec::new();
        let mut cursor = 0usize;
        while cursor < section_lines.len() {
            if section_lines[cursor].trim() == begin {
                let mut close = cursor + 1;
                while close < section_lines.len() && section_lines[close].trim() != end {
                    close += 1;
                }
                if close < section_lines.len() {
                    bodies.push(section_lines[cursor + 1..close].to_vec());
                    cursor = close + 1;
                    continue;
                }
            }
            cursor += 1;
        }
        let marked = !bodies.is_empty();
        let parse_lines: Vec<&str> = if marked {
            bodies.into_iter().flatten().collect()
        } else {
            section_lines.to_vec()
        };
        for entry in parse_lines {
            let Some((checked, text)) = parse_checklist_line(entry, marked) else {
                continue;
            };
            items.push(ChecklistItem {
                index: items.len() as u32 + 1,
                text,
                checked,
            });
        }
        line_index = section_end;
    }
    items
}

/// Parses a task Markdown file, including CRLF line endings, legacy date
/// formats and unknown frontmatter fields.
pub fn parse_task(content: &str, path: Option<&Path>) -> Result<Task, TaskError> {
    let parsed = parse_frontmatter(content).map_err(|message| TaskError::Frontmatter {
        path: path.map(|p| p.display().to_string()).unwrap_or_default(),
        message,
    })?;
    let values = parsed.values;
    let raw_id = scalar_of(&values, "id").unwrap_or_default();
    let dependencies = match values.get("dependencies") {
        Some(FrontValue::List(items)) => {
            if let Some(index) = items
                .iter()
                .position(|entry| matches!(entry, ListEntry::Structured))
            {
                return Err(TaskError::Dependencies {
                    task_id: raw_id,
                    entry_index: Some(index),
                });
            }
            list_scalars(items)
        }
        Some(FrontValue::Mapping) => {
            return Err(TaskError::Dependencies {
                task_id: raw_id,
                entry_index: None,
            });
        }
        _ => Vec::new(),
    };
    let id = normalize_task_id(&raw_id);
    let body = parsed.body;
    use crate::structured::{
        get_structured_sections, parse_all_checklist_items, parse_comments, ChecklistKind,
    };
    let sections = get_structured_sections(&body);
    let description = sections.description.unwrap_or_default();
    let implementation_plan = sections
        .implementation_plan
        .filter(|text| !text.trim().is_empty());
    let implementation_notes = sections
        .implementation_notes
        .filter(|text| !text.trim().is_empty());
    let final_summary = sections
        .final_summary
        .filter(|text| !text.trim().is_empty());
    let acceptance_criteria_items =
        parse_all_checklist_items(&body, ChecklistKind::AcceptanceCriteria);
    let definition_of_done_items =
        parse_all_checklist_items(&body, ChecklistKind::DefinitionOfDone);
    let comments = parse_comments(&body);
    let questions = crate::questions::parse_questions(&body)
        .map_err(|message| TaskError::Questions { message })?;
    let assignee = match values.get("assignee") {
        Some(FrontValue::List(items)) => list_scalars(items),
        Some(FrontValue::Scalar(value)) if !value.is_empty() => vec![value.clone()],
        _ => Vec::new(),
    };
    let mut unknown_fields = BTreeMap::new();
    let known = [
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
    for (key, value) in &values {
        if known.contains(&key.as_str()) {
            continue;
        }
        let rendered = match value {
            FrontValue::Scalar(text) => text.clone(),
            FrontValue::List(items) => format!("[{}]", list_scalars(items).join(", ")),
            FrontValue::Mapping => "{}".to_string(),
            FrontValue::Null => String::new(),
        };
        unknown_fields.insert(key.clone(), rendered);
    }
    let ordinal = scalar_of(&values, "ordinal").and_then(|text| text.trim().parse::<i64>().ok());
    let task_type = scalar_of(&values, "type").filter(|value| !value.is_empty());
    let project = scalar_of(&values, "project").filter(|value| !value.is_empty());
    let reporter = scalar_of(&values, "reporter").filter(|value| !value.is_empty());
    let milestone = scalar_of(&values, "milestone").filter(|value| !value.is_empty());
    let parent_task_id = scalar_of(&values, "parent_task_id")
        .filter(|value| !value.is_empty())
        .map(|value| normalize_task_id(&value));
    let on_status_change = scalar_of(&values, "onStatusChange").filter(|value| !value.is_empty());
    let created_date = normalize_date(scalar_of(&values, "created_date").as_deref());
    let updated_date = scalar_of(&values, "updated_date")
        .map(|value| normalize_date(Some(value.as_str())))
        .filter(|value| !value.is_empty());
    let due_date = scalar_of(&values, "due_date").and_then(|value| {
        if let Some(day) = normalize_due_date_value(value.as_str()) {
            return Some(day);
        }
        let fallback = normalize_date(Some(value.as_str()));
        if fallback.is_empty() {
            None
        } else {
            Some(fallback)
        }
    });
    let subtasks = match values.get("subtasks") {
        Some(FrontValue::List(items)) => list_scalars(items),
        _ => Vec::new(),
    };
    let priority = normalize_priority(scalar_of(&values, "priority").as_deref());
    Ok(Task {
        id,
        title: scalar_of(&values, "title").unwrap_or_default(),
        status: scalar_of(&values, "status").unwrap_or_default(),
        assignee,
        reporter,
        created_date,
        updated_date,
        due_date,
        labels: list_of(&values, "labels"),
        milestone,
        dependencies,
        references: list_of(&values, "references"),
        documentation: list_of(&values, "documentation"),
        modified_files: list_of(&values, "modified_files"),
        description,
        implementation_plan,
        implementation_notes,
        final_summary,
        comments,
        questions,
        question_decision_links: BTreeMap::new(),
        acceptance_criteria_items,
        definition_of_done_items,
        parent_task_id,
        subtasks,
        priority,
        task_type,
        project,
        ordinal,
        on_status_change,
        unknown_fields,
        archived: false,
        file_path: path.map(Path::to_path_buf),
        raw_content: body,
    })
}

/// Env-gated phase timing for the HDB-21 performance report. Disabled by
/// default: with `HDB21_TIMING` unset (or `0`) no timer runs and no output is
/// produced, so the shipped binary behaves exactly as before.
static PERF_TIMING: OnceLock<bool> = OnceLock::new();
static PERF_READ_NS: AtomicU64 = AtomicU64::new(0);
static PERF_PARSE_NS: AtomicU64 = AtomicU64::new(0);

/// Whether diagnostic phase timing (`HDB21_TIMING=1`) is enabled.
#[must_use]
pub fn perf_timing_enabled() -> bool {
    *PERF_TIMING.get_or_init(|| {
        std::env::var("HDB21_TIMING").is_ok_and(|value| value != "0" && !value.is_empty())
    })
}

/// Accumulated `(read_ms, parse_ms)` of task directory loads in this process.
#[must_use]
pub fn perf_load_split_ms() -> (f64, f64) {
    (
        PERF_READ_NS.load(Ordering::Relaxed) as f64 / 1e6,
        PERF_PARSE_NS.load(Ordering::Relaxed) as f64 / 1e6,
    )
}

fn perf_add(slot: &AtomicU64, start: Instant) {
    slot.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// Outcome of reading one task file, aligned with the sorted entry order.
enum TaskReadOutcome {
    Loaded(Task),
    /// Parse failure the sequential reader silently skips.
    Skip,
    Io(TaskError),
}

fn read_one_task(path: &Path) -> TaskReadOutcome {
    let timing = perf_timing_enabled();
    let read_start = timing.then(Instant::now);
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            if let Some(start) = read_start {
                perf_add(&PERF_READ_NS, start);
            }
            return TaskReadOutcome::Io(TaskError::Io {
                path: path.display().to_string(),
                message: error.to_string(),
            });
        }
    };
    if let Some(start) = read_start {
        perf_add(&PERF_READ_NS, start);
    }
    let parse_start = timing.then(Instant::now);
    let parsed = parse_task(&content, Some(path));
    if let Some(start) = parse_start {
        perf_add(&PERF_PARSE_NS, start);
    }
    match parsed {
        Ok(task) => TaskReadOutcome::Loaded(task),
        Err(TaskError::Io { .. }) => TaskReadOutcome::Io(TaskError::Io {
            path: path.display().to_string(),
            message: "failed to read task".to_string(),
        }),
        Err(_) => TaskReadOutcome::Skip,
    }
}

/// Reads every entry, preserving sorted order. Large directories fan out to
/// scoped workers capped at 8 and at the affinity-aware parallelism of the
/// process (so a 4-CPU pin yields at most 4 workers); small directories stay
/// sequential. Worker count never changes results: chunks are contiguous
/// slices of the sorted entries and outcomes are merged in entry order.
fn read_task_entries(entries: &[PathBuf]) -> Vec<TaskReadOutcome> {
    const MAX_WORKERS: usize = 8;
    const PARALLEL_MIN_ENTRIES: usize = 64;
    let workers = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(MAX_WORKERS);
    if workers <= 1 || entries.len() < PARALLEL_MIN_ENTRIES {
        return entries.iter().map(|path| read_one_task(path)).collect();
    }
    let chunk_size = entries.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = entries
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|path| read_one_task(path))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut outcomes = Vec::with_capacity(entries.len());
        for handle in handles {
            let mut part = handle.join().expect("task reader worker panicked");
            outcomes.append(&mut part);
        }
        outcomes
    })
}

fn read_task_dir(directory: &Path, archived: bool) -> Result<Vec<Task>, TaskError> {
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(directory)
        .map_err(|error| TaskError::Io {
            path: directory.display().to_string(),
            message: error.to_string(),
        })?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    entries.sort();
    let mut tasks = Vec::new();
    for outcome in read_task_entries(&entries) {
        match outcome {
            TaskReadOutcome::Loaded(mut task) => {
                task.archived = archived;
                tasks.push(task);
            }
            TaskReadOutcome::Skip => {}
            TaskReadOutcome::Io(error) => return Err(error),
        }
    }
    tasks.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    Ok(tasks)
}

/// Loads active tasks from the project's tasks directory.
pub fn load_tasks(project: &ProjectContext) -> Result<Vec<Task>, TaskError> {
    read_task_dir(&project.tasks_dir(), false)
}

/// Loads archived tasks from archive/tasks and legacy completed directories.
pub fn load_archived_tasks(project: &ProjectContext) -> Result<Vec<Task>, TaskError> {
    let mut tasks = read_task_dir(&project.archived_tasks_dir(), true)?;
    let legacy = project.backlog_path.join("completed");
    tasks.extend(read_task_dir(&legacy, true)?);
    Ok(tasks)
}

/// Loads all tasks visible for lookup (active first, then archived).
pub fn load_all_tasks(project: &ProjectContext) -> Result<Vec<Task>, TaskError> {
    let mut tasks = load_tasks(project)?;
    tasks.extend(load_archived_tasks(project)?);
    Ok(tasks)
}

fn extract_prefix(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    let dash = trimmed.find('-')?;
    let prefix = &trimmed[..dash];
    if !prefix.is_empty() && prefix.chars().all(|ch| ch.is_ascii_alphabetic()) {
        Some(prefix)
    } else {
        None
    }
}

fn canonical_segment(segment: &str) -> String {
    let trimmed = segment.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn numeric_task_body(value: &str, prefix: Option<&str>) -> Option<String> {
    let trimmed = value.trim();
    let candidate = match prefix {
        Some(prefix) => {
            let prefix_dash = format!("{prefix}-");
            if trimmed.len() > prefix_dash.len()
                && trimmed[..prefix_dash.len()].eq_ignore_ascii_case(&prefix_dash)
            {
                &trimmed[prefix_dash.len()..]
            } else {
                trimmed
            }
        }
        None => trimmed,
    };
    if candidate.is_empty() {
        return None;
    }
    let segments: Vec<&str> = candidate.split('.').collect();
    if segments
        .iter()
        .all(|segment| !segment.is_empty() && segment.chars().all(|ch| ch.is_ascii_digit()))
    {
        Some(segments.join("."))
    } else {
        None
    }
}

/// Compares two task IDs with the oracle's prefix and numeric-segment rules.
#[must_use]
pub fn task_ids_equal(left: &str, right: &str, default_prefix: &str) -> bool {
    let left_prefix = extract_prefix(left);
    let right_prefix = extract_prefix(right);
    let effective_prefix = left_prefix.or(right_prefix).unwrap_or(default_prefix);
    let left_body = numeric_task_body(left, Some(effective_prefix))
        .or_else(|| numeric_task_body(left, left_prefix));
    let right_body = numeric_task_body(right, Some(effective_prefix))
        .or_else(|| numeric_task_body(right, right_prefix));
    if let (Some(left_body), Some(right_body)) = (left_body, right_body) {
        let left_segments: Vec<String> = left_body.split('.').map(canonical_segment).collect();
        let right_segments: Vec<String> = right_body.split('.').map(canonical_segment).collect();
        if left_segments.len() == right_segments.len() && left_segments == right_segments {
            return true;
        }
        if left_prefix.is_some() && right_prefix.is_some() {
            return false;
        }
    }
    let left_norm = if extract_prefix(left).is_some() {
        left.trim().to_uppercase()
    } else {
        format!("{}-{}", default_prefix.to_uppercase(), left.trim()).to_uppercase()
    };
    let right_norm = if extract_prefix(right).is_some() {
        right.trim().to_uppercase()
    } else {
        format!("{}-{}", default_prefix.to_uppercase(), right.trim()).to_uppercase()
    };
    left_norm == right_norm
}

/// Extracts an arbitrary alphabetic prefix from a task ID, lowercased.
#[must_use]
pub fn extract_any_prefix(id: &str) -> Option<String> {
    let trimmed = id.trim();
    let dash = trimmed.find('-')?;
    let prefix = &trimmed[..dash];
    if !prefix.is_empty() && prefix.chars().all(|ch| ch.is_ascii_alphabetic()) {
        Some(prefix.to_ascii_lowercase())
    } else {
        None
    }
}

fn normalize_task_id(id: &str) -> String {
    let prefix = extract_any_prefix(id).unwrap_or_else(|| "task".to_string());
    normalize_id(id, &prefix)
}

fn normalize_id(id: &str, prefix: &str) -> String {
    let trimmed = id.trim();
    let upper_prefix = prefix.to_uppercase();
    let prefix_dash = format!("{prefix}-");
    let body = if trimmed.len() > prefix_dash.len()
        && trimmed.is_char_boundary(prefix_dash.len())
        && trimmed[..prefix_dash.len()].eq_ignore_ascii_case(&prefix_dash)
    {
        &trimmed[prefix_dash.len()..]
    } else {
        trimmed
    };
    format!("{upper_prefix}-{}", body.to_uppercase())
}

fn extract_task_body(value: &str, prefix: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let prefix_dash = format!("{prefix}-");
    let candidate = if trimmed.len() > prefix_dash.len()
        && trimmed.is_char_boundary(prefix_dash.len())
        && trimmed[..prefix_dash.len()].eq_ignore_ascii_case(&prefix_dash)
    {
        &trimmed[prefix_dash.len()..]
    } else {
        trimmed
    };
    let parts: Vec<&str> = candidate.split('.').collect();
    if parts
        .iter()
        .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()))
    {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// Returns the stable canonical identity used to group task IDs without numeric coercion.
#[must_use]
pub fn canonical_task_id(task_id: &str, prefix: &str) -> String {
    let trimmed = task_id.trim();
    let inferred_prefix = extract_any_prefix(trimmed);
    let effective_prefix = inferred_prefix.unwrap_or_else(|| prefix.to_string());
    if let Some(body) = extract_task_body(trimmed, &effective_prefix) {
        let canonical = body
            .split('.')
            .map(|segment| {
                let trimmed_segment = segment.trim_start_matches('0');
                if trimmed_segment.is_empty() {
                    "0".to_string()
                } else {
                    trimmed_segment.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(".");
        return format!("{}-{canonical}", effective_prefix.to_uppercase());
    }
    normalize_id(trimmed, &effective_prefix).to_uppercase()
}

/// Resolves a task lookup against a task corpus.
#[must_use]
pub fn resolve_task<'a>(
    tasks: &'a [Task],
    input: &str,
    config: &BacklogConfig,
) -> Option<&'a Task> {
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    tasks
        .iter()
        .find(|task| task_ids_equal(input, &task.id, &prefix))
}

/// Resolves a task for an explicit view lookup like the oracle.
///
/// Valid tasks are matched by identity first. When no loaded task matches,
/// the active task files are matched by filename identity and parsed only to
/// report structured dependency errors; other damaged files yield no match.
pub fn resolve_task_for_view(
    project: &ProjectContext,
    tasks: &[Task],
    input: &str,
) -> Result<Option<Task>, TaskError> {
    if let Some(task) = resolve_task(tasks, input, &project.config) {
        return Ok(Some(task.clone()));
    }
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let directory = project.tasks_dir();
    if !directory.is_dir() {
        return Ok(None);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(&directory)
        .map_err(|error| TaskError::Io {
            path: directory.display().to_string(),
            message: error.to_string(),
        })?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    entries.sort();
    for path in entries {
        let Some(file_id) = task_id_from_filename(&path) else {
            continue;
        };
        if !task_ids_equal(input, &file_id, &prefix) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        match parse_task(&content, Some(&path)) {
            Ok(_) => return Ok(None),
            Err(error @ TaskError::Dependencies { .. }) => return Err(error),
            Err(_) => return Ok(None),
        }
    }
    Ok(None)
}

fn task_id_from_filename(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".md").unwrap_or(name);
    let separator = stem.find(" - ")?;
    let id_part = &stem[..separator];
    let (prefix, body) = id_part.split_once('-')?;
    if prefix.is_empty() || !prefix.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    if body.is_empty()
        || !body
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
        || !body
            .chars()
            .last()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
    {
        return None;
    }
    let mut previous_separator = false;
    for ch in body.chars() {
        if ch.is_ascii_alphanumeric() {
            previous_separator = false;
        } else if matches!(ch, '.' | '_' | '-') {
            if previous_separator {
                return None;
            }
            previous_separator = true;
        } else {
            return None;
        }
    }
    Some(normalize_task_id(id_part))
}

/// Readiness verdict derived from dependencies and configured statuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskReadiness {
    /// Work can start now.
    pub is_ready: bool,
    /// At least one dependency is unfinished or unresolved.
    pub is_blocked: bool,
    /// Resolved dependencies not yet finished.
    pub blocking_dependencies: Vec<String>,
    /// Dependency IDs that did not resolve exactly once.
    pub missing_dependencies: Vec<String>,
}

/// Terminal status is the last configured status.
#[must_use]
pub fn terminal_status(config: &BacklogConfig) -> Option<&str> {
    config
        .statuses
        .last()
        .map(String::as_str)
        .filter(|status| !status.trim().is_empty())
}

/// Initial status is the first configured status.
#[must_use]
pub fn initial_status(config: &BacklogConfig) -> Option<&str> {
    config
        .statuses
        .first()
        .map(String::as_str)
        .filter(|status| !status.trim().is_empty())
}

fn status_equals(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

/// Whether a task status equals the configured terminal status.
#[must_use]
pub fn is_terminal_status(status: &str, config: &BacklogConfig) -> bool {
    terminal_status(config).is_some_and(|terminal| status_equals(status, terminal))
}

/// Whether a task status equals the configured initial status.
#[must_use]
pub fn is_initial_status(status: &str, config: &BacklogConfig) -> bool {
    initial_status(config).is_some_and(|initial| status_equals(status, initial))
}

/// Computes readiness for one task across the whole visible corpus.
#[must_use]
pub fn task_readiness(task: &Task, all_tasks: &[Task], config: &BacklogConfig) -> TaskReadiness {
    let empty = TaskReadiness {
        is_ready: false,
        is_blocked: false,
        blocking_dependencies: Vec::new(),
        missing_dependencies: Vec::new(),
    };
    if task.archived || is_terminal_status(&task.status, config) {
        return empty;
    }
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut blocking = Vec::new();
    let mut missing = Vec::new();
    for dependency in &task.dependencies {
        let matches: Vec<&Task> = all_tasks
            .iter()
            .filter(|candidate| task_ids_equal(dependency, &candidate.id, &prefix))
            .collect();
        if matches.len() != 1 {
            missing.push(dependency.clone());
        } else if !is_terminal_status(&matches[0].status, config) {
            blocking.push(matches[0].id.clone());
        }
    }
    let is_blocked = !blocking.is_empty() || !missing.is_empty();
    TaskReadiness {
        is_ready: !is_blocked && is_initial_status(&task.status, config),
        is_blocked,
        blocking_dependencies: blocking,
        missing_dependencies: missing,
    }
}

/// Bare canonical numeric body of an identifier (`TASK-01.2` -> `1.2`), when
/// the identifier is numeric-bodied under its own prefix. This is the key the
/// numeric branch of [`task_ids_equal`] effectively compares.
fn numeric_body_key(id: &str) -> Option<String> {
    let body = numeric_task_body(id, extract_prefix(id))?;
    Some(
        body.split('.')
            .map(canonical_segment)
            .collect::<Vec<String>>()
            .join("."),
    )
}

/// Fallback normalized form of an identifier, mirroring the string branch of
/// [`task_ids_equal`].
fn fallback_id_norm(id: &str, default_prefix: &str) -> String {
    if extract_prefix(id).is_some() {
        id.trim().to_uppercase()
    } else {
        format!("{}-{}", default_prefix.to_uppercase(), id.trim()).to_uppercase()
    }
}

/// Hash index over a corpus that answers dependency lookups for readiness
/// without scanning every task per dependency.
///
/// Equivalence with [`task_readiness`] is exact by construction: every task
/// is filed under both keys a truly equal identifier can share (its bare
/// numeric body and its fallback normalized form), candidate buckets are
/// merged, and every candidate is still confirmed with [`task_ids_equal`].
/// The index is derived in memory per snapshot and rebuildable at will; it
/// changes no ranking, order or error behaviour.
pub struct ReadinessIndex<'a> {
    tasks: &'a [Task],
    prefix: String,
    by_key: HashMap<String, Vec<usize>>,
}

impl<'a> ReadinessIndex<'a> {
    /// Builds the index over `tasks` (the same corpus `task_readiness`
    /// would scan linearly).
    #[must_use]
    pub fn new(tasks: &'a [Task], config: &BacklogConfig) -> Self {
        let prefix = config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string());
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        for (position, task) in tasks.iter().enumerate() {
            if let Some(body) = numeric_body_key(&task.id) {
                by_key.entry(format!("#{body}")).or_default().push(position);
            }
            by_key
                .entry(format!("${}", fallback_id_norm(&task.id, &prefix)))
                .or_default()
                .push(position);
        }
        Self {
            tasks,
            prefix,
            by_key,
        }
    }

    /// Computes readiness with exactly the semantics of [`task_readiness`].
    #[must_use]
    pub fn readiness(&self, task: &Task, config: &BacklogConfig) -> TaskReadiness {
        let empty = TaskReadiness {
            is_ready: false,
            is_blocked: false,
            blocking_dependencies: Vec::new(),
            missing_dependencies: Vec::new(),
        };
        if task.archived || is_terminal_status(&task.status, config) {
            return empty;
        }
        let mut blocking = Vec::new();
        let mut missing = Vec::new();
        for dependency in &task.dependencies {
            let mut candidates: Vec<usize> = Vec::new();
            if let Some(body) = numeric_body_key(dependency) {
                if let Some(bucket) = self.by_key.get(&format!("#{body}")) {
                    candidates.extend(bucket.iter().copied());
                }
            }
            if let Some(bucket) = self
                .by_key
                .get(&format!("${}", fallback_id_norm(dependency, &self.prefix)))
            {
                for &position in bucket {
                    if !candidates.contains(&position) {
                        candidates.push(position);
                    }
                }
            }
            let matches: Vec<&Task> = candidates
                .iter()
                .map(|&position| &self.tasks[position])
                .filter(|candidate| task_ids_equal(dependency, &candidate.id, &self.prefix))
                .collect();
            if matches.len() != 1 {
                missing.push(dependency.clone());
            } else if !is_terminal_status(&matches[0].status, config) {
                blocking.push(matches[0].id.clone());
            }
        }
        let is_blocked = !blocking.is_empty() || !missing.is_empty();
        TaskReadiness {
            is_ready: !is_blocked && is_initial_status(&task.status, config),
            is_blocked,
            blocking_dependencies: blocking,
            missing_dependencies: missing,
        }
    }
}

fn priority_rank(priority: Option<&str>, config: &BacklogConfig) -> usize {
    let Some(priority) = priority else {
        return 0;
    };
    let normalized = priority.trim().to_lowercase();
    let options = crate::config::priority_options(config);
    match options.iter().position(|(_, value)| *value == normalized) {
        Some(index) => options.len() - index,
        None => 0,
    }
}

/// Parses an integer prefix the way JavaScript's parseInt(value, 10) does.
fn parse_js_integer(text: &str) -> Option<f64> {
    let trimmed = text.trim_start();
    let mut characters = trimmed.chars().peekable();
    let negative = match characters.peek() {
        Some('+') => {
            characters.next();
            false
        }
        Some('-') => {
            characters.next();
            true
        }
        _ => false,
    };
    let digits: String = characters
        .take_while(|character| character.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    let signed = if negative {
        format!("-{digits}")
    } else {
        digits
    };
    Some(signed.parse::<f64>().unwrap_or(if negative {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    }))
}

/// Strips the leading letter prefix the way the oracle's parseTaskId does.
fn strip_task_prefix(value: &str) -> &str {
    let bytes = value.as_bytes();
    let mut end = 0usize;
    while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
        end += 1;
    }
    if end > 0 && end < bytes.len() && bytes[end] == b'-' {
        &value[end + 1..]
    } else {
        value
    }
}

fn parse_task_id(value: &str) -> Vec<f64> {
    let body = strip_task_prefix(value);
    let parts: Vec<&str> = body.split('.').collect();
    let mut numbers = Vec::with_capacity(parts.len());
    let mut all_numeric = true;
    for part in &parts {
        match parse_js_integer(part) {
            Some(number) => numbers.push(number),
            None => {
                all_numeric = false;
                break;
            }
        }
    }
    if all_numeric {
        return numbers;
    }
    let digits: String = body
        .chars()
        .rev()
        .take_while(|character| character.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if digits.is_empty() {
        vec![0.0]
    } else {
        vec![digits.parse::<f64>().unwrap_or(f64::INFINITY)]
    }
}

/// Orders one character by the root collation the oracle's localeCompare uses.
fn collation_weight(character: char) -> u32 {
    const PUNCTUATION: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    if let Some(index) = PUNCTUATION.find(character) {
        return index as u32;
    }
    if character.is_ascii_digit() {
        return 100 + u32::from(character) - u32::from('0');
    }
    if character.is_ascii_lowercase() {
        return 200 + u32::from(character) - u32::from('a');
    }
    300 + u32::from(character)
}

fn fold_for_collation(value: &str) -> Vec<char> {
    let mut folded = String::new();
    for character in value.chars() {
        match crate::fuse::fold_latin(character) {
            Some(replacement) => folded.push_str(replacement),
            None => folded.push(character),
        }
    }
    folded
        .chars()
        .flat_map(char::to_lowercase)
        .collect::<Vec<char>>()
}

/// Compares two strings like localeCompare with base sensitivity and numeric order.
fn compare_collation_base_numeric(left: &str, right: &str) -> std::cmp::Ordering {
    let left = fold_for_collation(left);
    let right = fold_for_collation(right);
    let mut left_index = 0usize;
    let mut right_index = 0usize;
    while left_index < left.len() && right_index < right.len() {
        let left_char = left[left_index];
        let right_char = right[right_index];
        if left_char.is_ascii_digit() && right_char.is_ascii_digit() {
            let left_end = left[left_index..]
                .iter()
                .position(|character| !character.is_ascii_digit())
                .map_or(left.len(), |offset| left_index + offset);
            let right_end = right[right_index..]
                .iter()
                .position(|character| !character.is_ascii_digit())
                .map_or(right.len(), |offset| right_index + offset);
            let left_digits: Vec<char> = left[left_index..left_end]
                .iter()
                .copied()
                .skip_while(|character| *character == '0')
                .collect();
            let right_digits: Vec<char> = right[right_index..right_end]
                .iter()
                .copied()
                .skip_while(|character| *character == '0')
                .collect();
            let ordering = left_digits
                .len()
                .cmp(&right_digits.len())
                .then_with(|| left_digits.cmp(&right_digits));
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }
            left_index = left_end;
            right_index = right_end;
            continue;
        }
        let ordering = collation_weight(left_char).cmp(&collation_weight(right_char));
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
        left_index += 1;
        right_index += 1;
    }
    if left_index == left.len() && right_index == right.len() {
        std::cmp::Ordering::Equal
    } else if left_index == left.len() {
        std::cmp::Ordering::Less
    } else {
        std::cmp::Ordering::Greater
    }
}

/// Compares two task IDs numerically, matching the oracle's ordering.
#[must_use]
pub fn compare_task_ids(left: &str, right: &str) -> std::cmp::Ordering {
    let left_parts = parse_task_id(left);
    let right_parts = parse_task_id(right);
    let length = left_parts.len().max(right_parts.len());
    for index in 0..length {
        let left_value = left_parts.get(index).copied().unwrap_or(0.0);
        let right_value = right_parts.get(index).copied().unwrap_or(0.0);
        if left_value != right_value {
            return if left_value < right_value {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            };
        }
    }
    compare_collation_base_numeric(left, right)
}

/// Sorts tasks according to the oracle's named orders.
#[must_use]
pub fn sort_tasks(tasks: &[Task], sort_field: Option<&str>, config: &BacklogConfig) -> Vec<Task> {
    let sorted = tasks.to_vec();
    let field = sort_field.map(|value| value.to_lowercase());
    // Priority rank depends only on (priority, config): precompute it once
    // per task instead of rebuilding the configured options on every
    // comparison. Rank values are identical, so ordering is unchanged.
    let mut rank_cache: HashMap<Option<String>, usize> = HashMap::new();
    let mut decorated: Vec<(usize, Task)> = Vec::with_capacity(sorted.len());
    for task in sorted {
        let key = task.priority.clone();
        let rank = match rank_cache.get(&key) {
            Some(rank) => *rank,
            None => {
                let rank = priority_rank(task.priority.as_deref(), config);
                rank_cache.insert(key, rank);
                rank
            }
        };
        decorated.push((rank, task));
    }
    decorated.sort_by(
        |(left_weight, left), (right_weight, right)| match field.as_deref() {
            Some("id") => compare_task_ids(&left.id, &right.id),
            Some("priority") => right_weight
                .cmp(left_weight)
                .then_with(|| compare_task_ids(&left.id, &right.id)),
            Some("ordinal") => match (left.ordinal, right.ordinal) {
                (Some(left_ordinal), Some(right_ordinal)) => left_ordinal
                    .cmp(&right_ordinal)
                    .then_with(|| compare_task_ids(&left.id, &right.id)),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => compare_task_ids(&left.id, &right.id),
            },
            _ => match (left.ordinal, right.ordinal) {
                (Some(left_ordinal), Some(right_ordinal)) => {
                    if left_ordinal != right_ordinal {
                        return left_ordinal.cmp(&right_ordinal);
                    }
                    right_weight
                        .cmp(left_weight)
                        .then_with(|| compare_task_ids(&left.id, &right.id))
                }
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => right_weight
                    .cmp(left_weight)
                    .then_with(|| compare_task_ids(&left.id, &right.id)),
            },
        },
    );
    decorated.into_iter().map(|(_, task)| task).collect()
}

#[allow(dead_code)]
fn _keep_hashmap_import() -> HashMap<(), ()> {
    HashMap::new()
}

/// Groups ordered tasks into the sections the plain list prints.
#[must_use]
pub fn section_tasks(
    tasks: &[Task],
    sort_field: Option<&str>,
    statuses: &[String],
) -> Vec<(Option<String>, Vec<Task>)> {
    if sort_field.is_some_and(|field| field.eq_ignore_ascii_case("priority")) {
        return vec![(None, tasks.to_vec())];
    }
    let mut groups: Vec<(String, Vec<Task>)> = Vec::new();
    let canonical_for = |status: &str| -> String {
        statuses
            .iter()
            .find(|configured| status_equals(configured, status))
            .cloned()
            .unwrap_or_else(|| status.trim().to_string())
    };
    for task in tasks {
        let canonical = canonical_for(&task.status);
        if let Some((_, bucket)) = groups.iter_mut().find(|(name, _)| *name == canonical) {
            bucket.push(task.clone());
        } else {
            groups.push((canonical, vec![task.clone()]));
        }
    }
    let mut ordered: Vec<(Option<String>, Vec<Task>)> = Vec::new();
    for status in statuses {
        if let Some(position) = groups.iter().position(|(name, _)| name == status) {
            let (_, bucket) = groups.remove(position);
            ordered.push((Some(status.clone()), bucket));
        }
    }
    for (name, bucket) in groups {
        ordered.push((Some(name), bucket));
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_crlf_legacy_dates_and_sections() {
        let content = "---\r\nid: TASK-2\r\ntitle: Legacy\r\nstatus: In Progress\r\ncreated_date: 15-03-24\r\nupdated_date: 2024-03-16\r\nlabels: [legacy, crlf]\r\npriority: medium\r\ntype: bug\r\nproject: alpha\r\ncustom_field: keep\r\n---\r\n\r\n## Description\r\n\r\nLegacy body\r\n";
        let task = parse_task(content, None).expect("parse");
        assert_eq!(task.id, "TASK-2");
        assert_eq!(task.created_date, "2024-03-15");
        assert_eq!(task.updated_date.as_deref(), Some("2024-03-16"));
        assert_eq!(task.labels, vec!["legacy", "crlf"]);
        assert_eq!(task.priority.as_deref(), Some("medium"));
        assert_eq!(task.task_type.as_deref(), Some("bug"));
        assert_eq!(task.description, "Legacy body");
        assert_eq!(
            task.unknown_fields.get("custom_field").map(String::as_str),
            Some("keep")
        );
    }

    #[test]
    fn parses_folded_block_scalar_title_and_reference_items() {
        let content = "---\nid: TASK-4\ntitle: >-\n  Folded title with\n  two lines\nstatus: To Do\nreferences:\n  - >-\n    https://example.invalid/first\n  - >-\n    https://example.invalid/second\n---\n\n## Description\n\nBody\n";
        let task = parse_task(content, None).expect("parse");
        assert_eq!(task.title, "Folded title with two lines");
        assert_eq!(
            task.references,
            vec![
                "https://example.invalid/first".to_string(),
                "https://example.invalid/second".to_string()
            ]
        );
    }

    #[test]
    fn task_ids_match_numeric_shorthand_and_custom_prefix() {
        assert!(task_ids_equal("1", "TASK-1", "task"));
        assert!(task_ids_equal("task-1", "TASK-01", "task"));
        assert!(task_ids_equal("1", "JIRA-1", "task"));
        assert!(!task_ids_equal("2", "TASK-1", "task"));
    }

    #[test]
    fn readiness_index_matches_linear_readiness_on_tricky_ids() {
        fn task(id: &str, status: &str, dependencies: &[&str]) -> Task {
            Task {
                id: id.into(),
                status: status.into(),
                dependencies: dependencies.iter().map(|value| (*value).into()).collect(),
                ..Task::default()
            }
        }
        let mut config = BacklogConfig::default();
        config.statuses = vec!["To Do".into(), "In Progress".into(), "Done".into()];
        config.task_prefix = Some("task".into());
        let corpus = vec![
            task("TASK-1", "Done", &[]),
            task("FOO-2", "To Do", &[]),
            task("TASK-2", "Done", &[]),
            task("custom", "In Progress", &[]),
            task(
                "TASK-3",
                "To Do",
                &[
                    "1",
                    "TASK-01",
                    "2",
                    "FOO-2",
                    "missing-9",
                    "custom",
                    "CUSTOM",
                ],
            ),
            task("TASK-4", "To Do", &["3"]),
            task("TASK-5", "Done", &["3"]),
        ];
        let index = ReadinessIndex::new(&corpus, &config);
        for candidate in &corpus {
            assert_eq!(
                index.readiness(candidate, &config),
                task_readiness(candidate, &corpus, &config),
                "readiness mismatch for {}",
                candidate.id
            );
        }
        // "2" matches both FOO-2 and TASK-2 (prefix-agnostic numeric branch),
        // so it is missing, exactly like the linear scan.
        let third = index.readiness(&corpus[4], &config);
        assert!(third.missing_dependencies.contains(&"2".to_string()));
        assert!(third.blocking_dependencies.contains(&"custom".to_string()));
    }

    #[test]
    fn default_order_uses_ordinal_then_priority_then_id() {
        let mut low = Task {
            id: "TASK-1".into(),
            title: "Low".into(),
            status: "To Do".into(),
            priority: Some("low".into()),
            ordinal: Some(1000),
            ..Task::default()
        };
        let high = Task {
            id: "TASK-2".into(),
            title: "High".into(),
            status: "To Do".into(),
            priority: Some("high".into()),
            ordinal: Some(1000),
            ..Task::default()
        };
        let config = BacklogConfig::default();
        let sorted = sort_tasks(&[low.clone(), high.clone()], None, &config);
        assert_eq!(sorted[0].id, "TASK-2");
        low.ordinal = Some(500);
        let sorted = sort_tasks(&[low, high], None, &config);
        assert_eq!(sorted[0].id, "TASK-1");
    }

    #[test]
    fn normalizes_missing_id_and_partial_unclosed_frontmatter() {
        let plain = parse_task("Just a body\n\n## Description\n\nHello\n", None).expect("plain");
        assert_eq!(plain.id, "TASK-");
        let partial =
            parse_task("---\nid: TASK-1\ntitle: x\nstatus: To Do\n", None).expect("partial");
        assert_eq!(partial.id, "TASK-1");
        assert_eq!(partial.title, "x");
        assert_eq!(partial.status, "To Do");
        assert!(parse_task(
            "---\nid: TASK-1\ntitle: x\nstatus: To Do\n\n## Description\n\nBody\n",
            None
        )
        .is_err());
        let four = parse_task(
            "---\nid: TASK-1\ntitle: x\nstatus: To Do\n----\nBody\n",
            None,
        )
        .expect("four dashes close");
        assert_eq!(four.id, "TASK-1");
        let bad = parse_task("---\nid: TASK-1\ntitle: [unclosed\n---\nBody\n", None);
        assert!(bad.is_err());
    }

    #[test]
    fn reports_structured_dependency_entries_with_index() {
        let error = parse_task(
            "---\nid: TASK-5\ntitle: x\ndependencies:\n  - TASK-1\n  - a: b\n---\nBody\n",
            None,
        )
        .expect_err("structured entry");
        assert_eq!(
            error,
            TaskError::Dependencies {
                task_id: "TASK-5".to_string(),
                entry_index: Some(1),
            }
        );
        assert!(error.to_string().contains("entry 2 contains a mapping"));
        let error = parse_task(
            "---\nid: TASK-7\ntitle: x\ndependencies:\n  a: b\n---\nBody\n",
            None,
        )
        .expect_err("mapping field");
        assert_eq!(
            error,
            TaskError::Dependencies {
                task_id: "TASK-7".to_string(),
                entry_index: None,
            }
        );
        assert!(error.to_string().contains("the field contains a mapping"));
        let scalar = parse_task(
            "---\nid: TASK-3\ntitle: x\ndependencies: nope\n---\nBody\n",
            None,
        )
        .expect("scalar ignored");
        assert!(scalar.dependencies.is_empty());
        let nested = parse_task(
            "---\nid: TASK-6\ndependencies:\n  - - TASK-1\n---\nBody\n",
            None,
        )
        .expect_err("nested list");
        assert_eq!(
            nested,
            TaskError::Dependencies {
                task_id: "TASK-6".to_string(),
                entry_index: Some(0),
            }
        );
    }

    #[test]
    fn compares_task_ids_like_the_oracle() {
        fn sorted(ids: &[&str]) -> Vec<String> {
            let mut values: Vec<String> = ids.iter().map(|id| (*id).to_string()).collect();
            values.sort_by(|left, right| compare_task_ids(left, right));
            values
        }
        assert_eq!(
            sorted(&["TASK-20", "TASK-11", "TASK-3", "TASK-10", "TASK-2", "TASK-1"]),
            ["TASK-1", "TASK-2", "TASK-3", "TASK-10", "TASK-11", "TASK-20"]
        );
        assert_eq!(
            sorted(&["TASK-2A.3", "TASK-2.1", "TASK-2.0", "TASK-2A", "TASK-2"]),
            ["TASK-2", "TASK-2.0", "TASK-2A", "TASK-2.1", "TASK-2A.3"]
        );
        assert_eq!(
            sorted(&["TASK-2.10", "TASK-2", "TASK-2.2", "TASK-2.1"]),
            ["TASK-2", "TASK-2.1", "TASK-2.2", "TASK-2.10"]
        );
        assert_eq!(
            sorted(&["TASK-1B", "TASK-1", "TASK-1A", "TASK-0"]),
            ["TASK-0", "TASK-1", "TASK-1A", "TASK-1B"]
        );
        assert_eq!(
            sorted(&["Z-2", "TASK-2", "JIRA-2", "DRAFT-2", "ABC-2"]),
            ["ABC-2", "DRAFT-2", "JIRA-2", "TASK-2", "Z-2"]
        );
        assert_eq!(
            sorted(&["TASK-01", "TASK-2", "TASK-001", "TASK-20"]),
            ["TASK-01", "TASK-001", "TASK-2", "TASK-20"]
        );
        assert_eq!(
            compare_task_ids("TASK-2A01", "TASK-2A1"),
            std::cmp::Ordering::Equal
        );
        assert_eq!(
            compare_task_ids("TASK-2Ñ", "TASK-2N"),
            std::cmp::Ordering::Equal
        );
    }
}
