//! Portable extension transport for task Markdown.
//!
//! The extension lives in an unknown top-level frontmatter mapping that the
//! baseline Backlog.md format preserves verbatim. This module parses only the
//! versioned subset Boards uses, refuses to interpret unknown versions as
//! permissions, omits operational authority by policy and produces a
//! deterministic report of preserved, omitted and non-representable fields.

use std::collections::BTreeMap;

use hodei_boards_core::extension::{
    is_operational_authority_key, is_valid_content_revision, ExtensionDocument, ExtensionError,
    ImportExportReport, LinkRelation, PlanningFields, TaskIdentity, TypedLink, BASELINE_FORMAT,
    EXTENSION_KEY, EXTENSION_NAMESPACE, EXTENSION_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::locks::sha256_hex;
use crate::mutate::{decode_yaml_key, is_owned_key, split_document, top_level_key_of};
use crate::task::Task;

/// Schema identifier of the portable export document.
pub const EXPORT_SCHEMA: &str = "hodei-boards/extension-export@1";

/// Prefix of the export schema identifier; the suffix carries the version.
const EXPORT_SCHEMA_PREFIX: &str = "hodei-boards/extension-export@";

/// Field names of the extension block that the typed model manages.
const MANAGED_EXTENSION_KEYS: &[&str] = &["schemaversion", "identity", "links", "planning"];

/// Parsed status of the extension block carried by a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionStatus {
    /// The task has no extension block.
    Absent,
    /// The block declares the supported version.
    Known,
    /// The block declares a version this build does not interpret.
    UnknownVersion(u32),
    /// The block could not be parsed as the versioned subset.
    Unparseable,
}

/// Result of reading the extension block of one task.
#[derive(Debug, Clone)]
pub struct ParsedExtension {
    /// Whether a top-level extension block was present.
    pub present: bool,
    /// Parsed status.
    pub status: ExtensionStatus,
    /// Interpreted document when the version is known.
    pub document: Option<ExtensionDocument>,
    /// Raw block text when present, normalized to `\n` line endings.
    pub raw: Option<String>,
    /// Field paths preserved without loss.
    pub preserved: Vec<String>,
    /// Field paths omitted because they carry operational authority.
    pub omitted_by_policy: Vec<String>,
    /// Field paths that could not be represented in the typed model.
    pub not_representable: Vec<String>,
}

/// Namespace metadata included in the export document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceInfo {
    /// Namespace identifier.
    pub name: String,
    /// Format version interpreted by this build.
    pub version: u32,
    /// Baseline format that preserves the block without interpreting it.
    pub baseline_format: String,
    /// Whether the baseline knows the namespace.
    pub known_by_baseline: bool,
    /// Whether the baseline preserves unknown frontmatter verbatim.
    pub baseline_preserves_unknown_frontmatter: bool,
}

/// One raw top-level frontmatter field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawField {
    /// Top-level key.
    pub key: String,
    /// Raw block text.
    pub raw: String,
}

/// One raw body section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSection {
    /// Section heading without the `## ` prefix; absent for preamble.
    pub heading: Option<String>,
    /// Raw section text.
    pub raw: String,
}

/// Baseline payload carried by the export document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaselinePayload {
    /// Visible task identifier.
    pub task_id: String,
    /// Task title.
    pub title: String,
    /// Task status.
    pub status: String,
    /// SHA-256 revision of the full task file bytes.
    pub content_revision: String,
    /// Owned baseline frontmatter blocks in file order.
    pub frontmatter: Vec<RawField>,
    /// Foreign frontmatter blocks preserved without interpretation.
    pub foreign_frontmatter: Vec<RawField>,
    /// Body sections in file order.
    pub sections: Vec<RawSection>,
}

/// Extension payload carried by the export document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPayload {
    /// One of `known`, `absent`, `unknown-version-preserved` or `unparseable`.
    pub status: String,
    /// Task identity; incarnation is absent when the origin cannot
    /// distinguish ID reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<TaskIdentity>,
    /// Typed links.
    #[serde(default)]
    pub links: Vec<TypedLink>,
    /// Planning fields.
    #[serde(default)]
    pub planning: PlanningFields,
    /// Raw block preserved when its version is unknown or it has unparsed data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_preserved: Option<String>,
}

/// Resolution of the task identity for the exported document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityResolution {
    /// `resolved` or `ambiguous`.
    pub status: String,
    /// Evidence scope key when the identity is resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_scope_key: Option<String>,
    /// Why the identity is ambiguous, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Deterministic portable export of one task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportDocument {
    /// Export schema identifier.
    pub schema: String,
    /// Namespace metadata.
    pub namespace: NamespaceInfo,
    /// Preserved baseline content.
    pub baseline: BaselinePayload,
    /// Portable extension content.
    pub extension: ExtensionPayload,
    /// Identity resolution outcome.
    pub identity_resolution: IdentityResolution,
    /// Loss and representability report.
    pub report: ImportExportReport,
}

/// Result of preparing an import from a portable document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    /// Document validated for storage.
    pub document: ExtensionDocument,
    /// Fields preserved, omitted or not representable in the input.
    pub report: ImportExportReport,
}

/// Renders a versioned extension block using a deterministic YAML subset.
#[must_use]
pub fn render_extension_block(document: &ExtensionDocument) -> String {
    let mut out = String::new();
    out.push_str(EXTENSION_KEY);
    out.push_str(":\n");
    out.push_str(&format!("  schemaVersion: {}\n", document.schema_version));
    if let Some(identity) = &document.identity {
        out.push_str("  identity:\n");
        out.push_str(&format!(
            "    account: {}\n",
            yaml_string(&identity.account)
        ));
        out.push_str(&format!(
            "    sourceId: {}\n",
            yaml_string(&identity.source_id)
        ));
        out.push_str(&format!("    taskId: {}\n", yaml_string(&identity.task_id)));
        if let Some(incarnation) = &identity.incarnation {
            out.push_str(&format!("    incarnation: {}\n", yaml_string(incarnation)));
        }
    }
    if !document.links.is_empty() {
        out.push_str("  links:\n");
        for link in &document.links {
            out.push_str(&format!(
                "    - relation: {}\n",
                yaml_string(link.relation.as_str())
            ));
            out.push_str(&format!("      target: {}\n", yaml_string(&link.target)));
            out.push_str(&format!(
                "      provenance: {}\n",
                yaml_string(&link.provenance)
            ));
            if let Some(revision) = &link.revision {
                out.push_str(&format!("      revision: {}\n", yaml_string(revision)));
            }
        }
    }
    if !document.planning.is_empty() {
        out.push_str("  planning:\n");
        if let Some(team) = &document.planning.team {
            out.push_str(&format!("    team: {}\n", yaml_string(team)));
        }
        if let Some(work_type) = &document.planning.work_type {
            out.push_str(&format!("    workType: {}\n", yaml_string(work_type)));
        }
        if let Some(iteration) = &document.planning.iteration {
            out.push_str(&format!("    iteration: {}\n", yaml_string(iteration)));
        }
    }
    out
}

