//! Reading side of the configuration: decoding a file's text into
//! the typed [`super::BacklogConfig`] with load-time defaults
//! applied. List-valued keys are validated strictly through the
//! constructors in [`super::validation`]; unknown keys and comments
//! are accepted and ignored here (serialization keeps them).

use std::collections::BTreeSet;
use std::path::Path;

use super::validation::{invalid_list, invalid_yaml};
use super::{BacklogConfig, ConfigDocument, ConfigError, ConfigNumber, DEFAULT_STATUSES};

pub(super) fn canonical_key(key: &str) -> String {
    match key {
        "filesystemOnly" => "filesystem_only".to_string(),
        "on_status_change" => "onStatusChange".to_string(),
        "backlogDirectory" => "backlog_directory".to_string(),
        other => other.to_string(),
    }
}

pub(super) fn decode_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[trimmed.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

/// Splits a YAML scalar/flow value from a trailing inline comment.
pub(super) fn split_inline_comment(raw: &str) -> (String, Option<String>) {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut prev_ws = true;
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
            prev_ws = false;
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                prev_ws = false;
            }
            '#' if prev_ws => {
                let value = raw[..index].trim_end().to_string();
                let comment = raw[index..].trim_end().to_string();
                return (value, Some(comment));
            }
            _ => {
                prev_ws = ch.is_whitespace();
            }
        }
    }
    (raw.trim_end().to_string(), None)
}

