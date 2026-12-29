//! Task comment blocks inside the managed Comments section.
//!
//! Owns `TaskComment`, comment parsing/formatting and validation.
//! Location goes through `sections`; rewriting orchestration stays in
//! the `structured` facade.

use super::sections::{find_task_question_range, get_structured_section_ranges, LegacyMatch};
use super::spans::{
    collapse_blank_lines, is_index_within_ranges, lf_cow, line_end_of, lines_with_offsets,
    ranges_overlap, TextRange,
};

/// One task comment parsed from the managed Comments section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskComment {
    /// 1-based comment index used for display.
    pub index: u32,
    /// Comment body text.
    pub body: String,
    /// Stored creation timestamp.
    pub created_date: String,
    /// Optional author.
    pub author: Option<String>,
}
const COMMENTS_SECTION_HEADER: &str = "## Comments";
const COMMENTS_BEGIN_MARKER: &str = "<!-- COMMENTS:BEGIN -->";
const COMMENTS_END_MARKER: &str = "<!-- COMMENTS:END -->";
const COMMENT_BEGIN_MARKER: &str = "<!-- COMMENT:BEGIN -->";
const COMMENT_END_MARKER: &str = "<!-- COMMENT:END -->";
const COMMENT_DELIMITER: &str = "---";
pub(super) fn find_comments_sentinel(
    content: &str,
    protected: &[TextRange],
) -> Option<(usize, usize, String)> {
    let lines = lines_with_offsets(content);
    for (index, (line, line_start)) in lines.iter().enumerate() {
        if !line
            .trim_end()
            .eq_ignore_ascii_case(COMMENTS_SECTION_HEADER)
        {
            continue;
        }
        if is_index_within_ranges(*line_start, protected) {
            continue;
        }
        let mut begin_index = index + 1;
        while begin_index < lines.len() && lines[begin_index].0.trim().is_empty() {
            begin_index += 1;
        }
        if begin_index >= lines.len() || lines[begin_index].0.trim_end() != COMMENTS_BEGIN_MARKER {
            continue;
        }
        let mut end_index = begin_index + 1;
        while end_index < lines.len() && lines[end_index].0.trim_end() != COMMENTS_END_MARKER {
            end_index += 1;
        }
        if end_index >= lines.len() {
            continue;
        }
        let match_start = if *line_start > 0 && content.as_bytes()[line_start - 1] == b'\n' {
            line_start - 1
        } else {
            *line_start
        };
        let begin_end = line_end_of(lines[begin_index].0, lines[begin_index].1);
        let end = line_end_of(lines[end_index].0, lines[end_index].1);
        let body = if begin_end < lines[end_index].1 {
            content[begin_end + 1..lines[end_index].1].to_string()
        } else {
            String::new()
        };
        return Some((match_start, end, body));
    }
    None
}