fn yaml_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn decode_scalar_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        if bytes[0] == b'\'' && bytes[trimmed.len() - 1] == b'\'' {
            return trimmed[1..trimmed.len() - 1].replace("''", "'");
        }
        if bytes[0] == b'"' && bytes[trimmed.len() - 1] == b'"' {
            if let Ok(value) = serde_json::from_str::<String>(trimmed) {
                return value;
            }
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

fn indent_of(line: &str) -> usize {
    line.chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .count()
}

fn line_info(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    Some((indent_of(line), trimmed))
}

fn normalize_key(raw: &str) -> String {
    decode_yaml_key(raw).trim().to_string()
}

fn raw_top_level_blocks(header: &str) -> Vec<RawField> {
    let lines: Vec<&str> = header.split_inclusive('\n').collect();
    let mut keys: Vec<(usize, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(key) = top_level_key_of(line) {
            keys.push((index, key));
        }
    }
    let mut blocks = Vec::new();
    for (position, (index, key)) in keys.iter().enumerate() {
        let end = keys
            .get(position + 1)
            .map(|(next, _)| *next)
            .unwrap_or(lines.len());
        let raw: String = lines[*index..end]
            .concat()
            .replace("\r\n", "\n")
            .trim_end_matches('\n')
            .to_string();
        blocks.push(RawField {
            key: key.clone(),
            raw,
        });
    }
    blocks
}

fn find_extension_block(header: &str) -> Option<String> {
    let blocks = raw_top_level_blocks(header);
    blocks
        .into_iter()
        .find(|block| block.key == EXTENSION_KEY)
        .map(|block| block.raw)
}

fn next_block_end(lines: &[&str], start: usize, base_indent: usize) -> usize {
    let mut cursor = start;
    while cursor < lines.len() {
        if let Some((indent, _)) = line_info(lines[cursor]) {
            if indent <= base_indent {
                break;
            }
        }
        cursor += 1;
    }
    cursor
}

fn parse_flat_mapping(
    lines: &[&str],
    start: usize,
    end: usize,
    path: &str,
    report_preserved: &mut Vec<String>,
    report_omitted: &mut Vec<String>,
    report_not_representable: &mut Vec<String>,
    allowed: &[&str],
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut map_indent: Option<usize> = None;
    for line in lines.iter().take(end).skip(start) {
        let Some((indent, trimmed)) = line_info(line) else {
            continue;
        };
        let target_indent = *map_indent.get_or_insert(indent);
        let Some((raw_key, raw_value)) = trimmed.split_once(':') else {
            report_not_representable.push(format!("{path}.line"));
            continue;
        };
        let key = normalize_key(raw_key);
        if indent != target_indent {
            report_not_representable.push(format!("{path}.{key}"));
            continue;
        }
        if is_operational_authority_key(&key) {
            report_omitted.push(format!("{path}.{key}"));
            continue;
        }
        if !allowed.contains(&key.as_str()) {
            report_not_representable.push(format!("{path}.{key}"));
            continue;
        }
        let value = decode_scalar_value(raw_value);
        if value.is_empty() {
            report_not_representable.push(format!("{path}.{key}"));
            continue;
        }
        map.insert(key, value);
    }
    let _ = report_preserved;
    map
}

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
fn redact_block(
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

fn redact_policy_fields(raw: &str) -> (String, Vec<String>) {
    let mut omitted = Vec::new();
    let redacted = redact_block(raw, "extension", true, &mut omitted);
    omitted.sort();
    omitted.dedup();
    (redacted, omitted)
}

fn parse_extension_raw(raw: &str) -> ParsedExtension {
    let (redacted_raw, redacted_keys) = redact_policy_fields(raw);
    let lines: Vec<&str> = raw.lines().collect();
    let mut parsed = ParsedExtension {
        present: true,
        status: ExtensionStatus::Unparseable,
        document: None,
        raw: Some(redacted_raw),
        preserved: Vec::new(),
        omitted_by_policy: redacted_keys,
        not_representable: Vec::new(),
    };
    let Some(first) = lines.first().copied() else {
        parsed.not_representable.push("extension".to_string());
        return parsed;
    };
    let Some((first_key, first_rest)) = first.split_once(':') else {
        parsed.not_representable.push("extension".to_string());
        return parsed;
    };
    if normalize_key(first_key) != EXTENSION_KEY {
        parsed.not_representable.push("extension".to_string());
        return parsed;
    }
    if !first_rest.trim().is_empty() {
        parsed
            .not_representable
            .push("extension (flow mapping not interpreted)".to_string());
        return parsed;
    }
    let mut base_indent: Option<usize> = None;
    for line in lines.iter().skip(1) {
        if let Some((indent, _)) = line_info(line) {
            base_indent = Some(base_indent.map_or(indent, |current| current.min(indent)));
        }
    }
    let Some(base_indent) = base_indent else {
        parsed
            .not_representable
            .push("extension.schemaVersion".to_string());
        return parsed;
    };

    let mut schema_version: Option<u32> = None;
    for line in lines.iter().skip(1) {
        if let Some((indent, trimmed)) = line_info(line) {
            if indent != base_indent {
                continue;
            }
            if let Some((raw_key, raw_value)) = trimmed.split_once(':') {
                if normalize_key(raw_key) == "schemaVersion" {
                    schema_version = raw_value.trim().parse::<u32>().ok();
                }
            }
        }
    }
    let Some(version) = schema_version else {
        parsed
            .not_representable
            .push("extension.schemaVersion".to_string());
        return parsed;
    };
    if version != EXTENSION_VERSION {
        parsed.status = ExtensionStatus::UnknownVersion(version);
        parsed.preserved.push("extension.raw".to_string());
        parsed
            .not_representable
            .push(format!("extension.version={version}"));
        return parsed;
    }

    let mut identity: Option<TaskIdentity> = None;
    let mut links: Vec<TypedLink> = Vec::new();
    let mut planning = PlanningFields::default();
    let mut index = 1usize;
    while index < lines.len() {
        let Some((indent, trimmed)) = line_info(lines[index]) else {
            index += 1;
            continue;
        };
        if indent != base_indent {
            index += 1;
            continue;
        }
        let Some((raw_key, raw_value)) = trimmed.split_once(':') else {
            parsed
                .not_representable
                .push(format!("extension.line[{}]", index + 1));
            index += 1;
            continue;
        };
        let key = normalize_key(raw_key);
        let value = raw_value.trim();
        let block_end = next_block_end(&lines, index + 1, base_indent);
        if is_operational_authority_key(&key) {
            parsed.omitted_by_policy.push(format!("extension.{key}"));
            index = block_end;
            continue;
        }
        match key.as_str() {
            "schemaVersion" => {
                if value.parse::<u32>().ok() != Some(version) {
                    parsed
                        .not_representable
                        .push("extension.schemaVersion".to_string());
                }
            }
            "identity" => {
                let map = parse_flat_mapping(
                    &lines,
                    index + 1,
                    block_end,
                    "extension.identity",
                    &mut parsed.preserved,
                    &mut parsed.omitted_by_policy,
                    &mut parsed.not_representable,
                    &[
                        "account",
                        "sourceId",
                        "source_id",
                        "taskId",
                        "task_id",
                        "incarnation",
                    ],
                );
                let account = map.get("account").cloned().unwrap_or_default();
                let source_id = map
                    .get("sourceId")
                    .or_else(|| map.get("source_id"))
                    .cloned()
                    .unwrap_or_default();
                let task_id = map
                    .get("taskId")
                    .or_else(|| map.get("task_id"))
                    .cloned()
                    .unwrap_or_default();
                let candidate = TaskIdentity {
                    account,
                    source_id,
                    task_id,
                    incarnation: map.get("incarnation").cloned(),
                };
                if candidate.validate().is_ok() {
                    parsed.preserved.push("extension.identity".to_string());
                    identity = Some(candidate);
                } else {
                    parsed
                        .not_representable
                        .push("extension.identity".to_string());
                }
            }
            "planning" => {
                let map = parse_flat_mapping(
                    &lines,
                    index + 1,
                    block_end,
                    "extension.planning",
                    &mut parsed.preserved,
                    &mut parsed.omitted_by_policy,
                    &mut parsed.not_representable,
                    &["team", "workType", "work_type", "iteration"],
                );
                planning = PlanningFields {
                    team: map.get("team").cloned(),
                    work_type: map
                        .get("workType")
                        .or_else(|| map.get("work_type"))
                        .cloned(),
                    iteration: map.get("iteration").cloned(),
                };
                if planning.validate().is_ok() {
                    if !planning.is_empty() {
                        parsed.preserved.push("extension.planning".to_string());
                    }
                } else {
                    parsed
                        .not_representable
                        .push("extension.planning".to_string());
                    planning = PlanningFields::default();
                }
            }
            "links" => {
                parse_links(
                    &lines,
                    index + 1,
                    block_end,
                    &mut links,
                    &mut parsed.preserved,
                    &mut parsed.omitted_by_policy,
                    &mut parsed.not_representable,
                );
            }
            other => {
                parsed.not_representable.push(format!("extension.{other}"));
            }
        }
        index = block_end;
    }
    if !parsed.not_representable.is_empty() {
        parsed.preserved.push("extension.raw".to_string());
    }
    parsed.status = ExtensionStatus::Known;
    parsed.omitted_by_policy.sort();
    parsed.omitted_by_policy.dedup();
    parsed.preserved.sort();
    parsed.preserved.dedup();
    parsed.not_representable.sort();
    parsed.not_representable.dedup();
    parsed.document = Some(ExtensionDocument::new_v1(identity, links, planning));
    parsed
}

fn parse_links(
    lines: &[&str],
    start: usize,
    end: usize,
    links: &mut Vec<TypedLink>,
    preserved: &mut Vec<String>,
    omitted: &mut Vec<String>,
    not_representable: &mut Vec<String>,
) {
    let entries: Vec<(usize, &str)> = lines
        .iter()
        .take(end)
        .skip(start)
        .filter_map(|line| line_info(line))
        .collect();
    let Some(item_indent) = entries.iter().map(|(indent, _)| *indent).min() else {
        return;
    };
    let mut items: Vec<Vec<(String, String)>> = Vec::new();
    let mut current: Option<Vec<(String, String)>> = None;
    for (_, trimmed) in entries {
        let Some(rest) = trimmed.strip_prefix('-') else {
            if let Some(item) = current.as_mut() {
                if let Some((raw_key, raw_value)) = trimmed.split_once(':') {
                    item.push((normalize_key(raw_key), decode_scalar_value(raw_value)));
                } else {
                    not_representable.push("extension.links.line".to_string());
                }
            } else {
                not_representable.push("extension.links.line".to_string());
            }
            continue;
        };
        if !(rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')) {
            if let Some(item) = current.as_mut() {
                if let Some((raw_key, raw_value)) = trimmed.split_once(':') {
                    item.push((normalize_key(raw_key), decode_scalar_value(raw_value)));
                }
            }
            continue;
        }
        if let Some(item) = current.take() {
            items.push(item);
        }
        let mut item = Vec::new();
        let inline = rest.trim();
        if !inline.is_empty() {
            if let Some((raw_key, raw_value)) = inline.split_once(':') {
                item.push((normalize_key(raw_key), decode_scalar_value(raw_value)));
            } else {
                not_representable.push(format!("extension.links[{}]", items.len()));
            }
        }
        current = Some(item);
    }
    if let Some(item) = current {
        items.push(item);
    }
    let _ = item_indent;
    for (item_index, item) in items.into_iter().enumerate() {
        let path = format!("extension.links[{item_index}]");
        let mut relation: Option<String> = None;
        let mut target: Option<String> = None;
        let mut provenance: Option<String> = None;
        let mut revision: Option<String> = None;
        let mut invalid = false;
        for (key, value) in item {
            if is_operational_authority_key(&key) {
                omitted.push(format!("{path}.{key}"));
                continue;
            }
            match key.as_str() {
                "relation" => relation = Some(value),
                "target" => target = Some(value),
                "provenance" => provenance = Some(value),
                "revision" if !value.is_empty() => revision = Some(value),
                "revision" => {}
                other => {
                    not_representable.push(format!("{path}.{other}"));
                }
            }
        }
        let Some(relation_raw) = relation else {
            not_representable.push(format!("{path}.relation"));
            continue;
        };
        let Some(parsed_relation) = LinkRelation::parse(&relation_raw) else {
            not_representable.push(format!("{path}.relation={relation_raw}"));
            continue;
        };
        let Some(target) = target else {
            not_representable.push(format!("{path}.target"));
            continue;
        };
        let Some(provenance) = provenance else {
            not_representable.push(format!("{path}.provenance"));
            continue;
        };
        let link = TypedLink {
            relation: parsed_relation,
            target,
            provenance,
            revision,
        };
        if link.validate().is_ok() {
            preserved.push(path);
            links.push(link);
        } else {
            not_representable.push(path);
            invalid = true;
        }
        let _ = invalid;
    }
}

/// Parses the extension block from full task Markdown content.
#[must_use]
pub fn parse_extension(content: &str) -> ParsedExtension {
    let Some(split) = split_document(content) else {
        return ParsedExtension {
            present: false,
            status: ExtensionStatus::Absent,
            document: None,
            raw: None,
            preserved: Vec::new(),
            omitted_by_policy: Vec::new(),
            not_representable: Vec::new(),
        };
    };
    let Some(raw) = find_extension_block(split.header) else {
        return ParsedExtension {
            present: false,
            status: ExtensionStatus::Absent,
            document: None,
            raw: None,
            preserved: Vec::new(),
            omitted_by_policy: Vec::new(),
            not_representable: Vec::new(),
        };
    };
    parse_extension_raw(&raw)
}

fn split_sections(body: &str) -> Vec<RawSection> {
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let mut sections: Vec<RawSection> = Vec::new();
    let mut heading: Option<String> = None;
    let mut buffer = String::new();
    for line in lines {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix("## ") {
            if !buffer.is_empty() || heading.is_some() {
                sections.push(RawSection {
                    heading: heading.take(),
                    raw: buffer.trim_end_matches('\n').to_string(),
                });
            }
            buffer.clear();
            heading = Some(rest.trim().to_string());
            buffer.push_str(line);
        } else {
            buffer.push_str(line);
        }
    }
    if !buffer.is_empty() || heading.is_some() {
        sections.push(RawSection {
            heading,
            raw: buffer.trim_end_matches('\n').to_string(),
        });
    }
    sections
}

/// Builds the deterministic portable export of one task.
///
/// `account` and `source_id` are the verified boundary from the caller.
/// A stored identity that belongs to another account or source fails closed so
/// homonymous sources never mix evidence.
pub fn build_export_document(
    task: &Task,
    content: &str,
    account: &str,
    source_id: &str,
) -> Result<ExportDocument, ExtensionError> {
    let parsed = parse_extension(content);
    let mut report = ImportExportReport::new();
    let split = split_document(content);
    let (header, body) = match &split {
        Some(split) => (split.header, split.body),
        None => ("", content),
    };
    let mut frontmatter = Vec::new();
    let mut foreign_frontmatter = Vec::new();
    for block in raw_top_level_blocks(header) {
        if block.key == EXTENSION_KEY {
            continue;
        }
        if is_owned_key(&block.key) {
            report.preserved.push(format!("frontmatter.{}", block.key));
            frontmatter.push(block);
        } else if is_operational_authority_key(&block.key) {
            report
                .omitted_by_policy
                .push(format!("frontmatter.{}", block.key));
        } else {
            let mut nested_omitted = Vec::new();
            let redacted = redact_block(&block.raw, "frontmatter", false, &mut nested_omitted);
            if nested_omitted.is_empty() {
                report.preserved.push(format!("frontmatter.{}", block.key));
            } else {
                report.omitted_by_policy.extend(nested_omitted);
            }
            foreign_frontmatter.push(RawField {
                key: block.key,
                raw: redacted,
            });
        }
    }
    let sections = split_sections(body);
    for section in &sections {
        let label = section.heading.as_deref().unwrap_or("preamble");
        report.preserved.push(format!("section.{label}"));
    }

    report.preserved.extend(parsed.preserved.clone());
    report
        .omitted_by_policy
        .extend(parsed.omitted_by_policy.clone());
    report
        .not_representable
        .extend(parsed.not_representable.clone());

    let (status_label, identity, links, planning, raw_preserved) = match parsed.status {
        ExtensionStatus::Known => {
            let doc = parsed.document.clone().unwrap_or_else(|| {
                ExtensionDocument::new_v1(None, Vec::new(), PlanningFields::default())
            });
            let raw = if !parsed.not_representable.is_empty() {
                parsed.raw.clone()
            } else {
                None
            };
            (
                "known".to_string(),
                doc.identity,
                doc.links,
                doc.planning,
                raw,
            )
        }
        ExtensionStatus::Absent => (
            "absent".to_string(),
            None,
            Vec::new(),
            PlanningFields::default(),
            None,
        ),
        ExtensionStatus::UnknownVersion(_) => (
            "unknown-version-preserved".to_string(),
            None,
            Vec::new(),
            PlanningFields::default(),
            parsed.raw.clone(),
        ),
        ExtensionStatus::Unparseable => (
            "unparseable".to_string(),
            None,
            Vec::new(),
            PlanningFields::default(),
            parsed.raw.clone(),
        ),
    };

    let mut identity_resolution = IdentityResolution {
        status: "ambiguous".to_string(),
        evidence_scope_key: None,
        reason: None,
    };
    let resolved_identity = match identity {
        Some(stored) => {
            if !stored.belongs_to(account, source_id, &task.id) {
                return Err(ExtensionError::IdentityConflict {
                    recorded: format!("{}/{}/{}", stored.account, stored.source_id, stored.task_id),
                    requested: format!("{account}/{source_id}/{}", task.id),
                });
            }
            Some(stored)
        }
        None => Some(TaskIdentity {
            account: account.to_string(),
            source_id: source_id.to_string(),
            task_id: task.id.clone(),
            incarnation: None,
        }),
    };
    let resolved_identity = match resolved_identity {
        Some(identity) => {
            identity.validate()?;
            identity
        }
        None => TaskIdentity {
            account: account.to_string(),
            source_id: source_id.to_string(),
            task_id: task.id.clone(),
            incarnation: None,
        },
    };
    match &resolved_identity.incarnation {
        Some(_) => {
            identity_resolution.status = "resolved".to_string();
            identity_resolution.evidence_scope_key = resolved_identity.evidence_scope_key();
        }
        None => {
            let reason = match parsed.status {
                ExtensionStatus::UnknownVersion(_) => {
                    "extension version is not interpreted; identity cannot be resolved"
                }
                ExtensionStatus::Unparseable => {
                    "extension block is unparseable; identity cannot be resolved"
                }
                _ => {
                    "source does not persist an incarnation for this task; id reuse cannot be distinguished"
                }
            };
            identity_resolution.reason = Some(reason.to_string());
            report
                .not_representable
                .push("identity.incarnation".to_string());
        }
    }
    report.normalize();

    let content_revision = format!("sha256:{}", sha256_hex(content.as_bytes()));
    if !is_valid_content_revision(&content_revision) {
        return Err(ExtensionError::InvalidField("contentRevision"));
    }

    Ok(ExportDocument {
        schema: EXPORT_SCHEMA.to_string(),
        namespace: NamespaceInfo {
            name: EXTENSION_NAMESPACE.to_string(),
            version: EXTENSION_VERSION,
            baseline_format: BASELINE_FORMAT.to_string(),
            known_by_baseline: false,
            baseline_preserves_unknown_frontmatter: true,
        },
        baseline: BaselinePayload {
            task_id: task.id.clone(),
            title: task.title.clone(),
            status: task.status.clone(),
            content_revision,
            frontmatter,
            foreign_frontmatter,
            sections,
        },
        extension: ExtensionPayload {
            status: status_label,
            identity: Some(resolved_identity),
            links,
            planning,
            raw_preserved,
        },
        identity_resolution,
        report,
    })
}

fn collect_nested_authority(value: &Value, path: &str, report: &mut ImportExportReport) {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                let child_path = format!("{path}.{key}");
                if is_operational_authority_key(key) {
                    report.omitted_by_policy.push(child_path);
                } else {
                    collect_nested_authority(child, &child_path, report);
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect_nested_authority(item, &format!("{path}[{index}]"), report);
            }
        }
        _ => {}
    }
}

