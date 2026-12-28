//! Writing side of the configuration: serializing a typed
//! configuration back to file text while preserving comments,
//! custom keys and ordering. Owned keys are updated in place or
//! appended in canonical order; owned keys with no configured
//! value are removed.

use super::parse::{canonical_key, decode_key, parse_config, split_inline_comment};
use super::{BacklogConfig, ConfigNumber};

#[derive(PartialEq)]
enum SerValue {
    Str(String),
    Single(String),
    Bool(bool),
    Int(i64),
    Nan,
    List(Vec<String>),
}

fn double_quoted(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("\"{}\"", value.replace('"', "\\\"")))
}

fn format_ser_value(value: &SerValue) -> String {
    match value {
        SerValue::Str(text) => double_quoted(text),
        SerValue::Single(text) => format!("'{}'", text.replace('\'', "''")),
        SerValue::Bool(flag) => flag.to_string(),
        SerValue::Int(number) => number.to_string(),
        SerValue::Nan => ".nan".to_string(),
        SerValue::List(items) => {
            let rendered: Vec<String> = items.iter().map(|item| double_quoted(item)).collect();
            format!("[{}]", rendered.join(", "))
        }
    }
}

fn owned_entries(
    config: &BacklogConfig,
    is_root_config: bool,
) -> Vec<(&'static str, Option<SerValue>)> {
    fn non_empty(value: &Option<String>) -> Option<String> {
        value.clone().filter(|text| !text.is_empty())
    }
    vec![
        (
            "project_name",
            Some(SerValue::Str(config.project_name.clone())),
        ),
        (
            "default_assignee",
            config
                .default_assignee
                .as_ref()
                .filter(|items| !items.is_empty())
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "default_reporter",
            non_empty(&config.default_reporter).map(SerValue::Str),
        ),
        (
            "default_status",
            non_empty(&config.default_status).map(SerValue::Str),
        ),
        ("statuses", Some(SerValue::List(config.statuses.clone()))),
        (
            "decision_statuses",
            config
                .decision_statuses
                .as_ref()
                .map(|items| SerValue::List(items.clone())),
        ),
        ("labels", Some(SerValue::List(config.labels.clone()))),
        ("milestones", None),
        (
            "types",
            config
                .task_types
                .as_ref()
                .filter(|items| !items.is_empty())
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "priorities",
            config
                .priorities
                .as_ref()
                .filter(|items| !items.is_empty())
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "projects",
            config
                .projects
                .as_ref()
                .filter(|items| !items.is_empty())
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "definition_of_done",
            config
                .definition_of_done
                .as_ref()
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "date_format",
            Some(SerValue::Str(config.date_format.clone())),
        ),
        (
            "max_column_width",
            match config.max_column_width {
                Some(ConfigNumber::Int(width)) if width != 0 => Some(SerValue::Int(width)),
                _ => None,
            },
        ),
        (
            "default_editor",
            non_empty(&config.default_editor).map(SerValue::Single),
        ),
        (
            "auto_open_browser",
            config.auto_open_browser.map(SerValue::Bool),
        ),
        (
            "hide_empty_columns",
            config.hide_empty_columns.map(SerValue::Bool),
        ),
        (
            "default_port",
            match config.default_port {
                Some(ConfigNumber::Int(port)) if port != 0 => Some(SerValue::Int(port)),
                _ => None,
            },
        ),
        (
            "browser_hostname",
            non_empty(&config.browser_hostname).map(SerValue::Str),
        ),
        (
            "remote_operations",
            config.remote_operations.map(SerValue::Bool),
        ),
        ("auto_commit", config.auto_commit.map(SerValue::Bool)),
        (
            "filesystem_only",
            config.filesystem_only.map(SerValue::Bool),
        ),
        (
            "zero_padded_ids",
            config.zero_padded_ids.map(|digits| match digits {
                ConfigNumber::Int(value) => SerValue::Int(value),
                ConfigNumber::NotANumber => SerValue::Nan,
            }),
        ),
        (
            "bypass_git_hooks",
            config.bypass_git_hooks.map(SerValue::Bool),
        ),
        (
            "check_active_branches",
            config.check_active_branches.map(SerValue::Bool),
        ),
        (
            "active_branch_days",
            config.active_branch_days.map(|days| match days {
                ConfigNumber::Int(value) => SerValue::Int(value),
                ConfigNumber::NotANumber => SerValue::Nan,
            }),
        ),
        (
            "onStatusChange",
            non_empty(&config.on_status_change).map(SerValue::Str),
        ),
        (
            "task_prefix",
            non_empty(&config.task_prefix).map(SerValue::Str),
        ),
        (
            "backlog_directory",
            if is_root_config {
                non_empty(&config.backlog_directory).map(SerValue::Str)
            } else {
                None
            },
        ),
    ]
}

fn root_key_of(line: &str) -> Option<String> {
    if line.starts_with(' ') || line.starts_with('\t') {
        return None;
    }
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let colon = line.find(':')?;
    Some(canonical_key(&decode_key(&line[..colon])))
}

