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

fn redact_policy_fields(raw: &str) -> (String, Vec<String>) {
    let mut out: Vec<String> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let mut skip_above: Option<usize> = None;
    for line in raw.split('\n') {
        let indent = indent_of(line);
        if let Some(limit) = skip_above {
            if line.trim().is_empty() || indent > limit {
                continue;
            }
            skip_above = None;
        }
        if let Some((indent, trimmed)) = line_info(line) {
            if let Some((raw_key, _)) = trimmed.split_once(':') {
                let key = decode_yaml_key(raw_key).trim().to_string();
                if is_operational_authority_key(&key) {
                    out.push(format!(
                        "{}{}: '[REDACTED]'",
                        " ".repeat(indent),
                        raw_key.trim()
                    ));
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                    skip_above = Some(indent);
                    continue;
                }
            }
        }
        out.push(line.to_string());
    }
    (out.join("\n"), keys)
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
        omitted_by_policy: redacted_keys
            .into_iter()
            .map(|key| format!("extension.{key}"))
            .collect(),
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
            report.preserved.push(format!("frontmatter.{}", block.key));
            foreign_frontmatter.push(block);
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
            if !stored.belongs_to(account, source_id) {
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

fn scan_unknown_keys(value: &Value, path: &str, allowed: &[&str], report: &mut ImportExportReport) {
    let Some(object) = value.as_object() else {
        return;
    };
    for (key, _) in object {
        if allowed.contains(&key.as_str()) {
            continue;
        }
        if is_operational_authority_key(key) {
            report.omitted_by_policy.push(format!("{path}.{key}"));
        } else {
            report.not_representable.push(format!("{path}.{key}"));
        }
    }
}

/// Parses a portable export document for import, applying the portability
/// policy and failing closed on unknown versions or incomplete identity.
pub fn prepare_import(value: &Value) -> Result<ImportOutcome, ExtensionError> {
    let Some(root) = value.as_object() else {
        return Err(ExtensionError::InvalidField("input"));
    };
    let mut report = ImportExportReport::new();

    if let Some(namespace) = root.get("namespace") {
        if let Some(version) = namespace.get("version").and_then(Value::as_u64) {
            if version as u32 != EXTENSION_VERSION {
                return Err(ExtensionError::UnsupportedVersion(version as u32));
            }
        }
    }
    if let Some(schema_version) = root.get("schemaVersion").and_then(Value::as_u64) {
        if schema_version as u32 != EXTENSION_VERSION {
            return Err(ExtensionError::UnsupportedVersion(schema_version as u32));
        }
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

/// Maps an extension-core result into a redacted display representation.
#[must_use]
pub fn identity_label(identity: &TaskIdentity) -> String {
    format!(
        "{}/{}/{}",
        identity.account, identity.source_id, identity.task_id
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_core::extension::ExtensionError;

    const SAMPLE: &str = "---\nid: TASK-1\ntitle: Sample\nstatus: To Do\napproval:\n  state: awaiting\nhodei:\n  schemaVersion: 1\n  identity:\n    account: acme\n    sourceId: home-repo\n    taskId: TASK-1\n    incarnation: inc-01\n  links:\n    - relation: evidence\n      target: hrn:hodei:boards:global:acme:WorkItem/TASK-2\n      provenance: https://example.invalid/run/1\n      revision: sha256:abc123\n  planning:\n    team: core\n    iteration: 2026-12\n---\n\n## Description\n\nBody\n\n## Extra Notes\n\nKeep this.\n";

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
}