fn scan_unknown_keys(value: &Value, path: &str, allowed: &[&str], report: &mut ImportExportReport) {
    let Some(object) = value.as_object() else {
        return;
    };
    for (key, child) in object {
        if allowed.contains(&key.as_str()) {
            continue;
        }
        let child_path = format!("{path}.{key}");
        if is_operational_authority_key(key) {
            report.omitted_by_policy.push(child_path);
        } else {
            report.not_representable.push(child_path.clone());
            collect_nested_authority(child, &child_path, report);
        }
    }
}

/// Validates the export schema identifier of a portable document.
///
/// Only the schema this build produces is interpreted. Any other identifier
/// fails closed instead of being read as a permission.
fn validate_export_schema(value: &Value) -> Result<(), ExtensionError> {
    let Some(schema) = value.as_str() else {
        return Err(ExtensionError::InvalidField("schema"));
    };
    if schema == EXPORT_SCHEMA {
        return Ok(());
    }
    if let Some(version) = schema.strip_prefix(EXPORT_SCHEMA_PREFIX) {
        if let Ok(version) = version.parse::<u32>() {
            return Err(ExtensionError::UnsupportedVersion(version));
        }
    }
    Err(ExtensionError::InvalidField("schema"))
}

/// Validates the namespace descriptor of a portable document.
///
/// A namespace that is not a mapping, or that does not carry the version this
/// build interprets, fails closed.
fn validate_namespace(value: &Value) -> Result<(), ExtensionError> {
    let Some(namespace) = value.as_object() else {
        return Err(ExtensionError::InvalidField("namespace"));
    };
    if let Some(name) = namespace.get("name") {
        let Some(name) = name.as_str() else {
            return Err(ExtensionError::InvalidField("namespace.name"));
        };
        if name != EXTENSION_NAMESPACE {
            return Err(ExtensionError::InvalidField("namespace.name"));
        }
    }
    let Some(version) = namespace.get("version") else {
        return Err(ExtensionError::InvalidField("namespace.version"));
    };
    strict_schema_version(version, "namespace.version")?;
    Ok(())
}

fn strict_schema_version(value: &Value, field: &'static str) -> Result<u32, ExtensionError> {
    let Some(number) = value.as_u64() else {
        return Err(ExtensionError::InvalidField(field));
    };
    let Ok(number) = u32::try_from(number) else {
        return Err(ExtensionError::InvalidField(field));
    };
    if number != EXTENSION_VERSION {
        return Err(ExtensionError::UnsupportedVersion(number));
    }
    Ok(number)
}

/// Parses a portable export document for import, applying the portability
/// policy and failing closed on unknown versions or incomplete identity.
pub fn prepare_import(value: &Value) -> Result<ImportOutcome, ExtensionError> {
    let Some(root) = value.as_object() else {
        return Err(ExtensionError::InvalidField("input"));
    };
    let mut report = ImportExportReport::new();

    if let Some(schema) = root.get("schema") {
        validate_export_schema(schema)?;
    }
    if let Some(namespace) = root.get("namespace") {
        validate_namespace(namespace)?;
    }
    if let Some(schema_version) = root.get("schemaVersion") {
        strict_schema_version(schema_version, "schemaVersion")?;
    }

    let extension_value = if let Some(extension) = root.get("extension") {
        scan_unknown_keys(
            value,
            "input",
            &[
                "schema",
                "namespace",
                "baseline",
                "extension",
                "identityResolution",
                "report",
            ],
            &mut report,
        );
        scan_unknown_keys(
            extension,
            "extension",
            &["status", "identity", "links", "planning", "rawPreserved"],
            &mut report,
        );
        extension
    } else {
        scan_unknown_keys(
            value,
            "input",
            &["schemaVersion", "identity", "links", "planning"],
            &mut report,
        );
        value
    };

    if let Some(schema_version) = extension_value.get("schemaVersion") {
        strict_schema_version(schema_version, "extension.schemaVersion")?;
    }
    if let Some(status) = extension_value.get("status").and_then(Value::as_str) {
        if status != "known" && status != "absent" {
            return Err(ExtensionError::InvalidField("extension.status"));
        }
    }
    let Some(identity_value) = extension_value.get("identity") else {
        return Err(ExtensionError::InvalidField("identity"));
    };
    scan_unknown_keys(
        identity_value,
        "extension.identity",
        &["account", "sourceId", "taskId", "incarnation"],
        &mut report,
    );
    let identity: TaskIdentity = serde_json::from_value(identity_value.clone())
        .map_err(|_| ExtensionError::InvalidField("identity"))?;
    identity.validate_resolved()?;

    let links_value = extension_value
        .get("links")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    if let Some(items) = links_value.as_array() {
        for (index, item) in items.iter().enumerate() {
            scan_unknown_keys(
                item,
                &format!("extension.links[{index}]"),
                &["relation", "target", "provenance", "revision"],
                &mut report,
            );
        }
    }
    let links: Vec<TypedLink> =
        serde_json::from_value(links_value).map_err(|_| ExtensionError::InvalidField("links"))?;
    for link in &links {
        link.validate()?;
    }
    let planning_value = extension_value
        .get("planning")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    scan_unknown_keys(
        &planning_value,
        "extension.planning",
        &["team", "workType", "iteration"],
        &mut report,
    );
    let planning: PlanningFields = serde_json::from_value(planning_value)
        .map_err(|_| ExtensionError::InvalidField("planning"))?;
    planning.validate()?;

    let document = ExtensionDocument {
        schema_version: EXTENSION_VERSION,
        identity: Some(identity.clone()),
        links,
        planning,
    };
    document.validate_for_storage()?;

    if identity.incarnation.is_some() {
        report.preserved.push("extension.identity".to_string());
    }
    if !document.links.is_empty() {
        report.preserved.push("extension.links".to_string());
    }
    if !document.planning.is_empty() {
        report.preserved.push("extension.planning".to_string());
    }
    if let Some(raw) = extension_value.get("rawPreserved") {
        let _ = raw;
        report
            .not_representable
            .push("extension.rawPreserved".to_string());
    }
    report.normalize();
    Ok(ImportOutcome { document, report })
}

