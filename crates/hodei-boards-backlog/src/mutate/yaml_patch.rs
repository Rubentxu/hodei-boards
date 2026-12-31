//! Pure frontmatter text transformation: owned-field serialization,
//! unknown-field preservation and YAML reference validation. This module
//! performs no filesystem or lock effects; callers in `mutate` coordinate
//! reading, locking and publishing around it.

use std::collections::{BTreeMap, BTreeSet};

use crate::task::Task;

use super::MutationError;

const OWNED_KEYS: [&str; 27] = [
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

/// Owned keys always emitted by `serialize_owned_frontmatter`, even when the
/// parsed value is empty, so a top-level merge that supplies them without an
/// explicit field would be overwritten by a synthetic value.
const ALWAYS_SERIALIZED_OWNED_KEYS: [&str; 8] = [
    "id",
    "title",
    "status",
    "assignee",
    "created_date",
    "updated_date",
    "labels",
    "dependencies",
];

fn yaml_needs_quote(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    if value.trim() != value {
        return true;
    }
    if value
        .chars()
        .any(|ch| ch == '\n' || ch == '\r' || ch == '\t')
    {
        return true;
    }
    let first = value.chars().next().unwrap_or(' ');
    if matches!(
        first,
        '!' | '&'
            | '*'
            | '-'
            | '?'
            | '|'
            | '>'
            | '@'
            | '`'
            | '\''
            | '"'
            | '%'
            | '#'
            | '['
            | ']'
            | '{'
            | '}'
            | ','
            | ' '
    ) && !(first == '-' && value.len() > 1 && !value.starts_with("- "))
    {
        if first != '-' || value == "-" || value.starts_with("- ") {
            return true;
        }
    }
    if value.contains(": ") || value.ends_with(':') || value.contains(" #") {
        return true;
    }
    let lower = value.to_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off"
    ) {
        return true;
    }
    if value.parse::<i64>().is_ok() || value.parse::<f64>().is_ok() {
        return true;
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && value[0..4].chars().all(|ch| ch.is_ascii_digit())
        && value[5..7].chars().all(|ch| ch.is_ascii_digit())
        && value[8..10].chars().all(|ch| ch.is_ascii_digit())
    {
        return true;
    }
    if value.starts_with('[') || value.starts_with('{') {
        return true;
    }
    false
}

pub(crate) fn yaml_scalar(value: &str) -> String {
    if yaml_needs_quote(value) {
        format!("'{}'", value.replace('\'', "''"))
    } else {
        value.to_string()
    }
}

pub(crate) fn yaml_list(key: &str, items: &[String], eol: &str) -> String {
    if items.is_empty() {
        return format!("{key}: []{eol}");
    }
    let mut out = format!("{key}:{eol}");
    for item in items {
        out.push_str("  - ");
        out.push_str(&yaml_scalar(item));
        out.push_str(eol);
    }
    out
}

pub(crate) fn serialize_owned_frontmatter(task: &Task, eol: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("id: {}{eol}", yaml_scalar(&task.id)));
    out.push_str(&format!("title: {}{eol}", yaml_scalar(&task.title)));
    out.push_str(&format!("status: {}{eol}", yaml_scalar(&task.status)));
    out.push_str(&yaml_list("assignee", &task.assignee, eol));
    if let Some(reporter) = task.reporter.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("reporter: {}{eol}", yaml_scalar(reporter)));
    }
    out.push_str(&format!(
        "created_date: {}{eol}",
        yaml_scalar(&task.created_date)
    ));
    if let Some(updated) = task.updated_date.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("updated_date: {}{eol}", yaml_scalar(updated)));
    }
    if let Some(due) = task.due_date.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("due_date: {}{eol}", yaml_scalar(due)));
    }
    // Lifecycle stamps serialize only when present, each with its
    // origin, so documents without reliable evidence stay byte-clean
    // and keep reading as unknown.
    let mut push_stamp = |key: &str, stamp: &crate::task::LifecycleStamp| {
        out.push_str(&format!("{key}: {}{eol}", yaml_scalar(&stamp.at)));
        out.push_str(&format!(
            "{key}_origin: {}{eol}",
            yaml_scalar(stamp.origin.as_str())
        ));
    };
    if let Some(stamp) = task.completed_at.as_ref() {
        push_stamp("completed_at", stamp);
    }
    if let Some(stamp) = task.archived_at.as_ref() {
        push_stamp("archived_at", stamp);
    }
    if let Some(stamp) = task.restored_at.as_ref() {
        push_stamp("restored_at", stamp);
    }
    out.push_str(&yaml_list("labels", &task.labels, eol));
    if let Some(milestone) = task.milestone.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("milestone: {}{eol}", yaml_scalar(milestone)));
    }
    out.push_str(&yaml_list("dependencies", &task.dependencies, eol));
    if !task.references.is_empty() {
        out.push_str(&yaml_list("references", &task.references, eol));
    }
    if !task.documentation.is_empty() {
        out.push_str(&yaml_list("documentation", &task.documentation, eol));
    }
    if !task.modified_files.is_empty() {
        out.push_str(&yaml_list("modified_files", &task.modified_files, eol));
    }
    if let Some(parent) = task
        .parent_task_id
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("parent_task_id: {}{eol}", yaml_scalar(parent)));
    }
    if !task.subtasks.is_empty() {
        out.push_str(&yaml_list("subtasks", &task.subtasks, eol));
    }
    if let Some(priority) = task.priority.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("priority: {}{eol}", yaml_scalar(priority)));
    }
    if let Some(task_type) = task.task_type.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("type: {}{eol}", yaml_scalar(task_type)));
    }
    if let Some(project) = task.project.as_ref().filter(|value| !value.is_empty()) {
        out.push_str(&format!("project: {}{eol}", yaml_scalar(project)));
    }
    if let Some(ordinal) = task.ordinal {
        out.push_str(&format!("ordinal: {ordinal}{eol}"));
    }
    if let Some(hook) = task
        .on_status_change
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("onStatusChange: {}{eol}", yaml_scalar(hook)));
    }
    out
}

