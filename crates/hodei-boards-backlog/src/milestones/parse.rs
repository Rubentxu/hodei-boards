//! Milestone file reading and serialization: frontmatter decoding,
//! directory listing, file naming and document rendering.

use std::fs;
use std::path::Path;

use super::{Milestone, MilestoneError};
use crate::project::ProjectContext;
use crate::task::compare_task_ids;

use super::dates::stored_due_date;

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

pub(super) fn parse_milestone_content(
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
    let due_date = stored_due_date(due_raw.as_deref())?;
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

pub(super) fn build_milestone_filename(id: &str, title: &str) -> String {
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

pub(super) fn serialize_milestone_content(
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

pub(super) fn rewrite_default_milestone_description(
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

pub(super) fn next_milestone_id(project: &ProjectContext) -> Result<u64, MilestoneError> {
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