pub(super) fn comments_legacy_match(content: &str, protected: &[TextRange]) -> Option<LegacyMatch> {
    let lines = lines_with_offsets(content);
    for (index, (line, line_start)) in lines.iter().enumerate() {
        if !line
            .trim_end()
            .eq_ignore_ascii_case(COMMENTS_SECTION_HEADER)
        {
            continue;
        }
        if is_index_within_ranges(*line_start, protected) {
            continue;
        }
        let mut begin_index = index + 1;
        while begin_index < lines.len() && lines[begin_index].0.trim().is_empty() {
            begin_index += 1;
        }
        if begin_index < lines.len() && lines[begin_index].0.trim_end() == COMMENTS_BEGIN_MARKER {
            continue;
        }
        let line_end = line_end_of(line, *line_start);
        let body_start = if line_end < content.len() {
            line_end + 1
        } else {
            content.len()
        };
        let mut next_index = None;
        for (offset_index, (candidate, _)) in lines.iter().enumerate().skip(index + 1) {
            if candidate.starts_with("## ") || candidate.starts_with("##\t") {
                next_index = Some(offset_index);
                break;
            }
        }
        let raw_end = match next_index {
            Some(position) => lines[position].1,
            None => content.len(),
        };
        let mut body_end = raw_end;
        while body_end > body_start && content.as_bytes()[body_end - 1] == b'\n' {
            body_end -= 1;
        }
        let match_start = if *line_start > 0 && content.as_bytes()[line_start - 1] == b'\n' {
            line_start - 1
        } else {
            *line_start
        };
        return Some(LegacyMatch {
            start: match_start,
            end: body_end,
            body: content[body_start..body_end].to_string(),
            heading_start: *line_start,
        });
    }
    None
}
fn contains_comment_marker(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let mut index = 0usize;
    while let Some(position) = lower[index..].find("<!--") {
        let mut cursor = index + position + 4;
        while cursor < lower.len() && lower.as_bytes()[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if lower[cursor..].starts_with("comment") {
            let mut after = cursor + "comment".len();
            if lower[after..].starts_with('s') {
                after += 1;
            }
            if lower[after..].starts_with(':') {
                return true;
            }
        }
        index = index + position + 4;
        if index >= lower.len() {
            break;
        }
    }
    false
}

fn contains_comment_delimiter(value: &str) -> bool {
    value
        .replace("\r\n", "\n")
        .split('\n')
        .any(|line| line.trim() == COMMENT_DELIMITER)
}

fn normalize_comment_metadata(value: Option<&str>) -> Option<String> {
    let normalized = value?
        .replace("\r\n", "\n")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn parse_comment_metadata(lines: &[&str], fallback_index: u32) -> (u32, Option<String>, String) {
    let mut index = fallback_index;
    let mut author: Option<String> = None;
    let mut created_date = String::new();
    for line in lines {
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = &line[..colon];
        if key.is_empty() || !key.chars().all(|ch| ch.is_ascii_alphabetic() || ch == '_') {
            continue;
        }
        let value = line[colon + 1..].trim_start();
        match key.to_ascii_lowercase().as_str() {
            "index" => {
                if let Ok(parsed) = value.trim().parse::<u32>() {
                    if parsed > 0 {
                        index = parsed;
                    }
                }
            }
            "author" => {
                author = normalize_comment_metadata(Some(value));
            }
            "created" => {
                created_date = value.trim().to_string();
            }
            _ => {}
        }
    }
    (index, author, created_date)
}

fn parse_legacy_comment_block(block: &str, fallback_index: u32) -> Option<TaskComment> {
    let normalized = block.replace("\r\n", "\n");
    let normalized = normalized.trim();
    if normalized.is_empty() {
        return None;
    }
    let lines: Vec<&str> = normalized.split('\n').collect();
    let blank_line = lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, line)| line.trim().is_empty())
        .map(|(index, _)| index);
    let (metadata_text, body) = match blank_line {
        Some(index) => {
            let metadata = lines[..index].join("\n");
            let body = lines[index..].join("\n").trim().to_string();
            (metadata, body)
        }
        None => (String::new(), normalized.to_string()),
    };
    if body.is_empty() {
        return None;
    }
    let metadata_lines: Vec<&str> = if metadata_text.is_empty() {
        Vec::new()
    } else {
        metadata_text.split('\n').collect()
    };
    let (index, author, created_date) = parse_comment_metadata(&metadata_lines, fallback_index);
    Some(TaskComment {
        index,
        body,
        created_date,
        author,
    })
}

fn parse_delimited_comments(section_body: &str) -> Vec<TaskComment> {
    let normalized = section_body.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut comments = Vec::new();
    let mut line_index = 0usize;
    let is_delimiter = |line: &str| line.trim() == COMMENT_DELIMITER;
    while line_index < lines.len() {
        while line_index < lines.len() && lines[line_index].trim().is_empty() {
            line_index += 1;
        }
        if line_index >= lines.len() {
            break;
        }
        let mut metadata_lines: Vec<&str> = Vec::new();
        while line_index < lines.len() && !is_delimiter(lines[line_index]) {
            metadata_lines.push(lines[line_index]);
            line_index += 1;
        }
        if line_index >= lines.len() {
            break;
        }
        line_index += 1;
        let mut body_lines: Vec<&str> = Vec::new();
        while line_index < lines.len() && !is_delimiter(lines[line_index]) {
            body_lines.push(lines[line_index]);
            line_index += 1;
        }
        if line_index >= lines.len() {
            break;
        }
        line_index += 1;
        let body = body_lines.join("\n").trim().to_string();
        if body.is_empty() {
            continue;
        }
        let (_, author, created_date) =
            parse_comment_metadata(&metadata_lines, comments.len() as u32 + 1);
        comments.push(TaskComment {
            index: comments.len() as u32 + 1,
            body,
            created_date,
            author,
        });
    }
    comments
}

