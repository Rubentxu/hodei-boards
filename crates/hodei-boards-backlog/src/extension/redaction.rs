//! Pure policy redaction of operational authority in raw extension text.
//!
//! The redaction walks block and flow YAML shapes line by line, replaces
//! every operational authority value with `'[REDACTED]'` and reports the
//! omitted field paths. It performs no validation and no writes: callers
//! in the facade coordinate parsing and reporting around it.

use hodei_boards_core::extension::{is_operational_authority_key, EXTENSION_KEY};

use super::{indent_of, line_info, normalize_key};

fn matching_flow_end(chars: &[char], start: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut index = start;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            if active == '\'' {
                if ch == '\'' {
                    if chars.get(index + 1) == Some(&'\'') {
                        index += 2;
                        continue;
                    }
                    quote = None;
                }
            } else if active == '"' {
                if ch == '\\' {
                    index += 2;
                    continue;
                }
                if ch == '"' {
                    quote = None;
                }
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            candidate if candidate == open => depth += 1,
            candidate if candidate == close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

fn split_top_level_commas(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(active) = quote {
            current.push(ch);
            if active == '\'' {
                if ch == '\'' {
                    if chars.peek() == Some(&'\'') {
                        current.push(chars.next().unwrap_or('\''));
                    } else {
                        quote = None;
                    }
                }
            } else if ch == '\\' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else if ch == '"' {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                current.push(ch);
            }
            '{' | '[' => {
                depth += 1;
                current.push(ch);
            }
            '}' | ']' => {
                depth -= 1;
                current.push(ch);
            }
            ',' if depth == 0 => parts.push(std::mem::take(&mut current)),
            _ => current.push(ch),
        }
    }
    parts.push(current);
    parts
}

fn split_entry_key_value(entry: &str) -> Option<(&str, &str)> {
    let mut quote: Option<char> = None;
    let mut chars = entry.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if let Some(active) = quote {
            if active == '\'' {
                if ch == '\'' {
                    if chars.peek().map(|(_, next)| *next) == Some('\'') {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
            } else if ch == '\\' {
                chars.next();
            } else if ch == '"' {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            ':' => return Some((&entry[..index], &entry[index + 1..])),
            _ => {}
        }
    }
    None
}

fn redact_flow_map_inner(inner: &str, base_path: &str, omitted: &mut Vec<String>) -> String {
    let entries = split_top_level_commas(inner);
    let mut redacted_entries = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some((raw_key, raw_value)) = split_entry_key_value(&entry) else {
            redacted_entries.push(redact_flow_text(&entry, base_path, omitted));
            continue;
        };
        let key = normalize_key(raw_key);
        if key.is_empty() {
            redacted_entries.push(redact_flow_text(&entry, base_path, omitted));
            continue;
        }
        let key_path = format!("{base_path}.{key}");
        if is_operational_authority_key(&key) {
            omitted.push(key_path);
            redacted_entries.push(format!("{}: '[REDACTED]'", raw_key.trim_end()));
        } else {
            let value = redact_flow_text(raw_value, &key_path, omitted);
            redacted_entries.push(format!("{raw_key}:{value}"));
        }
    }
    redacted_entries.join(",")
}

fn redact_flow_text(text: &str, base_path: &str, omitted: &mut Vec<String>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\'' {
            out.push(ch);
            index += 1;
            while index < chars.len() {
                let current = chars[index];
                out.push(current);
                index += 1;
                if current == '\'' {
                    if index < chars.len() && chars[index] == '\'' {
                        out.push(chars[index]);
                        index += 1;
                    } else {
                        break;
                    }
                }
            }
            continue;
        }
        if ch == '"' {
            out.push(ch);
            index += 1;
            while index < chars.len() {
                let current = chars[index];
                out.push(current);
                index += 1;
                if current == '\\' && index < chars.len() {
                    out.push(chars[index]);
                    index += 1;
                } else if current == '"' {
                    break;
                }
            }
            continue;
        }
        if ch == '{' {
            if let Some(end) = matching_flow_end(&chars, index, '{', '}') {
                let inner: String = chars[index + 1..end].iter().collect();
                let redacted = redact_flow_map_inner(&inner, base_path, omitted);
                out.push('{');
                out.push_str(&redacted);
                out.push('}');
                index = end + 1;
                continue;
            }
        }
        if ch == '[' {
            if let Some(end) = matching_flow_end(&chars, index, '[', ']') {
                let inner: String = chars[index + 1..end].iter().collect();
                let redacted = redact_flow_text(&inner, base_path, omitted);
                out.push('[');
                out.push_str(&redacted);
                out.push(']');
                index = end + 1;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Splits a sequence item into its dash prefix and the item body.
fn split_sequence_item(trimmed: &str) -> (&str, &str) {
    match trimmed.strip_prefix('-') {
        Some(rest) if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') => {
            let body = rest.trim_start();
            (&trimmed[..trimmed.len() - body.len()], body)
        }
        _ => ("", trimmed),
    }
}

/// Removes a trailing YAML comment from a raw mapping value.
fn strip_yaml_comment(value: &str) -> &str {
    match value.find(" #") {
        Some(index) => &value[..index],
        None => value,
    }
}

/// Returns true when the mapping value opens a YAML block scalar.
///
/// The content of a block scalar is literal text, so it never reaches the key
/// based policy unless the whole block is treated as opaque data.
fn is_block_scalar_header(value: &str) -> bool {
    let trimmed = strip_yaml_comment(value).trim();
    let mut chars = trimmed.chars();
    let Some(kind) = chars.next() else {
        return false;
    };
    if kind != '|' && kind != '>' {
        return false;
    }
    let mut seen_digit = false;
    let mut seen_chomp = false;
    for ch in chars {
        if !seen_digit && ('1'..='9').contains(&ch) {
            seen_digit = true;
            continue;
        }
        if !seen_chomp && (ch == '+' || ch == '-') {
            seen_chomp = true;
            continue;
        }
        return false;
    }
    true
}

/// Returns true when every flow collection opened in the text is closed.
fn flow_complete(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut stack: Vec<char> = Vec::new();
    let mut quote: Option<char> = None;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            match active {
                '\'' => {
                    if ch == '\'' {
                        if chars.get(index + 1) == Some(&'\'') {
                            index += 2;
                            continue;
                        }
                        quote = None;
                    }
                }
                '"' => {
                    if ch == '\\' {
                        index += 2;
                        continue;
                    }
                    if ch == '"' {
                        quote = None;
                    }
                }
                _ => {}
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '{' | '[' => stack.push(ch),
            '}' | ']' => {
                stack.pop();
            }
            _ => {}
        }
        index += 1;
    }
    stack.is_empty() && quote.is_none()
}

/// Returns the index of the first line that closes the block that starts
/// below `base_indent`.
fn block_end(lines: &[&str], start: usize, base_indent: usize) -> usize {
    let mut cursor = start;
    while cursor < lines.len() {
        let line = lines[cursor];
        if !line.trim().is_empty() && indent_of(line) <= base_indent {
            break;
        }
        cursor += 1;
    }
    cursor
}

/// Returns the authority key paths carried inside a block scalar.
///
/// The content of a block scalar is literal text, so the policy looks at the
/// first token of every line to decide whether the block carries authority.
fn block_authority_keys(content: &[&str], parent_path: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for line in content {
        let Some((_, trimmed)) = line_info(line) else {
            continue;
        };
        let (_, body) = split_sequence_item(trimmed);
        let Some((raw_key, _)) = body.split_once(':') else {
            continue;
        };
        let key = normalize_key(raw_key);
        if key.is_empty() || !is_operational_authority_key(&key) {
            continue;
        }
        let path = format!("{parent_path}.{key}");
        if !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

/// Joins the lines of a flow collection that spans several lines.
fn gather_flow(lines: &[&str], index: usize, first: &str) -> (String, usize) {
    let mut buffer = first.to_string();
    let mut cursor = index + 1;
    while cursor < lines.len() && !flow_complete(&buffer) {
        buffer.push('\n');
        buffer.push_str(lines[cursor]);
        cursor += 1;
    }
    (buffer, cursor)
}

/// Redacts the operational authority carried by a frontmatter block.
///
/// The redaction walks the block line by line and covers the YAML shapes that
/// carry data: mapping entries, block scalars, flow collections that span
/// several lines and flow collections used as sequence items.
pub(super) fn redact_block(
    raw: &str,
    root_path: &str,
    root_container: bool,
    omitted: &mut Vec<String>,
) -> String {
    let lines: Vec<&str> = raw.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index];
        let indent = indent_of(line);
        let Some((_, trimmed)) = line_info(line) else {
            out.push(line.to_string());
            index += 1;
            continue;
        };
        let (prefix, body) = split_sequence_item(trimmed);
        if body.starts_with('{') || body.starts_with('[') {
            while stack.last().is_some_and(|(level, _)| *level > indent) {
                stack.pop();
            }
            let parent = stack
                .last()
                .map(|(_, path)| path.as_str())
                .unwrap_or(root_path);
            let (flow_text, next_index) = gather_flow(&lines, index, body);
            let redacted = if flow_complete(&flow_text) {
                redact_flow_text(&flow_text, parent, omitted)
            } else {
                omitted.push(parent.to_string());
                "'[REDACTED]'".to_string()
            };
            out.push(format!("{}{}{}", " ".repeat(indent), prefix, redacted));
            index = next_index;
            continue;
        }
        let Some((raw_key, raw_value)) = body.split_once(':') else {
            out.push(line.to_string());
            index += 1;
            continue;
        };
        let key = normalize_key(raw_key);
        if key.is_empty() {
            out.push(line.to_string());
            index += 1;
            continue;
        }
        let is_extension_root = root_container && index == 0 && key == EXTENSION_KEY;
        let line_path = if is_extension_root {
            root_path.to_string()
        } else {
            while stack.last().is_some_and(|(level, _)| *level >= indent) {
                stack.pop();
            }
            let parent = stack
                .last()
                .map(|(_, path)| path.as_str())
                .unwrap_or(root_path);
            format!("{parent}.{key}")
        };
        if is_extension_root && raw_value.trim().is_empty() {
            stack.push((indent, root_path.to_string()));
            out.push(line.to_string());
            index += 1;
            continue;
        }
        let key_prefix = format!("{}{}{}:", " ".repeat(indent), prefix, raw_key.trim_end());
        if is_operational_authority_key(&key) {
            omitted.push(line_path.clone());
            if is_block_scalar_header(raw_value) {
                let end = block_end(&lines, index + 1, indent);
                out.push(format!("{key_prefix} '[REDACTED]'"));
                index = end;
                continue;
            }
            if raw_value.trim().is_empty() {
                let end = block_end(&lines, index + 1, indent);
                out.push(format!("{key_prefix} '[REDACTED]'"));
                index = end;
                continue;
            }
            if raw_value.contains('{') || raw_value.contains('[') {
                // The whole value is authority data, so the flow is consumed
                // without interpreting any of its entries.
                let (_, next_index) = gather_flow(&lines, index, raw_value);
                out.push(format!("{key_prefix} '[REDACTED]'"));
                index = next_index;
                continue;
            }
            out.push(format!("{key_prefix} '[REDACTED]'"));
            index += 1;
            continue;
        }
        if is_block_scalar_header(raw_value) {
            let end = block_end(&lines, index + 1, indent);
            let content = &lines[index + 1..end];
            let authority = block_authority_keys(content, &line_path);
            out.push(line.to_string());
            if authority.is_empty() {
                out.extend(
                    content
                        .iter()
                        .map(|content_line| (*content_line).to_string()),
                );
            } else {
                omitted.extend(authority);
                out.push(format!("{}'[REDACTED]'", " ".repeat(indent + 2)));
            }
            index = end;
            continue;
        }
        if raw_value.contains('{') || raw_value.contains('[') {
            let (flow_text, next_index) = gather_flow(&lines, index, raw_value);
            let redacted = if flow_complete(&flow_text) {
                redact_flow_text(&flow_text, &line_path, omitted)
            } else {
                omitted.push(line_path.clone());
                "'[REDACTED]'".to_string()
            };
            out.push(format!(
                "{}{}{}:{}",
                " ".repeat(indent),
                prefix,
                &body[..raw_key.len()],
                redacted
            ));
            index = next_index;
            continue;
        }
        out.push(format!(
            "{}{}{}:{}",
            " ".repeat(indent),
            prefix,
            &body[..raw_key.len()],
            raw_value
        ));
        if raw_value.trim().is_empty() {
            stack.push((indent, line_path));
        }
        index += 1;
    }
    out.join("\n")
}

pub(super) fn redact_policy_fields(raw: &str) -> (String, Vec<String>) {
    let mut omitted = Vec::new();
    let redacted = redact_block(raw, "extension", true, &mut omitted);
    omitted.sort();
    omitted.dedup();
    (redacted, omitted)
}