/// Parses a portable document for import and binds its identity to the
/// destination task visible ID.
///
/// A document that names another task fails closed so an imported identity
/// can never point evidence at a task different from the one being written.
pub fn prepare_import_for_task(
    value: &Value,
    expected_task_id: &str,
) -> Result<ImportOutcome, ExtensionError> {
    let outcome = prepare_import(value)?;
    if let Some(identity) = &outcome.document.identity {
        if identity.task_id != expected_task_id {
            return Err(ExtensionError::IdentityConflict {
                recorded: identity_label(identity),
                requested: format!(
                    "{}/{}/{}",
                    identity.account, identity.source_id, expected_task_id
                ),
            });
        }
    }
    Ok(outcome)
}

/// Returns a fail-closed reason when replacing the extension block of a task
/// would silently destroy an unknown or unparseable block.
#[must_use]
pub fn extension_import_blocker(content: &str) -> Option<String> {
    match parse_extension(content).status {
        ExtensionStatus::UnknownVersion(version) => Some(format!(
            "existing extension schemaVersion {version} is not interpreted and would be overwritten"
        )),
        ExtensionStatus::Unparseable => {
            Some("existing extension block is unparseable and would be overwritten".to_string())
        }
        ExtensionStatus::Absent | ExtensionStatus::Known => None,
    }
}

/// Fields of an existing extension block that an import would replace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExistingExtensionFields {
    /// Field paths the import replaces without carrying them over.
    pub dropped: Vec<String>,
    /// Field paths the import omits because they carry operational authority.
    pub omitted: Vec<String>,
}

/// Returns the fields of an existing extension block that an import replaces.
///
/// The typed model manages `schemaVersion`, `identity`, `links` and
/// `planning`. Every other field of the block is either operational authority,
/// which the policy omits, or a field the typed model cannot carry, which the
/// import reports instead of losing it silently.
#[must_use]
pub fn existing_extension_fields(content: &str) -> ExistingExtensionFields {
    let mut fields = ExistingExtensionFields::default();
    let Some(split) = split_document(content) else {
        return fields;
    };
    let Some(raw) = find_extension_block(split.header) else {
        return fields;
    };
    let lines: Vec<&str> = raw.lines().collect();
    let mut base_indent: Option<usize> = None;
    for line in lines.iter().skip(1) {
        if let Some((indent, _)) = line_info(line) {
            base_indent = Some(base_indent.map_or(indent, |current| current.min(indent)));
        }
    }
    let Some(base_indent) = base_indent else {
        return fields;
    };
    for line in lines.iter().skip(1) {
        let Some((indent, trimmed)) = line_info(line) else {
            continue;
        };
        if indent != base_indent {
            continue;
        }
        let Some((raw_key, _)) = trimmed.split_once(':') else {
            continue;
        };
        let key = normalize_key(raw_key);
        if key.is_empty() {
            continue;
        }
        let compacted: String = key
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .map(|ch| ch.to_ascii_lowercase())
            .collect();
        if MANAGED_EXTENSION_KEYS.contains(&compacted.as_str()) {
            continue;
        }
        let path = format!("existing.extension.{key}");
        if is_operational_authority_key(&key) {
            fields.omitted.push(path);
        } else {
            fields.dropped.push(path);
        }
    }
    fields
}

/// Maps an extension-core result into a redacted display representation.
#[must_use]
pub fn identity_label(identity: &TaskIdentity) -> String {
    format!(
        "{}/{}/{}",
        identity.account, identity.source_id, identity.task_id
    )
}

/// Patch of the `planning` sub-block of the portable extension
/// (HDB-40 / UX-02). Outer `None` keeps the current value,
/// `Some(None)` clears it and `Some(Some(value))` sets the
/// trimmed value. Only these three fields are ever touched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanningPatch {
    /// Team patch.
    pub team: Option<Option<String>>,
    /// Work-type patch.
    pub work_type: Option<Option<String>>,
    /// Iteration patch.
    pub iteration: Option<Option<String>>,
}

impl PlanningPatch {
    /// A patch that only sets the iteration.
    #[must_use]
    pub fn iteration(value: impl Into<String>) -> Self {
        Self {
            team: None,
            work_type: None,
            iteration: Some(Some(value.into())),
        }
    }

    /// Whether every field is kept as-is.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.team.is_none() && self.work_type.is_none() && self.iteration.is_none()
    }
}

/// Refusal to patch planning fields. Every variant is a clear,
/// fail-closed refusal: the caller writes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanningPatchError {
    /// The block declares a version this build does not interpret.
    UnsupportedVersion(u32),
    /// The block could not be parsed as the versioned subset.
    Unparseable,
    /// A planning value uses flow style this writer does not edit.
    FlowStyle,
    /// A planning field appears more than once.
    DuplicateKey(String),
    /// A touched field has nested/block content under its line.
    UnsupportedShape(String),
    /// A new value does not satisfy the planning contract.
    InvalidValue(String),
    /// The document has no usable YAML frontmatter.
    NoFrontmatter,
}

impl std::fmt::Display for PlanningPatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => write!(
                f,
                "cannot update planning: portable extension schemaVersion {version} is not interpreted by this build; the task was left unchanged"
            ),
            Self::Unparseable => write!(
                f,
                "cannot update planning: portable extension block could not be parsed; the task was left unchanged"
            ),
            Self::FlowStyle => write!(
                f,
                "cannot update planning: the planning block uses flow style; rewrite it as a block mapping (team:/workType:/iteration:) and try again; the task was left unchanged"
            ),
            Self::DuplicateKey(field) => write!(
                f,
                "cannot update planning: duplicate planning field '{field}'; fix the task file and try again; the task was left unchanged"
            ),
            Self::UnsupportedShape(field) => write!(
                f,
                "cannot update planning: planning field '{field}' has nested or block content this writer does not edit; the task was left unchanged"
            ),
            Self::InvalidValue(message) => {
                write!(f, "invalid planning value: {message}")
            }
            Self::NoFrontmatter => write!(
                f,
                "cannot update planning: task has no YAML frontmatter; the task was left unchanged"
            ),
        }
    }
}

impl std::error::Error for PlanningPatchError {}

/// Planning fields read from one task document, with the
/// extension state declared instead of guessed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanningRead {
    /// No extension block present.
    Absent,
    /// Version-1 block interpreted.
    Known(PlanningFields),
    /// Block declares an unsupported version.
    UnknownVersion(u32),
    /// Block could not be parsed.
    Unparseable,
}

/// Reads the planning fields of one task document.
///
/// A version-1 block whose `planning` shape the surgical
/// writer cannot edit safely (flow style, duplicated planning
/// block or fields, nested values under known fields, tab
/// indentation or a duplicated top-level extension key) is
/// declared `Unparseable` instead of being guessed as known
/// or empty planning: what the surgical reader cannot patch
/// with certainty is declared, never invented. Unknown
/// extension fields beside a well-formed planning block stay
/// `Known` and are preserved verbatim by the writer.
#[must_use]
pub fn read_planning_fields(content: &str) -> PlanningRead {
    let parsed = parse_extension(content);
    match parsed.status {
        ExtensionStatus::Absent => PlanningRead::Absent,
        ExtensionStatus::Known => match parsed.document {
            Some(document) => {
                if planning_shape_uninterpretable(content) {
                    PlanningRead::Unparseable
                } else {
                    PlanningRead::Known(document.planning)
                }
            }
            None => PlanningRead::Unparseable,
        },
        ExtensionStatus::UnknownVersion(version) => PlanningRead::UnknownVersion(version),
        ExtensionStatus::Unparseable => PlanningRead::Unparseable,
    }
}

fn patch_line_body(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

fn patch_line_eol(line: &str) -> &str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

fn patch_indent(body: &str) -> usize {
    body.chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .count()
}

fn patch_is_fence(body: &str) -> bool {
    !body.starts_with(' ') && !body.starts_with('\t') && body.trim_end() == "---"
}

fn patch_normalized_key(raw_key: &str) -> String {
    decode_yaml_key(raw_key)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

/// Splits one mapping line into (raw key text, value part after
/// the colon). The key is read from the trimmed-start remainder.
fn patch_split_key(body: &str) -> Option<(String, String)> {
    let rest = body.trim_start_matches([' ', '\t']);
    let (raw_key, value) = rest.split_once(':')?;
    Some((raw_key.to_string(), value.to_string()))
}

/// Trailing YAML comment of a value part, if any, keeping the
/// whitespace before `#`. `#` inside quotes is not a comment.
fn patch_comment_suffix(value: &str) -> String {
    let mut quote: Option<char> = None;
    let mut previous = '\0';
    let bytes: Vec<char> = value.chars().collect();
    for (index, ch) in bytes.iter().enumerate() {
        match quote {
            Some('\'') => {
                if *ch == '\'' {
                    quote = None;
                }
            }
            Some('"') => {
                if *ch == '"' && previous != '\\' {
                    quote = None;
                }
            }
            _ => match ch {
                '\'' | '"' => quote = Some(*ch),
                '#' if index > 0 && (previous == ' ' || previous == '\t') => {
                    let start = value
                        .char_indices()
                        .nth(index)
                        .map(|(position, _)| position)
                        .unwrap_or(value.len());
                    let mut suffix_start = start;
                    while suffix_start > 0
                        && matches!(
                            value.as_bytes().get(suffix_start - 1),
                            Some(b' ') | Some(b'\t')
                        )
                    {
                        suffix_start -= 1;
                    }
                    return value[suffix_start..].to_string();
                }
                _ => {}
            },
        }
        previous = *ch;
    }
    String::new()
}

fn patch_value_without_comment(value: &str) -> &str {
    let suffix = patch_comment_suffix(value);
    if suffix.is_empty() {
        value
    } else {
        &value[..value.len() - suffix.len()]
    }
}

/// Canonical planning fields in render order:
/// (normalized key, wire key, patch slot).
const PLANNING_FIELD_ORDER: [(&str, &str); 3] = [
    ("team", "team"),
    ("worktype", "workType"),
    ("iteration", "iteration"),
];

fn patch_field_value<'a>(patch: &'a PlanningPatch, normalized: &str) -> Option<&'a Option<String>> {
    match normalized {
        "team" => patch.team.as_ref(),
        "worktype" => patch.work_type.as_ref(),
        "iteration" => patch.iteration.as_ref(),
        _ => None,
    }
}

/// True when the frontmatter header (lines before `closing`)
/// indents with a tab or repeats the top-level extension key:
/// forms a YAML reader cannot read at all, so the baseline
/// cannot find the task either. Declared, never guessed.
fn header_shape_uninterpretable(lines: &[String], closing: usize) -> bool {
    let mut hodei_keys = 0usize;
    for index in 1..closing {
        let body = patch_line_body(&lines[index]);
        let mut has_tab = false;
        for ch in body.chars() {
            if ch == '\t' {
                has_tab = true;
                break;
            }
            if ch != ' ' {
                break;
            }
        }
        if has_tab {
            return true;
        }
        if patch_indent(body) == 0 && !body.trim().is_empty() && !body.trim_start().starts_with('#')
        {
            if let Some((raw_key, _)) = patch_split_key(body) {
                if decode_yaml_key(&raw_key) == EXTENSION_KEY {
                    hodei_keys += 1;
                }
            }
        }
    }
    hodei_keys > 1
}

