//! Acceptance Criteria and Definition of Done checklist handling.
//!
//! Owns `ChecklistKind`, sentinel resolution for checklists, parsing and
//! section composition. The rewriting orchestration stays in the
//! `structured` facade; this module depends only on `spans`.

use crate::task::ChecklistItem;

use super::spans::{
    closes_fence, html_block_ends, is_index_within_ranges, lf_cow, lines_with_offsets,
    match_fence_opener, match_html_block_start, ranges_overlap, resolve_known_sentinel_ranges,
    tokenize_known_sentinels, update_list_containers, FenceSpec, HtmlBlockState, SentinelToken,
    TextRange,
};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SentinelState {
    None,
    Balanced,
    Ambiguous,
}

#[derive(Clone)]
pub(super) struct SentinelPair {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) begin: SentinelToken,
    pub(super) end_token: SentinelToken,
}

#[derive(Clone)]
pub(super) struct ChecklistResolution {
    pub(super) foreign_ranges: Vec<TextRange>,
    pub(super) target_pairs: Vec<SentinelPair>,
    pub(super) target_state: SentinelState,
    pub(super) issue: Option<&'static str>,
}

pub(super) fn resolve_checklist_sentinels(
    content: &str,
    kind: ChecklistKind,
) -> ChecklistResolution {
    let tokens = tokenize_known_sentinels(content);
    resolve_checklist_sentinels_from_tokens(&tokens, kind)
}

/// Resolves one checklist family from sentinel tokens already computed
/// by the caller, so a single read can tokenize the body once.
pub(super) fn resolve_checklist_sentinels_from_tokens(
    tokens: &[SentinelToken],
    kind: ChecklistKind,
) -> ChecklistResolution {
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

pub(super) fn assert_unambiguous_checklist_sentinels(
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
pub(super) struct ChecklistSectionRange {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) body: String,
    pub(super) masked_ranges: Vec<TextRange>,
    pub(super) marked: bool,
    pub(super) has_checklist_items: bool,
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

pub(super) fn find_checklist_section_ranges(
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
    let src = lf_cow(content);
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

/// Parses every checklist range from an already LF-normalized body,
/// reusing sentinel tokens computed by the caller.
#[must_use]
pub(super) fn parse_all_checklist_items_lf(
    src: &str,
    kind: ChecklistKind,
    tokens: &[SentinelToken],
) -> Vec<ChecklistItem> {
    let resolution = resolve_checklist_sentinels_from_tokens(tokens, kind);
    if resolution.target_state == SentinelState::Ambiguous {
        return Vec::new();
    }
    let mut marked = Vec::new();
    let mut legacy = Vec::new();
    for range in find_checklist_section_ranges(src, kind, Some(resolution), false) {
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

/// Parses every checklist range, preferring marked sections over legacy ones.
#[must_use]
pub fn parse_all_checklist_items(content: &str, kind: ChecklistKind) -> Vec<ChecklistItem> {
    let src = lf_cow(content);
    let tokens = tokenize_known_sentinels(&src);
    parse_all_checklist_items_lf(&src, kind, &tokens)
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

pub(super) fn format_checklist_section(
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
