//! Preserving serialization and plain-file rewriting.

use super::parse::{header_fields, markdown_header, parse_frontmatter};
use super::{Document, DocumentError, DOCUMENT_ALWAYS_SERIALIZED, DOCUMENT_OWNED_KEYS};
use crate::locks::ContentRecordLockGuard;
use crate::mutate::{
    collect_unknown_frontmatter_with, preserved_merge_conflict_with,
    validate_merged_owned_fields_with, validate_owned_yaml_fields_with,
    validate_preserved_yaml_with, yaml_list, yaml_scalar,
};

pub(super) fn validate_document_frontmatter(
    guard: Option<&ContentRecordLockGuard>,
    existing: &Document,
    updated: &Document,
    original_source: &str,
) -> Result<(), DocumentError> {
    if let Some(guard) = guard {
        guard.ensure_owned()?;
    }
    let Some(header) = markdown_header(original_source)? else {
        return Ok(());
    };
    let eol = if original_source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let unknown = collect_unknown_frontmatter_with(header.fields, eol, &DOCUMENT_OWNED_KEYS);
    validate_owned_yaml_fields_with(&existing.id, header.fields, &DOCUMENT_OWNED_KEYS)?;
    validate_merged_owned_fields_with(
        &existing.id,
        header.fields,
        &unknown,
        &DOCUMENT_OWNED_KEYS,
        &DOCUMENT_ALWAYS_SERIALIZED,
    )?;
    let mut changed_keys = Vec::new();
    if existing.title != updated.title {
        changed_keys.push("title".to_string());
    }
    if existing.doc_type != updated.doc_type {
        changed_keys.push("type".to_string());
    }
    if existing.tags != updated.tags {
        changed_keys.push("tags".to_string());
    }
    if existing.updated_date != updated.updated_date {
        changed_keys.push("updated_date".to_string());
    }
    if existing.created_date != updated.created_date {
        changed_keys.push("created_date".to_string());
    }
    if existing.id != updated.id {
        changed_keys.push("id".to_string());
    }
    validate_preserved_yaml_with(&existing.id, &unknown, &changed_keys, &DOCUMENT_OWNED_KEYS)?;
    if let Some(key) = preserved_merge_conflict_with(&unknown, &changed_keys, &DOCUMENT_OWNED_KEYS)
    {
        return Err(DocumentError::Validation(format!(
            "Cannot save {}: a preserved YAML reference prevents applying the requested change to \"{key}\". Edit the reference or its anchor in the file, then try again.",
            existing.id
        )));
    }
    Ok(())
}

/// Serializes a managed document header and body.
pub(super) fn serialize_document(document: &Document, unknown: &str) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", yaml_scalar(&document.id)));
    out.push_str(&format!("title: {}\n", yaml_scalar(&document.title)));
    out.push_str(&format!("type: {}\n", yaml_scalar(&document.doc_type)));
    out.push_str(&format!(
        "created_date: {}\n",
        yaml_scalar(&document.created_date)
    ));
    if let Some(updated) = document
        .updated_date
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("updated_date: {}\n", yaml_scalar(updated)));
    }
    if !document.tags.is_empty() {
        out.push_str(&yaml_list("tags", &document.tags, "\n"));
    }
    out.push_str(unknown);
    out.push_str("---\n");
    out.push_str(&document.raw_content);
    if document.raw_content.is_empty() || !document.raw_content.ends_with('\n') {
        out.push('\n');
    }
    out
}

pub(super) fn update_markdown_file(
    source: &str,
    current_title: &str,
    title: Option<&str>,
    content: Option<&str>,
) -> Result<String, DocumentError> {
    let header = markdown_header(source)?;
    let bom = if source.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let body = match content {
        Some(value) => value.to_string(),
        None => match &header {
            Some(header) => header.body.to_string(),
            None => source[bom.len()..].to_string(),
        },
    };
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut prefix = match &header {
        None => {
            let effective_title = title.unwrap_or(current_title);
            let header_line = format!(
                "---{newline}title: {}{newline}---{newline}",
                yaml_scalar(effective_title)
            );
            format!("{bom}{header_line}")
        }
        Some(header) if title.is_some() => {
            let updated = update_title_header(header.header, title.unwrap_or_default(), newline)?;
            format!("{bom}{updated}")
        }
        Some(header) => format!("{bom}{}", header.header),
    };
    if !body.is_empty() && !prefix.ends_with('\n') {
        prefix.push_str(newline);
    }
    Ok(format!("{prefix}{body}"))
}