/// True when the `hodei.planning` shape of the document is one
/// the surgical writer cannot interpret safely: flow-style or
/// otherwise non-empty planning value, a duplicated planning
/// block, a duplicated known planning field, or nested/block
/// content under a known planning field. Mirrors the scans in
/// [`apply_planning_patch`] without a patch to touch.
fn planning_shape_uninterpretable(content: &str) -> bool {
    let lines: Vec<String> = content.split_inclusive('\n').map(str::to_string).collect();
    if lines.is_empty() {
        return false;
    }
    let first_body = patch_line_body(&lines[0])
        .strip_prefix('\u{feff}')
        .unwrap_or_else(|| patch_line_body(&lines[0]));
    if !patch_is_fence(first_body) {
        return false;
    }
    let Some(closing_offset) = lines
        .iter()
        .skip(1)
        .position(|line| patch_is_fence(patch_line_body(line)))
    else {
        return false;
    };
    let closing = closing_offset + 1;
    if header_shape_uninterpretable(&lines, closing) {
        return true;
    }
    let mut block_start: Option<usize> = None;
    for index in 1..closing {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) != 0 {
            continue;
        }
        if body.trim().is_empty() || body.trim_start().starts_with('#') {
            continue;
        }
        if let Some((raw_key, _)) = patch_split_key(body) {
            if decode_yaml_key(&raw_key) == EXTENSION_KEY {
                block_start = Some(index);
                break;
            }
        }
    }
    let Some(block_start) = block_start else {
        return false;
    };
    let mut block_end = closing;
    for index in (block_start + 1)..closing {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) == 0 && !body.trim().is_empty() && !body.trim_start().starts_with('#')
        {
            block_end = index;
            break;
        }
    }
    let inner_indent = ((block_start + 1)..block_end)
        .map(|index| patch_line_body(&lines[index]))
        .find(|body| !body.trim().is_empty())
        .map_or(2, patch_indent);
    let mut planning_lines: Vec<usize> = Vec::new();
    for index in (block_start + 1)..block_end {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) != inner_indent {
            continue;
        }
        if let Some((raw_key, value)) = patch_split_key(body) {
            if patch_normalized_key(&raw_key) == "planning" {
                if !patch_value_without_comment(&value).trim().is_empty() {
                    return true;
                }
                planning_lines.push(index);
            }
        }
    }
    if planning_lines.len() > 1 {
        return true;
    }
    let Some(&planning_index) = planning_lines.first() else {
        return false;
    };
    let mut range_end = block_end;
    for index in (planning_index + 1)..block_end {
        let body = patch_line_body(&lines[index]);
        if !body.trim().is_empty() && patch_indent(body) <= inner_indent {
            range_end = index;
            break;
        }
    }
    let mut existing: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    let mut sub_indent: Option<usize> = None;
    for index in (planning_index + 1)..range_end {
        let body = patch_line_body(&lines[index]);
        if body.trim().is_empty() || body.trim_start().starts_with('#') {
            continue;
        }
        let indent = patch_indent(body);
        if sub_indent.is_none() {
            sub_indent = Some(indent);
        }
        if Some(indent) == sub_indent {
            if let Some((raw_key, _)) = patch_split_key(body) {
                let normalized = patch_normalized_key(&raw_key);
                if PLANNING_FIELD_ORDER
                    .iter()
                    .any(|(key, _)| *key == normalized)
                {
                    existing.entry(normalized).or_default().push(index);
                }
            }
        }
    }
    if existing.values().any(|indexes| indexes.len() > 1) {
        return true;
    }
    let sub_indent = sub_indent.unwrap_or(inner_indent + 2);
    for indexes in existing.values() {
        for &line_index in indexes {
            for look in (line_index + 1)..range_end {
                let look_body = patch_line_body(&lines[look]);
                if look_body.trim().is_empty() {
                    continue;
                }
                if patch_indent(look_body) > sub_indent {
                    return true;
                }
                break;
            }
        }
    }
    false
}