pub(crate) struct DocumentSplit<'a> {
    pub(crate) bom: &'a str,
    pub(crate) header: &'a str,
    pub(crate) body: &'a str,
    pub(crate) eol: &'static str,
}

fn is_frontmatter_delimiter(line: &str) -> bool {
    let trimmed = line.trim_end_matches('\r').trim_end();
    !line.starts_with(' ') && !line.starts_with('\t') && trimmed == "---"
}

pub(crate) fn split_document(content: &str) -> Option<DocumentSplit<'_>> {
    let bom = if content.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let rest = &content[bom.len()..];
    let first_line_end = rest.find('\n')?;
    let first_line = rest[..first_line_end].trim_end_matches('\r');
    if !is_frontmatter_delimiter(first_line) {
        return None;
    }
    let opening_end = first_line_end + 1;
    let mut cursor = opening_end;
    while cursor <= rest.len() {
        let next_end = rest[cursor..].find('\n').map(|index| cursor + index);
        let line_end = next_end.unwrap_or(rest.len());
        let line = &rest[cursor..line_end];
        if is_frontmatter_delimiter(line) {
            let header = &rest[opening_end..cursor];
            let body_start = next_end.map(|index| index + 1).unwrap_or(rest.len());
            let body = &rest[body_start..];
            let eol = if rest[..opening_end].ends_with("\r\n") {
                "\r\n"
            } else if rest.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            return Some(DocumentSplit {
                bom,
                header,
                body,
                eol,
            });
        }
        match next_end {
            Some(index) => cursor = index + 1,
            None => break,
        }
    }
    None
}

fn strip_yaml_key_properties(mut raw: &str) -> &str {
    loop {
        raw = raw.trim_start();
        if let Some(rest) = raw.strip_prefix('&') {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if end == 0 {
                break;
            }
            raw = &rest[end..];
            continue;
        }
        if let Some(rest) = raw.strip_prefix("!<") {
            if let Some(end) = rest.find('>') {
                raw = &rest[end + 1..];
                continue;
            }
            break;
        }
        if let Some(rest) = raw.strip_prefix('!') {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            raw = &rest[end..];
            continue;
        }
        break;
    }
    raw.trim()
}

pub(crate) fn decode_yaml_key(raw: &str) -> String {
    let trimmed = strip_yaml_key_properties(raw.trim());
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        if bytes[0] == b'\'' && bytes[trimmed.len() - 1] == b'\'' {
            return trimmed[1..trimmed.len() - 1].replace("''", "'");
        }
        if bytes[0] == b'"' && bytes[trimmed.len() - 1] == b'"' {
            let inner = &trimmed[1..trimmed.len() - 1];
            if let Some(decoded) = decode_double_quoted_yaml(inner) {
                return decoded;
            }
            return inner.to_string();
        }
    }
    trimmed.to_string()
}

