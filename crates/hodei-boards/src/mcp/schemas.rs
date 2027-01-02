//! Schemas and input validation of the MCP tools.
//!
//! The schemas that depend on the project configuration are generated from
//! that configuration, so the announced enums follow the statuses, types,
//! priorities and projects of the selected project and change with the root.

use serde_json::{json, Map, Value};

use hodei_boards_backlog::config::{
    priority_options, project_values, task_type_values, BacklogConfig, DEFAULT_STATUSES,
};

/// Returns the status values accepted by the schemas.
fn status_values(config: &BacklogConfig) -> Vec<String> {
    let configured = if config.statuses.is_empty() {
        DEFAULT_STATUSES
            .iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
    } else {
        config.statuses.clone()
    };
    let normalized: Vec<String> = configured
        .iter()
        .map(|value| value.trim().to_string())
        .collect();
    let has_draft = normalized
        .iter()
        .any(|status| status.eq_ignore_ascii_case("draft"));
    if has_draft {
        normalized
    } else {
        let mut values = vec!["Draft".to_string()];
        values.extend(normalized);
        values
    }
}

/// Builds the status field of a task schema.
fn status_field(config: &BacklogConfig) -> Value {
    let values = status_values(config);
    let default = if config.statuses.is_empty() {
        DEFAULT_STATUSES[0].to_string()
    } else {
        config.statuses[0].trim().to_string()
    };
    json!({
        "type": "string",
        "maxLength": 100,
        "enum": values,
        "enumCaseInsensitive": true,
        "enumNormalizeWhitespace": true,
        "default": default,
        "description": format!(
            "Status value (case-insensitive). Valid values: {}",
            status_values(config).join(", ")
        )
    })
}

/// Builds the task type field of a task schema.
fn type_field(config: &BacklogConfig) -> Value {
    let values = task_type_values(config);
    json!({
        "type": "string",
        "maxLength": 50,
        "enum": values,
        "enumCaseInsensitive": true,
        "description": format!(
            "Optional task type (case-insensitive). Valid values: {}",
            task_type_values(config).join(", ")
        )
    })
}

/// Builds the task type filter of a list schema.
fn type_filter(config: &BacklogConfig) -> Value {
    json!({
        "type": "array",
        "items": type_field(config),
        "maxItems": 50,
        "description": "Filter tasks by one or more configured task types (OR semantics)."
    })
}

/// Builds the project field of a task schema.
fn project_field(config: &BacklogConfig) -> Value {
    let values = project_values(config);
    json!({
        "type": "string",
        "maxLength": 50,
        "enum": values,
        "enumCaseInsensitive": true,
        "description": format!(
            "Optional task project (case-insensitive). Valid values: {}",
            project_values(config).join(", ")
        )
    })
}

/// Builds the project filter of a list schema.
fn project_filter(config: &BacklogConfig) -> Value {
    json!({
        "type": "array",
        "items": project_field(config),
        "maxItems": 50,
        "description": "Filter tasks by one or more configured projects (OR semantics)."
    })
}

