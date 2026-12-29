//! Managed section types, sentinel/legacy location and extraction.
//!
//! Owns `StructuredKey`/`StructuredSections`, the sentinel blocks and
//! legacy heading matches, and `get_structured_sections`. Depends only
//! on `spans`; insertion search lives in `patch`.

use super::spans::{
    closes_fence, collapse_blank_lines, html_block_ends, is_index_within_ranges,
    leading_space_count, line_end_of, lines_with_offsets, match_fence_opener,
    match_html_block_start, ranges_overlap, resolve_known_sentinel_ranges,
    tokenize_known_sentinels, update_list_containers, FenceSpec, HtmlBlockState, TextRange,
};

/// Managed structured sections of a task body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StructuredKey {
    /// Description section.
    Description,
    /// Implementation Plan section.
    ImplementationPlan,
    /// Implementation Notes section.
    ImplementationNotes,
    /// Final Summary section.
    FinalSummary,
}

impl StructuredKey {
    /// Canonical insertion order.
    pub const ORDER: [StructuredKey; 4] = [
        StructuredKey::Description,
        StructuredKey::ImplementationPlan,
        StructuredKey::ImplementationNotes,
        StructuredKey::FinalSummary,
    ];

    /// Section heading text.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Description => "Description",
            Self::ImplementationPlan => "Implementation Plan",
            Self::ImplementationNotes => "Implementation Notes",
            Self::FinalSummary => "Final Summary",
        }
    }

    /// Marker identifier used in the SECTION begin and end markers.
    #[must_use]
    pub fn marker_id(self) -> &'static str {
        match self {
            Self::Description => "DESCRIPTION",
            Self::ImplementationPlan => "PLAN",
            Self::ImplementationNotes => "NOTES",
            Self::FinalSummary => "FINAL_SUMMARY",
        }
    }

    /// Begin marker line.
    #[must_use]
    pub fn begin_marker(self) -> String {
        format!("<!-- SECTION:{}:BEGIN -->", self.marker_id())
    }

    /// End marker line.
    #[must_use]
    pub fn end_marker(self) -> String {
        format!("<!-- SECTION:{}:END -->", self.marker_id())
    }

    fn legacy_titles(self) -> &'static [&'static str] {
        match self {
            Self::Description => &["Description"],
            Self::ImplementationPlan => &["Implementation Plan", "Implementation Plan (Optional)"],
            Self::ImplementationNotes => &[
                "Implementation Notes",
                "Implementation Notes (Optional)",
                "Notes",
                "Notes & Comments (Optional)",
            ],
            Self::FinalSummary => &["Final Summary"],
        }
    }
}
/// Values for the four managed structured sections.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StructuredSections {
    /// Description body.
    pub description: Option<String>,
    /// Implementation plan body.
    pub implementation_plan: Option<String>,
    /// Implementation notes body.
    pub implementation_notes: Option<String>,
    /// Final summary body.
    pub final_summary: Option<String>,
}

impl StructuredSections {
    pub(super) fn value(&self, key: StructuredKey) -> Option<&str> {
        match key {
            StructuredKey::Description => self.description.as_deref(),
            StructuredKey::ImplementationPlan => self.implementation_plan.as_deref(),
            StructuredKey::ImplementationNotes => self.implementation_notes.as_deref(),
            StructuredKey::FinalSummary => self.final_summary.as_deref(),
        }
    }
}
const KNOWN_SECTION_TITLES: [&str; 12] = [
    "description",
    "acceptance criteria",
    "definition of done",
    "implementation plan",
    "implementation notes",
    "comments",
    "final summary",
    "acceptance criteria (optional)",
    "implementation plan (optional)",
    "implementation notes (optional)",
    "notes",
    "notes & comments (optional)",
];

pub(super) const ACCEPTANCE_CRITERIA_TITLE: &str = "Acceptance Criteria";
pub(super) const DEFINITION_OF_DONE_TITLE: &str = "Definition of Done";
pub(super) const COMMENTS_TITLE: &str = "Comments";
#[derive(Debug, Clone)]
pub(super) struct SentinelBlock {
    pub(super) start: usize,
    pub(super) body_start: usize,
    pub(super) body_end: usize,
    pub(super) end: usize,
}

