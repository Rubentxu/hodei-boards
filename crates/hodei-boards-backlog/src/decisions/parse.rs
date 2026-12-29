//! Reading decision Markdown files and listing stored records.

use std::fs;
use std::path::Path;

use super::io_error;
use super::links::{decision_ids_equal, decision_order, normalize_decision_id};
use super::questions::parse_source_question;
use super::{Decision, DecisionError, DecisionStore};
use crate::decisions_sections::decision_section_value;

/// Parses one decision Markdown source into its record model.
pub fn parse_decision(source: &str) -> Result<Decision, DecisionError> {
    let cleaned = source.strip_prefix('\u{feff}').unwrap_or(source);
    let (fields, body) = split_decision_source(cleaned)?;
    let mut id = String::new();
    let mut title = String::new();
    let mut date = String::new();
    let mut status = String::from("proposed");
    let mut updated_date = None;
    let mut superseded_by = None;
    let mut resolution_reason = None;
    let mut source_question = None;
    let mut source_project = None;
    let mut source_decision_id = None;
    let mut promotion_id = None;
    for (key, value) in parse_header_fields(fields) {
        match key.as_str() {
            "id" => id = value.unwrap_or_default(),
            "title" => title = value.unwrap_or_default(),
            "date" => date = value.unwrap_or_default(),
            "status" => {
                status = value
                    .filter(|text| !text.is_empty())
                    .unwrap_or_else(|| "proposed".to_string())
            }
            "updated_date" => updated_date = value.filter(|text| !text.is_empty()),
            "superseded_by" => superseded_by = value.filter(|text| !text.is_empty()),
            "resolution_reason" => resolution_reason = value.filter(|text| !text.is_empty()),
            "source_question" => {
                source_question = value.as_deref().and_then(parse_source_question);
            }
            "source_project" => source_project = value.filter(|text| !text.is_empty()),
            "source_decision" => source_decision_id = value.filter(|text| !text.is_empty()),
            "answer_promotion" => promotion_id = value.filter(|text| !text.is_empty()),
            _ => {}
        }
    }
    let trimmed_body = body.trim();
    let mut decision = Decision {
        id,
        title,
        date,
        status,
        updated_date,
        superseded_by,
        resolution_reason,
        context: String::new(),
        decision: String::new(),
        consequences: String::new(),
        alternatives: None,
        source_question,
        source_project,
        source_decision_id,
        promotion_id,
        raw_content: trimmed_body.to_string(),
        archived: false,
        path: String::new(),
    };
    apply_parsed_sections(&mut decision, trimmed_body);
    Ok(decision)
}

fn apply_parsed_sections(decision: &mut Decision, body: &str) {
    use crate::decisions_sections::DecisionSectionKey;
    for key in DecisionSectionKey::ORDER {
        let value = decision_section_value(body, key);
        match key {
            DecisionSectionKey::Context => decision.context = value.unwrap_or_default(),
            DecisionSectionKey::Decision => decision.decision = value.unwrap_or_default(),
            DecisionSectionKey::Consequences => decision.consequences = value.unwrap_or_default(),
            DecisionSectionKey::Alternatives => {
                decision.alternatives = value.filter(|text| !text.is_empty())
            }
        }
    }
}

fn split_decision_source(source: &str) -> Result<(&str, &str), DecisionError> {
    let lines = crate::markdown_lines::scan_lines(source);
    let Some((first, first_line)) = lines.first() else {
        return Err(DecisionError::Validation(
            "Decision file is empty.".to_string(),
        ));
    };
    let opening = first_line.strip_prefix('\u{feff}').unwrap_or(first_line);
    if opening != "---" && !opening.starts_with("---") {
        return Err(DecisionError::Validation(
            "Decision Markdown must start with a YAML frontmatter header.".to_string(),
        ));
    }
    for (span, line) in lines.iter().skip(1) {
        if *line == "---" {
            let fields_start = first.next;
            let fields_end = span.start;
            let fields = if fields_end >= fields_start {
                &source[fields_start..fields_end]
            } else {
                ""
            };
            let body_start = span.next.min(source.len());
            return Ok((fields, &source[body_start..]));
        }
    }
    Err(DecisionError::Validation(
        "Decision frontmatter header is not closed.".to_string(),
    ))
}

