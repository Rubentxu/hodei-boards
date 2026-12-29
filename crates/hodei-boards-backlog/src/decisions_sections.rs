//! Managed decision Markdown sections and marker handling.

use crate::decisions::{Decision, DecisionError};
use crate::markdown_lines::{lines_outside_fences, scan_lines};

/// Decision section identifiers in canonical order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionSectionKey {
    /// Context section.
    Context,
    /// Decision section.
    Decision,
    /// Consequences section.
    Consequences,
    /// Alternatives section.
    Alternatives,
}

impl DecisionSectionKey {
    /// Canonical order of decision sections.
    pub const ORDER: [DecisionSectionKey; 4] = [
        DecisionSectionKey::Context,
        DecisionSectionKey::Decision,
        DecisionSectionKey::Consequences,
        DecisionSectionKey::Alternatives,
    ];

    /// Markdown heading title.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Context => "Context",
            Self::Decision => "Decision",
            Self::Consequences => "Consequences",
            Self::Alternatives => "Alternatives",
        }
    }

    /// Marker identifier used in SECTION comments.
    #[must_use]
    pub fn marker_id(self) -> &'static str {
        match self {
            Self::Context => "CONTEXT",
            Self::Decision => "DECISION",
            Self::Consequences => "CONSEQUENCES",
            Self::Alternatives => "ALTERNATIVES",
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
}

struct SectionRange {
    key: DecisionSectionKey,
    body_start: usize,
    range_end: usize,
    marked: bool,
}

fn section_ranges(content: &str) -> Vec<SectionRange> {
    let lines = lines_outside_fences(content);
    let mut ranges = Vec::new();
    let mut consumed_headings: Vec<usize> = Vec::new();
    for key in DecisionSectionKey::ORDER {
        let begin_marker = key.begin_marker();
        let end_marker = key.end_marker();
        let mut open: Option<(usize, usize, usize, Option<usize>)> = None;
        for (position, (span, line)) in lines.iter().enumerate() {
            let marker = line.trim_end();
            if *marker == begin_marker {
                if open.is_none() {
                    // Associate an immediately preceding heading with only blank lines between.
                    let mut heading_start = None;
                    let mut cursor = position;
                    while cursor > 0 {
                        cursor -= 1;
                        let previous_line = lines[cursor].1.trim_end();
                        if previous_line.is_empty() {
                            continue;
                        }
                        if previous_line.eq_ignore_ascii_case(&format!("## {}", key.title())) {
                            heading_start = Some(lines[cursor].0.start);
                        }
                        break;
                    }
                    if let Some(start) = heading_start {
                        consumed_headings.push(start);
                    }
                    open = Some((
                        span.next.min(content.len()),
                        span.start,
                        position,
                        heading_start,
                    ));
                }
            } else if *marker == end_marker {
                if let Some((body_start, _begin_start, _begin_pos, _heading)) = open.take() {
                    ranges.push(SectionRange {
                        key,
                        body_start,
                        range_end: span.start,
                        marked: true,
                    });
                }
            }
        }
    }
    // Legacy headings not owned by a marked block.
    for (position, (span, line)) in lines.iter().enumerate() {
        let trimmed = line.trim_end();
        let Some(key) = DecisionSectionKey::ORDER
            .iter()
            .copied()
            .find(|key| trimmed.eq_ignore_ascii_case(&format!("## {}", key.title())))
        else {
            continue;
        };
        if consumed_headings.contains(&span.start) {
            continue;
        }
        let body_start = span.next.min(content.len());
        let mut range_end = content.len();
        for (next_span, next_line) in lines.iter().skip(position + 1) {
            let next_trimmed = next_line.trim_end();
            if next_trimmed.starts_with("## ") {
                range_end = next_span.start;
                break;
            }
        }
        ranges.push(SectionRange {
            key,
            body_start,
            range_end,
            marked: false,
        });
    }
    ranges
}