/// Builds the priority field of a task schema.
fn priority_field(config: &BacklogConfig) -> Value {
    let values: Vec<String> = priority_options(config)
        .into_iter()
        .map(|(label, _)| label)
        .collect();
    json!({
        "type": "string",
        "maxLength": 50,
        "enum": values,
        "enumCaseInsensitive": true,
        "description": format!(
            "Optional task priority (case-insensitive). Valid values: {}",
            priority_options(config)
                .into_iter()
                .map(|(label, _)| label)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// Builds the due date field of a task schema.
fn due_date_field(description: &str, clearable: bool) -> Value {
    json!({
        "type": if clearable { json!(["string", "null"]) } else { json!("string") },
        "maxLength": 64,
        "description": format!(
            "{description} Use a date such as 2026-08-10. A due date names a day and carries no time."
        )
    })
}

/// Builds the input schema of the task list tool.
pub(crate) fn task_list_schema(config: &BacklogConfig) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "status".to_string(),
        json!({"type": "string", "maxLength": 100}),
    );
    properties.insert("type".to_string(), type_filter(config));
    if !project_values(config).is_empty() {
        properties.insert("project".to_string(), project_filter(config));
    }
    properties.insert(
        "assignee".to_string(),
        json!({"type": "string", "maxLength": 100}),
    );
    properties.insert(
        "unassigned".to_string(),
        json!({
            "type": "boolean",
            "description": "When true, only return tasks with no assignee. Cannot be combined with assignee."
        }),
    );
    properties.insert(
        "milestone".to_string(),
        json!({"type": "string", "maxLength": 100}),
    );
    properties.insert(
        "labels".to_string(),
        json!({"type": "array", "items": {"type": "string", "maxLength": 50}}),
    );
    properties.insert(
        "search".to_string(),
        json!({"type": "string", "maxLength": 200}),
    );
    properties.insert(
        "needsFeedback".to_string(),
        json!({
            "type": "boolean",
            "description": "Only return tasks with an unanswered question."
        }),
    );
    properties.insert(
        "ready".to_string(),
        json!({
            "type": "boolean",
            "description": "Only tasks in the first configured status whose dependencies are all completed."
        }),
    );
    properties.insert(
        "limit".to_string(),
        json!({"type": "number", "minimum": 1, "maximum": 1000}),
    );
    json!({
        "type": "object",
        "properties": properties,
        "required": [],
        "additionalProperties": false
    })
}

/// Builds the input schema of the task search tool.
pub(crate) fn task_search_schema(config: &BacklogConfig) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "query".to_string(),
        json!({"type": "string", "maxLength": 200}),
    );
    properties.insert(
        "status".to_string(),
        json!({"type": "string", "maxLength": 100}),
    );
    properties.insert("type".to_string(), type_filter(config));
    if !project_values(config).is_empty() {
        properties.insert("project".to_string(), project_filter(config));
    }
    properties.insert("priority".to_string(), priority_field(config));
    properties.insert(
        "modifiedFiles".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Filter tasks by case-insensitive substring match against modified file paths"
        }),
    );
    properties.insert(
        "limit".to_string(),
        json!({"type": "number", "minimum": 1, "maximum": 100}),
    );
    json!({
        "type": "object",
        "properties": properties,
        "required": [],
        "additionalProperties": false
    })
}


/// Builds the input schema of the board cards page tool (HDB-362):
/// the same fields the shared query core consumes on every surface.
pub(crate) fn board_cards_schema(_config: &BacklogConfig) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "statusId".to_string(),
        json!({"type": "string", "maxLength": 100}),
    );
    properties.insert(
        "limit".to_string(),
        json!({"type": "number", "minimum": 1, "maximum": 100}),
    );
    properties.insert(
        "after".to_string(),
        json!({"type": "string", "maxLength": 10000}),
    );
    json!({
        "type": "object",
        "properties": properties,
        "required": [],
        "additionalProperties": false
    })
}

/// Builds the input schema of the history tasks page tool (HDB-362).
pub(crate) fn history_tasks_schema(_config: &BacklogConfig) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "scope".to_string(),
        json!({"type": "string", "enum": ["all", "completed", "archived"]}),
    );
    for field in ["from", "until", "q", "assignee", "tag", "milestone"] {
        properties.insert(
            field.to_string(),
            json!({"type": "string", "maxLength": 500}),
        );
    }
    properties.insert(
        "unknownDate".to_string(),
        json!({"type": "boolean"}),
    );
    properties.insert(
        "tzOffsetMinutes".to_string(),
        json!({"type": "number", "minimum": -840, "maximum": 840}),
    );
    properties.insert(
        "limit".to_string(),
        json!({"type": "number", "minimum": 1, "maximum": 100}),
    );
    properties.insert(
        "after".to_string(),
        json!({"type": "string", "maxLength": 10000}),
    );
    json!({
        "type": "object",
        "properties": properties,
        "required": [],
        "additionalProperties": false
    })
}