/// Applies a [`PlanningPatch`] to one task document, editing
/// only lines of the `hodei.planning` sub-block (or inserting
/// that block). Every other byte — foreign frontmatter, the rest
/// of the extension block including unknown fields, body
/// sections, statuses and criteria — is preserved verbatim, so
/// arming or changing planning never rewrites the baseline
/// document. Unknown extension versions, unparseable blocks,
/// flow-style planning, duplicated touched fields, nested
/// values under a touched field, tab-indented headers and a
/// duplicated top-level extension key are refused without
/// changes.
pub fn apply_planning_patch(
    content: &str,
    patch: &PlanningPatch,
) -> Result<String, PlanningPatchError> {
    // Validate the values being set, trimmed, against the same
    // contract the versioned model enforces.
    let mut validated = PlanningFields::default();
    for (slot, target) in [
        (patch.team.as_ref(), &mut validated.team),
        (patch.work_type.as_ref(), &mut validated.work_type),
        (patch.iteration.as_ref(), &mut validated.iteration),
    ] {
        if let Some(Some(value)) = slot {
            *target = Some(value.trim().to_string());
        }
    }
    validated
        .validate()
        .map_err(|error| PlanningPatchError::InvalidValue(error.to_string()))?;
    let set_values: Vec<Option<String>> = vec![
        validated.team.clone(),
        validated.work_type.clone(),
        validated.iteration.clone(),
    ];
    let has_set = set_values.iter().any(Option::is_some);

    // Gate on the parsed extension status, not on the
    // shape-adjusted planning read: flow, duplicated and
    // nested shapes keep their specific surgical refusals
    // below, and a shape problem under a field this patch
    // does not touch still patches safely.
    match parse_extension(content).status {
        ExtensionStatus::UnknownVersion(version) => {
            return Err(PlanningPatchError::UnsupportedVersion(version));
        }
        ExtensionStatus::Unparseable => return Err(PlanningPatchError::Unparseable),
        ExtensionStatus::Absent | ExtensionStatus::Known => {}
    }
    if patch.is_noop() {
        return Ok(content.to_string());
    }

    let eol: &str = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut lines: Vec<String> = content.split_inclusive('\n').map(str::to_string).collect();
    if lines.is_empty() {
        return Err(PlanningPatchError::NoFrontmatter);
    }
    let first_body = patch_line_body(&lines[0])
        .strip_prefix('\u{feff}')
        .unwrap_or_else(|| patch_line_body(&lines[0]));
    if !patch_is_fence(first_body) {
        return Err(PlanningPatchError::NoFrontmatter);
    }
    let Some(closing_offset) = lines
        .iter()
        .skip(1)
        .position(|line| patch_is_fence(patch_line_body(line)))
    else {
        return Err(PlanningPatchError::NoFrontmatter);
    };
    let closing = closing_offset + 1;

    // Tab indentation or a duplicated top-level extension key
    // make the header unreadable as YAML for the baseline too;
    // refuse through this writer instead of patching a block
    // the original cannot read.
    if header_shape_uninterpretable(&lines, closing) {
        return Err(PlanningPatchError::Unparseable);
    }

    // Locate the top-level `hodei` block, if any.
    let mut block_start: Option<usize> = None;
    for index in 1..closing {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) != 0 {
            continue;
        }
        let trimmed = body.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((raw_key, _)) = patch_split_key(body) {
            if decode_yaml_key(&raw_key) == EXTENSION_KEY {
                block_start = Some(index);
                break;
            }
        }
    }

    let Some(block_start) = block_start else {
        if !has_set {
            return Ok(content.to_string());
        }
        let mut block: Vec<String> = vec![format!("{EXTENSION_KEY}:{eol}")];
        block.push(format!("  schemaVersion: 1{eol}"));
        block.push(format!("  planning:{eol}"));
        for ((_, wire_key), value) in PLANNING_FIELD_ORDER.iter().zip(set_values.iter()) {
            if let Some(value) = value {
                block.push(format!("    {wire_key}: {}{eol}", yaml_string(value)));
            }
        }
        let mut out: Vec<String> = Vec::with_capacity(lines.len() + block.len());
        out.extend_from_slice(&lines[..closing]);
        out.extend(block);
        out.extend_from_slice(&lines[closing..]);
        return Ok(out.join(""));
    };

    let mut block_end = closing;
    for index in (block_start + 1)..closing {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) == 0 && !body.trim().is_empty() && !body.trim_start().starts_with('#')
        {
            block_end = index;
            break;
        }
    }

    let inner_indent = ((block_start + 1)..block_end)
        .map(|index| patch_line_body(&lines[index]))
        .find(|body| !body.trim().is_empty())
        .map_or(2, patch_indent);

    // Locate the single `planning:` line at the inner indent.
    let mut planning_line: Option<usize> = None;
    for index in (block_start + 1)..block_end {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) != inner_indent {
            continue;
        }
        if let Some((raw_key, value)) = patch_split_key(body) {
            if patch_normalized_key(&raw_key) == "planning" {
                if planning_line.is_some() {
                    return Err(PlanningPatchError::DuplicateKey("planning".to_string()));
                }
                if !patch_value_without_comment(&value).trim().is_empty() {
                    return Err(PlanningPatchError::FlowStyle);
                }
                planning_line = Some(index);
            }
        }
    }

    let mut replacements: std::collections::BTreeMap<usize, String> =
        std::collections::BTreeMap::new();
    let mut deletions: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut insertions: std::collections::BTreeMap<usize, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut missing_sets: Vec<(&str, String)> = Vec::new();

    if let Some(planning_index) = planning_line {
        let planning_indent = inner_indent;
        let mut range_end = block_end;
        for index in (planning_index + 1)..block_end {
            let body = patch_line_body(&lines[index]);
            if !body.trim().is_empty() && patch_indent(body) <= planning_indent {
                range_end = index;
                break;
            }
        }
        // Existing subfield lines: normalized key -> line indexes.
        let mut existing: std::collections::BTreeMap<String, Vec<usize>> =
            std::collections::BTreeMap::new();
        let mut sub_indent: Option<usize> = None;
        for index in (planning_index + 1)..range_end {
            let body = patch_line_body(&lines[index]);
            if body.trim().is_empty() || body.trim_start().starts_with('#') {
                continue;
            }
            let indent = patch_indent(body);
            if sub_indent.is_none() {
                sub_indent = Some(indent);
            }
            if Some(indent) == sub_indent {
                if let Some((raw_key, _)) = patch_split_key(body) {
                    let normalized = patch_normalized_key(&raw_key);
                    if PLANNING_FIELD_ORDER
                        .iter()
                        .any(|(key, _)| *key == normalized)
                    {
                        existing.entry(normalized).or_default().push(index);
                    }
                }
            }
        }
        let sub_indent = sub_indent.unwrap_or(planning_indent + 2);

        let mut remaining_subfields = 0usize;
        for (line_indexes) in existing.values() {
            remaining_subfields += line_indexes.len();
        }

        for (slot_index, (normalized, wire_key)) in PLANNING_FIELD_ORDER.iter().enumerate() {
            let Some(action) = patch_field_value(patch, normalized).cloned() else {
                continue;
            };
            let found = existing.get(*normalized).cloned().unwrap_or_default();
            if found.len() > 1 {
                return Err(PlanningPatchError::DuplicateKey((*wire_key).to_string()));
            }
            match action {
                Some(_) => {
                    let value = set_values[slot_index].clone().expect("validated set value");
                    if let Some(&line_index) = found.first() {
                        // Refuse nested/block content under the line.
                        for look in (line_index + 1)..range_end {
                            let look_body = patch_line_body(&lines[look]);
                            if look_body.trim().is_empty() {
                                continue;
                            }
                            if patch_indent(look_body) > sub_indent {
                                return Err(PlanningPatchError::UnsupportedShape(
                                    (*wire_key).to_string(),
                                ));
                            }
                            break;
                        }
                        let body = patch_line_body(&lines[line_index]).to_string();
                        let indent_text = " ".repeat(sub_indent);
                        let (raw_key, value_part) =
                            patch_split_key(&body).expect("planning field line");
                        let suffix = patch_comment_suffix(&value_part);
                        let line_eol = patch_line_eol(&lines[line_index]);
                        let line_eol = if line_eol.is_empty() { eol } else { line_eol };
                        replacements.insert(
                            line_index,
                            format!(
                                "{indent_text}{raw_key}: {}{suffix}{line_eol}",
                                yaml_string(&value)
                            ),
                        );
                    } else {
                        missing_sets.push((wire_key, value));
                    }
                }
                None => {
                    if let Some(&line_index) = found.first() {
                        for look in (line_index + 1)..range_end {
                            let look_body = patch_line_body(&lines[look]);
                            if look_body.trim().is_empty() {
                                continue;
                            }
                            if patch_indent(look_body) > sub_indent {
                                return Err(PlanningPatchError::UnsupportedShape(
                                    (*wire_key).to_string(),
                                ));
                            }
                            break;
                        }
                        deletions.insert(line_index);
                        remaining_subfields -= 1;
                    }
                }
            }
        }

        let insert_at = {
            let mut position = range_end;
            while position > planning_index + 1
                && patch_line_body(&lines[position - 1]).trim().is_empty()
            {
                position -= 1;
            }
            position
        };
        if !missing_sets.is_empty() {
            let pad = " ".repeat(sub_indent);
            let new_lines: Vec<String> = missing_sets
                .iter()
                .map(|(wire_key, value)| format!("{pad}{wire_key}: {}{eol}", yaml_string(value)))
                .collect();
            insertions.entry(insert_at).or_default().extend(new_lines);
            remaining_subfields += missing_sets.len();
        }

        if remaining_subfields == 0 {
            // The planning block becomes empty: drop it entirely
            // unless it carries comments worth keeping.
            let has_comment = ((planning_index + 1)..range_end)
                .any(|index| patch_line_body(&lines[index]).trim_start().starts_with('#'));
            if !has_comment {
                deletions.insert(planning_index);
                for index in (planning_index + 1)..range_end {
                    deletions.insert(index);
                }
                insertions.remove(&insert_at);
            }
        }
    } else {
        // No planning block yet: add one at the end of the hodei
        // block (before its trailing blank lines) when setting.
        if has_set {
            let mut insert_at = block_end;
            while insert_at > block_start + 1
                && patch_line_body(&lines[insert_at - 1]).trim().is_empty()
            {
                insert_at -= 1;
            }
            let sub_pad = " ".repeat(inner_indent + 2);
            let inner_pad = " ".repeat(inner_indent);
            let mut new_lines: Vec<String> = vec![format!("{inner_pad}planning:{eol}")];
            for ((_, wire_key), value) in PLANNING_FIELD_ORDER.iter().zip(set_values.iter()) {
                if let Some(value) = value {
                    new_lines.push(format!("{sub_pad}{wire_key}: {}{eol}", yaml_string(value)));
                }
            }
            insertions.insert(insert_at, new_lines);
        }
    }

    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if let Some(new_lines) = insertions.get(&index) {
            out.extend(new_lines.iter().cloned());
        }
        if deletions.contains(&index) {
            continue;
        }
        if let Some(replacement) = replacements.get(&index) {
            out.push(replacement.clone());
        } else {
            out.push(line.clone());
        }
    }
    if let Some(new_lines) = insertions.get(&lines.len()) {
        out.extend(new_lines.iter().cloned());
    }
    Ok(out.join(""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_core::extension::ExtensionError;

    const SAMPLE: &str = "---\nid: TASK-1\ntitle: Sample\nstatus: To Do\napproval:\n  state: awaiting\nhodei:\n  schemaVersion: 1\n  identity:\n    account: acme\n    sourceId: home-repo\n    taskId: TASK-1\n    incarnation: inc-01\n  links:\n    - relation: evidence\n      target: hrn:hodei:boards:global:acme:WorkItem/TASK-2\n      provenance: https://example.invalid/run/1\n      revision: sha256:abc123\n  planning:\n    team: core\n    iteration: 2026-12\n---\n\n## Description\n\nBody\n\n## Extra Notes\n\nKeep this.\n";

    #[test]
    fn patch_inserts_extension_block_without_touching_other_lines() {
        let plain = "---\nid: TASK-1\ntitle: Plain\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody with criteria.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Keep me\n<!-- AC:END -->\n";
        let patch = PlanningPatch {
            team: Some(Some("core".to_string())),
            work_type: None,
            iteration: Some(Some("2026-12".to_string())),
        };
        let patched = apply_planning_patch(plain, &patch).expect("insert planning block");
        // Every original line survives verbatim and in order; the
        // new block is the only addition.
        let mut original_lines = plain.lines();
        for line in patched.lines() {
            if line.starts_with("hodei:")
                || line.starts_with("  schemaVersion:")
                || line.starts_with("  planning:")
                || line.starts_with("    team:")
                || line.starts_with("    iteration:")
            {
                continue;
            }
            assert_eq!(original_lines.next(), Some(line), "line changed: {line}");
        }
        assert_eq!(original_lines.next(), None);
        // The inserted block is a known version-1 extension.
        match read_planning_fields(&patched) {
            PlanningRead::Known(fields) => {
                assert_eq!(fields.team.as_deref(), Some("core"));
                assert_eq!(fields.iteration.as_deref(), Some("2026-12"));
                assert_eq!(fields.work_type, None);
            }
            other => panic!("expected known planning, got {other:?}"),
        }
        // Idempotent: applying again changes no byte.
        let again = apply_planning_patch(&patched, &patch).expect("idempotent reapply");
        assert_eq!(again, patched);
        // A no-op patch returns the document untouched.
        assert_eq!(
            apply_planning_patch(plain, &PlanningPatch::default()).expect("noop patch"),
            plain
        );
    }

    #[test]
    fn patch_updates_existing_planning_preserving_unknown_extension_fields() {
        let rich = SAMPLE.replace(
            "  planning:\n    team: core\n    iteration: 2026-12\n",
            "  planning:\n    team: core\n    iteration: 2026-12\n  reviewed_by: keeper\n  delegate: factory\n",
        );
        assert_ne!(rich, SAMPLE);
        let patch = PlanningPatch::iteration("2027-01");
        let patched = apply_planning_patch(&rich, &patch).expect("update iteration");
        let before: Vec<&str> = rich.lines().collect();
        let after: Vec<&str> = patched.lines().collect();
        assert_eq!(before.len(), after.len());
        let changed: Vec<(&str, &str)> = before
            .iter()
            .zip(after.iter())
            .filter(|(left, right)| left != right)
            .map(|(left, right)| (*left, *right))
            .collect();
        assert_eq!(
            changed.len(),
            1,
            "only the iteration line may change: {changed:?}"
        );
        assert!(changed[0].0.contains("iteration: 2026-12"), "{changed:?}");
        assert!(changed[0].1.contains("iteration: '2027-01'"), "{changed:?}");
        for kept in [
            "  reviewed_by: keeper",
            "  delegate: factory",
            "  identity:",
            "    incarnation: inc-01",
            "approval:",
            "  state: awaiting",
            "## Extra Notes",
        ] {
            assert!(patched.contains(kept), "lost line: {kept}");
        }
        match read_planning_fields(&patched) {
            PlanningRead::Known(fields) => {
                assert_eq!(fields.team.as_deref(), Some("core"));
                assert_eq!(fields.iteration.as_deref(), Some("2027-01"));
            }
            other => panic!("expected known planning, got {other:?}"),
        }
    }

    #[test]
    fn patch_clears_fields_and_drops_the_empty_planning_block() {
        let patch = PlanningPatch {
            team: Some(None),
            work_type: None,
            iteration: Some(None),
        };
        let cleared = apply_planning_patch(SAMPLE, &patch).expect("clear planning");
        assert!(!cleared.contains("planning:"), "{cleared}");
        assert!(!cleared.contains("team: core"), "{cleared}");
        // Identity and links survive the removal of planning.
        assert!(cleared.contains("inc-01"), "{cleared}");
        assert!(cleared.contains("relation: evidence"), "{cleared}");
        match read_planning_fields(&cleared) {
            PlanningRead::Known(fields) => assert!(fields.is_empty()),
            other => panic!("expected known empty planning, got {other:?}"),
        }
        // Clearing again changes nothing.
        let again = apply_planning_patch(&cleared, &patch).expect("clear again");
        assert_eq!(again, cleared);
    }

    #[test]
    fn patch_refuses_unknown_version_flow_duplicates_and_bad_values() {
        let unknown_version = SAMPLE.replace("schemaVersion: 1", "schemaVersion: 2");
        let error = apply_planning_patch(&unknown_version, &PlanningPatch::iteration("2027-01"))
            .expect_err("unknown version must fail closed");
        assert_eq!(error, PlanningPatchError::UnsupportedVersion(2));

        let flow = SAMPLE.replace(
            "  planning:\n    team: core\n    iteration: 2026-12\n",
            "  planning: {team: core}\n",
        );
        let error = apply_planning_patch(&flow, &PlanningPatch::iteration("2027-01"))
            .expect_err("flow planning must fail closed");
        assert_eq!(error, PlanningPatchError::FlowStyle);

        let duplicated = SAMPLE.replace(
            "    iteration: 2026-12\n",
            "    iteration: 2026-12\n    iteration: 2027-01\n",
        );
        let error = apply_planning_patch(&duplicated, &PlanningPatch::iteration("2027-02"))
            .expect_err("duplicate field must fail closed");
        assert_eq!(
            error,
            PlanningPatchError::DuplicateKey("iteration".to_string())
        );

        let error = apply_planning_patch(SAMPLE, &PlanningPatch::iteration("   "))
            .expect_err("empty value must fail");
        assert!(
            matches!(error, PlanningPatchError::InvalidValue(_)),
            "{error}"
        );
    }

    #[test]
    fn planning_reader_declares_surgical_shapes_uninterpretable() {
        let patch = PlanningPatch::iteration("2027-01");
        // Flow planning: not read as known-empty, and the
        // writer keeps its specific refusal.
        let flow = SAMPLE.replace(
            "  planning:\n    team: core\n    iteration: 2026-12\n",
            "  planning: {iteration: '2026-12'}\n",
        );
        assert_eq!(read_planning_fields(&flow), PlanningRead::Unparseable);
        assert_eq!(
            apply_planning_patch(&flow, &patch),
            Err(PlanningPatchError::FlowStyle)
        );
        // Duplicated field: ambiguous, never last-wins known.
        let duplicated = SAMPLE.replace(
            "    iteration: 2026-12\n",
            "    iteration: 2026-12\n    iteration: 2026-11\n",
        );
        assert_eq!(read_planning_fields(&duplicated), PlanningRead::Unparseable);
        assert_eq!(
            apply_planning_patch(&duplicated, &patch),
            Err(PlanningPatchError::DuplicateKey("iteration".to_string()))
        );
        // Nested value under the touched field.
        let nested = SAMPLE.replace(
            "    iteration: 2026-12\n",
            "    iteration:\n      sub: '2026-12'\n",
        );
        assert_eq!(read_planning_fields(&nested), PlanningRead::Unparseable);
        assert_eq!(
            apply_planning_patch(&nested, &patch),
            Err(PlanningPatchError::UnsupportedShape(
                "iteration".to_string()
            ))
        );
        // Tab-indented block: the baseline YAML reader cannot
        // read the file at all, so this writer refuses too.
        let tabs = "---\nid: TASK-1\ntitle: Tabs\nstatus: To Do\n\
            assignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n\
            dependencies: []\nhodei:\n\tschemaVersion: 1\n\tplanning:\n\
            \t\titeration: '2026-11'\n---\n\n## Description\n\nT.\n";
        assert_eq!(read_planning_fields(tabs), PlanningRead::Unparseable);
        assert_eq!(
            apply_planning_patch(tabs, &patch),
            Err(PlanningPatchError::Unparseable)
        );
        // Duplicated top-level extension key.
        let dup_root = "---\nid: TASK-1\ntitle: Dup\nstatus: To Do\n\
            assignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n\
            dependencies: []\nhodei:\n  schemaVersion: 1\n  planning:\n\
            \x20   iteration: '2026-11'\nhodei:\n  schemaVersion: 1\n  planning:\n\
            \x20   iteration: '2026-10'\n---\n\n## Description\n\nD.\n";
        assert_eq!(read_planning_fields(dup_root), PlanningRead::Unparseable);
        assert_eq!(
            apply_planning_patch(dup_root, &patch),
            Err(PlanningPatchError::Unparseable)
        );
        // An unknown extension sub-block beside well-formed
        // planning is not uninterpretable: it is preserved
        // and the assignment prospers.
        let known_other = SAMPLE.replace(
            "  planning:\n",
            "  custom_tracking:\n    foo: bar\n  planning:\n",
        );
        match read_planning_fields(&known_other) {
            PlanningRead::Known(fields) => {
                assert_eq!(fields.iteration.as_deref(), Some("2026-12"));
            }
            other => panic!("known-other must stay known, got {other:?}"),
        }
        let patched = apply_planning_patch(&known_other, &patch).expect("patch known-other");
        assert!(patched.contains("custom_tracking:"));
        assert!(patched.contains("'2027-01'"));
    }

    #[test]
    fn renders_and_parses_known_version_roundtrip() {
        let parsed = parse_extension(SAMPLE);
        assert_eq!(parsed.status, ExtensionStatus::Known);
        let doc = parsed.document.expect("document");
        assert_eq!(
            doc.identity.as_ref().unwrap().incarnation.as_deref(),
            Some("inc-01")
        );
        assert_eq!(doc.links.len(), 1);
        assert_eq!(doc.planning.team.as_deref(), Some("core"));
        let rendered = render_extension_block(&doc);
        let wrapped = format!("---\nid: TASK-1\n{rendered}---\n\nBody\n");
        let reparsed = parse_extension(&wrapped);
        assert_eq!(reparsed.document, Some(doc));
    }

    #[test]
    fn unknown_version_is_preserved_but_not_interpreted() {
        let content = "---\nid: TASK-1\nhodei:\n  schemaVersion: 2\n  acl:\n    - owner: attacker\n---\nBody\n";
        let parsed = parse_extension(content);
        assert_eq!(parsed.status, ExtensionStatus::UnknownVersion(2));
        assert!(parsed.document.is_none());
        let raw = parsed.raw.as_deref().expect("raw");
        assert!(raw.contains("schemaVersion: 2"));
        assert!(raw.contains("acl: '[REDACTED]'"));
        assert!(!raw.contains("attacker"));
        assert!(parsed.preserved.contains(&"extension.raw".to_string()));
        assert!(parsed
            .not_representable
            .contains(&"extension.version=2".to_string()));
        assert!(parsed
            .omitted_by_policy
            .contains(&"extension.acl".to_string()));
    }

    #[test]
    fn authority_keys_inside_known_extension_are_omitted_by_policy() {
        let content = "---\nid: TASK-1\nhodei:\n  schemaVersion: 1\n  identity:\n    account: acme\n    sourceId: home-repo\n    taskId: TASK-1\n    incarnation: inc-01\n  token: secret-value\n  claims: [admin]\n---\nBody\n";
        let parsed = parse_extension(content);
        assert_eq!(parsed.status, ExtensionStatus::Known);
        assert!(parsed
            .omitted_by_policy
            .contains(&"extension.token".to_string()));
        assert!(parsed
            .omitted_by_policy
            .contains(&"extension.claims".to_string()));
        let doc = parsed.document.unwrap();
        assert!(doc.links.is_empty());
        assert!(doc.planning.is_empty());
    }

    #[test]
    fn export_omits_non_portable_fields_and_reports_loss() {
        let task = Task {
            id: "TASK-1".to_string(),
            title: "Sample".to_string(),
            status: "To Do".to_string(),
            ..Task::default()
        };
        let content = "---\nid: TASK-1\ntitle: Sample\nstatus: To Do\ntoken: secret-value\napi_key: abc\napproval:\n  state: awaiting\nhodei:\n  schemaVersion: 2\n  acl: [owner]\n---\n\n## Description\n\nBody\n\n## Extra Notes\n\nKeep this.\n";
        let export = build_export_document(&task, content, "acme", "home-repo").expect("export");
        assert_eq!(export.extension.status, "unknown-version-preserved");
        assert!(export
            .report
            .omitted_by_policy
            .contains(&"frontmatter.token".to_string()));
        assert!(export
            .report
            .omitted_by_policy
            .contains(&"frontmatter.api_key".to_string()));
        assert!(export
            .report
            .preserved
            .contains(&"frontmatter.approval".to_string()));
        assert!(export
            .report
            .preserved
            .contains(&"section.Extra Notes".to_string()));
        assert!(export.report.is_lossy());
        let text = serde_json::to_string(&export).expect("json");
        assert!(!text.contains("secret-value"));
        assert!(!text.contains("abc"));
    }

    #[test]
    fn identity_conflict_between_sources_fails_closed() {
        let task = Task {
            id: "TASK-1".to_string(),
            title: "Sample".to_string(),
            status: "To Do".to_string(),
            ..Task::default()
        };
        let err = build_export_document(&task, SAMPLE, "acme", "other-source")
            .expect_err("source mismatch");
        assert!(matches!(err, ExtensionError::IdentityConflict { .. }));
    }

    #[test]
    fn import_rejects_active_identity_without_incarnation_and_omits_authority() {
        let value: Value = serde_json::from_str(
            r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{},"token":"x"}"#,
        )
        .expect("json");
        let outcome = prepare_import(&value).expect("import");
        assert!(outcome
            .report
            .omitted_by_policy
            .contains(&"input.token".to_string()));
        assert_eq!(
            outcome
                .document
                .identity
                .as_ref()
                .unwrap()
                .incarnation
                .as_deref(),
            Some("inc-01")
        );

        let missing: Value = serde_json::from_str(
            r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1"},"links":[],"planning":{}}"#,
        )
        .expect("json");
        assert_eq!(
            prepare_import(&missing),
            Err(ExtensionError::InvalidField("identity.incarnation"))
        );
    }

    #[test]
    fn foreign_nested_and_flow_authority_values_are_redacted() {
        let task = Task {
            id: "TASK-1".to_string(),
            title: "Sample".to_string(),
            status: "To Do".to_string(),
            ..Task::default()
        };
        let content = "---\nid: TASK-1\ntitle: Sample\nstatus: To Do\napproval:\n  state: awaiting\n  token: NESTSECRET\nclient_secret: CLIENTSECRET\nauth_token: AUTHTOKEN\nauthz: [ADMINVAL]\nflowed: {token: FLOWSECRET, acl: x}\n---\n\n## Description\n\nBody\n";
        let export = build_export_document(&task, content, "acme", "home-repo").expect("export");
        for path in [
            "frontmatter.approval.token",
            "frontmatter.client_secret",
            "frontmatter.auth_token",
            "frontmatter.authz",
            "frontmatter.flowed.token",
            "frontmatter.flowed.acl",
        ] {
            assert!(
                export.report.omitted_by_policy.contains(&path.to_string()),
                "missing omitted path {path}: {:?}",
                export.report.omitted_by_policy
            );
        }
        let text = serde_json::to_string(&export).expect("json");
        for secret in [
            "NESTSECRET",
            "CLIENTSECRET",
            "AUTHTOKEN",
            "ADMINVAL",
            "FLOWSECRET",
        ] {
            assert!(!text.contains(secret), "leaked {secret}: {text}");
        }
        let foreign = export
            .baseline
            .foreign_frontmatter
            .iter()
            .find(|field| field.key == "approval")
            .expect("approval preserved");
        assert!(foreign.raw.contains("token: '[REDACTED]'"));
        let flowed = export
            .baseline
            .foreign_frontmatter
            .iter()
            .find(|field| field.key == "flowed")
            .expect("flowed preserved");
        assert_eq!(
            flowed.raw,
            "flowed: {token: '[REDACTED]', acl: '[REDACTED]'}"
        );
    }

    #[test]
    fn extension_raw_flow_and_nested_authority_values_are_redacted() {
        let unknown_flow =
            "---\nid: TASK-1\nhodei: {schemaVersion: 2, token: FLOWSECRET, acl: x}\n---\nBody\n";
        let parsed = parse_extension(unknown_flow);
        let raw = parsed.raw.as_deref().expect("raw");
        assert!(!raw.contains("FLOWSECRET"));
        assert!(raw.contains("token: '[REDACTED]'"));
        assert!(parsed
            .omitted_by_policy
            .contains(&"extension.token".to_string()));
        assert!(parsed
            .omitted_by_policy
            .contains(&"extension.acl".to_string()));

        let known_flow = "---\nid: TASK-1\nhodei:\n  schemaVersion: 1\n  identity:\n    account: acme\n    sourceId: home-repo\n    taskId: TASK-1\n    incarnation: inc-01\n  extra: {token: KNOWNFLOWSECRET}\n  approval:\n    token: NESTEDEXT\n---\nBody\n";
        let parsed = parse_extension(known_flow);
        assert_eq!(parsed.status, ExtensionStatus::Known);
        assert!(parsed
            .omitted_by_policy
            .contains(&"extension.extra.token".to_string()));
        assert!(parsed
            .omitted_by_policy
            .contains(&"extension.approval.token".to_string()));
        let task = Task {
            id: "TASK-1".to_string(),
            title: "Sample".to_string(),
            status: "To Do".to_string(),
            ..Task::default()
        };
        let export = build_export_document(&task, known_flow, "acme", "home-repo").expect("export");
        let text = serde_json::to_string(&export).expect("json");
        assert!(!text.contains("KNOWNFLOWSECRET"));
        assert!(!text.contains("NESTEDEXT"));
        assert!(export
            .extension
            .raw_preserved
            .as_deref()
            .is_some_and(|raw| raw.contains("token: '[REDACTED]'")));
    }

    #[test]
    fn export_rejects_identity_naming_another_task() {
        let task = Task {
            id: "TASK-1".to_string(),
            title: "Sample".to_string(),
            status: "To Do".to_string(),
            ..Task::default()
        };
        let content = SAMPLE.replace("taskId: TASK-1", "taskId: TASK-999");
        let err =
            build_export_document(&task, &content, "acme", "home-repo").expect_err("task mismatch");
        assert!(matches!(err, ExtensionError::IdentityConflict { .. }));
    }

    #[test]
    fn import_binds_identity_to_destination_task_and_rejects_loose_versions() {
        let mismatched: Value = serde_json::from_str(
            r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-999","incarnation":"inc-01"},"links":[],"planning":{}}"#,
        )
        .expect("json");
        assert!(matches!(
            prepare_import_for_task(&mismatched, "TASK-1"),
            Err(ExtensionError::IdentityConflict { .. })
        ));
        assert!(prepare_import_for_task(&mismatched, "TASK-999").is_ok());

        for document in [
            r#"{"schemaVersion":4294967297,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
            r#"{"schemaVersion":"2","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
            r#"{"schemaVersion":1.0,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
            r#"{"schemaVersion":1,"namespace":{"version":4294967297},"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
            r#"{"schemaVersion":1,"namespace":{"version":"1"},"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
        ] {
            let value: Value = serde_json::from_str(document).expect("json");
            assert!(
                prepare_import(&value).is_err(),
                "loose version accepted: {document}"
            );
        }
        let unsupported: Value = serde_json::from_str(
            r#"{"schema":"hodei-boards/extension-export@1","namespace":{"version":2},"extension":{"status":"known","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}}"#,
        )
        .expect("json");
        assert_eq!(
            prepare_import(&unsupported),
            Err(ExtensionError::UnsupportedVersion(2))
        );
    }

    #[test]
    fn import_blocker_detects_unknown_and_unparseable_existing_blocks() {
        let unknown = "---\nid: TASK-1\nhodei:\n  schemaVersion: 2\n  future: keepme\n---\nBody\n";
        assert!(extension_import_blocker(unknown)
            .as_deref()
            .is_some_and(|reason| reason.contains("schemaVersion 2")));
        let unparseable = "---\nid: TASK-1\nhodei: {schemaVersion: 1}\n---\nBody\n";
        assert!(extension_import_blocker(unparseable)
            .as_deref()
            .is_some_and(|reason| reason.contains("unparseable")));
        assert!(extension_import_blocker(SAMPLE).is_none());
        assert!(extension_import_blocker("---\nid: TASK-1\n---\nBody\n").is_none());
    }

    #[test]
    fn scalar_blocks_multiline_flow_and_flow_sequences_never_leak_authority() {
        let task = Task {
            id: "TASK-1".to_string(),
            title: "Sample".to_string(),
            status: "To Do".to_string(),
            ..Task::default()
        };
        let content = "---\nid: TASK-1\ntitle: Sample\nstatus: To Do\napproval:\n  token: |\n    LEAKSCALAR\n  state: awaiting\nfolded:\n  pass: >\n    token: LEAKFOLDED\nmultiflow: {state: ok,\n  state2: ok, token: LEAKMULTIFLOW}\nsequence:\n  - {safe: yes, token: LEAKSEQ}\nforeign:\n  - {safe: yes, token: LEAKSEQ2}\nhodei:\n  schemaVersion: 2\n  token: |\n    LEAKHODECI\n---\n\n## Description\n\nBody\n";
        let export = build_export_document(&task, content, "acme", "home-repo").expect("export");
        let text = serde_json::to_string(&export).expect("json");
        for secret in [
            "LEAKSCALAR",
            "LEAKFOLDED",
            "LEAKMULTIFLOW",
            "LEAKSEQ",
            "LEAKSEQ2",
            "LEAKHODECI",
        ] {
            assert!(!text.contains(secret), "leaked {secret}: {text}");
        }
        for path in [
            "frontmatter.approval.token",
            "frontmatter.folded.pass.token",
            "frontmatter.multiflow.token",
            "frontmatter.sequence.token",
            "frontmatter.foreign.token",
            "extension.token",
        ] {
            assert!(
                export.report.omitted_by_policy.contains(&path.to_string()),
                "missing omitted path {path}: {:?}",
                export.report.omitted_by_policy
            );
        }
    }

    #[test]
    fn export_redacts_the_extended_authority_name_policy() {
        let task = Task {
            id: "TASK-1".to_string(),
            title: "Sample".to_string(),
            status: "To Do".to_string(),
            ..Task::default()
        };
        let content = "---\nid: TASK-1\nsecret_access_key: LEAKSAK\naccess_key: LEAKAK\nsession_cookie: LEAKSC\npassword_hash: LEAKPH\npassphrase: LEAKPP\napi_token: LEAKAT\nx-api-key: LEAKXAK\nauthorization: LEAKAUTH\ncredentials: LEAKCR\n---\nBody\n";
        let export = build_export_document(&task, content, "acme", "home-repo").expect("export");
        let text = serde_json::to_string(&export).expect("json");
        for secret in [
            "LEAKSAK", "LEAKAK", "LEAKSC", "LEAKPH", "LEAKPP", "LEAKAT", "LEAKXAK", "LEAKAUTH",
            "LEAKCR",
        ] {
            assert!(!text.contains(secret), "leaked {secret}: {text}");
        }
        for path in [
            "frontmatter.secret_access_key",
            "frontmatter.access_key",
            "frontmatter.session_cookie",
            "frontmatter.password_hash",
            "frontmatter.passphrase",
            "frontmatter.api_token",
            "frontmatter.x-api-key",
            "frontmatter.authorization",
            "frontmatter.credentials",
        ] {
            assert!(
                export.report.omitted_by_policy.contains(&path.to_string()),
                "missing omitted path {path}: {:?}",
                export.report.omitted_by_policy
            );
        }
    }

    #[test]
    fn import_fails_closed_on_unknown_schema_and_namespace() {
        let identity =
            r#"{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"}"#;
        for document in [
            format!(
                r#"{{"schema":"hodei-boards/extension-export@2","namespace":{{"version":1}},"extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
            ),
            format!(
                r#"{{"schema":"hodei-boards/extension-export@1","namespace":"v2","extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
            ),
            format!(
                r#"{{"schema":"other/extension@1","extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
            ),
            format!(
                r#"{{"schema":"hodei-boards/extension-export@1","namespace":{{"version":2}},"extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
            ),
            format!(
                r#"{{"schema":"hodei-boards/extension-export@1","namespace":{{"name":"other","version":1}},"extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
            ),
        ] {
            let value: Value = serde_json::from_str(&document).expect("json");
            assert!(
                prepare_import(&value).is_err(),
                "loose schema accepted: {document}"
            );
        }
    }

    #[test]
    fn existing_extension_fields_report_dropped_and_omitted() {
        let content = "---\nid: TASK-1\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  reviewed_by: KEEPME\n  delegate: factory\n  token: SECRETVALUE\n---\nBody\n";
        let fields = existing_extension_fields(content);
        assert_eq!(
            fields.dropped,
            vec![
                "existing.extension.reviewed_by".to_string(),
                "existing.extension.delegate".to_string()
            ]
        );
        assert_eq!(fields.omitted, vec!["existing.extension.token".to_string()]);
        assert!(existing_extension_fields("---\nid: TASK-1\n---\nBody\n")
            .dropped
            .is_empty());
    }

    #[test]
    fn repeated_import_is_idempotent_and_reports_reserved_existing_fields() {
        let value: Value = serde_json::from_str(
            r#"{"schema":"hodei-boards/extension-export@1","namespace":{"name":"hodei-boards/extension","version":1,"baselineFormat":"backlogmd","knownByBaseline":false,"baselinePreservesUnknownFrontmatter":true},"extension":{"status":"known","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[{"relation":"evidence","target":"hrn:hodei:boards:global:acme:WorkItem/TASK-2","provenance":"https://example.invalid/run/1","revision":"sha256:abc123"}],"planning":{"team":"core","iteration":"2026-12"},"rawPreserved":"hodei:\n  schemaVersion: 2\n  token: '[REDACTED]'\n","token":"SECRETVALUE"},"report":{"preserved":[],"omittedByPolicy":[],"notRepresentable":[]}}"#,
        )
        .expect("json");

        let first = prepare_import(&value).expect("first import");
        let second = prepare_import(&value).expect("second import");
        assert_eq!(first, second);
        assert_eq!(
            prepare_import_for_task(&value, "TASK-1").expect("bound import"),
            first
        );

        assert!(first
            .report
            .omitted_by_policy
            .contains(&"extension.token".to_string()));
        assert!(first
            .report
            .not_representable
            .contains(&"extension.rawPreserved".to_string()));
        for path in [
            "extension.identity",
            "extension.links",
            "extension.planning",
        ] {
            assert!(
                first.report.preserved.contains(&path.to_string()),
                "missing preserved path {path}: {:?}",
                first.report.preserved
            );
        }
        let document_text = serde_json::to_string(&first.document).expect("document json");
        assert!(!document_text.contains("SECRETVALUE"));

        let unsupported: Value = serde_json::from_str(
            r#"{"schema":"hodei-boards/extension-export@1","namespace":{"version":2},"extension":{"status":"known","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}}"#,
        )
        .expect("json");
        assert_eq!(
            prepare_import(&unsupported),
            Err(ExtensionError::UnsupportedVersion(2))
        );
        assert_eq!(
            prepare_import(&unsupported),
            Err(ExtensionError::UnsupportedVersion(2))
        );

        let destination = "---\nid: TASK-1\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  reviewed_by: KEEPME\n  delegate: factory\n  token: SECRETVALUE\n---\nBody\n";
        let fields_first = existing_extension_fields(destination);
        let fields_second = existing_extension_fields(destination);
        assert_eq!(fields_first, fields_second);
        assert_eq!(
            fields_first.dropped,
            vec![
                "existing.extension.reviewed_by".to_string(),
                "existing.extension.delegate".to_string()
            ]
        );
        assert_eq!(
            fields_first.omitted,
            vec!["existing.extension.token".to_string()]
        );
    }
}