/// Reads one managed decision section value (LF normalized and trimmed).
#[must_use]
pub fn decision_section_value(content: &str, key: DecisionSectionKey) -> Option<String> {
    let ranges = section_ranges(content);
    let found = ranges.iter().find(|range| range.key == key)?;
    let raw = &content[found.body_start..found.range_end.min(content.len())];
    let normalized = raw.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn marker_lines(value: &str) -> Option<String> {
    for line in value.replace("\r\n", "\n").split('\n') {
        let trimmed = line.trim_end();
        if trimmed.starts_with("<!-- SECTION:") && trimmed.ends_with(" -->") {
            let inner = &trimmed[13..trimmed.len() - 4];
            if inner.ends_with(":BEGIN") || inner.ends_with(":END") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Rejects section input carrying a reserved marker line.
pub fn assert_decision_section_input(
    value: Option<&str>,
    title: &str,
) -> Result<(), DecisionError> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.is_empty() {
        return Ok(());
    }
    if let Some(marker) = marker_lines(value) {
        return Err(DecisionError::Validation(format!(
            "{title} content cannot contain the reserved marker line \"{marker}\". Indent it with a space to include it as literal text."
        )));
    }
    Ok(())
}

fn terminated(value: &str, newline: &str) -> String {
    let normalized = value.replace("\r\n", "\n").replace('\n', newline);
    if normalized.is_empty() {
        String::new()
    } else if normalized.ends_with('\n') {
        normalized
    } else {
        format!("{normalized}{newline}")
    }
}

/// Builds a fresh decision body with every supplied section marked.
pub fn build_decision_body(decision: &Decision) -> Result<String, DecisionError> {
    assert_decision_section_input(Some(&decision.context), "Context")?;
    assert_decision_section_input(Some(&decision.decision), "Decision")?;
    assert_decision_section_input(Some(&decision.consequences), "Consequences")?;
    assert_decision_section_input(decision.alternatives.as_deref(), "Alternatives")?;
    let mut out = String::new();
    for key in DecisionSectionKey::ORDER {
        let value: Option<&str> = match key {
            DecisionSectionKey::Context => Some(&decision.context),
            DecisionSectionKey::Decision => Some(&decision.decision),
            DecisionSectionKey::Consequences => Some(&decision.consequences),
            DecisionSectionKey::Alternatives => decision.alternatives.as_deref(),
        };
        let Some(value) = value else {
            continue;
        };
        out.push_str(&format!("## {}\n\n", key.title()));
        out.push_str(&format!("{}\n", key.begin_marker()));
        out.push_str(&terminated(value, "\n"));
        out.push_str(&format!("{}\n\n", key.end_marker()));
    }
    Ok(out)
}

/// Rewrites managed decision sections, migrating legacy headings and preserving outside bytes.
pub fn update_decision_sections(
    content: &str,
    decision: &Decision,
    newline: &str,
) -> Result<String, DecisionError> {
    let ranges = section_ranges(content);
    for key in DecisionSectionKey::ORDER {
        let count = ranges.iter().filter(|range| range.key == key).count();
        if count > 1 {
            return Err(DecisionError::Validation(format!(
                "Cannot save decision: more than one {} section exists. Keep one managed section before saving.",
                key.title()
            )));
        }
    }
    let desired = |key: DecisionSectionKey| -> Option<String> {
        match key {
            DecisionSectionKey::Context => Some(decision.context.clone()),
            DecisionSectionKey::Decision => Some(decision.decision.clone()),
            DecisionSectionKey::Consequences => Some(decision.consequences.clone()),
            DecisionSectionKey::Alternatives => decision.alternatives.clone(),
        }
    };
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut appended = String::new();
    for key in DecisionSectionKey::ORDER {
        let value = desired(key);
        if let Some(value) = value.as_deref() {
            assert_decision_section_input(Some(value), key.title())?;
        }
        let current = decision_section_value(content, key).unwrap_or_default();
        let update = value
            .as_deref()
            .filter(|candidate| **candidate != current)
            .map(str::to_string);
        let range = ranges.iter().find(|range| range.key == key);
        let Some(range) = range else {
            if let Some(update) = update {
                appended.push_str(&format!("## {}{newline}{newline}", key.title()));
                appended.push_str(&format!("{}{newline}", key.begin_marker()));
                appended.push_str(&terminated(&update, newline));
                appended.push_str(&format!("{}{newline}{newline}", key.end_marker()));
            }
            continue;
        };
        if range.marked {
            if let Some(update) = update {
                edits.push((
                    range.body_start,
                    range.range_end,
                    terminated(&update, newline),
                ));
            }
            continue;
        }
        let existing_body = &content[range.body_start..range.range_end.min(content.len())];
        let body_source = match update {
            Some(update) => terminated(&update, newline),
            None => {
                if existing_body.is_empty() {
                    String::new()
                } else if existing_body.ends_with('\n') {
                    existing_body.to_string()
                } else {
                    format!("{existing_body}{newline}")
                }
            }
        };
        let suffix_newline = if range.range_end == content.len() && !content.ends_with('\n') {
            ""
        } else {
            newline
        };
        let replacement = format!(
            "{}{newline}{body_source}{}{suffix_newline}",
            key.begin_marker(),
            key.end_marker()
        );
        edits.push((range.body_start, range.range_end, replacement));
    }
    let mut result = content.to_string();
    edits.sort_by(|left, right| right.0.cmp(&left.0));
    for (start, end, text) in edits {
        result.replace_range(start..end, &text);
    }
    if !appended.is_empty() {
        if result.is_empty() {
            result.push_str(&appended);
        } else if result.ends_with("\n\n") {
            result.push_str(&appended);
        } else if result.ends_with('\n') {
            result.push('\n');
            result.push_str(&appended);
        } else {
            result.push_str(newline);
            result.push_str(newline);
            result.push_str(&appended);
        }
        let extra = if newline == "\r\n" { "\r\n" } else { "\n" };
        result.push_str(extra);
    }
    Ok(result)
}

/// Removes only structural marker lines when displaying a decision body.
#[must_use]
pub fn strip_decision_section_markers(content: &str) -> String {
    let mut markers: Vec<String> = Vec::new();
    for key in DecisionSectionKey::ORDER {
        markers.push(key.begin_marker());
        markers.push(key.end_marker());
    }
    let lines = lines_outside_fences(content);
    let skip: Vec<usize> = lines
        .iter()
        .filter(|(_, line)| markers.iter().any(|marker| line.trim_end() == marker))
        .map(|(span, _)| span.start)
        .collect();
    if skip.is_empty() {
        return content.to_string();
    }
    let mut output = String::new();
    for (span, _) in scan_lines(content) {
        if skip.contains(&span.start) {
            continue;
        }
        output.push_str(&content[span.start..span.next]);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision_with(context: &str, decision: &str) -> Decision {
        Decision {
            id: "decision-1".to_string(),
            title: "Title".to_string(),
            date: "2026-01-01".to_string(),
            status: "proposed".to_string(),
            updated_date: None,
            superseded_by: None,
            resolution_reason: None,
            context: context.to_string(),
            decision: decision.to_string(),
            consequences: String::new(),
            alternatives: None,
            source_question: None,
            source_project: None,
            source_decision_id: None,
            promotion_id: None,
            raw_content: String::new(),
            archived: false,
            path: String::new(),
        }
    }

    #[test]
    fn headings_and_markers_inside_fences_are_not_sections() {
        let content = "Intro\n\n```\n## Context\n<!-- SECTION:CONTEXT:BEGIN -->\nfake\n<!-- SECTION:CONTEXT:END -->\n```\n\n## Context\n\n<!-- SECTION:CONTEXT:BEGIN -->\nreal context\n<!-- SECTION:CONTEXT:END -->\n";
        assert_eq!(
            decision_section_value(content, DecisionSectionKey::Context),
            Some("real context".to_string())
        );
        let stripped = strip_decision_section_markers(content);
        assert!(stripped.contains("<!-- SECTION:CONTEXT:BEGIN -->\nfake"));
        assert!(stripped.contains("## Context\n\nreal context\n"));
        assert!(!stripped.contains("real context\n<!-- SECTION:CONTEXT:END -->"));
        assert_eq!(
            stripped.matches("<!-- SECTION:CONTEXT:BEGIN -->").count(),
            1
        );
    }

    #[test]
    fn updating_one_section_preserves_outside_bytes_crlf() {
        let lf = "# Decision\n\n```md\n## Decision\n<!-- SECTION:DECISION:BEGIN -->\nfake body\n<!-- SECTION:DECISION:END -->\n```\n\n## Context\n\n<!-- SECTION:CONTEXT:BEGIN -->\nold context\n<!-- SECTION:CONTEXT:END -->\n\n## Decision\n\n<!-- SECTION:DECISION:BEGIN -->\nold decision\n<!-- SECTION:DECISION:END -->\n";
        let crlf = lf.replace('\n', "\r\n");
        let desired = decision_with("new context", "old decision");
        let output = update_decision_sections(&crlf, &desired, "\r\n").expect("update");

        assert_eq!(
            decision_section_value(&output, DecisionSectionKey::Context),
            Some("new context".to_string())
        );
        assert_eq!(
            decision_section_value(&output, DecisionSectionKey::Decision),
            Some("old decision".to_string())
        );
        assert!(output.contains(
            "```md\r\n## Decision\r\n<!-- SECTION:DECISION:BEGIN -->\r\nfake body\r\n<!-- SECTION:DECISION:END -->\r\n```"
        ));
        let edit_start = crlf.find("old context").expect("old value");
        let suffix_start = crlf
            .rfind("<!-- SECTION:CONTEXT:END -->")
            .expect("real end");
        assert_eq!(&output[..edit_start], &crlf[..edit_start]);
        assert_eq!(
            &output[output.len() - (crlf.len() - suffix_start)..],
            &crlf[suffix_start..]
        );
    }
}
