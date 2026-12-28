//! Section and checklist extraction helpers for task bodies (HDB-153).
//! Kept verbatim from the pre-split `task.rs`; live section parsing
//! currently delegates to `crate::structured`, so these helpers stay
//! as the local extraction seam without callers.

use super::ChecklistItem;

fn extract_marked_or_section(body: &str, title: &str, marker: &str) -> Option<String> {
    let lines: Vec<&str> = body.split('\n').collect();
    let mut section_lines: Vec<&str> = Vec::new();
    let mut in_section = false;
    for line in &lines {
        if let Some(rest) = line.strip_prefix("## ") {
            let heading = rest.trim();
            if in_section {
                break;
            }
            if heading == title {
                in_section = true;
                continue;
            }
        } else if line.starts_with("# ") && in_section {
            break;
        }
        if in_section {
            section_lines.push(line);
        }
    }
    if !in_section {
        return None;
    }
    let begin = format!("<!-- SECTION:{marker}:BEGIN -->");
    let end = format!("<!-- SECTION:{marker}:END -->");
    let begin_index = section_lines.iter().position(|line| line.trim() == begin);
    if let Some(begin_index) = begin_index {
        let end_index = section_lines
            .iter()
            .skip(begin_index + 1)
            .position(|line| line.trim() == end)
            .map(|offset| begin_index + 1 + offset)
            .unwrap_or(section_lines.len());
        let content = section_lines[begin_index + 1..end_index].join("\n");
        let trimmed = content.trim();
        return Some(trimmed.to_string());
    }
    Some(section_lines.join("\n").trim().to_string())
}

fn extract_section_any(body: &str, titles: &[&str], marker: &str) -> Option<String> {
    for title in titles {
        if let Some(content) = extract_marked_or_section(body, title, marker) {
            return Some(content);
        }
    }
    None
}

fn strip_checklist_number(text: &str) -> &str {
    let Some(rest) = text.strip_prefix('#') else {
        return text;
    };
    let digits_len = rest.chars().take_while(char::is_ascii_digit).count();
    if digits_len == 0 {
        return text;
    }
    match rest[digits_len..].strip_prefix(' ') {
        Some(after) => after,
        None => text,
    }
}

fn parse_checklist_line(line: &str, marked: bool) -> Option<(bool, String)> {
    let (checked, rest) = if let Some(rest) = line.strip_prefix("- [ ] ") {
        (false, rest)
    } else if let Some(rest) = line.strip_prefix("- [x] ") {
        (true, rest)
    } else {
        return None;
    };
    let text = if marked {
        strip_checklist_number(rest)
    } else {
        rest
    };
    if text.is_empty() {
        return None;
    }
    Some((checked, text.to_string()))
}

fn parse_checklist(body: &str, titles: &[&str], marker: &str) -> Vec<ChecklistItem> {
    let begin = format!("<!-- {marker}:BEGIN -->");
    let end = format!("<!-- {marker}:END -->");
    let lines: Vec<&str> = body.split('\n').collect();
    let mut items = Vec::new();
    let mut line_index = 0usize;
    while line_index < lines.len() {
        let line = lines[line_index];
        let Some(rest) = line.strip_prefix("## ") else {
            line_index += 1;
            continue;
        };
        let heading = rest.trim();
        if !titles.iter().any(|title| *title == heading) {
            line_index += 1;
            continue;
        }
        let section_start = line_index + 1;
        let mut section_end = section_start;
        while section_end < lines.len() && !lines[section_end].starts_with("## ") {
            section_end += 1;
        }
        let section_lines = &lines[section_start..section_end];
        let mut bodies: Vec<Vec<&str>> = Vec::new();
        let mut cursor = 0usize;
        while cursor < section_lines.len() {
            if section_lines[cursor].trim() == begin {
                let mut close = cursor + 1;
                while close < section_lines.len() && section_lines[close].trim() != end {
                    close += 1;
                }
                if close < section_lines.len() {
                    bodies.push(section_lines[cursor + 1..close].to_vec());
                    cursor = close + 1;
                    continue;
                }
            }
            cursor += 1;
        }
        let marked = !bodies.is_empty();
        let parse_lines: Vec<&str> = if marked {
            bodies.into_iter().flatten().collect()
        } else {
            section_lines.to_vec()
        };
        for entry in parse_lines {
            let Some((checked, text)) = parse_checklist_line(entry, marked) else {
                continue;
            };
            items.push(ChecklistItem {
                index: items.len() as u32 + 1,
                text,
                checked,
            });
        }
        line_index = section_end;
    }
    items
}
