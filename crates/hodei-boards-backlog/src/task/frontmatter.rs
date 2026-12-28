//! Frontmatter analysis: scalar and flow/block decoding plus the
//! top-level key/value walk that feeds `parse_task` (HDB-153).
//! Pure text handling: no filesystem, locking or rendering effects.

use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ListEntry {
    Scalar(String),
    Structured,
}

pub(super) enum FrontValue {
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

pub(super) fn list_scalars(items: &[ListEntry]) -> Vec<String> {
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

pub(super) struct Frontmatter {
    pub(super) values: BTreeMap<String, FrontValue>,
    pub(super) body: String,
}

pub(super) fn parse_frontmatter(content: &str) -> Result<Frontmatter, String> {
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

pub(super) fn scalar_of(values: &BTreeMap<String, FrontValue>, key: &str) -> Option<String> {
    match values.get(key) {
        Some(FrontValue::Scalar(value)) => Some(value.clone()),
        Some(FrontValue::Null) => None,
        _ => None,
    }
}

pub(super) fn list_of(values: &BTreeMap<String, FrontValue>, key: &str) -> Vec<String> {
    match values.get(key) {
        Some(FrontValue::List(items)) => list_scalars(items),
        _ => Vec::new(),
    }
}
