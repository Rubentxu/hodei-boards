//! Backlog.md-compatible task question and answer Markdown handling.
//!
//! Questions live in the managed `## Questions & answers` section delimited by
//! SECTION:QUESTIONS markers. The Markdown file keeps every question oldest
//! first; open-question lists and Needs feedback read the same records.

use crate::markdown_lines::{fence_marker, lines_outside_fences, scan_lines};
use crate::task::Task;

/// Section heading for task questions.
pub const QUESTIONS_HEADING: &str = "## Questions & answers";
/// Begin marker line for the managed Questions & answers section.
pub const QUESTIONS_BEGIN: &str = "<!-- SECTION:QUESTIONS:BEGIN -->";
/// End marker line for the managed Questions & answers section.
pub const QUESTIONS_END: &str = "<!-- SECTION:QUESTIONS:END -->";

/// One message (question or answer) stored in a task question entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskQuestionMessage {
    /// Message text without quote markers.
    pub body: String,
    /// Stored creation timestamp.
    pub created_date: String,
    /// Optional author name.
    pub author: Option<String>,
}

/// One numbered question parsed from the task body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskQuestion {
    /// Positive question number.
    pub index: u32,
    /// Question body.
    pub body: String,
    /// Storage timestamp of the question.
    pub created_date: String,
    /// Optional question author.
    pub author: Option<String>,
    /// Recorded answer, if any.
    pub answer: Option<TaskQuestionMessage>,
    /// Decision linked after promotion completed.
    pub decision_id: Option<String>,
    /// Decision reserved before publication finishes.
    pub pending_decision_id: Option<String>,
    /// Promotion identity shared by the question and its decision.
    pub promotion_id: Option<String>,
}

impl TaskQuestion {
    /// Returns the newest unanswered questions first, matching the open list order.
    #[must_use]
    pub fn unanswered(questions: &[TaskQuestion]) -> Vec<&TaskQuestion> {
        let mut open: Vec<&TaskQuestion> = questions
            .iter()
            .filter(|question| question.answer.is_none())
            .collect();
        open.sort_by(|left, right| right.index.cmp(&left.index));
        open
    }
}

/// A task needs feedback until its last open question receives an answer.
#[must_use]
pub fn needs_feedback(task: &Task) -> bool {
    task.questions
        .iter()
        .any(|question| question.answer.is_none())
}

struct QuestionsSection {
    body_start: usize,
    body_end: usize,
}

fn find_questions_section(content: &str) -> Result<Option<QuestionsSection>, String> {
    if !content.contains("<!-- SECTION:QUESTIONS:") {
        return Ok(None);
    }
    let lines = lines_outside_fences(content);
    let mut opening: Option<usize> = None;
    let mut section: Option<QuestionsSection> = None;
    for (span, line) in &lines {
        let marker = line.trim_end();
        if marker == QUESTIONS_BEGIN {
            if opening.is_some() || section.is_some() {
                return Err(
                    "Questions & answers must have one matching pair of section markers."
                        .to_string(),
                );
            }
            let body_start = if span.next > span.content_end {
                span.next
            } else {
                span.content_end
            };
            opening = Some(body_start);
        } else if marker == QUESTIONS_END {
            let Some(body_start) = opening.take() else {
                return Err(
                    "Questions & answers must have one matching pair of section markers."
                        .to_string(),
                );
            };
            section = Some(QuestionsSection {
                body_start,
                body_end: span.start,
            });
        }
    }
    if opening.is_some() {
        return Err("Questions & answers is missing its closing section marker.".to_string());
    }
    Ok(section)
}

fn decode_quote_block(lines: &[&str]) -> Result<String, String> {
    if lines.is_empty()
        || !lines
            .iter()
            .all(|line| *line == ">" || line.starts_with("> "))
    {
        return Err(
            "Invalid task question. Use 'Asked <date> by <author>' followed by a Markdown block quote."
                .to_string(),
        );
    }
    let body = lines
        .iter()
        .map(|line| {
            line.strip_prefix("> ")
                .unwrap_or(line.strip_prefix('>').unwrap_or(""))
        })
        .collect::<Vec<_>>()
        .join("\n");
    if body.trim().is_empty() {
        return Err("A task question or answer cannot be empty.".to_string());
    }
    Ok(body)
}