fn decode_double_quoted_yaml(inner: &str) -> Option<String> {
    let chars: Vec<char> = inner.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        index += 1;
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let escaped = *chars.get(index)?;
        index += 1;
        match escaped {
            '0' => out.push('\0'),
            'a' => out.push('\u{7}'),
            'b' => out.push('\u{8}'),
            't' | '\t' => out.push('\t'),
            'n' => out.push('\n'),
            'v' => out.push('\u{b}'),
            'f' => out.push('\u{c}'),
            'r' => out.push('\r'),
            'e' => out.push('\u{1b}'),
            ' ' => out.push(' '),
            '"' => out.push('"'),
            '/' => out.push('/'),
            '\\' => out.push('\\'),
            'N' => out.push('\u{85}'),
            '_' => out.push('\u{a0}'),
            'L' => out.push('\u{2028}'),
            'P' => out.push('\u{2029}'),
            'x' => {
                let value = decode_hex_escape(&chars, &mut index, 2)?;
                out.push(char::from_u32(value)?);
            }
            'u' => {
                let value = decode_hex_escape(&chars, &mut index, 4)?;
                out.push(char::from_u32(value)?);
            }
            'U' => {
                let value = decode_hex_escape(&chars, &mut index, 8)?;
                out.push(char::from_u32(value)?);
            }
            '\n' => {
                while matches!(chars.get(index).copied(), Some(' ' | '\t')) {
                    index += 1;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

fn decode_hex_escape(chars: &[char], index: &mut usize, digits: usize) -> Option<u32> {
    if *index + digits > chars.len() {
        return None;
    }
    let mut value = 0u32;
    for _ in 0..digits {
        let digit = chars[*index].to_digit(16)?;
        value = value.checked_mul(16)?.checked_add(digit)?;
        *index += 1;
    }
    Some(value)
}

fn split_mapping_key_value(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut in_tag_uri = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if active == b'"' && escaped {
                escaped = false;
                index += 1;
                continue;
            }
            if active == b'"' && byte == b'\\' {
                escaped = true;
                index += 1;
                continue;
            }
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if in_tag_uri {
            if byte == b'>' {
                in_tag_uri = false;
            }
            index += 1;
            continue;
        }
        match byte {
            b'\'' | b'"' => quote = Some(byte),
            b'!' if bytes.get(index + 1) == Some(&b'<') => {
                in_tag_uri = true;
                index += 1;
            }
            b':' => return Some((&line[..index], &line[index + 1..])),
            _ => {}
        }
        index += 1;
    }
    None
}

fn merge_key_value(line: &str) -> Option<String> {
    let cleaned = strip_yaml_comment(line.trim_end_matches('\r'));
    let trimmed = cleaned.trim();
    if trimmed.starts_with('?') {
        return None;
    }
    let (key_part, value_part) = split_mapping_key_value(trimmed)?;
    if decode_yaml_key(key_part) == "<<" {
        Some(value_part.trim().to_string())
    } else {
        None
    }
}

pub(crate) fn is_owned_key(key: &str) -> bool {
    OWNED_KEYS.contains(&key)
}

fn split_raw_lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

pub(crate) fn line_without_eol(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

pub(crate) fn top_level_key_of(line: &str) -> Option<String> {
    let raw = line_without_eol(line);
    if raw.is_empty() || raw.starts_with(' ') || raw.starts_with('\t') {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (raw_key, _) = split_mapping_key_value(raw)?;
    let key = decode_yaml_key(raw_key);
    if key.is_empty() {
        None
    } else {
        Some(key)
    }
}

pub(crate) fn collect_unknown_frontmatter(header: &str, eol: &str) -> String {
    collect_unknown_frontmatter_with(header, eol, &OWNED_KEYS)
}

pub(crate) fn collect_unknown_frontmatter_with(
    header: &str,
    eol: &str,
    owned_keys: &[&str],
) -> String {
    let lines = split_raw_lines(header);
    let mut key_lines: Vec<(usize, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(key) = top_level_key_of(line) {
            key_lines.push((index, key));
        }
    }
    if key_lines.is_empty() {
        if header.trim().is_empty() {
            return String::new();
        }
        let mut out = header.to_string();
        if !out.ends_with('\n') {
            out.push_str(eol);
        }
        return out;
    }
    let mut starts: Vec<usize> = Vec::with_capacity(key_lines.len());
    for (position, (index, _)) in key_lines.iter().enumerate() {
        let previous_key = if position == 0 {
            0
        } else {
            key_lines[position - 1].0 + 1
        };
        let mut start = *index;
        while start > previous_key {
            let candidate = line_without_eol(lines[start - 1]);
            let trimmed = candidate.trim();
            if trimmed.is_empty() || (!candidate.starts_with(' ') && trimmed.starts_with('#')) {
                start -= 1;
            } else {
                break;
            }
        }
        starts.push(start);
    }
    let mut out = String::new();
    let first_start = starts.first().copied().unwrap_or(0);
    if first_start > 0 {
        let prefix = &lines[..first_start];
        let has_comment = prefix
            .iter()
            .any(|line| line_without_eol(line).trim_start().starts_with('#'));
        if has_comment {
            for line in prefix {
                out.push_str(line);
                if !line.ends_with('\n') {
                    out.push_str(eol);
                }
            }
        }
    }
    for (position, (index, key)) in key_lines.iter().enumerate() {
        if owned_keys.contains(&key.as_str()) {
            continue;
        }
        let start = starts[position];
        let end = if position + 1 < starts.len() {
            starts[position + 1]
        } else {
            lines.len()
        };
        let _ = index;
        for line in &lines[start..end] {
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str(eol);
            }
        }
    }
    out
}

pub(crate) fn replace_top_level_block(unknown: &str, key: &str, block: &str, eol: &str) -> String {
    let block_lines: Vec<String> = block.lines().map(|line| format!("{line}{eol}")).collect();
    let replacement = block_lines.concat();
    if unknown.is_empty() {
        return replacement;
    }
    let lines = split_raw_lines(unknown);
    let start = lines
        .iter()
        .position(|line| top_level_key_of(line).as_deref() == Some(key));
    let Some(start) = start else {
        let mut out = unknown.to_string();
        if !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(&replacement);
        return out;
    };
    let mut end = lines.len();
    for (index, line) in lines.iter().enumerate().skip(start + 1) {
        if top_level_key_of(line).is_some() {
            end = index;
            break;
        }
        let raw = line_without_eol(line);
        if !raw.starts_with(' ') && !raw.starts_with('\t') && raw.trim_start().starts_with('#') {
            end = index;
            break;
        }
    }
    let mut out = String::new();
    for line in &lines[..start] {
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str(eol);
        }
    }
    out.push_str(&replacement);
    for line in &lines[end..] {
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str(eol);
        }
    }
    out
}

#[derive(Default)]
struct YamlRefs {
    anchors: BTreeSet<String>,
    aliases: BTreeSet<String>,
    top_level_merge_aliases: Vec<String>,
    anchor_mapping_keys: BTreeMap<String, BTreeSet<String>>,
    anchor_merge_aliases: BTreeMap<String, Vec<String>>,
    ambiguous_keys: bool,
}

fn key_is_ambiguous(raw_key: &str) -> bool {
    let stripped = strip_yaml_key_properties(raw_key.trim());
    stripped.starts_with('*') || stripped.starts_with('[') || stripped.starts_with('{')
}

fn aliases_in_merge_value(value: &str) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '*' {
            let mut end = index + 1;
            while end < chars.len()
                && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '_' | '-'))
            {
                end += 1;
            }
            if end > index + 1 {
                let name: String = chars[index + 1..end].iter().collect();
                if !out.contains(&name) {
                    out.push(name);
                }
                index = end;
                continue;
            }
        }
        index += 1;
    }
    out
}