/// Builds the input schema of the task create tool.
pub(crate) fn task_create_schema(config: &BacklogConfig) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "title".to_string(),
        json!({"type": "string", "minLength": 1, "maxLength": 200}),
    );
    properties.insert(
        "description".to_string(),
        json!({"type": "string", "maxLength": 10000}),
    );
    properties.insert("status".to_string(), status_field(config));
    properties.insert(
        "dueDate".to_string(),
        due_date_field("Optional task due date.", false),
    );
    properties.insert("priority".to_string(), priority_field(config));
    properties.insert("type".to_string(), type_field(config));
    if !project_values(config).is_empty() {
        properties.insert("project".to_string(), project_field(config));
    }
    properties.insert(
        "ordinal".to_string(),
        json!({
            "type": "number",
            "minimum": 0,
            "description": "Optional non-negative ordering value for manual task ordering. Lower values sort earlier. Prefer spaced integers such as 1000, 2000, 3000 to leave room for inserts."
        }),
    );
    properties.insert(
        "milestone".to_string(),
        json!({
            "type": "string",
            "minLength": 1,
            "maxLength": 100,
            "description": "Optional milestone label (trimmed)."
        }),
    );
    properties.insert(
        "labels".to_string(),
        json!({"type": "array", "items": {"type": "string", "maxLength": 50}}),
    );
    properties.insert(
        "assignee".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 100},
            "description": "Optional assignees. When omitted, the project's configured defaultAssignee applies; pass an empty array to leave the task unassigned."
        }),
    );
    properties.insert(
        "dependencies".to_string(),
        json!({"type": "array", "items": {"type": "string", "maxLength": 50}}),
    );
    properties.insert(
        "references".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Reference URLs or file paths related to this task"
        }),
    );
    properties.insert(
        "documentation".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Documentation URLs or file paths for understanding this task"
        }),
    );
    properties.insert(
        "modifiedFiles".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Project-root-relative file paths modified by this task"
        }),
    );
    properties.insert(
        "finalSummary".to_string(),
        json!({
            "type": "string",
            "maxLength": 20000,
            "description": "Final summary for PR-style completion notes. Write this only when the task is complete."
        }),
    );
    properties.insert(
        "acceptanceCriteria".to_string(),
        json!({
            "type": "array",
            "description": "One single-line criterion per entry. Line breaks are not allowed.",
            "items": {"type": "string", "maxLength": 500, "preserveWhitespace": true}
        }),
    );
    properties.insert(
        "definitionOfDoneAdd".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Task-specific Definition of Done items to append for this task only. Do not copy project defaults here."
        }),
    );
    properties.insert(
        "disableDefinitionOfDoneDefaults".to_string(),
        json!({
            "type": "boolean",
            "description": "Disable project-level Definition of Done defaults for this task creation. Use definition_of_done_defaults_upsert to change project defaults."
        }),
    );
    properties.insert(
        "intentKey".to_string(),
        json!({
            "type": "string",
            "minLength": 8,
            "maxLength": 128,
            "description": "Optional client-generated key for this one creation attempt (HDB-346). Reusing it with the same body returns the originally created task instead of duplicating it; reusing it with a different body conflicts. A damaged, incompletely recorded intent also conflicts without creating anything, with the distinct CREATE_INTENT_INCOMPLETE code. Mint a fresh key for a deliberate new creation."
        }),
    );
    properties.insert("idempotency_key".to_string(), idempotency_key_field());
    properties.insert(
        "parentTaskId".to_string(),
        json!({
            "type": "string",
            "maxLength": 50,
            "description": "Existing parent task ID for a subtask. Do not pass milestone IDs here; use milestone instead."
        }),
    );
    json!({
        "type": "object",
        "properties": properties,
        "required": ["title"],
        "additionalProperties": false
    })
}
/// Builds the input schema of the task edit tool.
pub(crate) fn task_edit_schema(config: &BacklogConfig) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "id".to_string(),
        json!({"type": "string", "minLength": 1, "maxLength": 50}),
    );
    properties.insert(
        "title".to_string(),
        json!({
            "type": "string",
            "maxLength": 200,
            "description": "New title. Renames the task or draft file. Across branches, different task filenames match by ID and creation time to the second."
        }),
    );
    properties.insert(
        "description".to_string(),
        json!({"type": "string", "maxLength": 10000}),
    );
    properties.insert("status".to_string(), status_field(config));
    properties.insert(
        "dueDate".to_string(),
        due_date_field("Set the task due date, or pass null to clear it.", true),
    );
    properties.insert("priority".to_string(), priority_field(config));
    properties.insert("type".to_string(), type_field(config));
    if !project_values(config).is_empty() {
        properties.insert("project".to_string(), project_field(config));
    }
    properties.insert(
        "ordinal".to_string(),
        json!({
            "type": "number",
            "minimum": 0,
            "description": "Set task ordinal for manual ordering. Lower values sort earlier. Prefer spaced integers such as 1000, 2000, 3000 to leave room for inserts."
        }),
    );
    properties.insert(
        "milestone".to_string(),
        json!({
            "type": "string",
            "maxLength": 100,
            "minLength": 1,
            "description": "Set milestone label (string) or clear it (null)."
        }),
    );
    properties.insert(
        "labels".to_string(),
        json!({"type": "array", "items": {"type": "string", "maxLength": 50}}),
    );
    properties.insert(
        "assignee".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 100},
            "description": "Replace all assignees. Pass an empty array to clear them."
        }),
    );
    properties.insert(
        "dependencies".to_string(),
        json!({"type": "array", "items": {"type": "string", "maxLength": 50}}),
    );
    properties.insert(
        "references".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Set reference URLs or file paths (replaces existing)"
        }),
    );
    properties.insert(
        "addReferences".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Add reference URLs or file paths"
        }),
    );
    properties.insert(
        "removeReferences".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Remove reference URLs or file paths"
        }),
    );
    properties.insert(
        "documentation".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Set documentation URLs or file paths (replaces existing)"
        }),
    );
    properties.insert(
        "addDocumentation".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Add documentation URLs or file paths"
        }),
    );
    properties.insert(
        "removeDocumentation".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Remove documentation URLs or file paths"
        }),
    );
    properties.insert(
        "modifiedFiles".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "description": "Set project-root-relative modified file paths (replaces existing)"
        }),
    );
    properties.insert(
        "implementationNotes".to_string(),
        json!({"type": "string", "maxLength": 10000}),
    );
    properties.insert(
        "finalSummary".to_string(),
        json!({
            "type": "string",
            "maxLength": 20000,
            "description": "Final summary for PR-style completion notes. Write this only when the task is complete."
        }),
    );
    properties.insert(
        "finalSummaryAppend".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 5000},
            "maxItems": 20
        }),
    );
    properties.insert("finalSummaryClear".to_string(), json!({"type": "boolean"}));
    properties.insert(
        "notesSet".to_string(),
        json!({"type": "string", "maxLength": 20000}),
    );
    properties.insert(
        "notesAppend".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 5000},
            "maxItems": 20
        }),
    );
    properties.insert("notesClear".to_string(), json!({"type": "boolean"}));
    properties.insert(
        "commentsAppend".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 5000},
            "maxItems": 20,
            "description": "Append comments to the task. Comment bodies may contain Markdown, but standalone '---' lines are reserved as comment delimiters."
        }),
    );
    properties.insert(
        "commentAuthor".to_string(),
        json!({
            "type": "string",
            "maxLength": 100,
            "description": "Optional author label to store with appended comments."
        }),
    );
    properties.insert(
        "planSet".to_string(),
        json!({"type": "string", "maxLength": 20000}),
    );
    properties.insert(
        "planAppend".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 5000},
            "maxItems": 20
        }),
    );
    properties.insert("planClear".to_string(), json!({"type": "boolean"}));
    properties.insert(
        "acceptanceCriteriaSet".to_string(),
        json!({
            "type": "array",
            "description": "Replace all acceptance criteria with one single-line criterion per entry; line breaks are not allowed. Matching trimmed text keeps its check state, even after reordering; duplicate texts match old entries in order, once each. New or reworded entries start unchecked, and omitted entries are removed.",
            "items": {"type": "string", "maxLength": 500, "preserveWhitespace": true},
            "maxItems": 50
        }),
    );
    properties.insert(
        "acceptanceCriteriaAdd".to_string(),
        json!({
            "type": "array",
            "description": "Add one single-line criterion per entry. Line breaks are not allowed.",
            "items": {"type": "string", "maxLength": 500, "preserveWhitespace": true},
            "maxItems": 50
        }),
    );
    properties.insert(
        "acceptanceCriteriaRemove".to_string(),
        json!({
            "type": "array",
            "items": {"type": "number", "minimum": 1},
            "maxItems": 50
        }),
    );
    properties.insert(
        "acceptanceCriteriaCheck".to_string(),
        json!({
            "type": "array",
            "items": {"type": "number", "minimum": 1},
            "maxItems": 50
        }),
    );
    properties.insert(
        "acceptanceCriteriaUncheck".to_string(),
        json!({
            "type": "array",
            "items": {"type": "number", "minimum": 1},
            "maxItems": 50
        }),
    );
    properties.insert(
        "definitionOfDoneAdd".to_string(),
        json!({
            "type": "array",
            "items": {"type": "string", "maxLength": 500},
            "maxItems": 50,
            "description": "Task-specific Definition of Done items to add for this task only. Use definition_of_done_defaults_upsert to change project defaults."
        }),
    );
    properties.insert(
        "definitionOfDoneRemove".to_string(),
        json!({
            "type": "array",
            "items": {"type": "number", "minimum": 1},
            "maxItems": 50,
            "description": "Remove task-specific Definition of Done items by 1-based index on this task."
        }),
    );
    properties.insert(
        "definitionOfDoneCheck".to_string(),
        json!({
            "type": "array",
            "items": {"type": "number", "minimum": 1},
            "maxItems": 50,
            "description": "Mark task-specific Definition of Done items as complete by 1-based index on this task."
        }),
    );
    properties.insert(
        "definitionOfDoneUncheck".to_string(),
        json!({
            "type": "array",
            "items": {"type": "number", "minimum": 1},
            "maxItems": 50,
            "description": "Mark task-specific Definition of Done items as incomplete by 1-based index on this task."
        }),
    );
    properties.insert(
        "expectedRevision".to_string(),
        json!({
            "type": "string",
            "minLength": 1,
            "maxLength": 128,
            "description": "SHA-256 of the task file bytes as last read; the edit is rejected with TASK_CHANGED when the reread bytes differ. Mirrors the CLI --expected-revision guard so a stale edit fails the same way on every surface (HDB-124)."
        }),
    );
    properties.insert("idempotency_key".to_string(), idempotency_key_field());
    json!({
        "type": "object",
        "properties": properties,
        "required": ["id"],
        "additionalProperties": false
    })
}

