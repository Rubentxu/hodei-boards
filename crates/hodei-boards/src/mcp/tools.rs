//! Tool catalog and handlers of the MCP server.
//!
//! Every handler delegates to the shared use cases of the domain core, so the
//! MCP surface cannot drift from the CLI or the local API. The workspace scope
//! is owned by PAR-17 and is not announced here.

use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::decisions::{DecisionCreateInput, DecisionStore, DecisionUpdateInput};
use hodei_boards_backlog::documents::{DocumentCreateInput, DocumentStore, DocumentUpdateInput};
use hodei_boards_backlog::lifecycle;
use hodei_boards_backlog::milestones::{self, DueDateChange, RenameMilestoneOptions, TaskHandling};
use hodei_boards_backlog::mutate::{
    self, AnswerQuestionInput, CreateTaskInput, EditTaskInput, QuestionInput,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::promotion::{self, PromoteAnswerEdits};
use hodei_boards_backlog::render::render_task_list_plain;
use hodei_boards_backlog::task;

use super::resources;
use super::schemas;

/// Tool metadata captured from the pinned oracle.
const CATALOG: &str = include_str!("../../assets/mcp/tools.json");

/// Failure of a tool call.
pub(crate) enum ToolFailure {
    /// The call failed at protocol level.
    Rpc(i64, String),
    /// The call failed inside the tool.
    Tool(String),
}

/// Returns the tool metadata of the pinned oracle.
fn catalog() -> &'static Vec<Value> {
    static CATALOG_CACHE: OnceLock<Vec<Value>> = OnceLock::new();
    CATALOG_CACHE.get_or_init(|| {
        let parsed: Value = serde_json::from_str(CATALOG).unwrap_or_else(|_| json!({}));
        parsed
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    })
}

/// Lists the project tools of the pinned oracle.
pub(crate) fn list_tools(project: Option<&ProjectContext>) -> Value {
    let Some(project) = project else {
        return json!({"tools": []});
    };
    let config = &project.config;
    let tools: Vec<Value> = catalog()
        .iter()
        .map(|entry| {
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let schema = match name {
                "task_create" => schemas::task_create_schema(config),
                "task_edit" => schemas::task_edit_schema(config),
                "task_list" => schemas::task_list_schema(config),
                "task_search" => schemas::task_search_schema(config),
                _ => entry.get("schema").cloned().unwrap_or_else(|| json!({})),
            };
            let mut tool = Map::new();
            tool.insert("name".to_string(), json!(name));
            tool.insert(
                "description".to_string(),
                entry.get("description").cloned().unwrap_or(Value::Null),
            );
            tool.insert("inputSchema".to_string(), schema);
            if let Some(annotations) = entry.get("annotations") {
                if !annotations.is_null() {
                    tool.insert("annotations".to_string(), annotations.clone());
                }
            }
            Value::Object(tool)
        })
        .collect();
    json!({"tools": tools})
}

/// Builds a successful tool result with one text block.
fn text_result(text: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": text.into()}]})
}

/// Builds a successful tool result with one text block and structured content.
fn structured_result(text: impl Into<String>, structured: Value) -> Value {
    json!({
        "content": [{"type": "text", "text": text.into()}],
        "structuredContent": structured
    })
}

/// Builds a failed tool result.
fn error_result(code: &str, message: &str, details: Option<Value>) -> Value {
    let mut structured = Map::new();
    structured.insert("code".to_string(), json!(code));
    if let Some(details) = details {
        structured.insert("details".to_string(), details);
    }
    json!({
        "content": [{"type": "text", "text": message}],
        "isError": true,
        "structuredContent": Value::Object(structured)
    })
}

/// Reads a string argument.
fn str_arg(args: &Map<String, Value>, name: &str) -> Option<String> {
    args.get(name).and_then(Value::as_str).map(str::to_string)
}

/// Reads a boolean argument.
fn bool_arg(args: &Map<String, Value>, name: &str) -> Option<bool> {
    args.get(name).and_then(Value::as_bool)
}