fn flow_collection_delta(text: &str) -> i32 {
    let cleaned = strip_yaml_comment(text);
    let mut delta = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in cleaned.chars() {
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
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '[' | '{' => delta += 1,
            ']' | '}' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn merge_aliases_in_lines(
    lines: &[&str],
    line_index: usize,
    indent: usize,
    head_value: &str,
) -> Vec<String> {
    let mut out = aliases_in_merge_value(head_value);
    let mut cursor = line_index + 1;
    let mut flow_depth = flow_collection_delta(head_value);
    while flow_depth > 0 && cursor < lines.len() {
        let candidate = lines[cursor].trim_end_matches('\r');
        let cleaned = strip_yaml_comment(candidate);
        for name in aliases_in_merge_value(cleaned) {
            if !out.iter().any(|existing| existing == &name) {
                out.push(name);
            }
        }
        flow_depth += flow_collection_delta(cleaned);
        cursor += 1;
    }
    while cursor < lines.len() {
        let candidate = lines[cursor].trim_end_matches('\r');
        let trimmed = candidate.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            cursor += 1;
            continue;
        }
        let candidate_indent = candidate.len() - candidate.trim_start().len();
        if candidate_indent < indent {
            break;
        }
        let content = candidate.trim_start();
        // YAML allows block sequences at the same indentation as their mapping key.
        let Some(item) = content.strip_prefix('-') else {
            break;
        };
        for name in aliases_in_merge_value(item) {
            if !out.iter().any(|existing| existing == &name) {
                out.push(name);
            }
        }
        cursor += 1;
    }
    out
}

fn resolved_merge_keys(preserved: &YamlRefs, alias: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut stack = vec![alias.to_string()];
    while let Some(current) = stack.pop() {
        if !seen.insert(current.clone()) {
            continue;
        }
        if let Some(mapped) = preserved.anchor_mapping_keys.get(&current) {
            for key in mapped {
                if key != "<<" {
                    keys.insert(key.clone());
                }
            }
        }
        if let Some(targets) = preserved.anchor_merge_aliases.get(&current) {
            for target in targets {
                stack.push(target.clone());
            }
        }
    }
    keys
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut previous_whitespace = true;
    for (index, ch) in line.char_indices() {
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
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                previous_whitespace = false;
            }
            '#' if previous_whitespace => return &line[..index],
            _ => {
                previous_whitespace = ch == ' ' || ch == '\t';
            }
        }
    }
    line
}

