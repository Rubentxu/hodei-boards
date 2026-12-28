//! Frontmatter and Markdown reading into document records.

use super::{Document, DocumentError, DocumentKind, DOCUMENT_TYPE_VALUES};

pub(super) fn normalize_document_type(value: Option<&str>) -> Result<Option<&str>, DocumentError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if DOCUMENT_TYPE_VALUES.contains(&value) {
        Ok(Some(value))
    } else {
        Err(DocumentError::Validation(format!(
            "Document type must be one of: {}.",
            DOCUMENT_TYPE_VALUES.join(", ")
        )))
    }
}

pub(super) fn normalize_string_list(values: Option<&[String]>) -> Option<Vec<String>> {
    let values = values?;
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let trimmed = value.trim().to_string();
        if !trimmed.is_empty() && !out.contains(&trimmed) {
            out.push(trimmed);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

pub(super) struct HeaderSpan<'a> {
    pub(super) header: &'a str,
    pub(super) fields: &'a str,
    pub(super) body: &'a str,
}

pub(super) fn markdown_header(source: &str) -> Result<Option<HeaderSpan<'_>>, DocumentError> {
    let bom = if source.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let rest = &source[bom.len()..];
    let Some(first_line_end) = rest.find('\n') else {
        return Ok(None);
    };
    let first_line = rest[..first_line_end].trim_end_matches('\r');
    let Some(after_dashes) = first_line.strip_prefix("---") else {
        return Ok(None);
    };
    if after_dashes.starts_with('-') {
        return Ok(None);
    }
    let label = after_dashes.trim();
    let labeled = if label.is_empty() {
        false
    } else if label.eq_ignore_ascii_case("yaml") || label.eq_ignore_ascii_case("yml") {
        true
    } else {
        return Err(DocumentError::Validation(
            "Markdown frontmatter must use YAML. Use a plain --- opening line and YAML fields."
                .to_string(),
        ));
    };
    let opening_end = first_line_end + 1;
    let mut cursor = opening_end;
    while cursor <= rest.len() {
        let next_end = rest[cursor..].find('\n').map(|index| cursor + index);
        let line_end = next_end.unwrap_or(rest.len());
        let line = rest[cursor..line_end].trim_end_matches('\r');
        let candidate = line.trim_end_matches([' ', '\t']);
        let is_closing = candidate.strip_prefix("---").is_some_and(|tail| {
            tail.is_empty() || (tail.starts_with([' ', '\t']) && tail.trim_start().starts_with('#'))
        });
        if is_closing {
            let body_start = next_end.map(|index| index + 1).unwrap_or(rest.len());
            let fields = &rest[opening_end..cursor];
            if !labeled && !fields_root_is_mapping(fields) {
                return Ok(None);
            }
            return Ok(Some(HeaderSpan {
                header: &rest[..body_start],
                fields,
                body: &rest[body_start..],
            }));
        }
        match next_end {
            Some(index) => cursor = index + 1,
            None => break,
        }
    }
    Ok(None)
}

pub(super) fn header_fields(header: &str) -> &str {
    let Some(open_end) = header.find('\n').map(|index| index + 1) else {
        return "";
    };
    let trimmed_end = header.trim_end_matches(['\n', '\r']);
    let Some(close_start) = trimmed_end.rfind('\n').map(|index| index + 1) else {
        return "";
    };
    if close_start <= open_end {
        return "";
    }
    &header[open_end..close_start]
}

fn fields_root_is_mapping(fields: &str) -> bool {
    if fields.trim().is_empty() {
        return true;
    }
    let mut meaningful: Vec<(&str, usize)> = Vec::new();
    for line in fields.split('\n') {
        let raw = line.trim_end_matches('\r');
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        meaningful.push((trimmed, indent));
    }
    if meaningful.is_empty() {
        return true;
    }
    if meaningful[0].0.starts_with('{') {
        return true;
    }
    let base = meaningful
        .iter()
        .map(|(_, indent)| *indent)
        .min()
        .unwrap_or(0);
    for (trimmed, indent) in meaningful {
        if indent != base {
            continue;
        }
        if trimmed.starts_with('?') || trimmed.starts_with(':') {
            continue;
        }
        let Some(_) = mapping_key_end(trimmed) else {
            return false;
        };
    }
    true
}