fn split_quoted_comment(raw: &str) -> &str {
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
            '#' if previous_ws => return raw[..index].trim_end(),
            _ => previous_ws = ch.is_whitespace(),
        }
    }
    raw.trim_end()
}

fn decode_decision_scalar(raw: &str) -> String {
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

/// One entry of a YAML flow mapping, keeping the source text of key and value.
pub(super) struct FlowEntry {
    /// Decoded key without its quotes.
    pub(super) key: String,
    /// Source text of the key, quotes included.
    pub(super) source_key: String,
    /// Source text of the value, trailing spaces included.
    pub(super) source_value: String,
}

fn split_flow_mapping_parts(fields: &str) -> Option<Vec<String>> {
    let mut remainder = fields;
    loop {
        let trimmed = remainder.trim_start();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let newline = rest.find('\n')?;
            remainder = &rest[newline + 1..];
            continue;
        }
        if !trimmed.starts_with('{') {
            return None;
        }
        let close = trimmed.rfind('}')?;
        let inner = &trimmed[1..close];
        let mut current = String::new();
        let mut quote: Option<char> = None;
        let mut escaped = false;
        let mut parts: Vec<String> = Vec::new();
        for ch in inner.chars() {
            if let Some(active) = quote {
                current.push(ch);
                if active == '"' && escaped {
                    escaped = false;
                } else if active == '"' && ch == '\\' {
                    escaped = true;
                } else if ch == active {
                    quote = None;
                }
                continue;
            }
            match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    current.push(ch);
                }
                ',' => {
                    parts.push(std::mem::take(&mut current));
                }
                _ => current.push(ch),
            }
        }
        if !current.trim().is_empty() {
            parts.push(current);
        }
        return Some(parts);
    }
}

fn parse_flow_mapping(fields: &str) -> Option<Vec<(String, Option<String>)>> {
    let mut entries = Vec::new();
    for part in split_flow_mapping_parts(fields)? {
        let Some((key, value)) = part.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_matches('"').trim_matches('\'').to_string();
        let raw = value.trim();
        entries.push((key, Some(decode_decision_scalar(split_quoted_comment(raw)))));
    }
    Some(entries)
}

/// Parses a YAML flow mapping keeping the source text of every entry.
fn parse_flow_mapping_raw(fields: &str) -> Option<Vec<FlowEntry>> {
    let mut entries = Vec::new();
    for part in split_flow_mapping_parts(fields)? {
        let Some((key, value)) = part.split_once(':') else {
            continue;
        };
        let source_key = key.trim().to_string();
        entries.push(FlowEntry {
            key: source_key.trim_matches('"').trim_matches('\'').to_string(),
            source_key,
            source_value: value.trim_start().to_string(),
        });
    }
    Some(entries)
}

/// Reads the entries of a header written as one YAML flow mapping.
pub(super) fn flow_header_entries(lines: &[String]) -> Option<Vec<FlowEntry>> {
    let body = lines.concat();
    if !body.trim_start().starts_with('{') {
        return None;
    }
    parse_flow_mapping_raw(&body)
}

/// Builds the placeholder record used for a decision file that cannot be parsed.
fn unparsable_decision(source: &str) -> Decision {
    Decision {
        id: String::new(),
        title: String::new(),
        date: String::new(),
        status: "proposed".to_string(),
        updated_date: None,
        superseded_by: None,
        resolution_reason: None,
        context: String::new(),
        decision: String::new(),
        consequences: String::new(),
        alternatives: None,
        source_question: None,
        source_project: None,
        source_decision_id: None,
        promotion_id: None,
        raw_content: source.trim().to_string(),
        archived: false,
        path: String::new(),
    }
}