fn is_block_scalar_header(line: &str) -> bool {
    let Some((_, value)) = split_mapping_key_value(line) else {
        return false;
    };
    let value = value.trim();
    let Some(first) = value.chars().next() else {
        return false;
    };
    if first != '|' && first != '>' {
        return false;
    }
    value
        .chars()
        .skip(1)
        .all(|ch| ch.is_ascii_digit() || ch == '+' || ch == '-')
}

fn sanitize_yaml_for_refs(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut cleaned: Vec<String> = Vec::with_capacity(lines.len());
    let mut block_indent: Option<usize> = None;
    for raw_line in &lines {
        let line = raw_line.trim_end_matches('\r');
        let indent = line.len() - line.trim_start().len();
        if let Some(header_indent) = block_indent {
            if line.trim().is_empty() {
                cleaned.push(String::new());
                continue;
            }
            if indent > header_indent {
                cleaned.push(String::new());
                continue;
            }
            block_indent = None;
        }
        let uncommented = strip_yaml_comment(line);
        if is_block_scalar_header(uncommented) {
            block_indent = Some(indent);
        }
        cleaned.push(uncommented.to_string());
    }
    cleaned.join("\n")
}

#[derive(Default)]
struct FlowMappingScan {
    body: String,
    depth: i32,
    started: bool,
    done: bool,
    quote: Option<char>,
    escaped: bool,
}

impl FlowMappingScan {
    fn feed(&mut self, text: &str) {
        for ch in text.chars() {
            if self.done {
                return;
            }
            if let Some(active) = self.quote {
                if active == '"' && self.escaped {
                    self.escaped = false;
                    self.body.push(ch);
                    continue;
                }
                if active == '"' && ch == '\\' {
                    self.escaped = true;
                    self.body.push(ch);
                    continue;
                }
                if ch == active {
                    self.quote = None;
                }
                if self.started {
                    self.body.push(ch);
                }
                continue;
            }
            match ch {
                '\'' | '"' => {
                    self.quote = Some(ch);
                    if self.started {
                        self.body.push(ch);
                    }
                }
                '{' => {
                    self.depth += 1;
                    if self.started {
                        self.body.push(ch);
                    } else {
                        self.started = true;
                    }
                }
                '}' => {
                    self.depth -= 1;
                    if self.depth <= 0 {
                        self.done = self.started;
                        return;
                    }
                    self.body.push(ch);
                }
                _ => {
                    if self.started && self.depth > 0 {
                        self.body.push(ch);
                    }
                }
            }
        }
        if self.started && !self.done {
            self.body.push('\n');
        }
    }
}

fn multiline_flow_mapping_body(
    rest: &str,
    flow_start: usize,
    lines: &[&str],
    line_index: usize,
) -> String {
    let mut scan = FlowMappingScan::default();
    scan.feed(&rest[flow_start..]);
    let mut cursor = line_index + 1;
    while !scan.done && cursor < lines.len() {
        let candidate = lines[cursor].trim_end_matches('\r');
        let cleaned = strip_yaml_comment(candidate);
        scan.feed(cleaned);
        cursor += 1;
    }
    scan.body
}