fn serialize_line(key: &str, value: &SerValue, original_line: Option<&str>) -> String {
    let indent = original_line
        .map(|line| &line[..line.len() - line.trim_start().len()])
        .unwrap_or("");
    let comment = original_line.and_then(|line| {
        let colon = line.find(':')?;
        let rest = line[colon + 1..].trim_start();
        split_inline_comment(rest).1
    });
    let mut rendered = format!("{indent}{key}: {}", format_ser_value(value));
    if let Some(comment) = comment {
        rendered.push(' ');
        rendered.push_str(&comment);
    }
    rendered
}

/// Serializes a configuration while preserving unknown keys and comments.
///
/// Owned keys are updated in place or appended in Backlog.md's canonical
/// order. Owned keys with no configured value are removed. Unknown keys,
/// comments, blank lines and ordering are left untouched.
#[must_use]
pub fn serialize_config(
    config: &BacklogConfig,
    original: Option<&str>,
    is_root_config: bool,
) -> String {
    let raw_original = original.unwrap_or("");
    let original = raw_original
        .strip_prefix('\u{feff}')
        .unwrap_or(raw_original);
    let mut lines: Vec<String> = if original.is_empty() {
        Vec::new()
    } else {
        original
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
            .collect()
    };
    while matches!(lines.last(), Some(last) if last.is_empty()) {
        lines.pop();
    }

    // Trailing comment lines are document-level comments in the oracle's YAML
    // document. New owned keys are appended to the mapping before they print.
    let mut trailing_start = lines.len();
    while trailing_start > 0 {
        let candidate = lines[trailing_start - 1].trim();
        if candidate.is_empty() || candidate.starts_with('#') {
            trailing_start -= 1;
        } else {
            break;
        }
    }
    let trailing_comments: Vec<String> = lines[trailing_start..]
        .iter()
        .filter(|line| !line.trim().is_empty())
        .cloned()
        .collect();
    lines.truncate(trailing_start);
    while matches!(lines.last(), Some(last) if last.is_empty()) {
        lines.pop();
    }

    // Normalize legacy key aliases in place before owned-key updates.
    for line in &mut lines {
        let Some(colon) = line.find(':') else {
            continue;
        };
        if line[..colon].trim_start().starts_with(' ') {
            continue;
        }
        let raw_key = line[..colon].trim().to_string();
        let normalized = canonical_key(&decode_key(&raw_key));
        if normalized != raw_key.trim() {
            let rest = &line[colon..];
            let indent_len = line.len() - line.trim_start().len();
            let indent = line[..indent_len].to_string();
            *line = format!("{indent}{normalized}{rest}");
        }
    }

    let previous_entries = parse_config(original, std::path::Path::new(""))
        .ok()
        .map(|document| owned_entries(&document.config, is_root_config));
    let entries = owned_entries(config, is_root_config);
    for (key, value) in entries {
        let positions: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| root_key_of(line).as_deref() == Some(key))
            .map(|(position, _)| position)
            .collect();
        match value {
            Some(value) => {
                if let Some(&position) = positions.last() {
                    let unchanged = previous_entries.as_ref().is_some_and(|previous| {
                        previous
                            .iter()
                            .find(|(previous_key, _)| *previous_key == key)
                            .is_some_and(|(_, previous_value)| {
                                previous_value.as_ref() == Some(&value)
                            })
                    });
                    if unchanged {
                        continue;
                    }
                    let existing = lines[position].clone();
                    let raw_value = existing
                        .find(':')
                        .map(|colon| existing[colon + 1..].trim_start().to_string())
                        .unwrap_or_default();
                    let flow_open =
                        raw_value.starts_with('[') && !raw_value.trim_end().ends_with(']');
                    lines[position] = serialize_line(key, &value, Some(&existing));
                    let cursor = position + 1;
                    if flow_open {
                        while cursor < lines.len() {
                            let removed = lines.remove(cursor);
                            if removed.trim_end().ends_with(']') {
                                break;
                            }
                        }
                    } else {
                        while cursor < lines.len() {
                            let candidate = &lines[cursor];
                            if candidate.starts_with(' ') || candidate.starts_with('\t') {
                                lines.remove(cursor);
                            } else {
                                break;
                            }
                        }
                    }
                } else {
                    lines.push(format!("{key}: {}", format_ser_value(&value)));
                }
            }
            None => {
                if positions.is_empty() {
                    continue;
                }
                let first_position = positions[0];
                for &position in positions.iter().rev() {
                    lines.remove(position);
                }
                // Remove block-list continuation lines that belonged to a removed key.
                let cursor = first_position;
                while cursor < lines.len() {
                    let candidate = &lines[cursor];
                    if candidate.trim().is_empty() {
                        break;
                    }
                    if candidate.starts_with(' ') || candidate.starts_with('\t') {
                        lines.remove(cursor);
                    } else {
                        break;
                    }
                }
            }
        }
    }

    let mut output = lines.join("\n");
    if !trailing_comments.is_empty() {
        if !output.is_empty() {
            output.push_str("\n\n");
        }
        output.push_str(&trailing_comments.join("\n"));
    }
    if !output.is_empty() {
        output.push('\n');
    }
    output
}