/// Builds the input schema of the task claim tool (HDB-145).
/// Configuration-independent: the generator returns exactly the
/// pinned-asset schema, so the catalog entry and the MCP
/// announcement derive from this one declaration without drift.
pub(crate) fn task_claim_schema(_config: &BacklogConfig) -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {"type": "string", "minLength": 1, "maxLength": 50},
            "actor": {"type": "string", "minLength": 1},
            "leaseTtlSeconds": {"type": "integer", "minimum": 1},
            "idempotency_key": idempotency_key_field()
        },
        "required": ["id", "actor"],
        "additionalProperties": false
    })
}

/// Builds the input schema of the task renew tool (HDB-145).
/// Configuration-independent, exactly as pinned.
pub(crate) fn task_renew_schema(_config: &BacklogConfig) -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {"type": "string", "minLength": 1, "maxLength": 50},
            "actor": {"type": "string", "minLength": 1},
            "generation": {"type": "integer", "minimum": 0},
            "leaseTtlSeconds": {"type": "integer", "minimum": 1},
            "idempotency_key": idempotency_key_field()
        },
        "required": ["id", "actor", "generation"],
        "additionalProperties": false
    })
}

/// Builds the input schema of the task release tool (HDB-145).
/// Configuration-independent, exactly as pinned.
pub(crate) fn task_release_schema(_config: &BacklogConfig) -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {"type": "string", "minLength": 1, "maxLength": 50},
            "actor": {"type": "string", "minLength": 1},
            "generation": {"type": "integer", "minimum": 0},
            "idempotency_key": idempotency_key_field()
        },
        "required": ["id", "actor", "generation"],
        "additionalProperties": false
    })
}