fn decode_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[trimmed.len() - 1];
        if first == b'\'' && last == b'\'' {
            return trimmed[1..trimmed.len() - 1].replace("''", "'");
        }
        if first == b'"' && last == b'"' {
            if let Ok(value) = serde_json::from_str::<String>(trimmed) {
                return value;
            }
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

fn parse_flow_list(body: &str) -> Result<Vec<String>, &'static str> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in body.chars() {
        if let Some(active) = quote {
            current.push(ch);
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
            '"' | '\'' => {
                quote = Some(ch);
                current.push(ch);
            }
            ',' => {
                let item = decode_scalar(&current);
                if !item.is_empty() || !current.trim().is_empty() {
                    items.push(item);
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if quote.is_some() {
        return Err("YAML Parse error: Unexpected EOF");
    }
    let item = decode_scalar(&current);
    if !item.is_empty() || !current.trim().is_empty() {
        items.push(item);
    }
    Ok(items)
}

fn is_list_key(key: &str) -> bool {
    matches!(
        key,
        "statuses"
            | "decision_statuses"
            | "labels"
            | "types"
            | "priorities"
            | "projects"
            | "default_assignee"
            | "definition_of_done"
    )
}

/// Parses a configuration file into a typed configuration.
///
/// List-valued keys are validated strictly: a scalar where a list is expected
/// returns ConfigError::InvalidList rather than silently falling back to a
/// default. Unknown keys and comments are accepted and ignored by the parser;
/// serialization keeps them in place.
pub fn parse_config(content: &str, path: &Path) -> Result<ConfigDocument, ConfigError> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let lines: Vec<&str> = content
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut config = BacklogConfig {
        statuses: DEFAULT_STATUSES.iter().map(|s| (*s).to_string()).collect(),
        labels: Vec::new(),
        date_format: "yyyy-mm-dd".to_string(),
        ..BacklogConfig::default()
    };
    let mut present = BTreeSet::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            index += 1;
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent > 0 {
            index += 1;
            continue;
        }
        let Some(colon) = line.find(':') else {
            index += 1;
            continue;
        };
        let raw_key = line[..colon].trim();
        let key = canonical_key(&decode_key(raw_key));
        let raw_rest = line[colon + 1..].trim_start();
        let (value_part, _comment) = split_inline_comment(raw_rest);
        if is_list_key(&key) {
            let value_trimmed = value_part.trim();
            let parsed_list;
            if value_trimmed.starts_with('[') {
                let mut combined = value_trimmed.to_string();
                let mut closed = value_trimmed.ends_with(']');
                let mut lookahead = index + 1;
                while !closed && lookahead < lines.len() {
                    let next_line = lines[lookahead];
                    let next_indent = next_line.len() - next_line.trim_start().len();
                    let (segment, _) = split_inline_comment(next_line.trim());
                    let segment_trimmed = segment.trim();
                    let is_blank_or_comment = segment_trimmed.is_empty();
                    if next_indent == 0 && !is_blank_or_comment && !segment_trimmed.starts_with(']')
                    {
                        break;
                    }
                    combined.push_str(segment_trimmed);
                    if segment_trimmed.ends_with(']') {
                        closed = true;
                        index = lookahead;
                        break;
                    }
                    lookahead += 1;
                }
                if !closed {
                    return Err(invalid_yaml(
                        path,
                        &key,
                        "YAML Parse error: Unexpected token",
                    ));
                }
                let open = combined.find('[').unwrap_or(0);
                let close = combined.rfind(']').unwrap_or(combined.len());
                if close <= open {
                    return Err(invalid_yaml(
                        path,
                        &key,
                        "YAML Parse error: Unexpected token",
                    ));
                }
                parsed_list = parse_flow_list(&combined[open + 1..close])
                    .map_err(|detail| invalid_yaml(path, &key, detail))?;
            } else if !value_trimmed.is_empty() {
                let detail = if value_trimmed.starts_with('{') {
                    "expected a list, got a mapping"
                } else {
                    "expected a list, got a scalar"
                };
                return Err(invalid_list(path, &key, detail));
            } else {
                let mut items = Vec::new();
                let mut lookahead = index + 1;
                while lookahead < lines.len() {
                    let candidate = lines[lookahead];
                    let candidate_trimmed = candidate.trim();
                    if candidate_trimmed.is_empty() || candidate_trimmed.starts_with('#') {
                        lookahead += 1;
                        continue;
                    }
                    let candidate_indent = candidate.len() - candidate.trim_start().len();
                    if candidate_indent == 0 {
                        break;
                    }
                    if let Some(item) = candidate_trimmed.strip_prefix('-') {
                        let (item_value, _) = split_inline_comment(item);
                        items.push(decode_scalar(&item_value));
                        index = lookahead;
                        lookahead += 1;
                    } else {
                        break;
                    }
                }
                parsed_list = items;
            }
            present.insert(key.clone());
            match key.as_str() {
                "statuses" => {
                    if !parsed_list.is_empty() || value_trimmed == "[]" {
                        config.statuses = parsed_list;
                    }
                }
                "decision_statuses" => config.decision_statuses = Some(parsed_list),
                "labels" => config.labels = parsed_list,
                "types" => config.task_types = Some(parsed_list),
                "priorities" => config.priorities = Some(parsed_list),
                "projects" => config.projects = Some(parsed_list),
                "default_assignee" => config.default_assignee = Some(parsed_list),
                "definition_of_done" => config.definition_of_done = Some(parsed_list),
                _ => {}
            }
            index += 1;
            continue;
        }
        let scalar = decode_scalar(&value_part);
        present.insert(key.clone());
        match key.as_str() {
            "project_name" => config.project_name = scalar.clone(),
            "default_reporter" => config.default_reporter = Some(scalar.clone()),
            "default_status" => config.default_status = Some(scalar.clone()),
            "date_format" => config.date_format = scalar.clone(),
            "max_column_width" => {
                config.max_column_width = Some(ConfigNumber::parse_decimal_prefix(&scalar));
            }
            "default_editor" => config.default_editor = Some(scalar.clone()),
            "auto_open_browser" => {
                config.auto_open_browser = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "hide_empty_columns" => {
                config.hide_empty_columns = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "default_port" => {
                config.default_port = Some(ConfigNumber::parse_decimal_prefix(&scalar));
            }
            "remote_operations" => {
                config.remote_operations = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "auto_commit" => config.auto_commit = Some(scalar.eq_ignore_ascii_case("true")),
            "filesystem_only" => config.filesystem_only = Some(scalar.eq_ignore_ascii_case("true")),
            "zero_padded_ids" => {
                config.zero_padded_ids = Some(ConfigNumber::parse_decimal_prefix(&scalar));
            }
            "bypass_git_hooks" => {
                config.bypass_git_hooks = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "check_active_branches" => {
                config.check_active_branches = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "active_branch_days" => {
                config.active_branch_days = Some(ConfigNumber::parse_decimal_prefix(&scalar));
            }
            "onStatusChange" => config.on_status_change = Some(scalar.clone()),
            "task_prefix" => config.task_prefix = Some(scalar.clone()),
            "backlog_directory" => config.backlog_directory = Some(scalar.clone()),
            _ => {}
        }
        if key == "browser_hostname" {
            let hostname =
                crate::browser_host::normalize_browser_hostname(&scalar).map_err(|()| {
                    ConfigError::InvalidBrowserHostname {
                        path: path.display().to_string(),
                    }
                })?;
            config.browser_hostname = Some(hostname);
        }
        index += 1;
    }
    Ok(ConfigDocument {
        config,
        present_keys: present,
    })
}