fn split_flow_mapping_pairs(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut in_tag_uri = false;
    let mut depth = 0i32;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if active == b'"' && escaped {
                escaped = false;
                index += 1;
                continue;
            }
            if active == b'"' && byte == b'\\' {
                escaped = true;
                index += 1;
                continue;
            }
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if in_tag_uri {
            if byte == b'>' {
                in_tag_uri = false;
            }
            index += 1;
            continue;
        }
        match byte {
            b'\'' | b'"' => quote = Some(byte),
            b'!' if bytes.get(index + 1) == Some(&b'<') => {
                in_tag_uri = true;
                index += 1;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b',' | b'\n' if depth <= 0 => {
                out.push(&body[start..index]);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    if start < body.len() {
        out.push(&body[start..]);
    }
    out
}

fn record_flow_mapping_pairs(body: &str, refs: &mut YamlRefs, anchor: &str) {
    for pair in split_flow_mapping_pairs(body) {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        if let Some((key, value)) = split_mapping_key_value(pair) {
            let raw_key = key.trim();
            let raw_key = raw_key
                .strip_prefix('?')
                .map(str::trim_start)
                .unwrap_or(raw_key);
            if key_is_ambiguous(raw_key) {
                refs.ambiguous_keys = true;
            }
            let key = decode_yaml_key(raw_key);
            if key == "<<" {
                let targets = aliases_in_merge_value(value);
                if !targets.is_empty() {
                    refs.anchor_merge_aliases
                        .entry(anchor.to_string())
                        .or_default()
                        .extend(targets);
                }
            } else if !key.is_empty() {
                refs.anchor_mapping_keys
                    .entry(anchor.to_string())
                    .or_default()
                    .insert(key);
            }
        }
    }
}

fn collect_yaml_refs(text: &str) -> YamlRefs {
    let cleaned = sanitize_yaml_for_refs(text);
    let mut refs = YamlRefs::default();
    let chars: Vec<char> = cleaned.chars().collect();
    let mut index = 0usize;
    let mut quote: Option<char> = None;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            if active == '"' && ch == '\\' {
                index += 2;
                continue;
            }
            if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            index += 1;
            continue;
        }
        let boundary = index == 0
            || matches!(
                chars[index - 1],
                ' ' | '\t' | '\n' | '\r' | ':' | '-' | '[' | '{' | ','
            );
        if (ch == '&' || ch == '*') && boundary {
            let mut end = index + 1;
            while end < chars.len()
                && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '_' | '-'))
            {
                end += 1;
            }
            if end > index + 1 {
                let name: String = chars[index + 1..end].iter().collect();
                if ch == '&' {
                    refs.anchors.insert(name);
                } else {
                    refs.aliases.insert(name);
                }
                index = end;
                continue;
            }
        }
        index += 1;
    }
    let lines: Vec<&str> = cleaned.split('\n').collect();
    for (line_index, raw_line) in lines.iter().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if let Some((key, _)) = split_mapping_key_value(line) {
                if key_is_ambiguous(key) {
                    refs.ambiguous_keys = true;
                }
            }
            if let Some(value) = merge_key_value(line) {
                for name in merge_aliases_in_lines(&lines, line_index, 0, &value) {
                    if !refs.top_level_merge_aliases.contains(&name) {
                        refs.top_level_merge_aliases.push(name);
                    }
                }
            }
        }
        if let Some(anchor_pos) = line.find('&') {
            let after = &line[anchor_pos + 1..];
            let name_end = after
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'))
                .unwrap_or(after.len());
            let name = after[..name_end].to_string();
            if !name.is_empty() {
                let indent = line.len() - line.trim_start().len();
                let rest = after[name_end..].trim();
                if let Some(flow_start) = rest.find('{') {
                    let body = multiline_flow_mapping_body(rest, flow_start, &lines, line_index);
                    record_flow_mapping_pairs(&body, &mut refs, &name);
                } else {
                    let mut flow_depth = flow_collection_delta(rest);
                    let mut rest_aliases = aliases_in_merge_value(rest);
                    let mut rest_cursor = line_index + 1;
                    while flow_depth > 0 && rest_cursor < lines.len() {
                        let cleaned = strip_yaml_comment(lines[rest_cursor].trim_end_matches('\r'));
                        for target in aliases_in_merge_value(cleaned) {
                            if !rest_aliases.contains(&target) {
                                rest_aliases.push(target);
                            }
                        }
                        flow_depth += flow_collection_delta(cleaned);
                        rest_cursor += 1;
                    }
                    for target in rest_aliases {
                        refs.anchor_merge_aliases
                            .entry(name.clone())
                            .or_default()
                            .push(target);
                    }
                    for (following_index, following) in
                        lines.iter().enumerate().skip(line_index + 1)
                    {
                        let candidate = following.trim_end_matches('\r');
                        if candidate.trim().is_empty() || candidate.trim().starts_with('#') {
                            continue;
                        }
                        let following_indent = candidate.len() - candidate.trim_start().len();
                        if following_indent <= indent {
                            break;
                        }
                        let content = candidate.trim_start();
                        let effective = content
                            .strip_prefix('-')
                            .map(str::trim_start)
                            .unwrap_or(content);
                        if effective.starts_with('{') {
                            let flow_start = content.find('{').unwrap_or(0);
                            let body = multiline_flow_mapping_body(
                                content,
                                flow_start,
                                &lines,
                                following_index,
                            );
                            record_flow_mapping_pairs(&body, &mut refs, &name);
                            continue;
                        }
                        if split_mapping_key_value(effective).is_none() {
                            if let Some(alias_text) = effective.strip_prefix('*') {
                                let target: String = alias_text
                                    .chars()
                                    .take_while(|ch| {
                                        ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '-'
                                    })
                                    .collect();
                                if !target.is_empty() {
                                    refs.anchor_merge_aliases
                                        .entry(name.clone())
                                        .or_default()
                                        .push(target);
                                }
                                continue;
                            }
                        }
                        if let Some((key, value)) = split_mapping_key_value(effective) {
                            if key_is_ambiguous(key) {
                                refs.ambiguous_keys = true;
                            }
                            let key = decode_yaml_key(key.trim());
                            if key == "<<" {
                                let targets = merge_aliases_in_lines(
                                    &lines,
                                    following_index,
                                    following_indent,
                                    value.trim(),
                                );
                                if !targets.is_empty() {
                                    refs.anchor_merge_aliases
                                        .entry(name.clone())
                                        .or_default()
                                        .extend(targets);
                                }
                            } else if !key.is_empty() {
                                refs.anchor_mapping_keys
                                    .entry(name.clone())
                                    .or_default()
                                    .insert(key);
                            }
                        }
                    }
                }
            }
        }
    }
    refs
}