fn parse_message(
    label: &str,
    metadata: &str,
    quote_lines: &[&str],
) -> Result<TaskQuestionMessage, String> {
    let trimmed = metadata.trim_end();
    let (kind, rest) = trimmed
        .split_once(' ')
        .ok_or_else(|| {
            format!(
                "Invalid task question. Use '{label} <date> by <author>' followed by a Markdown block quote."
            )
        })?;
    if kind != label {
        return Err(format!(
            "Invalid task question. Use '{label} <date> by <author>' followed by a Markdown block quote."
        ));
    }
    let (date, author) = match rest.split_once(" by ") {
        Some((date, author)) => (date.trim(), Some(author.to_string())),
        None => (rest.trim(), None),
    };
    if date.is_empty() || date.contains(' ') {
        return Err(format!(
            "Invalid task question. Use '{label} <date> by <author>' followed by a Markdown block quote."
        ));
    }
    let body = decode_quote_block(quote_lines)?;
    Ok(TaskQuestionMessage {
        body,
        created_date: date.to_string(),
        author,
    })
}

fn parse_decision_link(
    line: &str,
    answered: bool,
    index: u32,
) -> Result<(Option<String>, Option<String>, Option<String>), String> {
    let (is_final, rest) = if let Some(rest) = line.strip_prefix("Decision: ") {
        (true, rest)
    } else if let Some(rest) = line.strip_prefix("Promoting to: ") {
        (false, rest)
    } else {
        return Err(format!("Invalid decision link for Q{index}."));
    };
    if !answered {
        return Err(format!("Invalid decision link for Q{index}."));
    }
    let (id_part, promotion) = match rest.rsplit_once(" <!-- promotion: ") {
        Some((id, promo)) if promo.ends_with(" -->") => {
            (id, Some(promo.trim_end_matches(" -->").to_string()))
        }
        _ => (rest, None),
    };
    let valid_id = id_part.strip_prefix("decision-").is_some_and(|body| {
        !body.is_empty()
            && body
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    });
    if !valid_id {
        return Err(format!("Invalid decision link for Q{index}."));
    }
    if let Some(promo) = &promotion {
        if promo.is_empty()
            || !promo
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        {
            return Err(format!("Invalid decision link for Q{index}."));
        }
    }
    if is_final {
        Ok((Some(id_part.to_string()), None, promotion))
    } else {
        Ok((None, Some(id_part.to_string()), promotion))
    }
}

/// Splits a question entry on blank lines, mirroring the oracle block layout.
fn split_entry_blocks(entry: &str) -> Vec<&str> {
    let mut blocks: Vec<&str> = Vec::new();
    let mut current_start: Option<usize> = None;
    let mut offset = 0usize;
    for line in entry.split('\n') {
        let blank = line.chars().all(|ch| ch == ' ' || ch == '\t');
        if blank {
            if let Some(start) = current_start.take() {
                blocks.push(entry[start..offset].trim_end_matches('\n'));
            }
        } else if current_start.is_none() {
            current_start = Some(offset);
        }
        offset += line.len() + 1;
    }
    if let Some(start) = current_start {
        blocks.push(&entry[start..]);
    }
    blocks
}

fn is_question_start(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("### Q") else {
        return false;
    };
    let digits_end = rest
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(rest.len());
    if digits_end == 0 {
        return false;
    }
    rest[digits_end..].chars().all(|ch| ch == ' ' || ch == '\t')
}