/// Reads a list of strings.
fn list_arg(args: &Map<String, Value>, name: &str) -> Option<Vec<String>> {
    args.get(name).and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    })
}

/// Reads a number argument.
fn number_arg(args: &Map<String, Value>, name: &str) -> Option<f64> {
    args.get(name).and_then(Value::as_f64)
}

/// Reads a list of indexes.
fn index_list(args: &Map<String, Value>, name: &str) -> Vec<usize> {
    args.get(name)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_f64)
                .filter(|value| *value >= 1.0)
                .map(|value| value as usize)
                .collect()
        })
        .unwrap_or_default()
}

/// Renders a task the way the MCP surface publishes it.
fn render_task(project: &ProjectContext, task: &task::Task, all: &[task::Task]) -> String {
    let path = task
        .file_path
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let view = hodei_boards_backlog::render::render_task_view_plain(
        task,
        all,
        &project.config,
        &project.root,
        true,
    );
    format!("File: {path}\n\n{}", view.trim_end())
}

/// Calls one tool of the project surface.
pub(crate) fn call_tool(
    project: Option<&ProjectContext>,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolFailure> {
    let Some(project) = project else {
        return Err(ToolFailure::Rpc(
            -32602,
            "Tool not found: init-required".to_string(),
        ));
    };
    let Some(entry) = catalog()
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
    else {
        return Err(ToolFailure::Rpc(-32602, format!("Tool not found: {name}")));
    };
    let config = &project.config;
    let schema = match name {
        "task_create" => schemas::task_create_schema(config),
        "task_edit" => schemas::task_edit_schema(config),
        "task_list" => schemas::task_list_schema(config),
        "task_search" => schemas::task_search_schema(config),
        _ => entry.get("schema").cloned().unwrap_or_else(|| json!({})),
    };
    let sanitized = match schemas::validate(&Value::Object(args.clone()), &schema) {
        Ok(sanitized) => sanitized,
        Err(errors) => {
            let details = Value::Array(
                errors
                    .iter()
                    .map(|error| Value::String(error.clone()))
                    .collect(),
            );
            return Ok(error_result(
                "VALIDATION_ERROR",
                &format!("Validation failed: {}", errors.join(", ")),
                Some(details),
            ));
        }
    };
    dispatch(project, name, &sanitized)
}
/// Dispatches one validated tool call.
fn dispatch(
    project: &ProjectContext,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolFailure> {
    match name {
        "get_backlog_instructions" => Ok(instructions(args)),
        "task_view" => Ok(task_view(project, args)),
        "task_list" => Ok(task_list(project, args)),
        "task_search" => Ok(task_search(project, args)),
        "task_create" => Ok(task_create(project, args)),
        "task_edit" => Ok(task_edit(project, args)),
        "task_archive" => Ok(task_archive(project, args)),
        "task_restore" => Ok(task_restore(project, args)),
        "task_delete" => Ok(task_delete(project, args)),
        "task_ask" => Ok(task_ask(project, args)),
        "task_answer" => Ok(task_answer(project, args)),
        "task_promote_answer" => Ok(task_promote_answer(project, args)),
        "milestone_list" => Ok(milestone_list(project)),
        "milestone_add" => Ok(milestone_add(project, args)),
        "milestone_rename" => Ok(milestone_rename(project, args)),
        "milestone_remove" => Ok(milestone_remove(project, args)),
        "milestone_archive" => Ok(milestone_archive(project, args)),
        "definition_of_done_defaults_get" => Ok(dod_get(project)),
        "definition_of_done_defaults_upsert" => Ok(dod_upsert(project, args)),
        "document_list" => Ok(document_list(project, args)),
        "document_view" => Ok(document_view(project, args)),
        "document_create" => Ok(document_create(project, args)),
        "document_update" => Ok(document_update(project, args)),
        "document_archive" => Ok(document_change(project, args, "archive")),
        "document_restore" => Ok(document_change(project, args, "restore")),
        "document_delete" => Ok(document_change(project, args, "delete")),
        "document_search" => Ok(document_search(project, args)),
        "decision_list" => Ok(decision_list(project)),
        "decision_view" => Ok(decision_view(project, args)),
        "decision_create" => Ok(decision_create(project, args)),
        "decision_update" => Ok(decision_update(project, args)),
        other => Err(ToolFailure::Rpc(-32602, format!("Tool not found: {other}"))),
    }
}

/// Returns the workflow guide requested by the instructions tool.
fn instructions(args: &Map<String, Value>) -> Value {
    let key = str_arg(args, "instruction").unwrap_or_else(|| "overview".to_string());
    let guide = resources::guide_by_key(&key).unwrap_or_else(|| {
        resources::guide_by_key("overview").expect("the overview guide is always present")
    });
    let text = guide.tool_text;
    structured_result(
        text,
        json!({
            "type": "resource",
            "uri": guide.uri,
            "title": guide.name,
            "description": guide.description,
            "mimeType": "text/markdown",
            "text": text
        }),
    )
}

/// Reads one task.
fn task_view(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let all = task::load_all_tasks(project).unwrap_or_default();
    match lifecycle::find_task(project, &requested) {
        Ok(found) => text_result(render_task(project, &found, &all)),
        Err(_) => error_result(
            "TASK_NOT_FOUND",
            &format!("Task {requested} not found."),
            None,
        ),
    }
}

/// Lists the tasks of the board.
fn task_list(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let all = task::load_tasks(project).unwrap_or_default();
    let status = str_arg(args, "status");
    let types = list_arg(args, "type");
    let projects = list_arg(args, "project");
    let assignee = str_arg(args, "assignee");
    let unassigned = bool_arg(args, "unassigned").unwrap_or(false);
    let milestone = str_arg(args, "milestone");
    let labels = list_arg(args, "labels");
    let search = str_arg(args, "search");
    let needs_feedback = bool_arg(args, "needsFeedback").unwrap_or(false);
    let limit = number_arg(args, "limit").map(|value| value as usize);
    let selected: Vec<task::Task> = all
        .iter()
        .filter(|candidate| {
            if let Some(status) = &status {
                if !candidate.status.eq_ignore_ascii_case(status) {
                    return false;
                }
            }
            if let Some(types) = &types {
                let value = candidate.task_type.clone().unwrap_or_default();
                if !types.iter().any(|item| item.eq_ignore_ascii_case(&value)) {
                    return false;
                }
            }
            if let Some(projects) = &projects {
                let value = candidate.project.clone().unwrap_or_default();
                if !projects
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(&value))
                {
                    return false;
                }
            }
            if let Some(assignee) = &assignee {
                if !candidate
                    .assignee
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(assignee))
                {
                    return false;
                }
            }
            if unassigned && !candidate.assignee.is_empty() {
                return false;
            }
            if let Some(milestone) = &milestone {
                let value = candidate.milestone.clone().unwrap_or_default();
                if !value.eq_ignore_ascii_case(milestone) {
                    return false;
                }
            }
            if let Some(labels) = &labels {
                if !labels.iter().all(|label| candidate.labels.contains(label)) {
                    return false;
                }
            }
            if let Some(search) = &search {
                let needle = search.to_lowercase();
                let haystack = format!(
                    "{} {} {}",
                    candidate.id, candidate.title, candidate.description
                )
                .to_lowercase();
                if !haystack.contains(&needle) {
                    return false;
                }
            }
            if needs_feedback && !hodei_boards_backlog::questions::needs_feedback(candidate) {
                return false;
            }
            true
        })
        .cloned()
        .collect();
    let selected = match limit {
        Some(limit) => selected
            .into_iter()
            .take(limit)
            .collect::<Vec<task::Task>>(),
        None => selected,
    };
    let rendered = render_task_list_plain(&selected, None, &project.config);
    text_result(rendered.trim_end().to_string())
}