fn owned_frontmatter_subset_with(header: &str, owned_keys: &[&str]) -> String {
    let mut out = String::new();
    let mut owned = false;
    for raw_line in header.split_inclusive('\n') {
        if let Some(key) = top_level_key_of(raw_line) {
            owned = owned_keys.contains(&key.as_str());
        }
        if owned {
            out.push_str(line_without_eol(raw_line));
            out.push('\n');
        }
    }
    out
}

fn has_explicit_yaml_key(text: &str) -> bool {
    sanitize_yaml_for_refs(text).lines().any(|raw| {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        trimmed == "?"
            || trimmed.starts_with("? ")
            || trimmed.starts_with("?\t")
            || trimmed == ":"
            || trimmed.starts_with(": ")
            || trimmed.starts_with(":\t")
    })
}

pub(crate) fn validate_owned_yaml_fields(task_id: &str, header: &str) -> Result<(), MutationError> {
    validate_owned_yaml_fields_with(task_id, header, &OWNED_KEYS)
}

pub(crate) fn validate_owned_yaml_fields_with(
    task_id: &str,
    header: &str,
    owned_keys: &[&str],
) -> Result<(), MutationError> {
    if has_explicit_yaml_key(header) {
        return Err(MutationError::FrontmatterReference {
            id: task_id.to_string(),
            message: format!(
                "Cannot save {task_id}: preserved frontmatter uses an explicit YAML key that cannot be preserved safely. Rewrite it as a regular mapping key, then try again."
            ),
        });
    }
    let owned_text = owned_frontmatter_subset_with(header, owned_keys);
    let refs = collect_yaml_refs(&owned_text);
    let has_merge = owned_text
        .lines()
        .any(|line| merge_key_value(line.trim_end_matches('\r')).is_some());
    if !refs.anchors.is_empty() || !refs.aliases.is_empty() || has_merge {
        return Err(MutationError::FrontmatterReference {
            id: task_id.to_string(),
            message: format!(
                "Cannot save {task_id}: an owned frontmatter field uses a YAML anchor, alias or merge that cannot be preserved safely. Remove the reference from the field, then try again."
            ),
        });
    }
    Ok(())
}