/// Parses the managed Questions & answers section of a task body.
pub fn parse_questions(body: &str) -> Result<Vec<TaskQuestion>, String> {
    let Some(section) = find_questions_section(body)? else {
        return Ok(Vec::new());
    };
    let raw = &body[section.body_start..section.body_end];
    let normalized = raw.replace("\r\n", "\n");
    let content = normalized.trim();
    if content.is_empty() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<&str> = Vec::new();
    let mut current_start = 0usize;
    let mut offset = 0usize;
    for line in content.split('\n') {
        if is_question_start(line) && offset > current_start {
            entries.push(&content[current_start..offset]);
            current_start = offset;
        }
        offset += line.len() + 1;
    }
    entries.push(&content[current_start..]);
    let mut seen = std::collections::BTreeSet::new();
    let mut questions = Vec::new();
    for entry in entries {
        let entry = entry.trim_end();
        if entry.is_empty() {
            continue;
        }
        let blocks = split_entry_blocks(entry);
        let title = blocks.first().copied().unwrap_or("");
        let digits = title.strip_prefix("### Q").unwrap_or("");
        let index: u32 = digits.parse().unwrap_or(0);
        if index == 0
            || digits.starts_with('0')
            || !digits.chars().all(|ch| ch.is_ascii_digit())
            || !seen.insert(index)
            || blocks.len() > 6
        {
            return Err(
                "Invalid Questions & answers entry. Each question needs a unique numbered heading such as '### Q1'."
                    .to_string(),
            );
        }
        let asked_metadata = blocks.get(1).copied().unwrap_or("");
        let question_quote = blocks.get(2).copied().unwrap_or("");
        let asked = parse_message("Asked", asked_metadata, &split_quote(question_quote))?;
        let answered_metadata = blocks.get(3).copied();
        let answer_quote = blocks.get(4).copied().unwrap_or("");
        let decision_link = blocks.get(5).copied();
        let answer = match answered_metadata {
            Some(metadata) => Some(parse_message(
                "Answered",
                metadata,
                &split_quote(answer_quote),
            )?),
            None => None,
        };
        let mut decision_id = None;
        let mut pending_decision_id = None;
        let mut promotion_id = None;
        if let Some(link) = decision_link {
            if answer.is_none() {
                return Err(format!("Invalid decision link for Q{index}."));
            }
            let (final_id, pending_id, promo) = parse_decision_link(link, true, index)?;
            decision_id = final_id;
            pending_decision_id = pending_id;
            promotion_id = promo;
        }
        questions.push(TaskQuestion {
            index,
            body: asked.body,
            created_date: asked.created_date,
            author: asked.author,
            answer,
            decision_id,
            pending_decision_id,
            promotion_id,
        });
    }
    Ok(questions)
}

fn split_quote(block: &str) -> Vec<&str> {
    if block.is_empty() {
        Vec::new()
    } else {
        block.split('\n').collect()
    }
}

fn format_message(label: &str, message: &TaskQuestionMessage) -> String {
    let quote = message
        .body
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                ">".to_string()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    match message.author.as_deref().filter(|value| !value.is_empty()) {
        Some(author) => format!("{label} {} by {author}\n\n{quote}", message.created_date),
        None => format!("{label} {}\n\n{quote}", message.created_date),
    }
}