pub(super) fn find_sentinel_blocks(content: &str, key: StructuredKey) -> Vec<SentinelBlock> {
    let heading = format!("## {}", key.title()).to_ascii_lowercase();
    let begin = key.begin_marker();
    let end = key.end_marker();
    let lines = lines_with_offsets(content);
    let texts: Vec<&str> = lines.iter().map(|(line, _)| *line).collect();
    let offsets: Vec<usize> = lines.iter().map(|(_, start)| *start).collect();
    let mut blocks = Vec::new();
    let mut index = 0usize;
    while index < texts.len() {
        if texts[index].trim_end().to_ascii_lowercase() != heading {
            index += 1;
            continue;
        }
        let mut begin_index = index + 1;
        while begin_index < texts.len() && texts[begin_index].trim().is_empty() {
            begin_index += 1;
        }
        if begin_index >= texts.len() || texts[begin_index].trim_end() != begin {
            index += 1;
            continue;
        }
        let mut depth = 1i32;
        let mut end_index = begin_index + 1;
        while end_index < texts.len() {
            let candidate = texts[end_index].trim_end();
            if candidate == begin {
                depth += 1;
            } else if candidate == end {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            end_index += 1;
        }
        if depth != 0 || end_index >= texts.len() {
            index += 1;
            continue;
        }
        let body_start = (offsets[begin_index] + texts[begin_index].len() + 1).min(content.len());
        blocks.push(SentinelBlock {
            start: offsets[index],
            body_start,
            body_end: offsets[end_index],
            end: offsets[end_index] + texts[end_index].len(),
        });
        index = end_index + 1;
    }
    blocks
}
/// Includes the `## Questions & answers` heading in the managed range when it
/// immediately precedes the opening sentinel, the way the oracle's Markdown
/// parser treats the heading as part of the HTML block.
fn question_heading_start(content: &str, begin: usize) -> usize {
    let lines = lines_with_offsets(content);
    let Some(index) = lines.iter().rposition(|(_, start)| *start <= begin) else {
        return begin;
    };
    let mut cursor = index;
    while cursor > 0 {
        cursor -= 1;
        let (line, line_start) = lines[cursor];
        if line.trim().is_empty() {
            continue;
        }
        if line.trim_end() == "## Questions & answers" {
            return line_start;
        }
        break;
    }
    begin
}

pub(super) fn find_task_question_range(content: &str) -> Option<TextRange> {
    const BEGIN: &str = "<!-- SECTION:QUESTIONS:BEGIN -->";
    const END: &str = "<!-- SECTION:QUESTIONS:END -->";
    let mut pending: Option<usize> = None;
    for (line, start) in lines_with_offsets(content) {
        let trimmed = line.trim_end_matches(['\t', ' ']);
        if trimmed == BEGIN {
            if pending.is_none() {
                pending = Some(start);
            }
        } else if trimmed == END {
            if let Some(begin) = pending.take() {
                let heading = question_heading_start(content, begin);
                return Some(TextRange {
                    start: heading,
                    end: start + trimmed.len(),
                });
            }
        }
    }
    None
}
fn heading_title(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("## ")?;
    let title = rest.trim_end();
    if title.is_empty() {
        None
    } else {
        Some(title)
    }
}

fn is_known_section_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    KNOWN_SECTION_TITLES.contains(&lower.as_str())
}

#[derive(Debug, Clone)]
pub(super) struct LegacyMatch {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) body: String,
    pub(super) heading_start: usize,
}

