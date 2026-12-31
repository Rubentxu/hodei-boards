//! Task analysis: date and priority normalization plus `parse_task`,
//! which assembles the normalized `Task` model from frontmatter and
//! body sections (HDB-153). Unknown frontmatter fields are preserved
//! on the model here; the preserving writer that emits them back
//! lives in `crate::mutate` and is not part of this seam.

use std::collections::BTreeMap;
use std::path::Path;

use super::frontmatter::{
    list_of, list_scalars, parse_frontmatter, scalar_of, FrontValue, ListEntry,
};
use super::identity::normalize_task_id;
use super::{LifecycleDateOrigin, LifecycleStamp, Task, TaskError};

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
    // One private per-invocation analysis: sections, both checklists
    // and comments share the LF body, the managed-section ranges and
    // the sentinel tokens instead of recomputing them per reader.
    let analysis = crate::structured::analyze_task_body(&body);
    let sections = analysis.sections;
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
    let acceptance_criteria_items = analysis.acceptance_criteria_items;
    let definition_of_done_items = analysis.definition_of_done_items;
    let comments = analysis.comments;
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
        "completed_at",
        "completed_at_origin",
        "archived_at",
        "archived_at_origin",
        "restored_at",
        "restored_at_origin",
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
    // Lifecycle stamps exist only when the document itself records a
    // valid instant; a missing or malformed pair stays unknown instead
    // of borrowing updated_date or any other date already on the task.
    let lifecycle_stamp = |at_key: &str, origin_key: &str| -> Option<LifecycleStamp> {
        let at = scalar_of(&values, at_key)?.trim().to_string();
        if at.is_empty() || normalize_due_date_value(&at).is_none() {
            return None;
        }
        let origin = scalar_of(&values, origin_key)
            .map(|value| LifecycleDateOrigin::parse(&value))
            .unwrap_or_default();
        Some(LifecycleStamp { at, origin })
    };
    let completed_at = lifecycle_stamp("completed_at", "completed_at_origin");
    let archived_at = lifecycle_stamp("archived_at", "archived_at_origin");
    let restored_at = lifecycle_stamp("restored_at", "restored_at_origin");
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
        completed_at,
        archived_at,
        restored_at,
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
        origin: super::TaskOrigin::Local,
        raw_content: body,
    })
}
