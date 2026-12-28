//! Structured Markdown section handling compatible with Backlog.md.
//!
//! Task bodies carry managed sections (description, plan, notes, final
//! summary, acceptance criteria, Definition of Done and comments) delimited by
//! whole-line sentinel markers. This module locates, parses and rewrites those
//! sections while preserving outside bytes, honoring CommonMark code fences and
//! HTML blocks for blank-line normalization, and protecting legacy sections
//! without markers from destructive rewrites.

use crate::task::ChecklistItem;

const BACKTICK: char = '\u{60}';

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

/// Checklist families managed as structured sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecklistKind {
    /// Acceptance Criteria.
    AcceptanceCriteria,
    /// Definition of Done.
    DefinitionOfDone,
}

impl ChecklistKind {
    /// Section title.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::AcceptanceCriteria => "Acceptance Criteria",
            Self::DefinitionOfDone => "Definition of Done",
        }
    }

    /// Full section header.
    #[must_use]
    pub fn section_header(self) -> String {
        format!("## {}", self.title())
    }

    /// Marker family identifier.
    #[must_use]
    pub fn marker_id(self) -> &'static str {
        match self {
            Self::AcceptanceCriteria => "AC",
            Self::DefinitionOfDone => "DOD",
        }
    }

    /// Begin marker line.
    #[must_use]
    pub fn begin_marker(self) -> String {
        format!("<!-- {}:BEGIN -->", self.marker_id())
    }

    /// End marker line.
    #[must_use]
    pub fn end_marker(self) -> String {
        format!("<!-- {}:END -->", self.marker_id())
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
    fn value(&self, key: StructuredKey) -> Option<&str> {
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

const ACCEPTANCE_CRITERIA_TITLE: &str = "Acceptance Criteria";
const DEFINITION_OF_DONE_TITLE: &str = "Definition of Done";
const COMMENTS_TITLE: &str = "Comments";
const COMMENTS_SECTION_HEADER: &str = "## Comments";
const COMMENTS_BEGIN_MARKER: &str = "<!-- COMMENTS:BEGIN -->";
const COMMENTS_END_MARKER: &str = "<!-- COMMENTS:END -->";
const COMMENT_BEGIN_MARKER: &str = "<!-- COMMENT:BEGIN -->";
const COMMENT_END_MARKER: &str = "<!-- COMMENT:END -->";
const COMMENT_DELIMITER: &str = "---";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextRange {
    start: usize,
    end: usize,
}

fn ranges_overlap(a_start: usize, a_end: usize, b_start: usize, b_end: usize) -> bool {
    a_start < b_end && b_start < a_end
}

fn is_index_within_ranges(index: usize, ranges: &[TextRange]) -> bool {
    ranges
        .iter()
        .any(|range| index >= range.start && index < range.end)
}

fn normalize_lf(content: &str) -> (String, bool) {
    let use_crlf = content.contains("\r\n");
    (content.replace("\r\n", "\n"), use_crlf)
}

fn restore_line_endings(text: &str, use_crlf: bool) -> String {
    if use_crlf {
        text.replace('\n', "\r\n")
    } else {
        text.to_string()
    }
}

fn lines_with_offsets(text: &str) -> Vec<(&str, usize)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for line in text.split('\n') {
        out.push((line, offset));
        offset += line.len() + 1;
    }
    out
}

fn line_end_of(line: &str, start: usize) -> usize {
    start + line.len()
}

fn is_sentinel_line(line: &str) -> bool {
    let trimmed = line.trim_end_matches('\r');
    let Some(rest) = trimmed.strip_prefix("<!-- SECTION:") else {
        return false;
    };
    let Some(rest) = rest.strip_suffix(" -->") else {
        return false;
    };
    let Some((family, kind)) = rest.split_once(':') else {
        return false;
    };
    if !matches!(kind, "BEGIN" | "END") {
        return false;
    }
    let Some(first) = family.chars().next() else {
        return false;
    };
    first.is_ascii_uppercase()
        && family
            .chars()
            .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
}

#[derive(Clone, Copy)]
struct FenceSpec {
    character: char,
    min_length: usize,
}

#[derive(Clone)]
enum HtmlEnd {
    ContainsCaseInsensitive(String),
    Contains(&'static str),
    CommentEnd,
    BlankLineOnly,
}

#[derive(Clone)]
struct HtmlBlockState {
    end: HtmlEnd,
}

fn leading_space_count(line: &str) -> usize {
    line.chars().take_while(|ch| *ch == ' ').count()
}

fn list_item_content_column(line: &str) -> Option<usize> {
    let indent = leading_space_count(line);
    let rest = &line[indent..];
    let marker_len = if rest.starts_with('-') || rest.starts_with('+') || rest.starts_with('*') {
        1
    } else {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        let after = &rest[digits..];
        if !(after.starts_with('.') || after.starts_with(')')) {
            return None;
        }
        digits + 1
    };
    let after_marker = &rest[marker_len..];
    let trailing = after_marker
        .chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .count();
    if trailing == 0 && !after_marker.is_empty() {
        return None;
    }
    Some(indent + marker_len + trailing)
}

fn update_list_containers(line: &str, container_columns: &mut Vec<usize>) {
    let leading = leading_space_count(line);
    while container_columns.last().copied().unwrap_or(0) > leading {
        container_columns.pop();
    }
    if let Some(column) = list_item_content_column(line) {
        container_columns.push(column);
    }
}

fn is_within_container_indent(indent: usize, container_columns: &[usize]) -> bool {
    indent <= 3
        || container_columns
            .iter()
            .any(|base| indent >= *base && indent - *base <= 3)
}

fn match_fence_opener(line: &str, container_columns: &[usize]) -> Option<FenceSpec> {
    let indent = leading_space_count(line);
    if !is_within_container_indent(indent, container_columns) {
        return None;
    }
    let remainder = &line[indent..];
    let character = remainder.chars().next()?;
    if character != BACKTICK && character != '~' {
        return None;
    }
    let run = remainder.chars().take_while(|ch| *ch == character).count();
    if run < 3 {
        return None;
    }
    let info = &remainder[run..];
    if character == BACKTICK && info.contains(BACKTICK) {
        return None;
    }
    Some(FenceSpec {
        character,
        min_length: run,
    })
}

fn closes_fence(line: &str, fence: FenceSpec, container_columns: &[usize]) -> bool {
    let indent = leading_space_count(line);
    if !is_within_container_indent(indent, container_columns) {
        return false;
    }
    let remainder = &line[indent..];
    let run = remainder
        .chars()
        .take_while(|ch| *ch == fence.character)
        .count();
    if run < fence.min_length {
        return false;
    }
    remainder[run..].chars().all(|ch| ch == ' ' || ch == '\t')
}

const HTML_BLOCK_TAGS: [&str; 62] = [
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];

fn strip_up_to_three_spaces(text: &str) -> Option<&str> {
    let spaces = leading_space_count(text);
    if spaces > 3 {
        return None;
    }
    Some(&text[spaces..])
}

fn html_block_tag_opening(relative: &str) -> bool {
    let Some(rest) = strip_up_to_three_spaces(relative) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('<') else {
        return false;
    };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let name: String = rest
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
        .collect();
    if name.is_empty() {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if !HTML_BLOCK_TAGS.contains(&lower.as_str()) {
        return false;
    }
    let after = &rest[name.len()..];
    after.is_empty()
        || after.starts_with('\t')
        || after.starts_with(' ')
        || after.starts_with('/')
        || after.starts_with('>')
}

fn html_complete_tag_line(relative: &str) -> bool {
    let Some(rest) = strip_up_to_three_spaces(relative) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('<') else {
        return false;
    };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let name_len = 1 + rest[1..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
        .count();
    let after_name = &rest[name_len..];
    let after_attrs = if let Some(text) = after_name.strip_prefix('>') {
        text
    } else if after_name.starts_with(' ') || after_name.starts_with('\t') {
        let trimmed = after_name.trim_start_matches([' ', '\t']);
        let Some(position) = trimmed.find('>') else {
            return false;
        };
        let before = &trimmed[..position];
        if before.contains('<') || before.contains('>') {
            return false;
        }
        &trimmed[position + 1..]
    } else {
        return false;
    };
    after_attrs.chars().all(|ch| ch == ' ' || ch == '\t')
}

fn match_html_block_start(line: &str, container_columns: &[usize]) -> Option<HtmlBlockState> {
    let base = container_columns.last().copied().unwrap_or(0);
    let relative = if base > 0 && leading_space_count(line) >= base {
        &line[base..]
    } else {
        line
    };
    let Some(trimmed) = strip_up_to_three_spaces(relative) else {
        return None;
    };
    let lower = trimmed.to_ascii_lowercase();
    for name in ["script", "pre", "style", "textarea"] {
        let opening = format!("<{name}");
        if lower.starts_with(&opening) {
            let after = &trimmed[opening.len()..];
            if after.is_empty()
                || after.starts_with('\t')
                || after.starts_with(' ')
                || after.starts_with('/')
                || after.starts_with('>')
            {
                let closing = format!("</{name}>");
                if lower.contains(&closing) {
                    return None;
                }
                return Some(HtmlBlockState {
                    end: HtmlEnd::ContainsCaseInsensitive(closing),
                });
            }
        }
    }
    if let Some(rest) = trimmed.strip_prefix("<!--") {
        if rest.contains("-->") || rest.contains("--!>") {
            return None;
        }
        return Some(HtmlBlockState {
            end: HtmlEnd::CommentEnd,
        });
    }
    if let Some(rest) = trimmed.strip_prefix("<?") {
        return if rest.contains("?>") {
            None
        } else {
            Some(HtmlBlockState {
                end: HtmlEnd::Contains("?>"),
            })
        };
    }
    if trimmed.len() >= 3
        && trimmed.starts_with("<!")
        && trimmed.as_bytes()[2].is_ascii_alphabetic()
    {
        let rest = &trimmed[2..];
        return if rest.contains('>') {
            None
        } else {
            Some(HtmlBlockState {
                end: HtmlEnd::Contains(">"),
            })
        };
    }
    if let Some(rest) = trimmed.strip_prefix("<![CDATA[") {
        return if rest.contains("]]>") {
            None
        } else {
            Some(HtmlBlockState {
                end: HtmlEnd::Contains("]]>"),
            })
        };
    }
    if html_block_tag_opening(relative) || html_complete_tag_line(relative) {
        return Some(HtmlBlockState {
            end: HtmlEnd::BlankLineOnly,
        });
    }
    None
}

fn html_block_ends(state: &HtmlBlockState, line: &str) -> bool {
    match &state.end {
        HtmlEnd::ContainsCaseInsensitive(needle) => line.to_ascii_lowercase().contains(needle),
        HtmlEnd::Contains(needle) => line.contains(needle),
        HtmlEnd::CommentEnd => line.contains("-->") || line.contains("--!>"),
        HtmlEnd::BlankLineOnly => line.trim().is_empty(),
    }
}

/// Collapses runs of two or more blank lines to a single blank line in prose,
/// leaving newlines inside CommonMark code fences and raw HTML blocks untouched.
pub fn collapse_blank_lines(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut pending_blank_lines = 0usize;
    let mut fence: Option<FenceSpec> = None;
    let mut html_block: Option<HtmlBlockState> = None;
    let mut container_columns: Vec<usize> = Vec::new();
    for line in text.split('\n') {
        if let Some(active) = fence {
            lines.push(line.to_string());
            if closes_fence(line, active, &container_columns) {
                fence = None;
            }
            continue;
        }
        if is_sentinel_line(line) {
            html_block = None;
            container_columns.clear();
        }
        if line.is_empty() {
            if html_block
                .as_ref()
                .is_some_and(|state| matches!(state.end, HtmlEnd::BlankLineOnly))
            {
                html_block = None;
            }
            pending_blank_lines += 1;
            continue;
        }
        if pending_blank_lines > 0 {
            lines.push(String::new());
            pending_blank_lines = 0;
        }
        lines.push(line.to_string());
        if let Some(state) = html_block.as_ref() {
            if html_block_ends(state, line) {
                html_block = None;
            }
            continue;
        }
        update_list_containers(line, &mut container_columns);
        fence = match_fence_opener(line, &container_columns);
        if fence.is_none() {
            html_block = match_html_block_start(line, &container_columns);
        }
    }
    if pending_blank_lines > 0 {
        lines.push(String::new());
    }
    lines.join("\n")
}

#[derive(Debug, Clone)]
struct SentinelToken {
    family: String,
    kind: &'static str,
    start: usize,
    end: usize,
}

fn tokenize_known_sentinels(content: &str) -> Vec<SentinelToken> {
    let mut tokens = Vec::new();
    for (line, start) in lines_with_offsets(content) {
        let trimmed_end = line.trim_end_matches(['\t', ' ']);
        let Some(rest) = trimmed_end.strip_prefix("<!-- ") else {
            continue;
        };
        let Some(rest) = rest.strip_suffix(" -->") else {
            continue;
        };
        let Some((family, kind)) = rest.split_once(':') else {
            continue;
        };
        let kind = match kind {
            "BEGIN" => "BEGIN",
            "END" => "END",
            _ => continue,
        };
        let valid_family = match family {
            "COMMENTS" | "COMMENT" | "AC" | "DOD" => true,
            other => {
                if let Some(name) = other.strip_prefix("SECTION:") {
                    name.chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_uppercase())
                        && name
                            .chars()
                            .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
                } else {
                    false
                }
            }
        };
        if !valid_family {
            continue;
        }
        let end = start + trimmed_end.len();
        tokens.push(SentinelToken {
            family: family.to_string(),
            kind,
            start,
            end,
        });
    }
    tokens
}

fn merge_ranges(mut ranges: Vec<TextRange>) -> Vec<TextRange> {
    ranges.sort_by(|a, b| a.start.cmp(&b.start).then(a.end.cmp(&b.end)));
    let mut merged: Vec<TextRange> = Vec::new();
    for range in ranges {
        if let Some(previous) = merged.last_mut() {
            if range.start <= previous.end {
                previous.end = previous.end.max(range.end);
                continue;
            }
        }
        merged.push(range);
    }
    merged
}

fn pair_foreign_family(tokens: &[SentinelToken]) -> Vec<TextRange> {
    let mut pending: Vec<&SentinelToken> = Vec::new();
    let mut ranges = Vec::new();
    for token in tokens {
        if token.kind == "BEGIN" {
            pending.push(token);
            continue;
        }
        if let Some(begin) = pending.pop() {
            ranges.push(TextRange {
                start: begin.start,
                end: token.end,
            });
        }
    }
    ranges
}

fn resolve_known_sentinel_ranges(tokens: &[SentinelToken]) -> Vec<TextRange> {
    let mut families: Vec<&str> = tokens.iter().map(|token| token.family.as_str()).collect();
    families.sort_unstable();
    families.dedup();
    let mut ranges = Vec::new();
    for family in families {
        let filtered: Vec<SentinelToken> = tokens
            .iter()
            .filter(|token| token.family == family)
            .cloned()
            .collect();
        ranges.extend(pair_foreign_family(&filtered));
    }
    merge_ranges(ranges)
}

#[derive(Debug, Clone)]
struct SentinelBlock {
    start: usize,
    body_start: usize,
    body_end: usize,
    end: usize,
}

fn find_sentinel_blocks(content: &str, key: StructuredKey) -> Vec<SentinelBlock> {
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

fn find_task_question_range(content: &str) -> Option<TextRange> {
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
struct LegacyMatch {
    start: usize,
    end: usize,
    body: String,
    heading_start: usize,
}

fn legacy_matches(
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
struct SectionRange {
    key: StructuredKey,
    start: usize,
    end: usize,
}

fn get_structured_section_ranges(content: &str, questions: Option<TextRange>) -> Vec<SectionRange> {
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

/// Extracts the managed structured sections from a task body.
#[must_use]
pub fn get_structured_sections(content: &str) -> StructuredSections {
    let source = content.replace("\r\n", "\n");
    let questions = find_task_question_range(&source);
    let ranges = get_structured_section_ranges(&source, questions);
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
        let block = find_sentinel_blocks(&source, key)
            .into_iter()
            .find(|block| !is_index_within_ranges(block.start, &others));
        let body = if let Some(block) = block {
            source[block.body_start..block.body_end].to_string()
        } else {
            let mut found = None;
            for title in key.legacy_titles() {
                let matches = legacy_matches(&source, title, &others, questions);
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

fn strip_section_instances(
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

fn build_section_block(key: StructuredKey, body: &str, legacy: bool) -> String {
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

fn find_comments_sentinel(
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

fn comments_legacy_match(content: &str, protected: &[TextRange]) -> Option<LegacyMatch> {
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

fn find_section_end_index(content: &str, title: &str) -> Option<usize> {
    let lower = title.trim().to_ascii_lowercase();
    if lower == ACCEPTANCE_CRITERIA_TITLE.to_ascii_lowercase() {
        return find_checklist_section_ranges(
            content,
            ChecklistKind::AcceptanceCriteria,
            None,
            false,
        )
        .first()
        .map(|range| range.end);
    }
    if lower == DEFINITION_OF_DONE_TITLE.to_ascii_lowercase() {
        return find_checklist_section_ranges(
            content,
            ChecklistKind::DefinitionOfDone,
            None,
            false,
        )
        .first()
        .map(|range| range.end);
    }
    let sentinel_ranges = resolve_known_sentinel_ranges(&tokenize_known_sentinels(content));
    if lower == COMMENTS_TITLE.to_ascii_lowercase() {
        if let Some((_, end, _)) = find_comments_sentinel(content, &sentinel_ranges) {
            return Some(end);
        }
    } else if let Some(block) = find_sentinel_block_for_title(content, title, &sentinel_ranges) {
        return Some(block.end);
    }
    let legacy = if lower == COMMENTS_TITLE.to_ascii_lowercase() {
        comments_legacy_match(content, &sentinel_ranges)
    } else {
        legacy_matches(content, title.trim(), &sentinel_ranges, None)
            .into_iter()
            .next()
    };
    legacy.map(|found| found.end)
}

fn find_sentinel_block_for_title(
    content: &str,
    title: &str,
    masked_ranges: &[TextRange],
) -> Option<SentinelBlock> {
    let normalized = title.trim().to_ascii_lowercase();
    for key in StructuredKey::ORDER {
        if key.title().to_ascii_lowercase() == normalized {
            return find_sentinel_blocks(content, key)
                .into_iter()
                .find(|block| !is_index_within_ranges(block.start, masked_ranges));
        }
    }
    None
}

fn find_section_start_index(content: &str, title: &str) -> Option<usize> {
    let lower = title.trim().to_ascii_lowercase();
    if lower == ACCEPTANCE_CRITERIA_TITLE.to_ascii_lowercase() {
        return find_checklist_section_ranges(
            content,
            ChecklistKind::AcceptanceCriteria,
            None,
            false,
        )
        .first()
        .map(|range| range.start);
    }
    if lower == DEFINITION_OF_DONE_TITLE.to_ascii_lowercase() {
        return find_checklist_section_ranges(
            content,
            ChecklistKind::DefinitionOfDone,
            None,
            false,
        )
        .first()
        .map(|range| range.start);
    }
    let sentinel_ranges = resolve_known_sentinel_ranges(&tokenize_known_sentinels(content));
    if lower == COMMENTS_TITLE.to_ascii_lowercase() {
        if let Some((start, _, _)) = find_comments_sentinel(content, &sentinel_ranges) {
            return Some(start);
        }
    } else if let Some(block) = find_sentinel_block_for_title(content, title, &sentinel_ranges) {
        return Some(block.start);
    }
    let legacy = if lower == COMMENTS_TITLE.to_ascii_lowercase() {
        comments_legacy_match(content, &sentinel_ranges)
    } else {
        legacy_matches(content, title.trim(), &sentinel_ranges, None)
            .into_iter()
            .next()
    };
    legacy.map(|found| found.start)
}

fn insert_after_section(content: &str, title: &str, block: &str) -> (bool, String) {
    if block.trim().is_empty() {
        return (false, content.to_string());
    }
    let Some(position) = find_section_end_index(content, title) else {
        return (false, content.to_string());
    };
    let before = content[..position].trim_end();
    let after = content[position..].trim_start();
    let mut result = String::new();
    result.push_str(before);
    if !before.is_empty() {
        result.push_str("\n\n");
    }
    result.push_str(block);
    if !after.is_empty() {
        result.push_str("\n\n");
        result.push_str(after);
    }
    (true, result)
}

fn insert_before_section(content: &str, title: &str, block: &str) -> (bool, String) {
    if block.trim().is_empty() {
        return (false, content.to_string());
    }
    let Some(position) = find_section_start_index(content, title) else {
        return (false, content.to_string());
    };
    let before = content[..position].trim_end();
    let after = content[position..].trim_start();
    let mut result = String::new();
    result.push_str(before);
    if !before.is_empty() {
        result.push_str("\n\n");
    }
    result.push_str(block);
    if !after.is_empty() {
        result.push_str("\n\n");
        result.push_str(after);
    }
    (true, result)
}

fn insert_at_start(content: &str, block: &str) -> String {
    let trimmed_block = block.trim();
    if trimmed_block.is_empty() {
        return content.to_string();
    }
    let trimmed_content = content.trim();
    if trimmed_content.is_empty() {
        return trimmed_block.to_string();
    }
    format!("{trimmed_block}\n\n{trimmed_content}")
}

fn append_block(content: &str, block: &str) -> String {
    let trimmed_block = block.trim();
    if trimmed_block.is_empty() {
        return content.to_string();
    }
    let trimmed_content = content.trim();
    if trimmed_content.is_empty() {
        return trimmed_block.to_string();
    }
    format!("{trimmed_content}\n\n{trimmed_block}")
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

/// Rewrites the four managed structured sections, preserving outside bytes.
///
/// Missing or empty values remove the corresponding section. Legacy sections
/// without markers are only replaced when their boundary is unambiguous and
/// migrated to the marked format.
pub fn update_structured_sections(
    content: &str,
    sections: &StructuredSections,
) -> Result<String, String> {
    for key in StructuredKey::ORDER {
        assert_section_input_has_no_marker_lines(sections.value(key), key)?;
    }
    let (src, use_crlf) = normalize_lf(content);
    let mut working = src;
    let mut legacy_sections: Vec<StructuredKey> = Vec::new();
    for key in StructuredKey::ORDER {
        let next = sections
            .value(key)
            .unwrap_or("")
            .replace("\r\n", "\n")
            .trim()
            .to_string();
        let (content, preserve_legacy) = strip_section_instances(&working, key, &next)?;
        working = content;
        if preserve_legacy {
            legacy_sections.push(key);
        }
    }
    let working = working.trim().to_string();
    let description = sections.description.as_deref().map(str::trim).unwrap_or("");
    let plan = sections
        .implementation_plan
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    let notes = sections
        .implementation_notes
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    let final_summary = sections
        .final_summary
        .as_deref()
        .map(str::trim)
        .unwrap_or("");

    let mut tail = working;
    if !plan.is_empty() {
        let block = build_section_block(
            StructuredKey::ImplementationPlan,
            plan,
            legacy_sections.contains(&StructuredKey::ImplementationPlan),
        );
        let mut result = insert_after_section(&tail, DEFINITION_OF_DONE_TITLE, &block);
        if !result.0 {
            result = insert_after_section(&tail, ACCEPTANCE_CRITERIA_TITLE, &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, "Description", &block);
        }
        if result.0 {
            tail = result.1;
        } else {
            tail = insert_at_start(&tail, &block);
        }
    }
    if !notes.is_empty() {
        let block = build_section_block(
            StructuredKey::ImplementationNotes,
            notes,
            legacy_sections.contains(&StructuredKey::ImplementationNotes),
        );
        let mut result = insert_after_section(&tail, "Implementation Plan", &block);
        if !result.0 {
            result = insert_after_section(&tail, DEFINITION_OF_DONE_TITLE, &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, ACCEPTANCE_CRITERIA_TITLE, &block);
        }
        if !result.0 {
            result = insert_before_section(&tail, COMMENTS_TITLE, &block);
        }
        if !result.0 {
            result = insert_before_section(&tail, "Final Summary", &block);
        }
        if result.0 {
            tail = result.1;
        } else {
            tail = append_block(&tail, &block);
        }
    }
    if !final_summary.is_empty() {
        let block = build_section_block(
            StructuredKey::FinalSummary,
            final_summary,
            legacy_sections.contains(&StructuredKey::FinalSummary),
        );
        let mut result = insert_after_section(&tail, COMMENTS_TITLE, &block);
        if !result.0 {
            result = insert_after_section(&tail, "Implementation Notes", &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, "Implementation Plan", &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, DEFINITION_OF_DONE_TITLE, &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, ACCEPTANCE_CRITERIA_TITLE, &block);
        }
        if result.0 {
            tail = result.1;
        } else {
            tail = append_block(&tail, &block);
        }
    }
    let output = if !description.is_empty() {
        let block = build_section_block(
            StructuredKey::Description,
            description,
            legacy_sections.contains(&StructuredKey::Description),
        );
        insert_at_start(&tail, &block)
    } else {
        tail
    };
    let final_output = collapse_blank_lines(&output).trim().to_string();
    Ok(restore_line_endings(&final_output, use_crlf))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SentinelState {
    None,
    Balanced,
    Ambiguous,
}

#[derive(Clone)]
struct SentinelPair {
    start: usize,
    end: usize,
    begin: SentinelToken,
    end_token: SentinelToken,
}

#[derive(Clone)]
struct ChecklistResolution {
    foreign_ranges: Vec<TextRange>,
    target_pairs: Vec<SentinelPair>,
    target_state: SentinelState,
    issue: Option<&'static str>,
}

fn resolve_checklist_sentinels(content: &str, kind: ChecklistKind) -> ChecklistResolution {
    let tokens = tokenize_known_sentinels(content);
    let foreign_tokens: Vec<SentinelToken> = tokens
        .iter()
        .filter(|token| token.family != kind.marker_id())
        .cloned()
        .collect();
    let foreign_ranges = resolve_known_sentinel_ranges(&foreign_tokens);
    let target_tokens: Vec<&SentinelToken> = tokens
        .iter()
        .filter(|token| {
            token.family == kind.marker_id()
                && !is_index_within_ranges(token.start, &foreign_ranges)
        })
        .collect();
    if target_tokens.is_empty() {
        return ChecklistResolution {
            foreign_ranges,
            target_pairs: Vec::new(),
            target_state: SentinelState::None,
            issue: None,
        };
    }
    let mut pairs = Vec::new();
    let mut begin: Option<&SentinelToken> = None;
    for token in target_tokens {
        if token.kind == "BEGIN" {
            if begin.is_some() {
                return ChecklistResolution {
                    foreign_ranges,
                    target_pairs: Vec::new(),
                    target_state: SentinelState::Ambiguous,
                    issue: Some("repeated-begin"),
                };
            }
            begin = Some(token);
            continue;
        }
        let Some(opening) = begin.take() else {
            return ChecklistResolution {
                foreign_ranges,
                target_pairs: Vec::new(),
                target_state: SentinelState::Ambiguous,
                issue: Some("unexpected-end"),
            };
        };
        pairs.push(SentinelPair {
            start: opening.start,
            end: token.end,
            begin: opening.clone(),
            end_token: token.clone(),
        });
    }
    if begin.is_some() {
        return ChecklistResolution {
            foreign_ranges,
            target_pairs: Vec::new(),
            target_state: SentinelState::Ambiguous,
            issue: Some("unclosed-begin"),
        };
    }
    ChecklistResolution {
        foreign_ranges,
        target_pairs: pairs,
        target_state: SentinelState::Balanced,
        issue: None,
    }
}

fn assert_unambiguous_checklist_sentinels(
    resolution: &ChecklistResolution,
    kind: ChecklistKind,
) -> Result<(), String> {
    if resolution.target_state != SentinelState::Ambiguous {
        return Ok(());
    }
    let detail = match resolution.issue {
        Some("unexpected-end") => format!(
            "found {} without a preceding {}",
            kind.end_marker(),
            kind.begin_marker()
        ),
        Some("repeated-begin") => format!(
            "found a second {} before the matching {}",
            kind.begin_marker(),
            kind.end_marker()
        ),
        _ => format!(
            "found {} without a following {}",
            kind.begin_marker(),
            kind.end_marker()
        ),
    };
    Err(format!("Malformed {} markers: {detail}.", kind.title()))
}

fn parse_checklist_body(
    body: &str,
    marked: bool,
    masked_ranges: &[TextRange],
) -> Vec<ChecklistItem> {
    let mut items = Vec::new();
    for (line, start) in lines_with_offsets(body) {
        if is_index_within_ranges(start, masked_ranges) {
            continue;
        }
        let (is_checked, rest) = if let Some(rest) = line.strip_prefix("- [ ] ") {
            (false, rest)
        } else if let Some(rest) = line.strip_prefix("- [x] ") {
            (true, rest)
        } else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        let text = if marked {
            let Some(after_hash) = rest.strip_prefix('#') else {
                continue;
            };
            let digits = after_hash.chars().take_while(char::is_ascii_digit).count();
            if digits == 0 {
                continue;
            }
            let Some(text) = after_hash[digits..].strip_prefix(' ') else {
                continue;
            };
            text
        } else {
            rest
        };
        items.push(ChecklistItem {
            index: items.len() as u32 + 1,
            text: text.to_string(),
            checked: is_checked,
        });
    }
    items
}

fn find_checklist_header_start(
    content: &str,
    marker_start: usize,
    kind: ChecklistKind,
) -> Option<usize> {
    let prefix = &content[..marker_start];
    let lines = lines_with_offsets(prefix);
    let (last_line, _) = lines.last().copied()?;
    if !last_line.chars().all(|ch| ch == ' ' || ch == '\t') {
        return None;
    }
    let mut index = lines.len().saturating_sub(1);
    let header = kind.section_header();
    while index > 0 {
        let (line, start) = lines[index - 1];
        if line.trim().is_empty() {
            index -= 1;
            continue;
        }
        if line.trim_end().eq_ignore_ascii_case(&header) {
            return Some(start);
        }
        return None;
    }
    None
}

#[derive(Clone)]
struct ChecklistSectionRange {
    start: usize,
    end: usize,
    body: String,
    masked_ranges: Vec<TextRange>,
    marked: bool,
    has_checklist_items: bool,
}

fn ranges_relative_to_body(
    ranges: &[TextRange],
    body_start: usize,
    body_end: usize,
) -> Vec<TextRange> {
    ranges
        .iter()
        .filter(|range| ranges_overlap(range.start, range.end, body_start, body_end))
        .map(|range| TextRange {
            start: range.start.max(body_start) - body_start,
            end: range.end.min(body_end) - body_start,
        })
        .collect()
}

fn top_level_headings(content: &str, sentinel_ranges: &[TextRange]) -> Vec<(usize, usize, String)> {
    let mut headings = Vec::new();
    for (line, start) in lines_with_offsets(content) {
        if is_index_within_ranges(start, sentinel_ranges) {
            continue;
        }
        let Some(rest) = line.strip_prefix("##") else {
            continue;
        };
        let mut chars = rest.chars();
        match chars.next() {
            Some(' ') | Some('\t') => {}
            _ => continue,
        }
        let title = rest[1..].trim();
        if title.is_empty() {
            continue;
        }
        let line_end = start + line.len();
        let body_start = if line_end < content.len() {
            line_end + 1
        } else {
            line_end
        };
        headings.push((start, body_start, title.to_string()));
    }
    headings
}

fn find_checklist_section_ranges(
    content: &str,
    kind: ChecklistKind,
    resolution: Option<ChecklistResolution>,
    include_legacy_with_marked: bool,
) -> Vec<ChecklistSectionRange> {
    let resolution = resolution.unwrap_or_else(|| resolve_checklist_sentinels(content, kind));
    if resolution.target_state == SentinelState::Ambiguous {
        return Vec::new();
    }
    let mut ranges: Vec<ChecklistSectionRange> = Vec::new();
    for pair in &resolution.target_pairs {
        let Some(start) = find_checklist_header_start(content, pair.begin.start, kind) else {
            continue;
        };
        if is_index_within_ranges(start, &resolution.foreign_ranges) {
            continue;
        }
        let raw_body = &content[pair.begin.end..pair.end_token.start];
        let leading = raw_body
            .char_indices()
            .take_while(|(_, ch)| *ch == ' ' || *ch == '\t' || *ch == '\n')
            .find(|(_, ch)| *ch == '\n')
            .map(|(index, ch)| {
                if raw_body[..index].chars().all(|c| c == ' ' || c == '\t') {
                    index + ch.len_utf8()
                } else {
                    0
                }
            })
            .unwrap_or(0);
        let body_start = pair.begin.end + leading;
        let body_end = pair.end_token.start;
        let body = content[body_start..body_end].to_string();
        let masked_ranges =
            ranges_relative_to_body(&resolution.foreign_ranges, body_start, body_end);
        let has_checklist_items = !parse_checklist_body(&body, true, &masked_ranges).is_empty();
        ranges.push(ChecklistSectionRange {
            start,
            end: pair.end,
            body,
            masked_ranges,
            marked: true,
            has_checklist_items,
        });
    }
    ranges.sort_by_key(|range| range.start);
    if !ranges.is_empty() && !include_legacy_with_marked {
        return ranges;
    }
    let headings = top_level_headings(content, &resolution.foreign_ranges);
    for (index, (heading_start, heading_body_start, title)) in headings.iter().enumerate() {
        if title.to_ascii_lowercase() != kind.title().to_ascii_lowercase() {
            continue;
        }
        let end = headings
            .get(index + 1)
            .map(|(next_start, _, _)| *next_start)
            .unwrap_or(content.len());
        if ranges
            .iter()
            .any(|range| ranges_overlap(range.start, range.end, *heading_start, end))
        {
            continue;
        }
        let body = content[*heading_body_start..end].to_string();
        let masked_ranges =
            ranges_relative_to_body(&resolution.foreign_ranges, *heading_body_start, end);
        let has_checklist_items = !parse_checklist_body(&body, false, &masked_ranges).is_empty();
        ranges.push(ChecklistSectionRange {
            start: *heading_start,
            end,
            body,
            masked_ranges,
            marked: false,
            has_checklist_items,
        });
    }
    ranges.sort_by_key(|range| range.start);
    ranges
}

/// Parses the primary acceptance criteria or Definition of Done checklist.
#[must_use]
pub fn parse_checklist(content: &str, kind: ChecklistKind) -> Vec<ChecklistItem> {
    let src = content.replace("\r\n", "\n");
    let resolution = resolve_checklist_sentinels(&src, kind);
    if resolution.target_state == SentinelState::Ambiguous {
        return Vec::new();
    }
    let ranges = find_checklist_section_ranges(&src, kind, Some(resolution), false);
    let Some(range) = ranges
        .iter()
        .find(|range| range.marked)
        .or_else(|| ranges.iter().find(|range| !range.marked))
    else {
        return Vec::new();
    };
    if !range.marked {
        return parse_checklist_body(&range.body, false, &range.masked_ranges);
    }
    let mut criteria = Vec::new();
    for (line, start) in lines_with_offsets(&range.body) {
        if is_index_within_ranges(start, &range.masked_ranges) {
            continue;
        }
        let is_checked = if line.starts_with("- [ ] ") {
            false
        } else if line.starts_with("- [x] ") {
            true
        } else {
            continue;
        };
        let rest = &line[6..];
        let Some(after_hash) = rest.strip_prefix('#') else {
            continue;
        };
        let digits = after_hash.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 {
            continue;
        }
        let Some(text) = after_hash[digits..].strip_prefix(' ') else {
            continue;
        };
        let Ok(index) = after_hash[..digits].parse::<u32>() else {
            continue;
        };
        criteria.push(ChecklistItem {
            index,
            text: text.to_string(),
            checked: is_checked,
        });
    }
    criteria
}

/// Parses every checklist range, preferring marked sections over legacy ones.
#[must_use]
pub fn parse_all_checklist_items(content: &str, kind: ChecklistKind) -> Vec<ChecklistItem> {
    let src = content.replace("\r\n", "\n");
    let resolution = resolve_checklist_sentinels(&src, kind);
    if resolution.target_state == SentinelState::Ambiguous {
        return Vec::new();
    }
    let mut marked = Vec::new();
    let mut legacy = Vec::new();
    for range in find_checklist_section_ranges(&src, kind, Some(resolution), false) {
        let items = parse_checklist_body(&range.body, range.marked, &range.masked_ranges);
        let target = if range.marked {
            &mut marked
        } else {
            &mut legacy
        };
        for item in items {
            target.push(ChecklistItem {
                index: target.len() as u32 + 1,
                text: item.text,
                checked: item.checked,
            });
        }
    }
    if marked.is_empty() {
        legacy
    } else {
        marked
    }
}

/// Rejects checklist lines that use a checkbox mark other than space or x.
pub fn assert_valid_checklist_marks(content: &str, kind: ChecklistKind) -> Result<(), String> {
    let src = content.replace("\r\n", "\n");
    let resolution = resolve_checklist_sentinels(&src, kind);
    let ranges = find_checklist_section_ranges(&src, kind, Some(resolution.clone()), false);
    if ranges.is_empty() {
        return Ok(());
    }
    let mut fence: Option<FenceSpec> = None;
    let mut html_block: Option<HtmlBlockState> = None;
    let mut container_columns: Vec<usize> = Vec::new();
    for (line, start) in lines_with_offsets(&src) {
        if is_index_within_ranges(start, &resolution.foreign_ranges) {
            continue;
        }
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
        fence = match_fence_opener(line, &container_columns);
        if fence.is_some() {
            continue;
        }
        html_block = match_html_block_start(line, &container_columns);
        if html_block.is_some()
            || !ranges
                .iter()
                .any(|range| start >= range.start && start < range.end)
        {
            continue;
        }
        if let Some(rest) = line.strip_prefix("- [") {
            let mark = rest.chars().next();
            if let Some(mark) = mark {
                if mark != ' ' && mark != 'x' && mark != ']' {
                    let after_mark = &rest[mark.len_utf8()..];
                    if after_mark.starts_with("] ") && after_mark.len() > 2 {
                        return Err(format!(
                            "Invalid {} checkbox mark in row \"{}\". Use [ ] or [x].",
                            kind.title(),
                            line
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn normalize_criterion(value: &str) -> Result<String, String> {
    if value.contains('\n') || value.contains('\r') {
        return Err(
            "Acceptance criteria must be a single line. Add separate criteria for separate items."
                .to_string(),
        );
    }
    Ok(value.trim().to_string())
}

fn checkbox_pattern_match(trimmed: &str) -> Option<&str> {
    let rest = if let Some(rest) = trimmed.strip_prefix("- [ ] ") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("- [x] ") {
        rest
    } else {
        return None;
    };
    if let Some(after_hash) = rest.strip_prefix('#') {
        let digits = after_hash.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 {
            if let Some(after) = after_hash[digits..].strip_prefix(' ') {
                return Some(after);
            }
        }
    }
    Some(rest)
}

fn compose_checklist_body(
    criteria: &[ChecklistItem],
    existing_body: Option<&str>,
    masked_ranges: &[TextRange],
) -> String {
    let mut sorted: Vec<ChecklistItem> = criteria.to_vec();
    sorted.sort_by_key(|item| item.index);
    let mut queue: std::collections::VecDeque<ChecklistItem> = sorted.into();
    let mut lines: Vec<String> = Vec::new();
    let mut next_number = 1u32;
    if let Some(existing) = existing_body {
        let source = existing.replace("\r\n", "\n");
        let mut source_offset = 0usize;
        for line in source.split('\n') {
            let line_start = source_offset;
            source_offset += line.len() + 1;
            let trimmed = line.trim();
            let is_checkbox = !is_index_within_ranges(line_start, masked_ranges)
                && checkbox_pattern_match(trimmed).is_some();
            if is_checkbox {
                let Some(criterion) = queue.pop_front() else {
                    continue;
                };
                lines.push(format!(
                    "- [{}] #{} {}",
                    if criterion.checked { "x" } else { " " },
                    next_number,
                    criterion.text
                ));
                next_number += 1;
            } else {
                lines.push(line.to_string());
            }
        }
    }
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    while let Some(criterion) = queue.pop_front() {
        let last_is_text = lines
            .last()
            .is_some_and(|line| !line.trim().is_empty() && !line.trim().starts_with("- ["));
        if last_is_text {
            lines.push(String::new());
        }
        lines.push(format!(
            "- [{}] #{} {}",
            if criterion.checked { "x" } else { " " },
            next_number,
            criterion.text
        ));
        next_number += 1;
    }
    lines.join("\n")
}

fn format_checklist_section(
    criteria: &[ChecklistItem],
    kind: ChecklistKind,
    existing_body: Option<&str>,
    masked_ranges: Option<&[TextRange]>,
) -> Result<String, String> {
    if kind == ChecklistKind::AcceptanceCriteria {
        for criterion in criteria {
            normalize_criterion(&criterion.text)?;
        }
    }
    let effective_masks: Vec<TextRange> = match masked_ranges {
        Some(ranges) => ranges.to_vec(),
        None => match existing_body {
            Some(body) => resolve_checklist_sentinels(body, kind).foreign_ranges,
            None => Vec::new(),
        },
    };
    let body = compose_checklist_body(criteria, existing_body, &effective_masks);
    if body.trim().is_empty() {
        return Ok(String::new());
    }
    let mut lines = vec![kind.section_header(), kind.begin_marker()];
    lines.extend(body.split('\n').map(str::to_string));
    lines.push(kind.end_marker());
    Ok(lines.join("\n"))
}

/// Replaces the managed checklist section, or creates it when criteria exist.
pub fn update_checklist_content(
    content: &str,
    criteria: &[ChecklistItem],
    kind: ChecklistKind,
) -> Result<String, String> {
    let (src, use_crlf) = normalize_lf(content);
    let resolution = resolve_checklist_sentinels(&src, kind);
    assert_unambiguous_checklist_sentinels(&resolution, kind)?;
    let existing_ranges = find_checklist_section_ranges(&src, kind, Some(resolution), true);
    let mut mutable_ranges: Vec<ChecklistSectionRange> = existing_ranges
        .into_iter()
        .filter(|range| range.marked || range.has_checklist_items)
        .collect();
    if criteria.is_empty() && mutable_ranges.is_empty() {
        return Ok(content.to_string());
    }
    let existing = mutable_ranges.first().cloned();
    let new_section = format_checklist_section(
        criteria,
        kind,
        existing.as_ref().map(|range| range.body.as_str()),
        existing
            .as_ref()
            .map(|range| range.masked_ranges.as_slice()),
    )?;
    mutable_ranges.sort_by(|a, b| b.start.cmp(&a.start));
    let mut stripped = src.clone();
    for range in &mutable_ranges {
        let before = stripped[..range.start].trim_end();
        let after = stripped[range.end..].trim_start();
        stripped = if !before.is_empty() && !after.is_empty() {
            format!("{before}\n\n{after}")
        } else {
            format!("{before}{after}")
        };
    }
    let stripped = stripped.trim().to_string();
    if new_section.is_empty() {
        return Ok(restore_line_endings(&stripped, use_crlf));
    }
    let preceding_titles: &[&str] = if kind == ChecklistKind::AcceptanceCriteria {
        &["Description"]
    } else {
        &["Acceptance Criteria", "Description"]
    };
    for title in preceding_titles {
        let (inserted, content) = insert_after_section(&stripped, title, &new_section);
        if inserted {
            return Ok(restore_line_endings(content.trim(), use_crlf));
        }
    }
    let following_titles: &[&str] = if kind == ChecklistKind::AcceptanceCriteria {
        &[
            "Definition of Done",
            "Implementation Plan",
            "Implementation Notes",
            "Comments",
            "Final Summary",
        ]
    } else {
        &[
            "Implementation Plan",
            "Implementation Notes",
            "Comments",
            "Final Summary",
        ]
    };
    for title in following_titles {
        let (inserted, content) = insert_before_section(&stripped, title, &new_section);
        if inserted {
            return Ok(restore_line_endings(content.trim(), use_crlf));
        }
    }
    Ok(restore_line_endings(
        append_block(&stripped, &new_section).trim(),
        use_crlf,
    ))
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

/// Parses task comments from the managed Comments section.
#[must_use]
pub fn parse_comments(content: &str) -> Vec<TaskComment> {
    let src = content.replace("\r\n", "\n");
    let questions = find_task_question_range(&src);
    let ranges = get_structured_section_ranges(&src, questions);
    let protected: Vec<TextRange> = ranges
        .iter()
        .map(|range| TextRange {
            start: range.start,
            end: range.end,
        })
        .collect();
    let Some((_, _, section_body)) = find_comments_sentinel(&src, &protected) else {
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

fn format_comments_section(comments: &[TaskComment]) -> Result<String, String> {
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

fn strip_comments_section(content: &str) -> String {
    let mut stripped = content.to_string();
    let mut found_ranges = find_all_comments_sections(content);
    found_ranges.sort_by(|a, b| b.0.cmp(&a.0));
    for (start, end) in found_ranges {
        stripped = format!("{}\n{}", &stripped[..start], &stripped[end..]);
    }
    collapse_blank_lines(&stripped).trim_end().to_string()
}

/// Rewrites the managed Comments section, inserting it at the upstream position.
pub fn update_comments_content(content: &str, comments: &[TaskComment]) -> Result<String, String> {
    let (src, use_crlf) = normalize_lf(content);
    let stripped = strip_comments_section(&src).trim().to_string();
    let new_section = format_comments_section(comments)?;
    if new_section.is_empty() {
        return Ok(restore_line_endings(&stripped, use_crlf));
    }
    let mut result = insert_after_section(&stripped, "Implementation Notes", &new_section);
    if !result.0 {
        result = insert_after_section(&stripped, "Implementation Plan", &new_section);
    }
    if !result.0 {
        result = insert_before_section(&stripped, "Final Summary", &new_section);
    }
    if !result.0 {
        result = insert_after_section(&stripped, DEFINITION_OF_DONE_TITLE, &new_section);
    }
    if !result.0 {
        result = insert_after_section(&stripped, ACCEPTANCE_CRITERIA_TITLE, &new_section);
    }
    if !result.0 {
        result = insert_after_section(&stripped, "Description", &new_section);
    }
    let output = if result.0 {
        result.1
    } else {
        append_block(&stripped, &new_section)
    };
    Ok(restore_line_endings(
        collapse_blank_lines(&output).trim(),
        use_crlf,
    ))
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

#[cfg(test)]
mod tests {
    use super::*;

    const LITERAL_NOTES: &str = "The section ends at <!-- SECTION:NOTES:END --> on disk.\n\n <!-- SECTION:NOTES:END -->\n\n```\n<!-- SECTION:DESCRIPTION:BEGIN -->\nstill fenced\n```";

    #[test]
    fn section_input_rejects_own_markers_and_accepts_literals() {
        let error = assert_section_input_has_no_marker_lines(
            Some("x\n<!-- SECTION:NOTES:END -->\ny"),
            StructuredKey::ImplementationNotes,
        )
        .expect_err("reserved marker line");
        assert_eq!(
            error,
            "Implementation Notes content cannot contain the reserved marker line \"<!-- SECTION:NOTES:END -->\". Indent it with a space to include it as literal text."
        );
        assert!(assert_section_input_has_no_marker_lines(
            Some(LITERAL_NOTES),
            StructuredKey::ImplementationNotes
        )
        .is_ok());
        assert!(assert_section_input_has_no_marker_lines(
            Some("inline mention <!-- SECTION:DESCRIPTION:BEGIN -->"),
            StructuredKey::Description
        )
        .is_ok());
    }

    #[test]
    fn fenced_sentinel_examples_do_not_become_section_boundaries() {
        let notes = [
            "intro",
            "",
            "```",
            "<!-- SECTION:DESCRIPTION:BEGIN -->",
            "",
            "",
            "still fenced",
            "```",
            "outro",
        ]
        .join("\n");
        let content = update_structured_sections(
            "# Task\n\nInitial description",
            &StructuredSections {
                description: None,
                implementation_plan: None,
                implementation_notes: Some(notes.clone()),
                final_summary: None,
            },
        )
        .expect("write notes");
        let sections = get_structured_sections(&content);
        assert_eq!(
            sections.implementation_notes.as_deref(),
            Some(notes.as_str())
        );

        let unterminated = ["intro", "", "```", "opened", "", "", "still fenced"].join("\n");
        let summary = ["alpha", "", "", "", "beta"].join("\n");
        let content = update_structured_sections(
            "# Task\n\nInitial description",
            &StructuredSections {
                description: None,
                implementation_plan: None,
                implementation_notes: Some(unterminated.clone()),
                final_summary: Some(summary),
            },
        )
        .expect("write notes and summary");
        let sections = get_structured_sections(&content);
        assert_eq!(
            sections.implementation_notes.as_deref(),
            Some(unterminated.as_str())
        );
        assert_eq!(sections.final_summary.as_deref(), Some("alpha\n\nbeta"));
    }

    #[test]
    fn fenced_checklist_examples_are_not_parsed_as_sections() {
        let content = [
            "## Description",
            "",
            "```markdown",
            "<!-- AC:BEGIN -->",
            "- [ ] #1 example in fence",
            "<!-- AC:END -->",
            "```",
            "",
            "## Acceptance Criteria",
            "<!-- AC:BEGIN -->",
            "- [ ] #1 real one",
            "- [x] #2 real two",
            "<!-- AC:END -->",
        ]
        .join("\n");
        let parsed = parse_all_checklist_items(&content, ChecklistKind::AcceptanceCriteria);
        assert_eq!(
            parsed,
            vec![
                ChecklistItem {
                    index: 1,
                    text: "real one".to_string(),
                    checked: false,
                },
                ChecklistItem {
                    index: 2,
                    text: "real two".to_string(),
                    checked: true,
                },
            ]
        );
        let updated = update_checklist_content(
            &content,
            &[
                ChecklistItem {
                    index: 1,
                    text: "real two".to_string(),
                    checked: true,
                },
                ChecklistItem {
                    index: 2,
                    text: "real one".to_string(),
                    checked: false,
                },
            ],
            ChecklistKind::AcceptanceCriteria,
        )
        .expect("update checklist");
        assert!(updated.contains("<!-- AC:BEGIN -->\n- [ ] #1 example in fence\n<!-- AC:END -->"));
        assert!(updated.contains("- [x] #1 real two\n- [ ] #2 real one"));
    }

    #[test]
    fn legacy_checklist_items_are_reindexed_sequentially() {
        let content = "## Acceptance Criteria\n- [ ] alpha\n- [x] beta\n";
        assert_eq!(
            parse_all_checklist_items(content, ChecklistKind::AcceptanceCriteria),
            vec![
                ChecklistItem {
                    index: 1,
                    text: "alpha".to_string(),
                    checked: false,
                },
                ChecklistItem {
                    index: 2,
                    text: "beta".to_string(),
                    checked: true,
                },
            ]
        );
    }

    #[test]
    fn malformed_checkbox_marks_are_rejected_only_inside_sections() {
        let bad = "## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [~] #1 bad\n<!-- AC:END -->\n";
        let error = assert_valid_checklist_marks(bad, ChecklistKind::AcceptanceCriteria)
            .expect_err("malformed mark");
        assert!(
            error.contains("Invalid Acceptance Criteria checkbox mark in row \"- [~] #1 bad\". Use [ ] or [x]."),
            "unexpected error: {error}"
        );
        let fenced = "## Description\n\n```\n- [~] #1 example\n```\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 good\n<!-- AC:END -->\n";
        assert!(assert_valid_checklist_marks(fenced, ChecklistKind::AcceptanceCriteria).is_ok());
    }

    #[test]
    fn comments_roundtrip_preserves_author_and_timestamp() {
        let (body, author, created) =
            validate_comment_input("Review note", Some("alice"), Some("2026-01-01T10:00:00Z"))
                .expect("valid comment");
        assert_eq!(body, "Review note");
        assert_eq!(author.as_deref(), Some("alice"));
        assert_eq!(created.as_deref(), Some("2026-01-01T10:00:00Z"));
        assert!(validate_comment_input("first\n---\nsecond", None, None)
            .expect_err("delimiter")
            .contains("standalone '---' delimiter"));
        assert!(
            validate_comment_input("<!-- COMMENTS:BEGIN -->", None, None)
                .expect_err("marker")
                .contains("Backlog comment markers")
        );

        let content = "## Description\n\nBody\n\n## Implementation Notes\n\n<!-- SECTION:NOTES:BEGIN -->\nNotes\n<!-- SECTION:NOTES:END -->\n";
        let comments = vec![
            TaskComment {
                index: 1,
                body: "Review note".to_string(),
                created_date: "2026-01-01T10:00:00Z".to_string(),
                author: Some("alice".to_string()),
            },
            TaskComment {
                index: 2,
                body: "Second".to_string(),
                created_date: "2026-01-02T10:00:00Z".to_string(),
                author: None,
            },
        ];
        let updated = update_comments_content(content, &comments).expect("comments");
        assert_eq!(parse_comments(&updated), comments);
        let cleared = update_comments_content(&updated, &[]).expect("clear comments");
        assert!(parse_comments(&cleared).is_empty());
        assert!(!cleared.contains("## Comments"));
        assert!(cleared.contains("Notes"));

        let compact = [
            "## Description",
            "",
            "Task description",
            "",
            "## Comments",
            "",
            "<!-- COMMENTS:BEGIN -->",
            "author: Alex",
            "created: 2026-06-07 21:21",
            "---",
            "test",
            "---",
            "",
            "author: Codex",
            "created: 2026-06-07 21:22",
            "---",
            "second comment",
            "---",
            "<!-- COMMENTS:END -->",
        ]
        .join("\n");
        let parsed = parse_comments(&compact);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].index, 1);
        assert_eq!(parsed[0].body, "test");
        assert_eq!(parsed[0].author.as_deref(), Some("Alex"));
        assert_eq!(parsed[0].created_date, "2026-06-07 21:21");
        assert_eq!(parsed[1].index, 2);
        assert_eq!(parsed[1].body, "second comment");
        assert_eq!(parsed[1].author.as_deref(), Some("Codex"));
    }

    #[test]
    fn repeated_criteria_sections_and_comment_blocks_roundtrip() {
        let repeated = [
            "## Acceptance Criteria",
            "",
            "<!-- AC:BEGIN -->",
            "- [ ] #1 first",
            "- [x] #7 second",
            "<!-- AC:END -->",
            "",
            "## Acceptance Criteria",
            "",
            "<!-- AC:BEGIN -->",
            "- [ ] #3 first",
            "- [x] #4 third",
            "<!-- AC:END -->",
            "",
        ]
        .join("\n");
        let expected = vec![
            ChecklistItem {
                index: 1,
                text: "first".to_string(),
                checked: false,
            },
            ChecklistItem {
                index: 2,
                text: "second".to_string(),
                checked: true,
            },
            ChecklistItem {
                index: 3,
                text: "first".to_string(),
                checked: false,
            },
            ChecklistItem {
                index: 4,
                text: "third".to_string(),
                checked: true,
            },
        ];
        assert_eq!(
            parse_all_checklist_items(&repeated, ChecklistKind::AcceptanceCriteria),
            expected
        );

        let updated =
            update_checklist_content(&repeated, &expected, ChecklistKind::AcceptanceCriteria)
                .expect("repeated criteria sections");
        assert_eq!(updated.matches("<!-- AC:BEGIN -->").count(), 1);
        assert_eq!(
            parse_all_checklist_items(&updated, ChecklistKind::AcceptanceCriteria),
            expected
        );

        let content = "## Description\n\nBody\n";
        let comments = vec![
            TaskComment {
                index: 7,
                body: "Alpha note\nsecond line".to_string(),
                created_date: "2026-01-01T10:00:00Z".to_string(),
                author: Some("alice".to_string()),
            },
            TaskComment {
                index: 0,
                body: "Beta".to_string(),
                created_date: String::new(),
                author: None,
            },
            TaskComment {
                index: 3,
                body: "Gamma again\n\nwith blank".to_string(),
                created_date: "2026-01-03".to_string(),
                author: Some("  bob   smith ".to_string()),
            },
        ];
        let expected_comments = vec![
            TaskComment {
                index: 1,
                body: "Alpha note\nsecond line".to_string(),
                created_date: "2026-01-01T10:00:00Z".to_string(),
                author: Some("alice".to_string()),
            },
            TaskComment {
                index: 2,
                body: "Beta".to_string(),
                created_date: String::new(),
                author: None,
            },
            TaskComment {
                index: 3,
                body: "Gamma again\n\nwith blank".to_string(),
                created_date: "2026-01-03".to_string(),
                author: Some("bob smith".to_string()),
            },
        ];
        let updated = update_comments_content(content, &comments).expect("comment blocks");
        assert_eq!(parse_comments(&updated), expected_comments);
        let rewritten = update_comments_content(&updated, &comments).expect("comment blocks again");
        assert_eq!(parse_comments(&rewritten), expected_comments);
    }
}