pub(super) fn legacy_matches(
    content: &str,
    title: &str,
    protected: &[TextRange],
    questions: Option<TextRange>,
) -> Vec<LegacyMatch> {
    let lines = lines_with_offsets(content);
    let lower_title = title.to_ascii_lowercase();
    let mut matches = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let (line, line_start) = lines[index];
        let Some(found) = heading_title(line) else {
            index += 1;
            continue;
        };
        if found.to_ascii_lowercase() != lower_title {
            index += 1;
            continue;
        }
        let heading_start = line_start;
        if is_index_within_ranges(heading_start, protected)
            || questions
                .is_some_and(|range| heading_start >= range.start && heading_start < range.end)
        {
            index += 1;
            continue;
        }
        let match_start = if line_start > 0 && content.as_bytes()[line_start - 1] == b'\n' {
            line_start - 1
        } else {
            line_start
        };
        let line_end = line_end_of(line, line_start);
        let body_start = if line_end < content.len() {
            line_end + 1
        } else {
            content.len()
        };
        let mut next_index = None;
        for (offset_index, (candidate, _)) in lines.iter().enumerate().skip(index + 1) {
            if let Some(candidate_title) = heading_title(candidate) {
                let lower_candidate = candidate_title.to_ascii_lowercase();
                if is_known_section_title(candidate_title) && lower_candidate != lower_title {
                    next_index = Some(offset_index);
                    break;
                }
            }
        }
        let mut raw_end = match next_index {
            Some(position) => lines[position].1,
            None => content.len(),
        };
        if let Some(range) = questions {
            if match_start < range.start && raw_end > range.start {
                raw_end = range.start;
            }
        }
        let mut body_end = raw_end;
        while body_end > body_start && content.as_bytes()[body_end - 1] == b'\n' {
            body_end -= 1;
        }
        matches.push(LegacyMatch {
            start: match_start,
            end: body_end,
            body: content[body_start..body_end].to_string(),
            heading_start,
        });
        index = next_index.unwrap_or(lines.len());
    }
    matches
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SectionRange {
    pub(super) key: StructuredKey,
    pub(super) start: usize,
    pub(super) end: usize,
}

pub(super) fn get_structured_section_ranges(
    content: &str,
    questions: Option<TextRange>,
) -> Vec<SectionRange> {
    let mut ranges: Vec<SectionRange> = Vec::new();
    for key in StructuredKey::ORDER {
        for block in find_sentinel_blocks(content, key) {
            ranges.push(SectionRange {
                key,
                start: block.start,
                end: block.end,
            });
        }
        for title in key.legacy_titles() {
            let protected: Vec<TextRange> = ranges
                .iter()
                .map(|range| TextRange {
                    start: range.start,
                    end: range.end,
                })
                .collect();
            for found in legacy_matches(content, title, &protected, questions) {
                if ranges
                    .iter()
                    .any(|range| ranges_overlap(range.start, range.end, found.start, found.end))
                {
                    continue;
                }
                ranges.push(SectionRange {
                    key,
                    start: found.start,
                    end: found.end,
                });
            }
        }
    }
    ranges
}

/// Computes the managed-section ranges and the questions range of an
/// already LF-normalized body, for sharing within one read invocation.
pub(super) fn structured_ranges_lf(content: &str) -> (Vec<SectionRange>, Option<TextRange>) {
    let questions = find_task_question_range(content);
    let ranges = get_structured_section_ranges(content, questions);
    (ranges, questions)
}

/// Extracts the managed structured sections from an already
/// LF-normalized body, reusing ranges computed by the caller.
#[must_use]
pub(super) fn get_structured_sections_lf(
    source: &str,
    ranges: &[SectionRange],
    questions: Option<TextRange>,
) -> StructuredSections {
    let mut values = StructuredSections::default();
    for key in StructuredKey::ORDER {
        let others: Vec<TextRange> = ranges
            .iter()
            .filter(|range| range.key != key)
            .map(|range| TextRange {
                start: range.start,
                end: range.end,
            })
            .collect();
        let block = find_sentinel_blocks(source, key)
            .into_iter()
            .find(|block| !is_index_within_ranges(block.start, &others));
        let body = if let Some(block) = block {
            source[block.body_start..block.body_end].to_string()
        } else {
            let mut found = None;
            for title in key.legacy_titles() {
                let matches = legacy_matches(source, title, &others, questions);
                if let Some(first) = matches.into_iter().next() {
                    found = Some(first.body);
                    break;
                }
            }
            found.unwrap_or_default()
        };
        let trimmed = body.trim();
        let value = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        match key {
            StructuredKey::Description => values.description = value,
            StructuredKey::ImplementationPlan => values.implementation_plan = value,
            StructuredKey::ImplementationNotes => values.implementation_notes = value,
            StructuredKey::FinalSummary => values.final_summary = value,
        }
    }
    values
}