fn mapping_key_end(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut index = 0;
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(b'"') => {
                if byte == b'\\' {
                    index += 2;
                    continue;
                }
                if byte == b'"' {
                    quote = None;
                }
            }
            Some(b'\'') => {
                if byte == b'\'' {
                    if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                        index += 2;
                        continue;
                    }
                    quote = None;
                }
            }
            _ => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth -= 1,
                b':' if depth == 0 => {
                    let next = bytes.get(index + 1).copied();
                    if next.is_none() || matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n')) {
                        return Some(index);
                    }
                }
                _ => {}
            },
        }
        index += 1;
    }
    None
}

#[derive(Default)]
pub(super) struct ParsedFrontmatter {
    pub(super) has_id: bool,
    pub(super) id: String,
    pub(super) title: Option<String>,
    pub(super) doc_type: Option<String>,
    pub(super) created_date: Option<String>,
    pub(super) updated_date: Option<String>,
    pub(super) tags: Option<Vec<String>>,
}

pub(super) fn parse_frontmatter(fields: &str) -> Result<ParsedFrontmatter, DocumentError> {
    let mut parsed = ParsedFrontmatter::default();
    let meaningful: Vec<&str> = fields
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        })
        .collect();
    if meaningful.is_empty() {
        return Ok(parsed);
    }
    if meaningful[0].trim().starts_with('{') {
        parse_flow_root(fields.trim(), &mut parsed)?;
        return Ok(parsed);
    }
    let base = meaningful
        .iter()
        .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    let lines: Vec<&str> = fields.split('\n').collect();
    let mut index = 0usize;
    while index < lines.len() {
        let raw = lines[index].trim_end_matches('\r');
        let trimmed = raw.trim();
        let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        if trimmed.is_empty() || trimmed.starts_with('#') || indent != base {
            index += 1;
            continue;
        }
        let Some(colon) = mapping_key_end(trimmed) else {
            index += 1;
            continue;
        };
        let raw_key = trimmed[..colon].trim();
        let key = decode_yaml_key(raw_key);
        let remainder = &trimmed[colon + 1..];
        let mut continuation: Vec<&str> = Vec::new();
        let mut next = index + 1;
        while next < lines.len() {
            let candidate = lines[next].trim_end_matches('\r');
            let candidate_trimmed = candidate.trim();
            let candidate_indent =
                candidate.len() - candidate.trim_start_matches([' ', '\t']).len();
            if candidate_trimmed.is_empty() {
                continuation.push(candidate);
                next += 1;
                continue;
            }
            if candidate_indent > base {
                continuation.push(candidate);
                next += 1;
                continue;
            }
            break;
        }
        match key.as_str() {
            "id" => {
                parsed.has_id = true;
                parsed.id = decode_scalar_value(remainder)?.unwrap_or_default();
            }
            "title" => {
                let value = decode_scalar_value(remainder)?;
                parsed.title = value.filter(|value| !value.is_empty());
            }
            "type" => {
                parsed.doc_type = decode_scalar_value(remainder)?;
            }
            "created_date" => {
                parsed.created_date = decode_scalar_value(remainder)?;
            }
            "updated_date" => {
                parsed.updated_date =
                    decode_scalar_value(remainder)?.filter(|value| !value.is_empty());
            }
            "tags" => {
                parsed.tags = parse_tags_value(remainder, &continuation)?;
            }
            _ => {}
        }
        index = next;
    }
    Ok(parsed)
}

fn parse_flow_root(fields: &str, parsed: &mut ParsedFrontmatter) -> Result<(), DocumentError> {
    let trimmed = fields.trim();
    let body = trimmed
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .unwrap_or("");
    for pair in split_flow_items(body) {
        let Some(colon) = mapping_key_end(pair.trim()) else {
            continue;
        };
        let trimmed_pair = pair.trim();
        let key = decode_yaml_key(trimmed_pair[..colon].trim());
        let remainder = &trimmed_pair[colon + 1..];
        match key.as_str() {
            "id" => {
                parsed.has_id = true;
                parsed.id = decode_scalar_value(remainder)?.unwrap_or_default();
            }
            "title" => {
                parsed.title = decode_scalar_value(remainder)?.filter(|value| !value.is_empty())
            }
            "type" => parsed.doc_type = decode_scalar_value(remainder)?,
            "created_date" => parsed.created_date = decode_scalar_value(remainder)?,
            "updated_date" => {
                parsed.updated_date =
                    decode_scalar_value(remainder)?.filter(|value| !value.is_empty())
            }
            "tags" => parsed.tags = parse_tags_value(remainder, &[])?,
            _ => {}
        }
    }
    Ok(())
}