fn ambiguous_yaml_key_error(task_id: &str) -> MutationError {
    MutationError::FrontmatterReference {
        id: task_id.to_string(),
        message: format!(
            "Cannot save {task_id}: preserved frontmatter uses an ambiguous YAML mapping key that cannot be preserved safely. Rewrite it with a plain key, then try again."
        ),
    }
}

pub(crate) fn validate_merged_owned_fields(
    task_id: &str,
    header: &str,
    unknown: &str,
) -> Result<(), MutationError> {
    validate_merged_owned_fields_with(
        task_id,
        header,
        unknown,
        &OWNED_KEYS,
        &ALWAYS_SERIALIZED_OWNED_KEYS,
    )
}

pub(crate) fn validate_merged_owned_fields_with(
    task_id: &str,
    header: &str,
    unknown: &str,
    owned_keys: &[&str],
    always_serialized: &[&str],
) -> Result<(), MutationError> {
    let preserved = collect_yaml_refs(unknown);
    if preserved.ambiguous_keys {
        return Err(ambiguous_yaml_key_error(task_id));
    }
    let explicit: BTreeSet<String> = header
        .split_inclusive('\n')
        .filter_map(top_level_key_of)
        .collect();
    for alias in &preserved.top_level_merge_aliases {
        for key in resolved_merge_keys(&preserved, alias) {
            if !owned_keys.contains(&key.as_str()) || explicit.contains(&key) {
                continue;
            }
            if always_serialized.contains(&key.as_str()) {
                return Err(MutationError::FrontmatterReference {
                    id: task_id.to_string(),
                    message: format!(
                        "Cannot save {task_id}: a preserved YAML merge supplies \"{key}\" without an explicit field, and the edit cannot preserve it. Declare the field explicitly or remove the merge reference, then try again."
                    ),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_preserved_yaml(
    task_id: &str,
    unknown: &str,
    changed_keys: &[String],
) -> Result<(), MutationError> {
    validate_preserved_yaml_with(task_id, unknown, changed_keys, &OWNED_KEYS)
}

pub(crate) fn validate_preserved_yaml_with(
    task_id: &str,
    unknown: &str,
    changed_keys: &[String],
    owned_keys: &[&str],
) -> Result<(), MutationError> {
    let preserved = collect_yaml_refs(unknown);
    if preserved.ambiguous_keys {
        return Err(ambiguous_yaml_key_error(task_id));
    }
    for alias in &preserved.aliases {
        if !preserved.anchors.contains(alias) {
            return Err(MutationError::FrontmatterReference {
                id: task_id.to_string(),
                message: format!(
                    "Cannot save {task_id}: the update would break a YAML reference in preserved frontmatter. Edit the reference or its anchor in the file, then try again."
                ),
            });
        }
    }
    for alias in &preserved.top_level_merge_aliases {
        for key in resolved_merge_keys(&preserved, alias) {
            if owned_keys.contains(&key.as_str())
                && changed_keys.iter().any(|changed| changed == &key)
            {
                return Err(MutationError::FrontmatterReference {
                    id: task_id.to_string(),
                    message: format!(
                        "Cannot save {task_id}: a preserved YAML reference prevents applying the requested change to \"{key}\". Edit the reference or its anchor in the file, then try again."
                    ),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn push_unique(values: &mut Vec<String>, value: &str) {
    if !values.iter().any(|existing| existing == value) {
        values.push(value.to_string());
    }
}

pub(crate) fn preserved_merge_conflict(unknown: &str, requested_keys: &[String]) -> Option<String> {
    preserved_merge_conflict_with(unknown, requested_keys, &OWNED_KEYS)
}

pub(crate) fn preserved_merge_conflict_with(
    unknown: &str,
    requested_keys: &[String],
    owned_keys: &[&str],
) -> Option<String> {
    let preserved = collect_yaml_refs(unknown);
    for alias in &preserved.top_level_merge_aliases {
        for key in resolved_merge_keys(&preserved, alias) {
            if owned_keys.contains(&key.as_str())
                && requested_keys.iter().any(|requested| requested == &key)
            {
                return Some(key);
            }
        }
    }
    None
}
