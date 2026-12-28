//! Effective values: what a caller observes for the configured
//! list-valued options once normalization and the built-in defaults
//! are applied. A configured (project) value wins over the default,
//! and a value set on the config wins over both, because this layer
//! only ever reads the final fields of [`super::BacklogConfig`].

use super::{BacklogConfig, DEFAULT_DECISION_STATUSES, DEFAULT_PRIORITIES, DEFAULT_TASK_TYPES};

/// Returns configured priority options as (label, normalized value) pairs,
/// falling back to the default High/Medium/Low set when none are configured.
#[must_use]
pub fn priority_options(config: &BacklogConfig) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = Vec::new();
    if let Some(configured) = &config.priorities {
        for entry in configured {
            let label = entry.split_whitespace().collect::<Vec<_>>().join(" ");
            let value = label.to_lowercase();
            if !value.is_empty() && !options.iter().any(|(_, existing)| *existing == value) {
                options.push((label, value));
            }
        }
    }
    if options.is_empty() {
        DEFAULT_PRIORITIES
            .iter()
            .map(|(label, value)| ((*label).to_string(), (*value).to_string()))
            .collect()
    } else {
        options
    }
}

/// Returns configured task types, falling back to the default types.
#[must_use]
pub fn task_type_values(config: &BacklogConfig) -> Vec<String> {
    if let Some(configured) = &config.task_types {
        let mut values: Vec<String> = Vec::new();
        for entry in configured {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = trimmed.to_lowercase();
            if !values
                .iter()
                .any(|existing: &String| existing.to_lowercase() == normalized)
            {
                values.push(trimmed.to_string());
            }
        }
        if !values.is_empty() {
            return values;
        }
    }
    DEFAULT_TASK_TYPES
        .iter()
        .map(|entry| (*entry).to_string())
        .collect()
}

/// Returns configured decision statuses, falling back to the default set.
#[must_use]
pub fn decision_status_values(config: &BacklogConfig) -> Vec<String> {
    match &config.decision_statuses {
        Some(values) if !values.is_empty() => values.clone(),
        _ => DEFAULT_DECISION_STATUSES
            .iter()
            .map(|entry| (*entry).to_string())
            .collect(),
    }
}

/// Returns configured projects (empty when none are configured).
///
/// Values are trimmed, blank entries are dropped, and duplicates are removed
/// case-insensitively, keeping the first entry's original case. Every surface
/// that exposes configured projects (MCP schemas, config reads and project
/// validation messages) consumes this normalized list.
#[must_use]
pub fn project_values(config: &BacklogConfig) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for entry in config.projects.clone().unwrap_or_default() {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = trimmed.to_lowercase();
        if seen.contains(&normalized) {
            continue;
        }
        seen.push(normalized);
        values.push(trimmed.to_string());
    }
    values
}