/// Parses task comments from an already LF-normalized body, reusing
/// the protected ranges computed by the caller.
#[must_use]
pub(super) fn parse_comments_lf(src: &str, protected: &[TextRange]) -> Vec<TaskComment> {
    let Some((_, _, section_body)) = find_comments_sentinel(src, protected) else {
        return Vec::new();
    };
    if !section_body.contains(COMMENT_BEGIN_MARKER) {
        return parse_delimited_comments(&section_body);
    }
    let mut comments = Vec::new();
    let mut cursor = 0usize;
    while let Some(found) = section_body[cursor..].find(COMMENT_BEGIN_MARKER) {
        let begin = cursor + found;
        let mut after = begin + COMMENT_BEGIN_MARKER.len();
        let rest = &section_body[after..];
        let skipped = rest
            .char_indices()
            .take_while(|(_, ch)| ch.is_whitespace())
            .last()
            .map(|(index, ch)| index + ch.len_utf8())
            .unwrap_or(0);
        after += skipped;
        let Some(end_offset) = section_body[after..].find(COMMENT_END_MARKER) else {
            break;
        };
        let body = &section_body[after..after + end_offset];
        if let Some(parsed) = parse_legacy_comment_block(body, comments.len() as u32 + 1) {
            comments.push(parsed);
        }
        cursor = after + end_offset + COMMENT_END_MARKER.len();
    }
    comments
        .into_iter()
        .enumerate()
        .map(|(index, mut comment)| {
            if comment.index == 0 {
                comment.index = index as u32 + 1;
            }
            comment
        })
        .collect()
}
/// Parses task comments from the managed Comments section.
#[must_use]
pub fn parse_comments(content: &str) -> Vec<TaskComment> {
    let src = lf_cow(content);
    let questions = find_task_question_range(&src);
    let ranges = get_structured_section_ranges(&src, questions);
    let protected: Vec<TextRange> = ranges
        .iter()
        .map(|range| TextRange {
            start: range.start,
            end: range.end,
        })
        .collect();
    parse_comments_lf(&src, &protected)
}

fn format_comment_block(comment: &TaskComment) -> Result<String, String> {
    let body = comment.body.replace("\r\n", "\n").trim().to_string();
    if contains_comment_marker(&body) {
        return Err("Comment body cannot contain Backlog comment markers.".to_string());
    }
    if contains_comment_delimiter(&body) {
        return Err("Comment body cannot contain standalone '---' delimiter lines.".to_string());
    }
    let mut lines: Vec<String> = Vec::new();
    if let Some(author) = normalize_comment_metadata(comment.author.as_deref()) {
        if contains_comment_marker(&author) {
            return Err("Comment author cannot contain Backlog comment markers.".to_string());
        }
        if contains_comment_delimiter(&author) {
            return Err(
                "Comment author cannot contain standalone '---' delimiter lines.".to_string(),
            );
        }
        lines.push(format!("author: {author}"));
    }
    let created_date = comment.created_date.trim().to_string();
    if contains_comment_marker(&created_date) {
        return Err("Comment created date cannot contain Backlog comment markers.".to_string());
    }
    if contains_comment_delimiter(&created_date) {
        return Err(
            "Comment created date cannot contain standalone '---' delimiter lines.".to_string(),
        );
    }
    if !created_date.is_empty() {
        lines.push(format!("created: {created_date}"));
    }
    lines.push(String::new());
    lines.push(COMMENT_DELIMITER.to_string());
    lines.push(String::new());
    lines.push(body);
    lines.push(String::new());
    lines.push(COMMENT_DELIMITER.to_string());
    Ok(lines.join("\n"))
}

