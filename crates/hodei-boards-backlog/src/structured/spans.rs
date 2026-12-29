//! Byte ranges, line scanning and CommonMark-aware blank-line handling.
//!
//! Lowest layer of `structured`: offsets, line endings, fence and HTML
//! block tracking, and known-sentinel tokenization. No sibling module
//! is imported here, so every other submodule may depend on this one.

const BACKTICK: char = '\u{60}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TextRange {
    pub(super) start: usize,
    pub(super) end: usize,
}

pub(super) fn ranges_overlap(a_start: usize, a_end: usize, b_start: usize, b_end: usize) -> bool {
    a_start < b_end && b_start < a_end
}

pub(super) fn is_index_within_ranges(index: usize, ranges: &[TextRange]) -> bool {
    ranges
        .iter()
        .any(|range| index >= range.start && index < range.end)
}

pub(super) fn normalize_lf(content: &str) -> (String, bool) {
    let use_crlf = content.contains("\r\n");
    (content.replace("\r\n", "\n"), use_crlf)
}

/// LF-normalizes `content` without copying when it has no CRLF pairs.
///
/// The borrowed case is byte-identical to `content.replace("\r\n", "\n")`
/// because that replacement is a no-op without the two-byte sequence.
pub(super) fn lf_cow(content: &str) -> std::borrow::Cow<'_, str> {
    if content.contains("\r\n") {
        std::borrow::Cow::Owned(content.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(content)
    }
}

pub(super) fn restore_line_endings(text: &str, use_crlf: bool) -> String {
    if use_crlf {
        text.replace('\n', "\r\n")
    } else {
        text.to_string()
    }
}

pub(super) fn lines_with_offsets(text: &str) -> Vec<(&str, usize)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for line in text.split('\n') {
        out.push((line, offset));
        offset += line.len() + 1;
    }
    out
}

pub(super) fn line_end_of(line: &str, start: usize) -> usize {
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
pub(super) struct FenceSpec {
    pub(super) character: char,
    pub(super) min_length: usize,
}

#[derive(Clone)]
pub(super) enum HtmlEnd {
    ContainsCaseInsensitive(String),
    Contains(&'static str),
    CommentEnd,
    BlankLineOnly,
}

#[derive(Clone)]
pub(super) struct HtmlBlockState {
    pub(super) end: HtmlEnd,
}

pub(super) fn leading_space_count(line: &str) -> usize {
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

pub(super) fn update_list_containers(line: &str, container_columns: &mut Vec<usize>) {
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

pub(super) fn match_fence_opener(line: &str, container_columns: &[usize]) -> Option<FenceSpec> {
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

pub(super) fn closes_fence(line: &str, fence: FenceSpec, container_columns: &[usize]) -> bool {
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

pub(super) fn match_html_block_start(
    line: &str,
    container_columns: &[usize],
) -> Option<HtmlBlockState> {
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

pub(super) fn html_block_ends(state: &HtmlBlockState, line: &str) -> bool {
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
pub(super) struct SentinelToken {
    pub(super) family: String,
    pub(super) kind: &'static str,
    pub(super) start: usize,
    pub(super) end: usize,
}

pub(super) fn tokenize_known_sentinels(content: &str) -> Vec<SentinelToken> {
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

pub(super) fn resolve_known_sentinel_ranges(tokens: &[SentinelToken]) -> Vec<TextRange> {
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