/// Extracts the managed structured sections from a task body.
#[must_use]
pub fn get_structured_sections(content: &str) -> StructuredSections {
    let source = super::spans::lf_cow(content);
    let (ranges, questions) = structured_ranges_lf(&source);
    get_structured_sections_lf(&source, &ranges, questions)
}
fn find_heading_in_body(body: &str) -> Option<String> {
    let lines = lines_with_offsets(body);
    let mut fence: Option<FenceSpec> = None;
    let mut html_block: Option<HtmlBlockState> = None;
    let mut container_columns: Vec<usize> = Vec::new();
    for (line, _) in lines {
        if let Some(active) = fence {
            if closes_fence(line, active, &container_columns) {
                fence = None;
            }
            continue;
        }
        if let Some(state) = html_block.as_ref() {
            if html_block_ends(state, line) {
                html_block = None;
            }
            continue;
        }
        update_list_containers(line, &mut container_columns);
        if let Some(opened) = match_fence_opener(line, &container_columns) {
            fence = Some(opened);
            continue;
        }
        if let Some(state) = match_html_block_start(line, &container_columns) {
            html_block = Some(state);
            continue;
        }
        let indent = leading_space_count(line);
        if indent <= 3 {
            let rest = &line[indent..];
            if rest.starts_with("## ") || rest.starts_with("##\t") {
                return Some(line.trim_end().to_string());
            }
        }
    }
    None
}

fn must_keep_legacy_section(
    key: StructuredKey,
    body: &str,
    next_body: &str,
) -> Result<bool, String> {
    let Some(heading) = find_heading_in_body(body) else {
        return Ok(false);
    };
    if collapse_blank_lines(next_body).starts_with(&collapse_blank_lines(body.trim())) {
        return Ok(true);
    }
    Err(format!(
        "Cannot replace {} without section markers: \"{}\" may be a separate section. Ask the user to put {} after \"## {}\" and {} after the intended body in the Markdown file, then retry.",
        key.title(),
        heading,
        key.begin_marker(),
        key.title(),
        key.end_marker()
    ))
}

pub(super) fn strip_section_instances(
    content: &str,
    key: StructuredKey,
    next_body: &str,
) -> Result<(String, bool), String> {
    let mut stripped = content.to_string();
    let mut blocks = find_sentinel_blocks(content, key);
    blocks.sort_by(|a, b| b.start.cmp(&a.start));
    for block in blocks {
        stripped = format!("{}{}", &stripped[..block.start], &stripped[block.end..]);
    }
    let protected = resolve_known_sentinel_ranges(&tokenize_known_sentinels(&stripped));
    let mut preserve_legacy = false;
    let matches = legacy_matches(&stripped, key.title(), &[], None);
    for found in matches.into_iter().rev() {
        if !is_index_within_ranges(found.heading_start, &protected) {
            preserve_legacy =
                must_keep_legacy_section(key, &found.body, next_body)? || preserve_legacy;
        }
        stripped = format!("{}\n{}", &stripped[..found.start], &stripped[found.end..]);
    }
    Ok((
        collapse_blank_lines(&stripped).trim_end().to_string(),
        preserve_legacy,
    ))
}

pub(super) fn build_section_block(key: StructuredKey, body: &str, legacy: bool) -> String {
    let normalized = collapse_blank_lines(body.replace("\r\n", "\n").trim_end());
    if legacy {
        return format!("## {}\n\n{}", key.title(), normalized);
    }
    let content = if normalized.is_empty() {
        String::new()
    } else {
        format!("{normalized}\n")
    };
    format!(
        "## {}\n\n{}\n{}{}",
        key.title(),
        key.begin_marker(),
        content,
        key.end_marker()
    )
}
/// Rejects section input that carries the section's own sentinel as a whole line.
///
/// Inline mentions stay legal; wrapping nested markers would hide content from
/// every reader.
pub fn assert_section_input_has_no_marker_lines(
    value: Option<&str>,
    key: StructuredKey,
) -> Result<(), String> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.is_empty() {
        return Ok(());
    }
    let begin = key.begin_marker();
    let end = key.end_marker();
    for line in value.replace("\r\n", "\n").split('\n') {
        let trimmed = line.trim_end();
        if trimmed == begin || trimmed == end {
            return Err(format!(
                "{} content cannot contain the reserved marker line \"{}\". Indent it with a space to include it as literal text.",
                key.title(),
                trimmed
            ));
        }
    }
    Ok(())
}