/// Searches the tasks of the board.
fn task_search(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let query = str_arg(args, "query").unwrap_or_default();
    let status = str_arg(args, "status");
    let types = list_arg(args, "type");
    let priorities = list_arg(args, "priority");
    let needle = query.to_lowercase();
    let all = task::load_tasks(project).unwrap_or_default();
    let selected: Vec<&task::Task> = all
        .iter()
        .filter(|candidate| {
            if let Some(status) = &status {
                if !candidate.status.eq_ignore_ascii_case(status) {
                    return false;
                }
            }
            if let Some(types) = &types {
                let value = candidate.task_type.clone().unwrap_or_default();
                if !types.iter().any(|item| item.eq_ignore_ascii_case(&value)) {
                    return false;
                }
            }
            if let Some(priorities) = &priorities {
                let value = candidate.priority.clone().unwrap_or_default();
                if !priorities
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(&value))
                {
                    return false;
                }
            }
            let haystack = format!(
                "{} {} {} {}",
                candidate.id,
                candidate.title,
                candidate.description,
                candidate.task_type.clone().unwrap_or_default()
            )
            .to_lowercase();
            needle.is_empty() || haystack.contains(&needle)
        })
        .collect();
    if selected.is_empty() {
        return text_result(format!("No tasks found for \"{query}\"."));
    }
    let lines: Vec<String> = selected
        .iter()
        .map(|candidate| {
            let mut line = String::from("  ");
            if let Some(priority) = &candidate.priority {
                line.push_str(&format!("[{priority}] "));
            }
            if let Some(task_type) = &candidate.task_type {
                line.push_str(&format!("[{task_type}] "));
            }
            line.push_str(&format!(
                "{} - {} ({})",
                candidate.id, candidate.title, candidate.status
            ));
            line
        })
        .collect();
    text_result(format!("Tasks:\n{}", lines.join("\n")))
}