fn format_questions(questions: &[TaskQuestion]) -> String {
    questions
        .iter()
        .map(|question| {
            let mut blocks = vec![format!("### Q{}", question.index)];
            blocks.push(format_message(
                "Asked",
                &TaskQuestionMessage {
                    body: question.body.clone(),
                    created_date: question.created_date.clone(),
                    author: question.author.clone(),
                },
            ));
            if let Some(answer) = &question.answer {
                blocks.push(format_message("Answered", answer));
            }
            let tag = question
                .promotion_id
                .as_deref()
                .filter(|value| !value.is_empty())
                .map(|value| format!(" <!-- promotion: {value} -->"))
                .unwrap_or_default();
            if let Some(decision_id) = &question.decision_id {
                blocks.push(format!("Decision: {decision_id}{tag}"));
            } else if let Some(pending) = &question.pending_decision_id {
                blocks.push(format!("Promoting to: {pending}{tag}"));
            }
            blocks.join("\n\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

// Fence/comment precedence stays local to this consumer: while an HTML
// comment is open, fence markers inside it must not open a fence, and
// comment starts inside a fence are ignored. The shared reader in
// markdown_lines classifies fences only, so this loop reuses its scan and
// marker primitives but keeps the combined state machine (HDB-137).
fn has_unclosed_markup(body: &str) -> bool {
    let mut active_fence: Option<(char, usize)> = None;
    let mut in_comment = false;
    for (_, line) in scan_lines(body) {
        if in_comment {
            if line.contains("-->") {
                in_comment = false;
            }
            continue;
        }
        if let Some((fence, length)) = fence_marker(line) {
            match active_fence {
                None => {
                    active_fence = Some((fence, length));
                    continue;
                }
                Some((open_char, open_len))
                    if open_char == fence
                        && length >= open_len
                        && line.trim().trim_end_matches(fence).is_empty() =>
                {
                    active_fence = None;
                    continue;
                }
                _ => {}
            }
        }
        if active_fence.is_some() {
            continue;
        }
        if let Some(comment_start) = line.find("<!--") {
            let rest = &line[comment_start + 4..];
            if !rest.contains("-->") {
                in_comment = true;
            }
        }
    }
    active_fence.is_some() || in_comment
}

/// Rewrites the managed Questions & answers section in place, preserving outside bytes.
pub fn write_questions(body: &str, questions: &[TaskQuestion]) -> Result<String, String> {
    let current = parse_questions(body)?;
    if questions.is_empty() && current.is_empty() {
        return Ok(body.to_string());
    }
    let formatted = format_questions(questions);
    if formatted == format_questions(&current) {
        return Ok(body.to_string());
    }
    let newline = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let section = find_questions_section(body)?;
    if let Some(section) = section {
        let formatted_newline = formatted.replace('\n', newline);
        let prefix_has_newline = body[..section.body_start].ends_with('\n');
        let content = if prefix_has_newline {
            format!("{formatted_newline}{newline}")
        } else {
            format!("{newline}{formatted_newline}{newline}")
        };
        let mut output = String::new();
        output.push_str(&body[..section.body_start]);
        output.push_str(&content);
        output.push_str(&body[section.body_end..]);
        return Ok(output);
    }
    let block = format!(
        "{QUESTIONS_HEADING}{newline}{newline}{QUESTIONS_BEGIN}{newline}{}{newline}{QUESTIONS_END}",
        formatted.replace('\n', newline)
    );
    if body.is_empty() {
        return Ok(block);
    }
    let appended = format!("{body}{newline}{newline}{block}");
    if !has_unclosed_markup(body) {
        if let Ok(parsed) = parse_questions(&appended) {
            if parsed.len() == questions.len() && formatted == format_questions(&parsed) {
                return Ok(appended);
            }
        }
    }
    Ok(format!("{block}{newline}{newline}{body}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FENCED_FAKE_SECTION_LF: &str = "# Task title\n\n```\n<!-- SECTION:QUESTIONS:BEGIN -->\n<!-- SECTION:QUESTIONS:END -->\n### Q99\n```\n";

    fn body_with_real_section() -> String {
        format!(
            "{FENCED_FAKE_SECTION_LF}\n## Questions & answers\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01 by Ana\n\n> Body?\n<!-- SECTION:QUESTIONS:END -->\n\nAfter.\n"
        )
    }

    #[test]
    fn section_markers_inside_fences_are_not_a_section() {
        let tilde_only = "# Task\n\n~~~\n<!-- SECTION:QUESTIONS:BEGIN -->\n<!-- SECTION:QUESTIONS:END -->\n~~~\n";
        assert!(
            parse_questions(tilde_only).expect("parse").is_empty(),
            "markers inside a tilde fence must not open a section"
        );
        let parsed = parse_questions(&body_with_real_section()).expect("parse");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].index, 1);
        assert_eq!(parsed[0].body, "Body?");
    }

    #[test]
    fn answering_preserves_bytes_outside_the_section_crlf() {
        let crlf = body_with_real_section().replace('\n', "\r\n");
        let mut questions = parse_questions(&crlf).expect("parse");
        assert_eq!(questions.len(), 1);
        questions[0].answer = Some(TaskQuestionMessage {
            body: "Yes.".to_string(),
            created_date: "2026-01-02".to_string(),
            author: Some("Beto".to_string()),
        });
        let output = write_questions(&crlf, &questions).expect("write");

        let real_begin = crlf.rfind(QUESTIONS_BEGIN).expect("real begin");
        let prefix_end = real_begin + QUESTIONS_BEGIN.len() + 2;
        let suffix_start = crlf.rfind(QUESTIONS_END).expect("real end");
        assert_eq!(&output[..prefix_end], &crlf[..prefix_end]);
        assert_eq!(
            &output[output.len() - (crlf.len() - suffix_start)..],
            &crlf[suffix_start..]
        );
        assert!(output.contains("```\r\n<!-- SECTION:QUESTIONS:BEGIN -->\r\n"));
        assert!(output.contains("### Q99\r\n"));
        let reparsed = parse_questions(&output).expect("reparse");
        assert_eq!(reparsed.len(), 1);
        assert_eq!(reparsed[0].answer.as_ref().expect("answer").body, "Yes.");
    }

    #[test]
    fn unclosed_fence_prepends_section_instead_of_appending() {
        let body = "# Task\n\n```\nopen code\n";
        let questions = vec![TaskQuestion {
            index: 1,
            body: "Body?".to_string(),
            created_date: "2026-01-01".to_string(),
            author: Some("Ana".to_string()),
            answer: None,
            decision_id: None,
            pending_decision_id: None,
            promotion_id: None,
        }];
        let output = write_questions(body, &questions).expect("write");
        assert!(output.starts_with(QUESTIONS_HEADING));
        assert!(output.ends_with(body));
        assert_eq!(parse_questions(&output).expect("reparse").len(), 1);
    }
}