pub(super) fn format_comments_section(comments: &[TaskComment]) -> Result<String, String> {
    let normalized: Vec<&TaskComment> = comments
        .iter()
        .enumerate()
        .filter(|(_, comment)| !comment.body.trim().is_empty())
        .map(|(_, comment)| comment)
        .collect();
    if normalized.is_empty() {
        return Ok(String::new());
    }
    let mut lines: Vec<String> = vec![
        COMMENTS_SECTION_HEADER.to_string(),
        String::new(),
        COMMENTS_BEGIN_MARKER.to_string(),
    ];
    for (position, comment) in normalized.into_iter().enumerate() {
        if position > 0 {
            lines.push(String::new());
        }
        let index = if comment.index > 0 {
            comment.index
        } else {
            position as u32 + 1
        };
        let block = format_comment_block(&TaskComment {
            index,
            body: comment.body.clone(),
            created_date: comment.created_date.clone(),
            author: comment.author.clone(),
        })?;
        lines.push(block);
    }
    lines.push(COMMENTS_END_MARKER.to_string());
    Ok(lines.join("\n"))
}

fn find_all_comments_sections(content: &str) -> Vec<(usize, usize)> {
    let questions = find_task_question_range(content);
    let ranges = get_structured_section_ranges(content, questions);
    let protected: Vec<TextRange> = ranges
        .iter()
        .map(|range| TextRange {
            start: range.start,
            end: range.end,
        })
        .collect();
    let mut found_ranges: Vec<(usize, usize)> = Vec::new();
    let mut search_offset = 0usize;
    while search_offset < content.len() {
        let Some((start, end, _)) = find_comments_sentinel(&content[search_offset..], &[])
            .map(|(s, e, body)| (s + search_offset, e + search_offset, body))
        else {
            break;
        };
        let heading = if content.as_bytes()[start] == b'\n' {
            start + 1
        } else {
            start
        };
        let overlaps = found_ranges.iter().any(|(existing_start, existing_end)| {
            ranges_overlap(*existing_start, *existing_end, start, end)
        });
        if !is_index_within_ranges(heading, &protected) && !overlaps {
            found_ranges.push((start, end));
        }
        search_offset = end.max(search_offset + 1);
    }
    found_ranges
}

pub(super) fn strip_comments_section(content: &str) -> String {
    let mut stripped = content.to_string();
    let mut found_ranges = find_all_comments_sections(content);
    found_ranges.sort_by(|a, b| b.0.cmp(&a.0));
    for (start, end) in found_ranges {
        stripped = format!("{}\n{}", &stripped[..start], &stripped[end..]);
    }
    collapse_blank_lines(&stripped).trim_end().to_string()
}
/// Validates one comment body, author and date triple before it is stored.
pub fn validate_comment_input(
    body: &str,
    author: Option<&str>,
    created_date: Option<&str>,
) -> Result<(String, Option<String>, Option<String>), String> {
    let body = body.replace("\r\n", "\n").trim().to_string();
    if body.is_empty() {
        return Ok((String::new(), None, None));
    }
    if contains_comment_marker(&body) {
        return Err("Comment body cannot contain Backlog comment markers.".to_string());
    }
    if contains_comment_delimiter(&body) {
        return Err("Comment body cannot contain standalone '---' delimiter lines.".to_string());
    }
    let normalized_author = normalize_comment_metadata(author);
    if let Some(author) = normalized_author.as_deref() {
        if contains_comment_marker(author) {
            return Err("Comment author cannot contain Backlog comment markers.".to_string());
        }
        if contains_comment_delimiter(author) {
            return Err(
                "Comment author cannot contain standalone '---' delimiter lines.".to_string(),
            );
        }
    }
    let created = created_date
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(date) = created {
        if contains_comment_marker(date) {
            return Err("Comment created date cannot contain Backlog comment markers.".to_string());
        }
        if contains_comment_delimiter(date) {
            return Err(
                "Comment created date cannot contain standalone '---' delimiter lines.".to_string(),
            );
        }
    }
    Ok((body, normalized_author, created.map(str::to_string)))
}