/// Builds the versioned input contract of the CLI-only next-work
/// capability (HDB-145). The catalog derives its published input
/// names from this generator; output-format flags are not domain
/// inputs and stay out, as they do for every other catalog entry.
pub(crate) fn task_next_schema(_config: &BacklogConfig) -> Value {
    json!({
        "type": "object",
        "properties": {
            "actor": {"type": "string", "minLength": 1},
            "claim": {"type": "boolean"}
        },
        "required": [],
        "additionalProperties": false
    })
}

/// Schema field for the uniform retry key every mutating MCP tool
/// accepts. The composition layer (`crate::idempotency`) scopes it
/// by project, tool and actor: the same key with the same content
/// replays the original result, and with different content it is a
/// typed conflict that applies nothing.
pub(crate) fn idempotency_key_field() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": 200,
        "description": "Optional idempotency key for safe retries: resending the same key with the same content returns the original result without repeating effects; the same key with different content is a typed conflict. Scope is this project, this tool and the acting actor when the tool takes one."
    })
}

/// Validates tool arguments against a schema and returns the sanitized input.
pub(crate) fn validate(input: &Value, schema: &Value) -> Result<Map<String, Value>, Vec<String>> {
    let Some(data) = input.as_object() else {
        return Err(vec!["Input must be an object".to_string()]);
    };
    let mut errors: Vec<String> = Vec::new();
    let mut sanitized = Map::new();
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for field in required {
            let Some(name) = field.as_str() else {
                continue;
            };
            match data.get(name) {
                None | Some(Value::Null) => {
                    errors.push(format!("Required field '{name}' is missing or null"));
                }
                _ => {}
            }
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    for (key, value) in data {
        let field_schema = properties.and_then(|properties| properties.get(key));
        let Some(field_schema) = field_schema else {
            if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                errors.push(format!("Unknown field '{key}' is not allowed"));
            }
            continue;
        };
        match validate_field(key, value, field_schema) {
            Ok(Some(sanitized_value)) => {
                sanitized.insert(key.clone(), sanitized_value);
            }
            Ok(None) => {}
            Err(field_errors) => errors.extend(field_errors),
        }
    }
    if errors.is_empty() {
        Ok(sanitized)
    } else {
        Err(errors)
    }
}