fn split_flow_items(body: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let bytes = body.as_bytes();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(b'"') => {
                if byte == b'\\' {
                    index += 2;
                    continue;
                }
                if byte == b'"' {
                    quote = None;
                }
            }
            Some(b'\'') => {
                if byte == b'\'' {
                    if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                        index += 2;
                        continue;
                    }
                    quote = None;
                }
            }
            _ => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth -= 1,
                b',' if depth == 0 => {
                    items.push(&body[start..index]);
                    start = index + 1;
                }
                _ => {}
            },
        }
        index += 1;
    }
    if start <= body.len() {
        items.push(&body[start..]);
    }
    items
}

fn parse_tags_value(
    remainder: &str,
    continuation: &[&str],
) -> Result<Option<Vec<String>>, DocumentError> {
    let trimmed = strip_yaml_comment(remainder).trim().to_string();
    if trimmed.is_empty() {
        let mut tags = Vec::new();
        for line in continuation {
            let candidate = line.trim();
            if candidate.is_empty() || candidate.starts_with('#') {
                continue;
            }
            if let Some(rest) = candidate.strip_prefix('-') {
                let value = decode_yaml_scalar(rest.trim());
                if !value.is_empty() {
                    tags.push(value);
                }
            }
        }
        return Ok(if tags.is_empty() { None } else { Some(tags) });
    }
    if trimmed == "[]" {
        return Ok(None);
    }
    if let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    {
        let mut tags = Vec::new();
        for item in split_flow_items(inner) {
            let value = decode_yaml_scalar(item.trim());
            if !value.is_empty() {
                tags.push(value);
            }
        }
        return Ok(if tags.is_empty() { None } else { Some(tags) });
    }
    let value = decode_yaml_scalar(&trimmed);
    Ok(if value.is_empty() {
        None
    } else {
        Some(vec![value])
    })
}

fn decode_scalar_value(remainder: &str) -> Result<Option<String>, DocumentError> {
    let trimmed = remainder.trim_start();
    if trimmed.starts_with('|') || trimmed.starts_with('>') {
        return Ok(Some(String::new()));
    }
    let stripped = strip_yaml_comment(trimmed).trim();
    if stripped.is_empty() {
        return Ok(None);
    }
    Ok(Some(decode_yaml_scalar(stripped)))
}

fn strip_yaml_comment(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(b'"') => {
                if byte == b'\\' {
                    index += 2;
                    continue;
                }
                if byte == b'"' {
                    quote = None;
                }
            }
            Some(b'\'') => {
                if byte == b'\'' {
                    if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                        index += 2;
                        continue;
                    }
                    quote = None;
                }
            }
            _ => {
                if byte == b'"' || byte == b'\'' {
                    quote = Some(byte);
                } else if byte == b'#' && (index == 0 || matches!(bytes[index - 1], b' ' | b'\t')) {
                    return text[..index].trim_end();
                }
            }
        }
        index += 1;
    }
    text
}

fn decode_yaml_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        return trimmed[1..trimmed.len() - 1].replace("''", "'");
    }
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        if let Ok(value) = serde_json::from_str::<String>(trimmed) {
            return value;
        }
    }
    trimmed.to_string()
}

fn decode_yaml_scalar(raw: &str) -> String {
    let mut trimmed = raw.trim().to_string();
    loop {
        if trimmed.starts_with('&') || trimmed.starts_with('!') {
            if let Some(space) = trimmed.find(' ') {
                trimmed = trimmed[space + 1..].trim_start().to_string();
                continue;
            }
        }
        break;
    }
    if trimmed.starts_with('\'') {
        let inner = &trimmed[1..];
        if let Some(end) = find_single_quote_end(inner) {
            return inner[..end].replace("''", "'");
        }
        return inner.trim_end_matches('\'').replace("''", "'");
    }
    if trimmed.starts_with('"') {
        let inner = &trimmed[1..];
        if let Some(end) = find_double_quote_end(inner) {
            let token = &trimmed[..end + 2];
            if let Ok(value) = serde_json::from_str::<String>(token) {
                return value;
            }
            return inner[..end].to_string();
        }
        return inner.trim_end_matches('"').to_string();
    }
    trimmed.trim_end().to_string()
}

fn find_single_quote_end(inner: &str) -> Option<usize> {
    let bytes = inner.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\'' {
            if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                index += 2;
                continue;
            }
            return Some(index);
        }
        index += 1;
    }
    None
}

fn find_double_quote_end(inner: &str) -> Option<usize> {
    let bytes = inner.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index] == b'"' {
            return Some(index);
        }
        index += 1;
    }
    None
}