fn update_title_header(header: &str, title: &str, newline: &str) -> Result<String, DocumentError> {
    let fields_start = header
        .find('\n')
        .map(|index| index + 1)
        .unwrap_or(header.len());
    let fields = header_fields(header);
    let parsed = parse_frontmatter(fields)?;
    if parsed.title.as_deref() == Some(title) {
        return Ok(header.to_string());
    }
    let quoted = serde_json::to_string(title).unwrap_or_else(|_| format!("\"{title}\""));
    if let Some((line_start, line_end, value_start, value_end, indent)) =
        find_title_field_span(header, fields_start)
    {
        let mut out = String::new();
        out.push_str(&header[..line_start + value_start]);
        out.push_str(&quoted);
        out.push_str(&header[line_start + value_end..]);
        let _ = (line_end, indent);
        return Ok(out);
    }
    let closing_line_start = closing_delimiter_line_start(header).unwrap_or(header.len());
    let indent = root_indent(fields);
    let mut out = String::new();
    out.push_str(&header[..closing_line_start]);
    if !out.ends_with('\n') {
        out.push_str(newline);
    }
    out.push_str(&indent);
    out.push_str("title: ");
    out.push_str(&quoted);
    out.push_str(newline);
    out.push_str(&header[closing_line_start..]);
    Ok(out)
}

fn find_title_field_span(
    header: &str,
    fields_start: usize,
) -> Option<(usize, usize, usize, usize, String)> {
    let mut cursor = fields_start;
    while cursor < header.len() {
        let line_end_rel = header[cursor..].find('\n').unwrap_or(header.len() - cursor);
        let line_end = cursor + line_end_rel;
        let line = &header[cursor..line_end];
        let raw = line.trim_end_matches('\r');
        let indent_len = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        let trimmed = &raw[indent_len..];
        if trimmed.starts_with("title:") {
            let after_colon = &raw[indent_len + "title:".len()..];
            let value_rel = after_colon.len() - after_colon.trim_start().len();
            let value_start = cursor + indent_len + "title:".len() + value_rel;
            let rest = &raw[value_start - cursor..];
            let value_len = scalar_token_len(rest);
            let value_end = value_start + value_len;
            return Some((
                cursor,
                line_end,
                value_start - cursor,
                value_end - cursor,
                raw[..indent_len].to_string(),
            ));
        }
        if line_end == header.len() {
            break;
        }
        cursor = line_end + 1;
    }
    None
}

fn scalar_token_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return 0;
    }
    if bytes[0] == b'"' || bytes[0] == b'\'' {
        let quote = bytes[0];
        let mut index = 1;
        while index < bytes.len() {
            if bytes[index] == quote {
                if quote == b'\'' && index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                    index += 2;
                    continue;
                }
                if quote == b'"' && index > 0 && bytes[index - 1] == b'\\' {
                    index += 1;
                    continue;
                }
                let mut end = index + 1;
                while end < bytes.len() && (bytes[end] == b' ' || bytes[end] == b'\t') {
                    end += 1;
                }
                return end.min(text.len());
            }
            index += 1;
        }
    }
    let mut index = 0;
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
                    quote = None;
                }
            }
            _ => {
                if byte == b'"' || byte == b'\'' {
                    quote = Some(byte);
                } else if byte == b'#'
                    && index > 0
                    && (bytes[index - 1] == b' ' || bytes[index - 1] == b'\t')
                {
                    break;
                } else if byte == b'\r' || byte == b'\n' {
                    break;
                }
            }
        }
        index += 1;
    }
    text[..index.min(text.len())].trim_end().len()
}

fn closing_delimiter_line_start(header: &str) -> Option<usize> {
    let trimmed_end = header.trim_end_matches(['\n', '\r']);
    trimmed_end.rfind('\n').map(|index| index + 1)
}

fn root_indent(fields: &str) -> String {
    let mut base: Option<usize> = None;
    for line in fields.split('\n') {
        let raw = line.trim_end_matches('\r');
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        base = Some(match base {
            Some(current) => current.min(indent),
            None => indent,
        });
    }
    let width = base.unwrap_or(0);
    fields
        .split('\n')
        .find_map(|line| {
            let raw = line.trim_end_matches('\r');
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                None
            } else {
                let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
                if indent == width {
                    Some(raw[..width].to_string())
                } else {
                    None
                }
            }
        })
        .unwrap_or_default()
}