/// Validates one field against its schema.
fn validate_field(name: &str, value: &Value, schema: &Value) -> Result<Option<Value>, Vec<String>> {
    if value.is_null() {
        return Ok(Some(Value::Null));
    }
    let Some(field_type) = schema.get("type") else {
        return Ok(Some(value.clone()));
    };
    let kind = match field_type {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .find(|item| *item != "null")
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    };
    match kind.as_str() {
        "string" => {
            let Some(text) = value.as_str() else {
                return Err(vec![format!("Field '{name}' must be a string")]);
            };
            let preserve = schema.get("preserveWhitespace") == Some(&Value::Bool(true));
            let sanitized = if preserve {
                text.replace("\r\n", "\n").replace('\r', "\n")
            } else {
                text.replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .trim()
                    .to_string()
            };
            let length = sanitized.chars().count();
            if let Some(minimum) = schema.get("minLength").and_then(Value::as_u64) {
                if (length as u64) < minimum {
                    return Err(vec![format!(
                        "Field '{name}' must be at least {minimum} characters long"
                    )]);
                }
            }
            if let Some(maximum) = schema.get("maxLength").and_then(Value::as_u64) {
                if (length as u64) > maximum {
                    return Err(vec![format!(
                        "Field '{name}' exceeds maximum length of {maximum} ({length} characters)"
                    )]);
                }
            }
            if let Some(options) = schema.get("enum").and_then(Value::as_array) {
                let normalize = |input: &str| -> String {
                    let without_whitespace =
                        if schema.get("enumNormalizeWhitespace") == Some(&Value::Bool(true)) {
                            input
                                .chars()
                                .filter(|ch| !ch.is_whitespace())
                                .collect::<String>()
                        } else {
                            input.to_string()
                        };
                    if schema.get("enumCaseInsensitive") == Some(&Value::Bool(true)) {
                        without_whitespace.to_lowercase()
                    } else {
                        without_whitespace
                    }
                };
                let candidate = normalize(&sanitized);
                let mut canonical: Option<String> = None;
                let mut labels: Vec<String> = Vec::new();
                for option in options {
                    let Some(option) = option.as_str() else {
                        continue;
                    };
                    labels.push(option.to_string());
                    if canonical.is_none() && normalize(option) == candidate {
                        canonical = Some(option.to_string());
                    }
                }
                match canonical {
                    Some(value) => Ok(Some(Value::String(value))),
                    None => Err(vec![format!(
                        "Field '{name}' must be one of: {}",
                        labels.join(", ")
                    )]),
                }
            } else {
                Ok(Some(Value::String(sanitized)))
            }
        }
        "number" | "integer" => {
            let Some(number) = value.as_f64() else {
                return Err(vec![format!("Field '{name}' must be a number")]);
            };
            if kind == "integer" && number.fract() != 0.0 {
                return Err(vec![format!("Field '{name}' must be an integer")]);
            }
            if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64) {
                if number < minimum {
                    return Err(vec![format!(
                        "Field '{name}' must be at least {}",
                        trim_number(minimum)
                    )]);
                }
            }
            if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64) {
                if number > maximum {
                    return Err(vec![format!(
                        "Field '{name}' must be at most {}",
                        trim_number(maximum)
                    )]);
                }
            }
            Ok(Some(value.clone()))
        }
        "array" => {
            let Some(items) = value.as_array() else {
                return Err(vec![format!("Field '{name}' must be an array")]);
            };
            if let Some(maximum) = schema.get("maxItems").and_then(Value::as_u64) {
                if items.len() as u64 > maximum {
                    return Err(vec![format!(
                        "Field '{name}' must have at most {maximum} items"
                    )]);
                }
            }
            let mut sanitized: Vec<Value> = Vec::new();
            if let Some(item_schema) = schema.get("items") {
                for (index, item) in items.iter().enumerate() {
                    let label = format!("{name}[{index}]");
                    match validate_field(&label, item, item_schema) {
                        Ok(Some(value)) => sanitized.push(value),
                        Ok(None) => {}
                        Err(item_errors) => return Err(item_errors),
                    }
                }
            } else {
                sanitized = items.clone();
            }
            Ok(Some(Value::Array(sanitized)))
        }
        "boolean" => Ok(Some(Value::Bool(value.as_bool().unwrap_or(false)))),
        "object" => {
            if !value.is_object() {
                return Err(vec![format!("Field '{name}' must be an object")]);
            }
            Ok(Some(value.clone()))
        }
        other => Err(vec![format!(
            "Unknown schema type '{other}' for field '{name}'"
        )]),
    }
}

/// Formats a number without a trailing fractional part.
fn trim_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}