fn parse_header_fields(fields: &str) -> Vec<(String, Option<String>)> {
    if let Some(entries) = parse_flow_mapping(fields) {
        return entries;
    }
    let lines: Vec<&str> = fields.lines().collect();
    let mut result = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index].trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') || line.trim().is_empty() {
            index += 1;
            continue;
        }
        if line.trim_start().starts_with('#') {
            index += 1;
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            index += 1;
            continue;
        };
        let key = key.trim().trim_matches('"').trim_matches('\'').to_string();
        let raw = rest.trim();
        let mut value = decode_decision_scalar(split_quoted_comment(raw));
        if raw.starts_with('|') || raw.starts_with('>') {
            let folded = raw.starts_with('>');
            let mut block: Vec<String> = Vec::new();
            index += 1;
            while index < lines.len() {
                let candidate = lines[index].trim_end_matches('\r');
                if candidate.starts_with(' ') || candidate.starts_with('\t') {
                    block.push(candidate.trim().to_string());
                    index += 1;
                } else if candidate.trim().is_empty() {
                    let mut lookahead = index + 1;
                    while lookahead < lines.len() && lines[lookahead].trim().is_empty() {
                        lookahead += 1;
                    }
                    let continues = lookahead < lines.len()
                        && (lines[lookahead].starts_with(' ')
                            || lines[lookahead].starts_with('\t'));
                    if continues {
                        block.push(String::new());
                        index += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            let joined = if folded {
                let mut out = String::new();
                let mut pending_blank = 0usize;
                for line in block {
                    if line.is_empty() {
                        pending_blank += 1;
                        continue;
                    }
                    if !out.is_empty() {
                        if pending_blank > 0 {
                            out.push_str(&"\n".repeat(pending_blank));
                        } else {
                            out.push(' ');
                        }
                    }
                    out.push_str(&line);
                    pending_blank = 0;
                }
                out
            } else {
                block.join("\n")
            };
            value = joined.trim().to_string();
        } else {
            index += 1;
        }
        result.push((key, Some(value)));
    }
    result
}

impl DecisionStore {
    fn load_decisions_from(
        &self,
        directory: &Path,
        archived: bool,
    ) -> Result<Vec<Decision>, DecisionError> {
        if !directory.is_dir() {
            return Ok(Vec::new());
        }
        let mut decisions = Vec::new();
        let mut names: Vec<String> = fs::read_dir(directory)
            .map_err(|error| io_error(directory, error))?
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.to_lowercase().ends_with(".md"))
            .collect();
        // The reference reader keeps the directory order and only sorts by ID, so
        // files claiming the same ID stay in the order the directory reports them.
        for name in names {
            let path = directory.join(&name);
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let source = String::from_utf8_lossy(&bytes).into_owned();
            let mut decision = match parse_decision(&source) {
                Ok(decision) => decision,
                // A malformed file keeps its slot in the list and its name still
                // reserves the ID, so no other record can take it over.
                Err(_) => unparsable_decision(&source),
            };
            decision.path = name;
            decision.archived = archived;
            decisions.push(decision);
        }
        decisions.sort_by(decision_order);
        Ok(decisions)
    }

    /// Lists active decisions ordered by decision ID.
    pub fn list_decisions(&self) -> Result<Vec<Decision>, DecisionError> {
        self.load_decisions_from(&self.decisions_dir(), false)
    }

    /// Lists archived decisions ordered by decision ID.
    pub fn list_archived_decisions(&self) -> Result<Vec<Decision>, DecisionError> {
        self.load_decisions_from(&self.archive_decisions_dir(), true)
    }

    /// Resolves a decision ID across the decisions folder and the archive.
    pub fn get_decision(&self, id: &str) -> Result<Option<Decision>, DecisionError> {
        let mut decisions = self.list_decisions()?;
        decisions.extend(self.list_archived_decisions()?);
        let matches: Vec<&Decision> = decisions
            .iter()
            .filter(|decision| decision_ids_equal(id, &decision.id))
            .collect();
        if matches.len() > 1 {
            let mut candidates: Vec<String> = matches
                .iter()
                .map(|decision| self.content_record_project_path(decision))
                .collect();
            candidates.sort();
            return Err(DecisionError::Ambiguous {
                id: normalize_decision_id(id),
                candidates,
            });
        }
        Ok(matches.first().map(|decision| (*decision).clone()))
    }
}