pub(super) fn parse_document(source: &str, path: Option<&str>) -> Result<Document, DocumentError> {
    let header = markdown_header(source)?;
    if let Some(header) = header.as_ref() {
        let frontmatter = parse_frontmatter(header.fields)?;
        if path.is_some() && !frontmatter.has_id {
            let title = frontmatter
                .title
                .clone()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| read_markdown_file_title(header.body, path.unwrap()));
            return Ok(Document {
                kind: DocumentKind::File,
                id: String::new(),
                path: path.unwrap().to_string(),
                title,
                doc_type: "other".to_string(),
                created_date: String::new(),
                updated_date: None,
                tags: Vec::new(),
                raw_content: header.body.to_string(),
                archived: false,
            });
        }
        return Ok(Document {
            kind: DocumentKind::Managed,
            id: frontmatter.id,
            path: path.unwrap_or("").to_string(),
            title: frontmatter.title.unwrap_or_default(),
            doc_type: frontmatter.doc_type.unwrap_or_else(|| "other".to_string()),
            created_date: normalize_date(frontmatter.created_date.as_deref()),
            updated_date: frontmatter
                .updated_date
                .map(|value| normalize_date(Some(&value)))
                .filter(|value| !value.is_empty()),
            tags: frontmatter.tags.unwrap_or_default(),
            raw_content: header.body.trim().to_string(),
            archived: false,
        });
    }
    if let Some(path) = path {
        let body = source.strip_prefix('\u{feff}').unwrap_or(source);
        let title = read_markdown_file_title(body, path);
        return Ok(Document {
            kind: DocumentKind::File,
            id: String::new(),
            path: path.to_string(),
            title,
            doc_type: "other".to_string(),
            created_date: String::new(),
            updated_date: None,
            tags: Vec::new(),
            raw_content: body.to_string(),
            archived: false,
        });
    }
    Ok(Document {
        kind: DocumentKind::Managed,
        id: String::new(),
        path: String::new(),
        title: String::new(),
        doc_type: "other".to_string(),
        created_date: String::new(),
        updated_date: None,
        tags: Vec::new(),
        raw_content: source.trim().to_string(),
        archived: false,
    })
}

fn normalize_date(value: Option<&str>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    let trimmed = value.trim().trim_matches(['\'', '"']);
    if trimmed.is_empty() {
        return String::new();
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return trimmed.to_string();
    }
    for (pattern, separator) in [(8usize, b'-'), (8, b'/'), (8, b'.')] {
        let _ = pattern;
        if bytes.len() == 8
            && bytes[2] == separator
            && bytes[5] == separator
            && bytes[0..2].iter().all(u8::is_ascii_digit)
            && bytes[3..5].iter().all(u8::is_ascii_digit)
            && bytes[6..8].iter().all(u8::is_ascii_digit)
        {
            let day = &trimmed[0..2];
            let month = &trimmed[3..5];
            let year = &trimmed[6..8];
            return format!("20{year}-{month}-{day}");
        }
    }
    trimmed.to_string()
}

fn read_markdown_file_title(body: &str, path: &str) -> String {
    if let Some(heading) = first_h1(body) {
        if !heading.is_empty() {
            return heading;
        }
    }
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let stem =
        if file_name.len() >= 3 && file_name[file_name.len() - 3..].eq_ignore_ascii_case(".md") {
            &file_name[..file_name.len() - 3]
        } else {
            file_name
        };
    if !stem.is_empty() {
        stem.to_string()
    } else {
        file_name.to_string()
    }
}

fn first_h1(body: &str) -> Option<String> {
    let mut fenced = false;
    let mut fence_marker = String::new();
    for line in body.lines() {
        let trimmed_start = line.trim_start();
        if trimmed_start.starts_with("```") || trimmed_start.starts_with("~~~") {
            let marker = if trimmed_start.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            if !fenced {
                fenced = true;
                fence_marker = marker.to_string();
            } else if marker == fence_marker.as_str() {
                fenced = false;
            }
            continue;
        }
        if fenced {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent > 3 {
            continue;
        }
        let rest = &line[indent..];
        let hashes = rest.chars().take_while(|ch| *ch == '#').count();
        if hashes != 1 {
            continue;
        }
        let after = &rest[1..];
        if !(after.is_empty() || after.starts_with(' ') || after.starts_with('\t')) {
            continue;
        }
        let mut text = after.trim().to_string();
        if text.ends_with('#') {
            let without = text.trim_end_matches('#');
            if without.is_empty() || without.ends_with(' ') || without.ends_with('\t') {
                text = without.trim_end().to_string();
            }
        }
        return Some(text);
    }
    None
}