/// Creates one task.
fn task_create(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let input = CreateTaskInput {
        title: str_arg(args, "title").unwrap_or_default(),
        description: str_arg(args, "description"),
        status: str_arg(args, "status"),
        assignee: list_arg(args, "assignee"),
        labels: list_arg(args, "labels").unwrap_or_default(),
        priority: str_arg(args, "priority"),
        task_type: str_arg(args, "type"),
        project: str_arg(args, "project"),
        due_date: str_arg(args, "dueDate"),
        milestone: str_arg(args, "milestone"),
        parent: str_arg(args, "parentTaskId"),
        dependencies: list_arg(args, "dependencies").unwrap_or_default(),
        references: list_arg(args, "references").unwrap_or_default(),
        documentation: list_arg(args, "documentation").unwrap_or_default(),
        modified_files: list_arg(args, "modifiedFiles").unwrap_or_default(),
        ordinal: number_arg(args, "ordinal").map(|value| value as i64),
        acceptance_criteria: list_arg(args, "acceptanceCriteria").unwrap_or_default(),
        definition_of_done_add: list_arg(args, "definitionOfDoneAdd").unwrap_or_default(),
        disable_definition_of_done_defaults: bool_arg(args, "disableDefinitionOfDoneDefaults")
            .unwrap_or(false),
        implementation_plan: None,
        implementation_notes: None,
        final_summary: str_arg(args, "finalSummary"),
    };
    match mutate::create_task(project, input) {
        Ok(created) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(render_task(project, &created.task, &all))
        }
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Edits one task.
fn task_edit(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let input = EditTaskInput {
        title: str_arg(args, "title"),
        description: str_arg(args, "description"),
        status: str_arg(args, "status"),
        assignee: list_arg(args, "assignee"),
        labels: list_arg(args, "labels"),
        add_labels: Vec::new(),
        remove_labels: Vec::new(),
        priority: str_arg(args, "priority"),
        task_type: str_arg(args, "type"),
        project: str_arg(args, "project"),
        due_date: args
            .get("dueDate")
            .map(|value| value.as_str().map(str::to_string)),
        milestone: args
            .get("milestone")
            .map(|value| value.as_str().map(str::to_string)),
        ordinal: number_arg(args, "ordinal").map(|value| value as i64),
        dependencies: None,
        add_dependencies: Vec::new(),
        remove_dependencies: Vec::new(),
        references: list_arg(args, "references"),
        add_references: list_arg(args, "addReferences").unwrap_or_default(),
        remove_references: list_arg(args, "removeReferences").unwrap_or_default(),
        documentation: list_arg(args, "documentation"),
        add_documentation: list_arg(args, "addDocumentation").unwrap_or_default(),
        remove_documentation: list_arg(args, "removeDocumentation").unwrap_or_default(),
        modified_files: list_arg(args, "modifiedFiles"),
        acceptance_criteria_set: list_arg(args, "acceptanceCriteriaSet"),
        add_acceptance_criteria: list_arg(args, "acceptanceCriteriaAdd").unwrap_or_default(),
        remove_acceptance_criteria: index_list(args, "acceptanceCriteriaRemove"),
        check_acceptance_criteria: index_list(args, "acceptanceCriteriaCheck"),
        uncheck_acceptance_criteria: index_list(args, "acceptanceCriteriaUncheck"),
        add_definition_of_done: list_arg(args, "definitionOfDoneAdd").unwrap_or_default(),
        remove_definition_of_done: index_list(args, "definitionOfDoneRemove"),
        check_definition_of_done: index_list(args, "definitionOfDoneCheck"),
        uncheck_definition_of_done: index_list(args, "definitionOfDoneUncheck"),
        implementation_plan: str_arg(args, "planSet"),
        append_implementation_plan: list_arg(args, "planAppend").unwrap_or_default(),
        implementation_notes: str_arg(args, "notesSet"),
        append_implementation_notes: list_arg(args, "notesAppend").unwrap_or_default(),
        final_summary: str_arg(args, "finalSummary"),
        append_final_summary: list_arg(args, "finalSummaryAppend").unwrap_or_default(),
        clear_final_summary: bool_arg(args, "finalSummaryClear").unwrap_or(false),
        comments_append: list_arg(args, "commentsAppend").unwrap_or_default(),
        comment_author: str_arg(args, "commentAuthor"),
        ask_question: None,
        answer_question: None,
        question_link: None,
        extension: None,
        expected_revision: None,
    };
    match mutate::edit_task(project, &requested, input) {
        Ok(edited) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(render_task(project, &edited.task, &all))
        }
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}
/// Moves one task off the board.
fn task_archive(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    match lifecycle::archive_task(project, &requested) {
        Ok(archived) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(format!(
                "Archived task {}.\n\n{}",
                archived.id,
                render_task(project, &archived, &all)
            ))
        }
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Moves one archived task back to the board.
fn task_restore(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    match lifecycle::restore_task(project, &requested) {
        Ok(restored) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(format!(
                "Restored task {}.\n\n{}",
                restored.id,
                render_task(project, &restored, &all)
            ))
        }
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Deletes one archived task.
fn task_delete(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    match lifecycle::delete_task(project, &requested) {
        Ok(outcome) => text_result(format!("Deleted task {}.", outcome.task_id)),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Adds a question to one task.
fn task_ask(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let input = EditTaskInput {
        ask_question: Some(QuestionInput {
            body: str_arg(args, "body").unwrap_or_default(),
            author: str_arg(args, "author"),
        }),
        ..EditTaskInput::default()
    };
    match mutate::edit_task(project, &requested, input) {
        Ok(edited) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(render_task(project, &edited.task, &all))
        }
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Answers one open question of a task.
fn task_answer(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let index = number_arg(args, "number").unwrap_or(0.0) as u32;
    let input = EditTaskInput {
        answer_question: Some(AnswerQuestionInput {
            index,
            body: str_arg(args, "body").unwrap_or_default(),
            author: str_arg(args, "author"),
        }),
        ..EditTaskInput::default()
    };
    match mutate::edit_task(project, &requested, input) {
        Ok(edited) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(render_task(project, &edited.task, &all))
        }
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Promotes one answered question to a project decision.
fn task_promote_answer(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let index = number_arg(args, "number").unwrap_or(0.0) as u32;
    let edits = PromoteAnswerEdits {
        title: str_arg(args, "title"),
        decision: str_arg(args, "decision"),
    };
    match promotion::promote_answer(project, &requested, index, edits) {
        Ok(record) => {
            let text = hodei_boards_backlog::decisions::format_decision_plain_text(&record);
            let structured = serde_json::from_str::<Value>(
                &hodei_boards_backlog::decisions::render_decision_view_json(&record),
            )
            .unwrap_or(Value::Null);
            structured_result(text, structured)
        }
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Lists the milestones of the project.
fn milestone_list(project: &ProjectContext) -> Value {
    let active = milestones::list_active_milestones(project);
    let mut text = format!("Milestones ({}):\n", active.len());
    if active.is_empty() {
        text.push_str("  (none)\n");
    } else {
        for milestone in &active {
            text.push_str(&format!("  - {}: {}\n", milestone.id, milestone.title));
        }
    }
    text.push_str("\nMilestones found on tasks without files (0):\n  (none)\n");
    text.push_str("\nArchived milestone values still on tasks (0):\n  (none)\n");
    text.push_str(
        "\nHint: use milestone_add to create milestone files, milestone_rename / milestone_remove to manage, milestone_archive to archive."
    );
    text_result(text)
}

/// Creates one milestone.
fn milestone_add(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let name = str_arg(args, "name").unwrap_or_default();
    match milestones::add_milestone(
        project,
        &name,
        str_arg(args, "description").as_deref(),
        str_arg(args, "dueDate").as_deref(),
    ) {
        Ok(milestone) => text_result(format!(
            "Created milestone \"{}\" ({}).\n",
            milestone.title, milestone.id
        )),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Renames one milestone.
fn milestone_rename(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let from = str_arg(args, "from").unwrap_or_default();
    let to = str_arg(args, "to").unwrap_or_default();
    let update_tasks = bool_arg(args, "updateTasks").unwrap_or(true);
    let due_date = match str_arg(args, "dueDate") {
        Some(value) if !value.is_empty() => DueDateChange::Set(value),
        _ => DueDateChange::Keep,
    };
    let options = RenameMilestoneOptions {
        update_tasks,
        due_date,
    };
    match milestones::rename_milestone(project, &from, &to, &options) {
        Ok(outcome) => text_result(format!(
            "Renamed milestone \"{}\" to \"{}\".",
            outcome.previous_title, outcome.title
        )),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Removes one milestone.
fn milestone_remove(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let name = str_arg(args, "name").unwrap_or_default();
    let handling = match str_arg(args, "taskHandling").as_deref() {
        Some("keep") => TaskHandling::Keep,
        Some("reassign") => TaskHandling::Reassign,
        _ => TaskHandling::Clear,
    };
    let reassign_to = str_arg(args, "reassignTo");
    match milestones::remove_milestone(project, &name, handling, reassign_to.as_deref()) {
        Ok(outcome) => text_result(format!(
            "Removed milestone \"{}\" ({} tasks updated).",
            outcome.title,
            outcome.updated_task_ids.len()
        )),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Archives one milestone.
fn milestone_archive(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let name = str_arg(args, "name").unwrap_or_default();
    match milestones::archive_milestone(project, &name) {
        Ok(outcome) => text_result(format!(
            "Archived milestone \"{}\" ({}).",
            outcome.title, outcome.id
        )),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Reads the project Definition of Done defaults.
fn dod_get(project: &ProjectContext) -> Value {
    text_result(format_dod_defaults(&project.config))
}

/// Replaces the project Definition of Done defaults.
fn dod_upsert(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let items = list_arg(args, "items").unwrap_or_default();
    let mut config = project.config.clone();
    config.definition_of_done = Some(items);
    let mut owned = project.clone();
    owned.config = config;
    match owned.save_config() {
        Ok(()) => text_result(format!(
            "Updated project Definition of Done defaults.\n\n{}",
            format_dod_defaults(&owned.config)
        )),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Formats the project Definition of Done defaults.
fn format_dod_defaults(config: &BacklogConfig) -> String {
    let items = config.definition_of_done.clone().unwrap_or_default();
    let mut text = format!("Project Definition of Done defaults ({}):\n", items.len());
    if items.is_empty() {
        text.push_str("  (none)");
    } else {
        for (index, item) in items.iter().enumerate() {
            text.push_str(&format!("  {}. {}\n", index + 1, item));
        }
        text.pop();
    }
    text
}
/// Lists the documents of the project.
fn document_list(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let search = str_arg(args, "search").unwrap_or_default();
    let documents = store.list_documents().unwrap_or_default();
    let selected: Vec<&hodei_boards_backlog::documents::Document> = documents
        .iter()
        .filter(|document| {
            if search.is_empty() {
                return true;
            }
            let needle = search.to_lowercase();
            format!("{} {} {}", document.id, document.title, document.path)
                .to_lowercase()
                .contains(&needle)
        })
        .collect();
    if selected.is_empty() {
        return text_result("No documents found.");
    }
    let lines: Vec<String> = selected
        .iter()
        .map(|document| {
            format!(
                "  {} - {} (type: {}, path: {}, created: {}, tags: {})",
                document.id,
                document.title,
                document.doc_type,
                document.path,
                document.created_date,
                format_tags(&document.tags)
            )
        })
        .collect();
    text_result(format!("Documents:\n{}", lines.join("\n")))
}

/// Formats the tags of a document.
fn format_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        return "(none)".to_string();
    }
    tags.join(", ")
}

/// Reads one document.
fn document_view(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let requested = str_arg(args, "id").unwrap_or_default();
    match store.get_document(&requested, None) {
        Ok(Some(document)) => {
            let body = store.view_text(&document).unwrap_or_default();
            text_result(format!(
                "Document {} - {}\nType: {}\nPath: {}\nCreated: {}\nTags: {}\n\n{}",
                document.id,
                document.title,
                document.doc_type,
                document.path,
                document.created_date,
                format_tags(&document.tags),
                body.trim_end()
            ))
        }
        Ok(None) => error_result(
            "DOCUMENT_NOT_FOUND",
            &format!("Document {requested} not found."),
            None,
        ),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Creates one document.
fn document_create(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let input = DocumentCreateInput {
        title: str_arg(args, "title").unwrap_or_default(),
        content: str_arg(args, "content"),
        doc_type: str_arg(args, "type"),
        path: str_arg(args, "path"),
        tags: list_arg(args, "tags"),
    };
    match store.create_document(input) {
        Ok(document) => text_result(format!(
            "Document created successfully.\n\nDocument {} - {}",
            document.id, document.title
        )),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Updates one document.
fn document_update(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let input = DocumentUpdateInput {
        id: str_arg(args, "id").unwrap_or_default(),
        selector_kind: None,
        title: str_arg(args, "title"),
        content: str_arg(args, "content"),
        doc_type: str_arg(args, "type"),
        path: str_arg(args, "path"),
        tags: list_arg(args, "tags"),
    };
    match store.update_document(input) {
        Ok(document) => text_result(format!(
            "Document updated successfully.\n\nDocument {} - {}",
            document.id, document.title
        )),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Archives, restores or deletes one document.
fn document_change(project: &ProjectContext, args: &Map<String, Value>, operation: &str) -> Value {
    let store = DocumentStore::from_project(project);
    let requested = str_arg(args, "id").unwrap_or_default();
    let outcome = match operation {
        "archive" => store.archive_document(&requested),
        "restore" => store.restore_document(&requested),
        _ => store.delete_document(&requested),
    };
    match outcome {
        Ok(Some(change)) => {
            let verb = match operation {
                "archive" => "archived",
                "restore" => "restored",
                _ => "deleted",
            };
            text_result(format!("Document {verb}: {}", change.id))
        }
        Ok(None) => error_result(
            "DOCUMENT_NOT_FOUND",
            &format!("Document {requested} not found."),
            None,
        ),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Searches the documents of the project.
fn document_search(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let query = str_arg(args, "query").unwrap_or_default();
    let limit = number_arg(args, "limit").map(|value| value as usize);
    let documents = store.list_documents().unwrap_or_default();
    let needle = query.to_lowercase();
    let mut selected: Vec<&hodei_boards_backlog::documents::Document> = documents
        .iter()
        .filter(|document| {
            let haystack = format!(
                "{} {} {}",
                document.id, document.title, document.raw_content
            )
            .to_lowercase();
            needle.is_empty() || haystack.contains(&needle)
        })
        .collect();
    if let Some(limit) = limit {
        selected.truncate(limit);
    }
    if selected.is_empty() {
        return text_result(format!("No documents found for \"{query}\"."));
    }
    let lines: Vec<String> = selected
        .iter()
        .map(|document| {
            format!(
                "  {} - {} (type: {}, path: {})",
                document.id, document.title, document.doc_type, document.path
            )
        })
        .collect();
    text_result(format!("Documents:\n{}", lines.join("\n")))
}

/// Lists the decisions of the project.
fn decision_list(project: &ProjectContext) -> Value {
    let store = DecisionStore::from_project(project);
    let decisions = store.list_decisions().unwrap_or_default();
    let lines: Vec<String> = decisions
        .iter()
        .map(|decision| format!("{} - {} ({})", decision.id, decision.title, decision.status))
        .collect();
    let text = if lines.is_empty() {
        "No decisions found.".to_string()
    } else {
        lines.join("\n")
    };
    let structured = serde_json::from_str::<Value>(
        &hodei_boards_backlog::decisions::render_decision_list_json(&decisions, None),
    )
    .unwrap_or(Value::Null);
    structured_result(text, structured)
}

/// Reads one decision.
fn decision_view(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DecisionStore::from_project(project);
    let requested = str_arg(args, "id").unwrap_or_default();
    match store.get_decision(&requested) {
        Ok(Some(decision)) => {
            let text = hodei_boards_backlog::decisions::format_decision_plain_text(&decision);
            let structured = serde_json::from_str::<Value>(
                &hodei_boards_backlog::decisions::render_decision_view_json(&decision),
            )
            .unwrap_or(Value::Null);
            structured_result(text, structured)
        }
        Ok(None) => error_result(
            "DECISION_NOT_FOUND",
            &format!("Decision {requested} not found."),
            None,
        ),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Creates one decision.
fn decision_create(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DecisionStore::from_project(project);
    let input = DecisionCreateInput {
        title: str_arg(args, "title").unwrap_or_default(),
        status: str_arg(args, "status"),
        context: str_arg(args, "context"),
        decision: str_arg(args, "decision"),
        consequences: str_arg(args, "consequences"),
        alternatives: str_arg(args, "alternatives"),
    };
    match store.create_decision(input) {
        Ok(decision) => structured_result(
            format!("Created decision {}", decision.id),
            json!({"id": decision.id, "status": decision.status}),
        ),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Updates one decision.
fn decision_update(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DecisionStore::from_project(project);
    let input = DecisionUpdateInput {
        id: str_arg(args, "id").unwrap_or_default(),
        title: str_arg(args, "title"),
        status: str_arg(args, "status"),
        superseded_by: str_arg(args, "supersededBy"),
        context: str_arg(args, "context"),
        decision: str_arg(args, "decision"),
        consequences: str_arg(args, "consequences"),
        alternatives: str_arg(args, "alternatives"),
    };
    match store.update_decision(input) {
        Ok(decision) => structured_result(
            format!("Updated decision {}", decision.id),
            json!({"id": decision.id, "status": decision.status}),
        ),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}
