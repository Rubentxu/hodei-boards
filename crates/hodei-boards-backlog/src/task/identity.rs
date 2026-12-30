//! Task identity (HDB-153): prefix extraction, numeric-body
//! normalization, equality, canonicalization, lookup resolution and
//! the oracle ordering (`compare_task_ids`). Pure string analysis
//! over typed tasks: it never reads the body or writes a file.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::BacklogConfig;
use crate::project::ProjectContext;

use super::parse::parse_task;
use super::{Task, TaskError};

/// Sorts by task ID with each ID parsed to its numeric key once, instead of
/// re-parsing both IDs on every comparison. The ordering is exactly
/// `compare_task_ids`: numeric keys compare element-wise with zero fill,
/// and equal keys fall back to `compare_task_ids` itself. The sort is
/// stable, so fully-equal comparisons keep the read order as before.
pub(super) fn sort_tasks_by_id(tasks: &mut Vec<Task>) {
    fn numeric_key_cmp(left: &[f64], right: &[f64]) -> std::cmp::Ordering {
        let length = left.len().max(right.len());
        for index in 0..length {
            let left_value = left.get(index).copied().unwrap_or(0.0);
            let right_value = right.get(index).copied().unwrap_or(0.0);
            if left_value != right_value {
                // Mirrors compare_task_ids exactly, including its handling
                // of non-finite keys.
                return if left_value < right_value {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                };
            }
        }
        std::cmp::Ordering::Equal
    }
    // Sort (key-range, index) pairs so the large Task values move only
    // once, when the sorted order is materialized. Keys live in one arena
    // instead of one Vec per task.
    fn fast_js_integer(text: &str) -> Option<f64> {
        // Allocation-free subset of parse_js_integer: digit runs of at most
        // 15 digits are exact in f64, so accumulating them matches parsing
        // the signed string. Longer runs return None and the caller falls
        // back to parse_task_id for the whole ID.
        let trimmed = text.trim_start();
        let bytes = trimmed.as_bytes();
        let (negative, digits_start) = match bytes.first() {
            Some(b'+') => (false, 1),
            Some(b'-') => (true, 1),
            _ => (false, 0),
        };
        let mut end = digits_start;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        let digits = &trimmed[digits_start..end];
        if digits.is_empty() || digits.len() > 15 {
            return None;
        }
        let mut value = 0.0f64;
        for byte in digits.bytes() {
            value = value * 10.0 + f64::from(byte - b'0');
        }
        Some(if negative { -value } else { value })
    }
    fn numeric_key_into(id: &str, arena: &mut Vec<f64>) -> (u32, u32) {
        let start = arena.len() as u32;
        let body = strip_task_prefix(id);
        let mut all_numeric = true;
        for part in body.split('.') {
            match fast_js_integer(part) {
                Some(number) => arena.push(number),
                None => {
                    all_numeric = false;
                    break;
                }
            }
        }
        if all_numeric {
            return (start, arena.len() as u32 - start);
        }
        arena.truncate(start as usize);
        let values = parse_task_id(id);
        let len = values.len() as u32;
        arena.extend_from_slice(&values);
        (start, len)
    }
    let mut arena: Vec<f64> = Vec::with_capacity(tasks.len());
    let mut decorated: Vec<((u32, u32), usize)> = Vec::with_capacity(tasks.len());
    for (index, task) in tasks.iter().enumerate() {
        decorated.push((numeric_key_into(&task.id, &mut arena), index));
    }
    decorated.sort_by(
        |((left_start, left_len), left_index), ((right_start, right_len), right_index)| {
            let left_key = &arena[*left_start as usize..(*left_start + *left_len) as usize];
            let right_key = &arena[*right_start as usize..(*right_start + *right_len) as usize];
            numeric_key_cmp(left_key, right_key)
                .then_with(|| compare_task_ids(&tasks[*left_index].id, &tasks[*right_index].id))
        },
    );
    let mut slots: Vec<Option<Task>> = tasks.drain(..).map(Some).collect();
    tasks.extend(
        decorated
            .into_iter()
            .map(|(_, index)| slots[index].take().expect("each task sorted once")),
    );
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
        // Two explicitly prefixed ids from different projects never
        // match on the numeric body alone: ND-101 is not HOD-101
        // (HDB-318). A bare number still matches any one prefix.
        if let (Some(left_prefix), Some(right_prefix)) = (left_prefix, right_prefix) {
            if !left_prefix.eq_ignore_ascii_case(right_prefix) {
                return false;
            }
        }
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

pub(super) fn normalize_task_id(id: &str) -> String {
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

/// Bare canonical numeric body of an identifier (`TASK-01.2` -> `1.2`), when
/// the identifier is numeric-bodied under its own prefix. This is the key the
/// numeric branch of [`task_ids_equal`] effectively compares.
///
/// Public so hash indexes outside this crate (the report crossing in
/// `hodei-boards` `task_claims`, HDB-112) file identifiers under exactly
/// the key [`crate::task::ReadinessIndex`] uses, instead of re-deriving it.
#[must_use]
pub fn numeric_body_key(id: &str) -> Option<String> {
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
///
/// Public for the same reason as [`numeric_body_key`]: external hash
/// indexes must file under the identical fallback form.
#[must_use]
pub fn fallback_id_norm(id: &str, default_prefix: &str) -> String {
    if extract_prefix(id).is_some() {
        id.trim().to_uppercase()
    } else {
        format!("{}-{}", default_prefix.to_uppercase(), id.trim()).to_uppercase()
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
