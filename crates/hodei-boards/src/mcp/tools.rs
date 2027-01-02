//! Tool catalog and handlers of the MCP server.
//!
//! Every handler delegates to the shared use cases of the domain core, so the
//! MCP surface cannot drift from the CLI or the local API. The workspace scope
//! is owned by PAR-17 and is not announced here.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use hodei_boards_backlog::decisions::{
    validated_question_decision_links, DecisionCreateInput, DecisionError, DecisionStore,
    DecisionUpdateInput,
};
use hodei_boards_backlog::documents::{
    document_selector, Document, DocumentCreateInput, DocumentError, DocumentKind, DocumentStore,
    DocumentUpdateInput, ARCHIVED_DOCUMENT_NOTICE,
};
use hodei_boards_backlog::lifecycle;
use hodei_boards_backlog::milestone_filter::{MilestoneFilterMatcher, MilestoneFilterResolver};
use hodei_boards_backlog::milestones::{
    self, DueDateChange, MilestoneError, RenameMilestoneOptions, TaskHandling,
};
use hodei_boards_backlog::mutate::{
    self, AnswerQuestionInput, CreateTaskInput, EditTaskInput, Patch, QuestionInput,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::promotion::{self, PromoteAnswerEdits};
use hodei_boards_backlog::render::format_task_summary_line;
use hodei_boards_backlog::render::format_utc_date_for_display;
use hodei_boards_backlog::search::{
    search, search_tasks, LabelMatchMode, SearchCorpus, SearchEntity, SearchTypes,
    TaskFilterOptions,
};
use hodei_boards_backlog::task;

use super::resources;
use super::schemas;
use crate::milestone_presentation::present_rename_outcome;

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

/// Builds the MCP annotations of one pilot tool from its single
/// declaration (HDB-123): title plus every hint spelled out, so
/// the announcement states read-only, destructive and idempotent
/// behavior explicitly and matches the pinned asset exactly.
fn pilot_annotations(pilot: &crate::capabilities::PilotCapability) -> Value {
    let mut annotations = Map::new();
    annotations.insert("title".to_string(), json!(pilot.title));
    annotations.insert(
        "readOnlyHint".to_string(),
        json!(pilot.effects == "read-only"),
    );
    annotations.insert(
        "destructiveHint".to_string(),
        json!(pilot.effects == "destructive"),
    );
    annotations.insert("idempotentHint".to_string(), json!(pilot.idempotent));
    Value::Object(annotations)
}

/// Lists the project tools of the pinned oracle. Declared tools
/// (the pilots `task_list`/`task_edit` and the coordination tools
/// `task_claim`/`task_renew`/`task_release`) are announced from
/// their single declaration (HDB-123, HDB-145); every other tool
/// keeps the pinned metadata.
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
            if let Some(pilot) = crate::capabilities::pilot_by_mcp_tool(name) {
                let mut tool = Map::new();
                tool.insert("name".to_string(), json!(pilot.mcp_tool));
                tool.insert("description".to_string(), json!(pilot.description));
                tool.insert("inputSchema".to_string(), (pilot.schema)(config));
                tool.insert("annotations".to_string(), pilot_annotations(pilot));
                return Value::Object(tool);
            }
            let schema = match name {
                "task_create" => schemas::task_create_schema(config),
                "task_search" => schemas::task_search_schema(config),
                "board_cards" => schemas::board_cards_schema(config),
                "history_tasks" => schemas::history_tasks_schema(config),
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
    // Link validated promoted decisions like the CLI view does, so a
    // promoted answer renders as available instead of unavailable.
    let mut task = task.clone();
    let store = DecisionStore::from_project(project);
    let mut decisions = store.list_decisions().unwrap_or_default();
    if let Ok(mut archived) = store.list_archived_decisions() {
        decisions.append(&mut archived);
    }
    task.question_decision_links
        .extend(validated_question_decision_links(
            &task.id,
            &task.questions,
            &decisions,
        ));
    hodei_boards_backlog::render::render_task_view_plain(
        &task,
        all,
        &project.config,
        &project.root,
        true,
    )
}

/// Calls one tool of the project surface.
pub(crate) fn call_tool(
    project: Option<&ProjectContext>,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolFailure> {
    let Some(project) = project else {
        return Err(ToolFailure::Rpc(-32602, format!("Tool not found: {name}. Next: call capabilities_discover to list the available tools, their annotations and schemas.")));
    };
    let fresh = reload_project(project);
    call_tool_inner(fresh.as_ref().unwrap_or(project), name, args)
}

/// Calls a tool on a context opened for this one call, without reloading
/// it from disk: workspace routing opens a fresh project per call.
pub(crate) fn call_tool_fresh(
    project: &ProjectContext,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolFailure> {
    call_tool_inner(project, name, args)
}

fn call_tool_inner(
    project: &ProjectContext,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolFailure> {
    // The stdio server has no credential channel: in hosted mode it
    // must not serve records unfiltered (HDB-27). Hosted MCP calls
    // go through `interfaces::mcp::call_hosted_tool` instead. The
    // capability discovery tools are the one exception: they serve
    // no records, and answering with a denied verdict (HDB-89) is
    // exactly how this surface reports the hosted refusal.
    let is_discovery = matches!(name, "capabilities_discover" | "capabilities_describe");
    if crate::hosted::hosted_mode_requested() && !is_discovery {
        return Err(ToolFailure::Tool(
            "hosted profile: stdio MCP is a local-profile surface; use the hosted MCP entry point"
                .to_string(),
        ));
    }
    let Some(entry) = catalog()
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
    else {
        return Err(ToolFailure::Rpc(-32602, format!("Tool not found: {name}. Next: call capabilities_discover to list the available tools, their annotations and schemas.")));
    };
    let config = &project.config;
    // Declared tools (pilots and coordination, HDB-123/HDB-145)
    // validate against the schema of their single declaration,
    // regenerated from the fresh project configuration on every
    // call: discovery never shares a cached schema or
    // authorization with execution.
    let schema = match crate::capabilities::pilot_by_mcp_tool(name) {
        Some(pilot) => (pilot.schema)(config),
        None => match name {
            "task_create" => schemas::task_create_schema(config),
            "task_search" => schemas::task_search_schema(config),
            "board_cards" => schemas::board_cards_schema(config),
            "history_tasks" => schemas::history_tasks_schema(config),
            _ => entry.get("schema").cloned().unwrap_or_else(|| json!({})),
        },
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
                &format!(
                    "Validation failed: {}. Next: correct the named field(s) and resend the call; tools/list announces the accepted schema for this tool.",
                    errors.join(", ")
                ),
                Some(details),
            ));
        }
    };
    dispatch_with_idempotency(project, name, &sanitized)
}

/// Whether the catalog declares one MCP tool as a write.
fn tool_is_mutating(name: &str) -> bool {
    crate::capabilities::catalog()
        .iter()
        .find(|capability| capability.mcp_tool == Some(name))
        .map(|capability| capability.permission == crate::capabilities::Permission::Write)
        .unwrap_or(false)
}

/// Dispatches one validated call, honoring its retry key when it
/// carries one: a matching retry replays the recorded result, a
/// key reused with different content is a typed conflict with a
/// safe next action, and a first success records its receipt. A
/// call without a key, or a read tool, dispatches unchanged.
fn dispatch_with_idempotency(
    project: &ProjectContext,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolFailure> {
    let Some(raw_key) = args.get(crate::idempotency::KEY_NAME) else {
        return dispatch(project, name, args);
    };
    if !tool_is_mutating(name) {
        return dispatch(project, name, args);
    }
    let Some(key) = raw_key
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(error_result(
            "IDEMPOTENCY_KEY_INVALID",
            "The idempotency_key must be a non-empty string. Next: omit the key, or resend with a non-empty key; no effects were applied.",
            None,
        ));
    };
    let operation = format!("mcp:{name}");
    let scope_actor = crate::idempotency::actor_scope(args);
    let fingerprint = crate::idempotency::fingerprint_without_key(args);
    let ledger = crate::idempotency::Ledger::for_backlog(&project.backlog_path);
    // Serialize lookup+dispatch+store under the ledger lock so
    // concurrent calls with the same scoped key cannot both pass
    // the lookup and apply their effects twice.
    let hold = ledger
        .acquire_hold()
        .map_err(|error| ToolFailure::Tool(format!("idempotency ledger: {error}")))?;
    match ledger.lookup(&operation, &scope_actor, key) {
        Ok(Some(found)) if found.fingerprint == fingerprint => return Ok(found.result),
        Ok(Some(_)) => {
            return Ok(error_result(
                crate::idempotency::CONFLICT_CODE,
                &format!(
                    "The idempotency key '{key}' was already used with different content for {operation}. {}",
                    crate::idempotency::CONFLICT_NEXT_ACTION
                ),
                Some(json!({"nextAction": crate::idempotency::CONFLICT_NEXT_ACTION})),
            ));
        }
        Ok(None) => {}
        Err(error) => {
            return Err(ToolFailure::Tool(format!(
                "idempotency ledger: {error}"
            )));
        }
    }
    let result = dispatch(project, name, args)?;
    if result.get("isError").and_then(Value::as_bool) != Some(true) {
        let record = crate::idempotency::Record {
            operation,
            scope_actor,
            key: key.to_string(),
            fingerprint,
            result: result.clone(),
        };
        ledger.store_locked(&record, &hold).map_err(|error| {
            ToolFailure::Tool(format!(
                "mutation applied but its idempotency receipt could not be recorded ({error}); do not retry blindly with the same key"
            ))
        })?;
    }
    Ok(result)
}
/// Dispatches one validated tool call.
fn dispatch(
    project: &ProjectContext,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolFailure> {
    match name {
        "get_backlog_instructions" => Ok(instructions(args)),
        "capabilities_discover" => Ok(capabilities_discover(args)),
        "capabilities_describe" => Ok(capabilities_describe(args)),
        "task_view" => Ok(task_view(project, args)),
        "task_list" => Ok(task_list(project, args)),
        "board_cards" => Ok(board_cards(project, args)),
        "history_tasks" => Ok(history_tasks(project, args)),
        "task_search" => Ok(task_search(project, args)),
        "task_create" => Ok(task_create(project, args)),
        "task_edit" => Ok(task_edit(project, args)),
        "task_archive" => Ok(task_archive(project, args)),
        "task_restore" => Ok(task_restore(project, args)),
        "task_delete" => Ok(task_delete(project, args)),
        "task_ask" => Ok(task_ask(project, args)),
        "task_answer" => Ok(task_answer(project, args)),
        "task_promote_answer" => Ok(task_promote_answer(project, args)),
        "task_explain_eligibility" => Ok(task_explain_eligibility(project, args)),
        "task_semantic_explain" => Ok(task_semantic_explain(project, args)),
        "task_context_capsule" => Ok(task_context_capsule(project, args)),
        "context_bootstrap" => Ok(context_bootstrap(project, args)),
        "task_claim" => Ok(task_claim(project, args)),
        "task_renew" => Ok(task_renew_release(project, args, true)),
        "task_release" => Ok(task_renew_release(project, args, false)),
        "task_evidence_list" => Ok(task_evidence_list(project, args)),
        "task_evidence_add" => Ok(task_evidence_add(project, args)),
        "task_evidence_accept" => Ok(task_evidence_accept(project, args)),
        "task_review_open" => Ok(task_review_open(project, args)),
        "task_review_verdict" => Ok(task_review_verdict(project, args)),
        "task_review_show" => Ok(task_review_show(project, args)),
        "task_change_preview" => Ok(task_change_preview(project, args)),
        "task_change_apply" => Ok(task_change_apply(project, args)),
        "task_change_view" => Ok(task_change_view(project, args)),
        "task_change_draft" => Ok(task_change_draft(project, args)),
        "task_change_redo" => Ok(task_change_redo(project, args)),
        "task_change_withdraw" => Ok(task_change_withdraw(project, args)),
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
        other => Err(ToolFailure::Rpc(-32602, format!("Tool not found: {other}. Next: call capabilities_discover to list the available tools, their annotations and schemas."))),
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

/// Builds a discovery request from validated tool arguments. The
/// schema already restricts the enums; an unparseable value simply
/// leaves that filter unset rather than failing the call.
fn discovery_request(args: &Map<String, Value>) -> crate::capabilities::DiscoveryRequest {
    let mut request =
        crate::capabilities::DiscoveryRequest::new(crate::capabilities::current_profile());
    request.actor = str_arg(args, "actor").filter(|value| !value.trim().is_empty());
    request.presented = str_arg(args, "permission")
        .and_then(|value| crate::capabilities::Permission::parse(&value));
    request.surface =
        str_arg(args, "surface").and_then(|value| crate::capabilities::Surface::parse(&value));
    if let Some(version) = args.get("version").and_then(Value::as_u64) {
        request.version = u32::try_from(version).unwrap_or(u32::MAX);
    }
    request
}

/// Lists the capabilities available to the requesting actor (HDB-89).
/// The structured content is the same versioned document the CLI and
/// the local API return.
fn capabilities_discover(args: &Map<String, Value>) -> Value {
    let document = crate::capabilities::discover(&discovery_request(args));
    structured_result(
        crate::capabilities::render_discover_plain(&document),
        document,
    )
}

/// Describes one capability for the requesting actor (HDB-89). An
/// absent verdict and a denied verdict are different tool errors
/// with different codes, so a client never has to guess whether the
/// tool exists.
fn capabilities_describe(args: &Map<String, Value>) -> Value {
    let id = str_arg(args, "id").unwrap_or_default();
    let description = crate::capabilities::describe(&id, &discovery_request(args));
    let text = crate::capabilities::render_describe_plain(&description.document);
    match description.status {
        crate::capabilities::DescribeStatus::Available => {
            structured_result(text, description.document)
        }
        crate::capabilities::DescribeStatus::Absent => {
            error_result("CAPABILITY_ABSENT", &text, Some(description.document))
        }
        crate::capabilities::DescribeStatus::Denied => {
            error_result("PERMISSION_DENIED", &text, Some(description.document))
        }
    }
}

/// Reads a list argument with oracle clearable semantics.
fn clearable_list_arg(args: &Map<String, Value>, name: &str) -> Option<Vec<String>> {
    let items = args.get(name)?.as_array()?;
    let cleaned: Vec<String> = items
        .iter()
        .filter_map(Value::as_str)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    if !cleaned.is_empty() {
        Some(cleaned)
    } else if items.is_empty() {
        Some(Vec::new())
    } else {
        None
    }
}

/// Reads a list argument, keeping only non-empty values.
fn trimmed_list_arg(args: &Map<String, Value>, name: &str) -> Option<Vec<String>> {
    let items = args.get(name)?.as_array()?;
    let cleaned: Vec<String> = items
        .iter()
        .filter_map(Value::as_str)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Builds a milestone filter resolver and matcher for one query.
fn milestone_filter(
    project: &ProjectContext,
    query: &str,
    corpus: &[task::Task],
) -> (MilestoneFilterResolver, MilestoneFilterMatcher) {
    let mut all_milestones = milestones::list_active_milestones(project);
    all_milestones.extend(milestones::list_archived_milestones(project));
    let resolver = MilestoneFilterResolver::new(&all_milestones);
    let values: Vec<String> = corpus
        .iter()
        .map(|candidate| candidate.milestone.clone().unwrap_or_default())
        .collect();
    let matcher = MilestoneFilterMatcher::new(query, &values, &resolver);
    (resolver, matcher)
}

/// Maps a lifecycle error to the MCP tool error of the task handlers.
fn lifecycle_error(error: &lifecycle::LifecycleError, requested: &str) -> Value {
    match error {
        lifecycle::LifecycleError::TaskNotFound { .. } => error_result(
            "TASK_NOT_FOUND",
            &format!("Task {requested} not found."),
            None,
        ),
        other => error_result("VALIDATION_ERROR", &other.to_string(), None),
    }
}

/// Resolves the project tasks for readiness and dependency checks.
fn readiness_corpus(project: &ProjectContext) -> Vec<task::Task> {
    task::load_all_tasks(project).unwrap_or_default()
}

/// Whether a draft status was requested.
fn is_draft_status(status: Option<&str>) -> bool {
    status
        .map(|value| value.trim().eq_ignore_ascii_case("draft"))
        .unwrap_or(false)
}

/// Reads one task or draft.
fn task_view(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let all = task::load_all_tasks(project).unwrap_or_default();
    if let Ok(draft) = lifecycle::view_draft(project, &requested) {
        return text_result(render_task(project, &draft, &all));
    }
    match lifecycle::find_task(project, &requested) {
        Ok(found) => text_result(render_task(project, &found, &all)),
        Err(error) => lifecycle_error(&error, &requested),
    }
}

/// Integer argument helper for claim tools.
fn i64_arg(args: &Map<String, Value>, name: &str) -> Option<i64> {
    args.get(name).and_then(Value::as_i64)
}

/// Resolves one task for claim use cases through the shared finder.
fn claim_task_target(project: &ProjectContext, requested: &str) -> Result<task::Task, Value> {
    let all = task::load_all_tasks(project).unwrap_or_default();
    crate::task_claims::find_task_in(&all, requested, project).ok_or_else(|| {
        lifecycle_error(
            &lifecycle::LifecycleError::TaskNotFound {
                id: requested.to_string(),
            },
            requested,
        )
    })
}

/// Shared eligibility explanation (HDB-29): same use case as CLI/API.

fn evidence_selector(
    args: &Map<String, Value>,
) -> Result<crate::task_evidence::CriterionSelector, Value> {
    if let Some(hash) = str_arg(args, "criterionHash") {
        if hodei_boards_core::is_sha256_hex(&hash) {
            return Ok(crate::task_evidence::CriterionSelector::Hash(hash));
        }
        return Err(error_result(
            "VALIDATION_ERROR",
            "criterionHash must be 64 lowercase hex chars",
            None,
        ));
    }
    match i64_arg(args, "criterionIndex") {
        Some(index) if index >= 1 => {
            Ok(crate::task_evidence::CriterionSelector::Index(index as u32))
        }
        _ => Err(error_result(
            "VALIDATION_ERROR",
            "criterionIndex (1-based) or criterionHash is required",
            None,
        )),
    }
}

fn evidence_string_array(args: &Map<String, Value>, name: &str) -> Vec<String> {
    args.get(name)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn evidence_tool_error(error: &hodei_boards_backlog::evidence::EvidenceStoreError) -> Value {
    error_result("VALIDATION_ERROR", &error.to_string(), None)
}

/// Criterion evidence view (HDB-31 / HDB-256): same shared use case
/// as CLI/API. Optional `currentCodeRevision` and `requireFreshness`
/// expose or enforce revision freshness against the task observed now.
fn task_evidence_list(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    let current_code_revision = str_arg(args, "currentCodeRevision")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let require_freshness = args
        .get("requireFreshness")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let report = if current_code_revision.is_some() || require_freshness {
        crate::task_evidence::view_with_freshness(
            project,
            &task,
            current_code_revision,
            require_freshness,
        )
    } else {
        crate::task_evidence::view(project, &task)
    };
    match report {
        Ok(report) => {
            let text = hodei_boards_backlog::evidence::render_report_plain(&report);
            let value = serde_json::to_value(&report).unwrap_or(Value::Null);
            structured_result(text, value)
        }
        Err(error) => evidence_tool_error(&error),
    }
}

/// Declared support evidence (HDB-31). The stdio surface never
/// executes commands: executed evidence goes through the CLI --run
/// path, so MCP records stay honestly `declared`.
fn task_evidence_add(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    use hodei_boards_core::{ExecutionResult, KnowledgeClass};
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    let expected_task_revision = str_arg(args, "expectedTaskRevision");
    if let Err(error) = crate::task_evidence::check_expected_task_revision(
        &task,
        expected_task_revision.as_deref(),
    ) {
        return evidence_tool_error(&error);
    }
    let selector = match evidence_selector(args) {
        Ok(selector) => selector,
        Err(error) => return error,
    };
    let Some(result) = str_arg(args, "result").and_then(|raw| ExecutionResult::parse(&raw)) else {
        return error_result("VALIDATION_ERROR", "result is required", None);
    };
    let knowledge = match str_arg(args, "knowledgeClass") {
        Some(raw) => match KnowledgeClass::parse(&raw) {
            Some(KnowledgeClass::Observed) | None => {
                return error_result(
                    "VALIDATION_ERROR",
                    "knowledgeClass observed is reserved for executed evidence",
                    None,
                )
            }
            Some(class) => class,
        },
        None => KnowledgeClass::Declared,
    };
    let input = crate::task_evidence::AddSupportInput {
        criterion: selector,
        producer: str_arg(args, "producer").unwrap_or_default(),
        method: str_arg(args, "method").unwrap_or_default(),
        knowledge_class: knowledge,
        result: Some(result),
        run_command: None,
        code_revision: str_arg(args, "codeRevision"),
        artifacts: evidence_string_array(args, "artifacts"),
        note: str_arg(args, "note"),
        recorded_at: crate::task_claims::claim_now(),
    };
    match crate::task_evidence::add_support(project, &task, input) {
        Ok(record) => {
            let value = serde_json::to_value(&record).unwrap_or(Value::Null);
            structured_result(
                format!(
                    "Recorded support {} for criterion [{}]; task status unchanged",
                    record.id, record.criterion_hash
                ),
                value,
            )
        }
        Err(error) => evidence_tool_error(&error),
    }
}

/// Acceptance decision (HDB-31): bound to the observed incarnation,
/// recorded-pending without a canonical receipt; never closes.
fn task_evidence_accept(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    let expected_task_revision = str_arg(args, "expectedTaskRevision");
    if let Err(error) = crate::task_evidence::check_expected_task_revision(
        &task,
        expected_task_revision.as_deref(),
    ) {
        return evidence_tool_error(&error);
    }
    let selector = match evidence_selector(args) {
        Ok(selector) => selector,
        Err(error) => return error,
    };
    let accept_by = str_arg(args, "acceptBy").unwrap_or_default();
    let method = str_arg(args, "method").unwrap_or_else(|| "acceptance".to_string());
    match crate::task_evidence::accept(
        project,
        &task,
        &selector,
        &accept_by,
        &method,
        str_arg(args, "scope"),
        str_arg(args, "policy"),
        str_arg(args, "targetStatus"),
        evidence_string_array(args, "supports"),
        str_arg(args, "receipt"),
        str_arg(args, "note"),
        crate::task_claims::claim_now(),
    ) {
        Ok(record) => {
            let value = serde_json::to_value(&record).unwrap_or(Value::Null);
            structured_result(
                format!(
                    "Recorded acceptance {} by {}; confirmation requires a canonical receipt, task status unchanged",
                    record.id,
                    accept_by
                ),
                value,
            )
        }
        Err(error) => evidence_tool_error(&error),
    }
}

fn review_tool_error(error: &crate::task_review::ReviewServiceError) -> Value {
    error_result(error.code(), &error.to_string(), None)
}

/// Anchored review opening (HDB-375): same shared use case as
/// CLI/API. The declared actor opens the round; the sealed
/// package is returned without duplicating the dossier.
fn task_review_open(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    let actor = str_arg(args, "actor").unwrap_or_default();
    match crate::task_review::open_review(project, &task, &actor, crate::task_claims::claim_now())
    {
        Ok(outcome) => {
            let text = crate::task_review::render_open_plain(&outcome);
            let value = serde_json::to_value(&outcome).unwrap_or(Value::Null);
            structured_result(text, value)
        }
        Err(error) => review_tool_error(&error),
    }
}

/// Anchored review verdict (HDB-375): approval or change
/// request with actor and motive over the open round. A stale
/// anchor fails closed instead of dictating over history.
fn task_review_verdict(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    let actor = str_arg(args, "actor").unwrap_or_default();
    let verdict = str_arg(args, "verdict").unwrap_or_default();
    let reason = str_arg(args, "reason").unwrap_or_default();
    match crate::task_review::record_verdict(
        project,
        &task,
        &actor,
        &verdict,
        &reason,
        crate::task_claims::claim_now(),
    ) {
        Ok(view) => {
            let text = crate::task_review::render_verdict_plain(&view);
            let value = serde_json::to_value(&view).unwrap_or(Value::Null);
            structured_result(text, value)
        }
        Err(error) => review_tool_error(&error),
    }
}

/// Anchored review consultation (HDB-375): rounds and verdicts
/// with freshness derived against the current anchor, same
/// states and codes as CLI/API.
fn task_review_show(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    match crate::task_review::show_review(project, &task) {
        Ok(show) => {
            let text = crate::task_review::render_show_plain(&show);
            let value = serde_json::to_value(&show).unwrap_or(Value::Null);
            structured_result(text, value)
        }
        Err(error) => review_tool_error(&error),
    }
}

/// Bounded semantic explanation (HDB-37): same shared use case and
/// DTO as CLI/API; querying never writes tasks, claims or evidence.
fn task_semantic_explain(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    let all = task::load_all_tasks(project).unwrap_or_default();
    let budget = crate::semantic_query::SemanticBudgetRequest::from_i64s(
        i64_arg(args, "maxDepth"),
        i64_arg(args, "maxNodes"),
        i64_arg(args, "maxTimeMs"),
        i64_arg(args, "pageSize"),
        i64_arg(args, "pageOffset"),
    );
    let explanation = crate::semantic_query::explain_task_semantic(
        project,
        &task,
        &all,
        str_arg(args, "actor").as_deref(),
        budget,
    );
    let value = serde_json::to_value(&explanation).unwrap_or(Value::Null);
    structured_result(
        crate::semantic_query::render_semantic_plain(&explanation),
        value,
    )
}

/// Deterministic context capsule (HDB-30): same shared use case as CLI/API.
fn task_context_capsule(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    let budget = args
        .get("budget")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(hodei_boards_core::DEFAULT_BUDGET_BYTES);
    let max_age = args
        .get("maxAgeSeconds")
        .and_then(Value::as_i64)
        .unwrap_or(hodei_boards_core::DEFAULT_CHECKPOINT_MAX_AGE_SECS);
    let checkpoint = match args.get("checkpoint") {
        Some(Value::Null) | None => None,
        Some(value) => {
            match serde_json::from_value::<hodei_boards_core::ContextCheckpoint>(value.clone()) {
                Ok(checkpoint) => Some(checkpoint),
                Err(_) => {
                    return error_result(
                        "CHECKPOINT_REJECTED",
                        "checkpoint document is malformed",
                        None,
                    );
                }
            }
        }
    };
    let mut request = crate::task_context::ContextRequestParams::new(
        task.id.clone(),
        crate::task_claims::claim_now(),
    );
    request.budget = budget;
    request.checkpoint = checkpoint;
    request.max_checkpoint_age_secs = max_age;
    match crate::task_context::build_local(project, &request) {
        Ok(capsule) => {
            let text = crate::task_context::render_plain(&capsule);
            let value = serde_json::to_value(&capsule).unwrap_or(Value::Null);
            structured_result(text, value)
        }
        Err(crate::task_context::TaskContextError::NotFound) => {
            error_result("NOT_FOUND", &format!("Task {requested} not found"), None)
        }
        Err(error) => {
            if let Some(document) = crate::task_context::error_document(&error) {
                let details = serde_json::to_value(&document).unwrap_or(Value::Null);
                error_result(&document.code, &document.message, Some(details))
            } else {
                error_result("CONTEXT_UNAVAILABLE", &error.to_string(), None)
            }
        }
    }
}

/// Agent bootstrap (HDB-87 / DIST-AG2): same shared composition
/// and scope resolution as the CLI `context bootstrap` command.
/// Verdicts for denied, absent or incompatible skill references
/// are part of the successful document; only an unknown task or
/// an insufficient mandatory budget is a tool error.
fn context_bootstrap(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let mut params =
        crate::task_context::BootstrapRequestParams::new(crate::task_claims::claim_now());
    params.task_id = str_arg(args, "taskId").filter(|value| !value.trim().is_empty());
    let requested_task = params.task_id.clone().unwrap_or_default();
    if let Some(budget) = args
        .get("budget")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
    {
        params.budget = budget;
    }
    params.presented = str_arg(args, "permission")
        .and_then(|value| crate::capabilities::Permission::parse(&value));
    if let Some(version) = args.get("version").and_then(Value::as_u64) {
        params.catalog_version = u32::try_from(version).unwrap_or(u32::MAX);
    }
    if let Some(skills) = args.get("requestedSkills").and_then(Value::as_array) {
        params.requested_skill_ids = skills
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
    }
    match crate::task_context::build_bootstrap_local(
        project,
        crate::capabilities::Surface::Mcp,
        &params,
    ) {
        Ok(bootstrap) => {
            let text = crate::task_context::render_plain_bootstrap(&bootstrap);
            let value = serde_json::to_value(&bootstrap).unwrap_or(Value::Null);
            structured_result(text, value)
        }
        Err(crate::task_context::BootstrapAdapterError::NotFound) => error_result(
            "NOT_FOUND",
            &format!("Task {requested_task} not found"),
            None,
        ),
        Err(error) => {
            if let Some(document) = crate::task_context::bootstrap_error_document(&error) {
                let details = serde_json::to_value(&document).unwrap_or(Value::Null);
                error_result(&document.code, &document.message, Some(details))
            } else {
                error_result("BOOTSTRAP_UNAVAILABLE", &error.to_string(), None)
            }
        }
    }
}

fn change_tool_error(error: &crate::task_changes::ChangeError) -> Value {
    error_result(&error.code(), &error.to_string(), None)
}

fn change_actor(args: &Map<String, Value>) -> Result<String, Value> {
    str_arg(args, "actor")
        .map(|actor| actor.trim().to_string())
        .filter(|actor| !actor.is_empty())
        .ok_or_else(|| {
            error_result(
                "VALIDATION_ERROR",
                "actor is required; assignee, session and claim references do not substitute the acting principal",
                None,
            )
        })
}

fn change_token(args: &Map<String, Value>) -> Result<String, Value> {
    str_arg(args, "token")
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
        .ok_or_else(|| error_result("VALIDATION_ERROR", "token is required", None))
}

/// Deterministic change preview (HDB-34 / AG-04).
fn task_change_preview(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let actor = match change_actor(args) {
        Ok(actor) => actor,
        Err(error) => return error,
    };
    let items: Vec<crate::task_changes::PreviewItemRequest> =
        match serde_json::from_value(args.get("items").cloned().unwrap_or(Value::Null)) {
            Ok(items) => items,
            Err(error) => {
                return error_result(
                    "VALIDATION_ERROR",
                    &format!("items must be an array of taskId and edit: {error}"),
                    None,
                )
            }
        };
    let binding = crate::task_changes::local_binding(project, &actor);
    let claims = crate::task_changes::FileClaimSource::for_project(project);
    match crate::task_changes::preview_changes(
        project,
        &binding,
        &items,
        &claims,
        crate::task_claims::claim_now(),
        None,
    ) {
        Ok(value) => {
            let token = value
                .get("token")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            structured_result(
                format!("Preview {token} ready; state=prepared, no claim reserved and no task written, remote confirmation pending"),
                crate::sync_presentation::enrich_apply_value(&value),
            )
        }
        Err(error) => change_tool_error(&error),
    }
}

/// Batch apply with per-item receipts (HDB-34 / AG-04).
fn task_change_apply(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let actor = match change_actor(args) {
        Ok(actor) => actor,
        Err(error) => return error,
    };
    let token = match change_token(args) {
        Ok(token) => token,
        Err(error) => return error,
    };
    let binding = crate::task_changes::local_binding(project, &actor);
    let claims = crate::task_changes::FileClaimSource::for_project(project);
    let batch_id = str_arg(args, "batchId");
    match crate::task_changes::apply_change(
        project,
        &token,
        &binding,
        batch_id.as_deref(),
        &claims,
        crate::task_claims::claim_now(),
        None,
    ) {
        Ok(value) => {
            let summary = value
                .get("receipt")
                .map(|receipt| {
                    format!(
                        "Batch applied locally (local receipt only; state=applied_local, remote confirmation pending, not confirmed_by_receipt): confirmed {} rejected {} failed {} indeterminate {}",
                        receipt
                            .get("confirmed")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        receipt.get("rejected").and_then(Value::as_u64).unwrap_or(0),
                        receipt.get("failed").and_then(Value::as_u64).unwrap_or(0),
                        receipt
                            .get("indeterminate")
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                    )
                })
                .unwrap_or_else(|| "Batch processed".to_string());
            structured_result(summary, crate::sync_presentation::enrich_apply_value(&value))
        }
        Err(error) => change_tool_error(&error),
    }
}

/// Re-read a preview against current state (HDB-34 / AG-04).
fn task_change_view(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let actor = match change_actor(args) {
        Ok(actor) => actor,
        Err(error) => return error,
    };
    let token = match change_token(args) {
        Ok(token) => token,
        Err(error) => return error,
    };
    let binding = crate::task_changes::local_binding(project, &actor);
    let claims = crate::task_changes::FileClaimSource::for_project(project);
    match crate::task_changes::view_change(
        project,
        &token,
        &binding,
        &claims,
        crate::task_claims::claim_now(),
        None,
    ) {
        Ok(value) => structured_result("Preview re-read", value),
        Err(error) => change_tool_error(&error),
    }
}

/// Preserve a local proposed candidate (HDB-34 / AG-04).
fn task_change_draft(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let actor = match change_actor(args) {
        Ok(actor) => actor,
        Err(error) => return error,
    };
    let token = match change_token(args) {
        Ok(token) => token,
        Err(error) => return error,
    };
    let Some(task_id) = str_arg(args, "taskId") else {
        return error_result("VALIDATION_ERROR", "taskId is required", None);
    };
    let binding = crate::task_changes::local_binding(project, &actor);
    match crate::task_changes::preserve_draft(
        project,
        &token,
        &binding,
        &task_id,
        str_arg(args, "proposedContent").as_deref(),
        str_arg(args, "reason").as_deref(),
        crate::task_claims::claim_now(),
        None,
    ) {
        Ok(value) => structured_result("Candidate draft preserved", value),
        Err(error) => change_tool_error(&error),
    }
}

/// Rebuild a proposal after a conflict (HDB-34 / AG-04).
fn task_change_redo(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let actor = match change_actor(args) {
        Ok(actor) => actor,
        Err(error) => return error,
    };
    let token = match change_token(args) {
        Ok(token) => token,
        Err(error) => return error,
    };
    let binding = crate::task_changes::local_binding(project, &actor);
    let claims = crate::task_changes::FileClaimSource::for_project(project);
    match crate::task_changes::redo_change(
        project,
        &token,
        &binding,
        &claims,
        crate::task_claims::claim_now(),
        None,
    ) {
        Ok(value) => structured_result("Proposal rebuilt against current state", value),
        Err(error) => change_tool_error(&error),
    }
}

/// Withdraw a proposal without applying it (HDB-378), with the
/// same semantics as the HTTP route and CLI: the presenter must
/// be the recorded binding actor, repeating it is idempotent, a
/// fully applied proposal is refused, and no task claim is
/// released.
fn task_change_withdraw(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let actor = match change_actor(args) {
        Ok(actor) => actor,
        Err(error) => return error,
    };
    let token = match change_token(args) {
        Ok(token) => token,
        Err(error) => return error,
    };
    let binding = crate::task_changes::local_binding(project, &actor);
    match crate::task_changes::withdraw_change(
        project,
        &token,
        &binding,
        crate::task_claims::claim_now(),
        None,
    ) {
        Ok(value) => {
            let withdrawn_token = value
                .get("token")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            structured_result(
                format!(
                    "Proposal withdrawn: {withdrawn_token}; nothing applied and no claim released"
                ),
                value,
            )
        }
        Err(error) => change_tool_error(&error),
    }
}

fn task_explain_eligibility(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    let all = task::load_all_tasks(project).unwrap_or_default();
    match crate::task_claims::explain_task(
        project,
        &task,
        &all,
        str_arg(args, "actor").as_deref(),
        crate::task_claims::claim_now(),
    ) {
        Ok(report) => {
            let value = hodei_boards_backlog::claims::eligibility_json(&report);
            structured_result(
                hodei_boards_backlog::claims::render_eligibility_plain(&report),
                value,
            )
        }
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Native claim (HDB-29) under the compatible file provider.
fn task_claim(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let actor = str_arg(args, "actor").unwrap_or_default();
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    let ttl =
        i64_arg(args, "leaseTtlSeconds").unwrap_or(crate::task_claims::DEFAULT_CLAIM_TTL_SECS);
    match crate::task_claims::claim_task(
        project,
        &task,
        &actor,
        ttl,
        crate::task_claims::claim_now(),
    ) {
        Ok(record) => {
            let value = hodei_boards_backlog::claims::claim_record_json(
                &record,
                hodei_boards_backlog::claims::claim_scope_visibility_for_project(project),
            );
            structured_result(
                format!(
                    "Claimed {} generation {} expires at {}",
                    record.scope, record.generation, record.lease_expires_at_unix
                ),
                value,
            )
        }
        Err(error) => claim_tool_error(&error),
    }
}

/// Renew/release shared handler (HDB-29).
fn task_renew_release(project: &ProjectContext, args: &Map<String, Value>, renew: bool) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let actor = str_arg(args, "actor").unwrap_or_default();
    let generation = i64_arg(args, "generation").unwrap_or(-1);
    if generation < 0 {
        return error_result(
            "VALIDATION_ERROR",
            "generation is required and must be a non-negative integer",
            None,
        );
    }
    // The task must exist in the local corpus for renew/release too;
    // the canonical corpus id is the claim scope.
    let task = match claim_task_target(project, &requested) {
        Ok(task) => task,
        Err(error) => return error,
    };
    // Present the wire generation as a typed reservation bound to
    // this project and the canonical corpus task (HDB-122).
    let presented_generation = match crate::task_claims::ClaimGeneration::new(generation as u64) {
        Some(generation) => generation,
        None => {
            return error_result(
                "VALIDATION_ERROR",
                "generation must be a held generation (a positive integer)",
                None,
            )
        }
    };
    let reservation =
        match crate::task_claims::present_reservation(project, &task, &actor, presented_generation)
        {
            Ok(reservation) => reservation,
            Err(error) => return claim_tool_error(&error),
        };
    let result = if renew {
        let ttl =
            i64_arg(args, "leaseTtlSeconds").unwrap_or(crate::task_claims::DEFAULT_CLAIM_TTL_SECS);
        crate::task_claims::renew_task(project, &reservation, ttl, crate::task_claims::claim_now())
    } else {
        crate::task_claims::release_task(project, &reservation)
    };
    match result {
        Ok(record) => {
            let value = hodei_boards_backlog::claims::claim_record_json(
                &record,
                hodei_boards_backlog::claims::claim_scope_visibility_for_project(project),
            );
            structured_result(
                format!(
                    "{} {} generation {}",
                    if renew { "Renewed" } else { "Released" },
                    record.scope,
                    record.generation
                ),
                value,
            )
        }
        Err(error) => claim_tool_error(&error),
    }
}

fn claim_tool_error(error: &hodei_boards_backlog::claims::ClaimStoreError) -> Value {
    use hodei_boards_core::ClaimError;
    let code = match error {
        hodei_boards_backlog::claims::ClaimStoreError::Claim(ClaimError::Contended { .. })
        | hodei_boards_backlog::claims::ClaimStoreError::Claim(ClaimError::Quarantined {
            ..
        })
        | hodei_boards_backlog::claims::ClaimStoreError::Claim(ClaimError::StaleGeneration {
            ..
        })
        | hodei_boards_backlog::claims::ClaimStoreError::Claim(ClaimError::ProviderMismatch {
            ..
        }) => "CLAIM_CONFLICT",
        _ => "VALIDATION_ERROR",
    };
    error_result(code, &error.to_string(), None)
}

/// Lists the tasks of the board.
fn task_list(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let status = str_arg(args, "status");
    let types = list_arg(args, "type").unwrap_or_default();
    let projects = list_arg(args, "project").unwrap_or_default();
    let assignee = str_arg(args, "assignee");
    let unassigned = bool_arg(args, "unassigned").unwrap_or(false);
    let milestone = str_arg(args, "milestone");
    let labels = list_arg(args, "labels").unwrap_or_default();
    let search = str_arg(args, "search").filter(|value| !value.trim().is_empty());
    let needs_feedback = bool_arg(args, "needsFeedback").unwrap_or(false);
    let ready = bool_arg(args, "ready").unwrap_or(false);
    let limit = number_arg(args, "limit").map(|value| value as usize);
    if assignee.is_some() && unassigned {
        return error_result(
            "VALIDATION_ERROR",
            "unassigned cannot be combined with assignee.",
            None,
        );
    }
    let config = &project.config;
    if is_draft_status(status.as_deref()) {
        if needs_feedback {
            return text_result("No tasks found.");
        }
        let drafts = lifecycle::list_drafts(project);
        let filters = TaskFilterOptions {
            query: search.clone(),
            status: if search.is_some() || !types.is_empty() || !projects.is_empty() {
                vec!["Draft".to_string()]
            } else {
                Vec::new()
            },
            task_type: types,
            project: projects,
            assignee: assignee.clone().into_iter().collect(),
            unassigned,
            labels: labels.clone(),
            label_match: LabelMatchMode::All,
            needs_feedback: false,
            ..TaskFilterOptions::default()
        };
        let matched: Vec<&task::Task> = search_tasks(&drafts, "", &filters);
        let (resolver, matcher) = milestone.as_deref().map_or((None, None), |query| {
            let (resolver, matcher) = milestone_filter(project, query, &drafts);
            (Some(resolver), Some(matcher))
        });
        let mut selected: Vec<task::Task> = matched
            .into_iter()
            .filter(|candidate| {
                if let (Some(resolver), Some(matcher)) = (&resolver, &matcher) {
                    if !matcher.matches(candidate.milestone.as_deref().unwrap_or(""), resolver) {
                        return false;
                    }
                }
                if ready {
                    let corpus = readiness_corpus(project);
                    if !task::task_readiness(candidate, &corpus, config).is_ready {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        if selected.is_empty() {
            return text_result("No tasks found.");
        }
        selected = task::sort_tasks(&selected, None, config);
        if let Some(limit) = limit {
            selected.truncate(limit);
        }
        let mut lines: Vec<String> = vec!["Draft:".to_string()];
        for candidate in &selected {
            lines.push(format_task_summary_line(candidate, false));
        }
        return text_result(lines.join("\n"));
    }

    let all_active = task::load_tasks(project).unwrap_or_default();
    let filters = TaskFilterOptions {
        query: search.clone(),
        status: status.clone().into_iter().collect(),
        task_type: types,
        project: projects,
        assignee: assignee.clone().into_iter().collect(),
        unassigned,
        labels: labels.clone(),
        label_match: LabelMatchMode::All,
        needs_feedback,
        ..TaskFilterOptions::default()
    };
    let matched = search_tasks(&all_active, search.as_deref().unwrap_or(""), &filters);
    let milestone_matcher = milestone.as_deref().map(|query| {
        let (resolver, matcher) = milestone_filter(project, query, &all_active);
        (resolver, matcher)
    });
    let corpus = if ready {
        readiness_corpus(project)
    } else {
        Vec::new()
    };
    let mut selected: Vec<task::Task> = matched
        .into_iter()
        .filter(|candidate| {
            if let Some((resolver, matcher)) = &milestone_matcher {
                if !matcher.matches(candidate.milestone.as_deref().unwrap_or(""), resolver) {
                    return false;
                }
            }
            if ready && !task::task_readiness(candidate, &corpus, config).is_ready {
                return false;
            }
            true
        })
        .cloned()
        .collect();
    if selected.is_empty() {
        return text_result("No tasks found.");
    }
    selected = task::sort_tasks(&selected, None, config);
    let sections = task::section_tasks(&selected, None, &config.statuses);
    let mut content_items: Vec<Value> = Vec::new();
    let mut remaining = limit;
    for (section_status, bucket) in sections {
        let limited: Vec<task::Task> = match remaining {
            Some(remaining) => bucket.into_iter().take(remaining).collect(),
            None => bucket,
        };
        if let Some(remaining) = remaining.as_mut() {
            *remaining = remaining.saturating_sub(limited.len());
        }
        if limited.is_empty() {
            continue;
        }
        let title = section_status
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "No Status".to_string());
        let mut lines: Vec<String> = vec![format!("{title}:")];
        for candidate in &limited {
            lines.push(format_task_summary_line(candidate, false));
        }
        content_items.push(json!({"type": "text", "text": lines.join("\n")}));
    }
    if content_items.is_empty() {
        content_items.push(json!({"type": "text", "text": "No tasks found."}));
    }
    json!({"content": content_items})
}

/// Searches the tasks of the board.
fn task_search(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let query = str_arg(args, "query")
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    let modified_files: Vec<String> = args
        .get("modifiedFiles")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let types = list_arg(args, "type").unwrap_or_default();
    let projects = list_arg(args, "project").unwrap_or_default();
    if query.is_empty() && modified_files.is_empty() && types.is_empty() && projects.is_empty() {
        return error_result(
            "VALIDATION_ERROR",
            "Search query, modifiedFiles, type filter, or project filter is required",
            None,
        );
    }
    let status = str_arg(args, "status");
    let priority = str_arg(args, "priority");
    let limit = number_arg(args, "limit").map(|value| value as usize);
    let display_query = if query.is_empty() {
        modified_files.join(", ")
    } else {
        query.clone()
    };
    let filters = TaskFilterOptions {
        query: if query.is_empty() {
            None
        } else {
            Some(query.clone())
        },
        status: if is_draft_status(status.as_deref()) {
            vec!["Draft".to_string()]
        } else {
            status.into_iter().collect()
        },
        task_type: types,
        project: projects,
        priority: priority.into_iter().collect(),
        modified_files,
        ..TaskFilterOptions::default()
    };
    let corpus: Vec<task::Task> = if is_draft_status(filters.status.first().map(String::as_str)) {
        lifecycle::list_drafts(project)
    } else {
        let mut tasks = task::load_all_tasks(project).unwrap_or_default();
        tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
        tasks
    };
    let mut selected: Vec<task::Task> = search_tasks(&corpus, &query, &filters)
        .into_iter()
        .cloned()
        .collect();
    if let Some(limit) = limit {
        selected.truncate(limit);
    }
    if selected.is_empty() {
        return text_result(format!("No tasks found for \"{display_query}\"."));
    }
    let mut lines: Vec<String> = vec!["Tasks:".to_string()];
    for candidate in &selected {
        lines.push(format_task_summary_line(candidate, true));
    }
    text_result(lines.join("\n"))
}


/// Builds the shared local identity for cursor binding (HDB-362):
/// canonical root and the local principal, like CLI and HTTP local.
/// The project slot is the workspace manifest key when this
/// project is listed in an enclosing workspace (the key the GUI
/// workspace mode marks), empty otherwise.
fn local_query_identity(project: &ProjectContext) -> crate::query_core::QueryIdentity {
    let root = std::fs::canonicalize(&project.root)
        .unwrap_or_else(|_| project.root.clone())
        .to_string_lossy()
        .into_owned();
    crate::query_core::QueryIdentity {
        project_id: crate::query_core::workspace_project_id_for_root(&project.root),
        root,
        source: "local".to_string(),
        principal: "local".to_string(),
    }
}

/// Maps one core query failure to the MCP error shape (HDB-362):
/// 400 is a validation error, 409 a stale cursor; neither carries
/// record content.
fn query_tool_error(error: &crate::query_core::QueryError) -> Value {
    let code = if error.status() == 409 {
        "STALE_CURSOR"
    } else {
        "VALIDATION_ERROR"
    };
    error_result(code, error.message(), None)
}

/// Reads the integer `limit` argument through the shared parser.
fn limit_arg(args: &Map<String, Value>) -> Result<Option<String>, Value> {
    match number_arg(args, "limit") {
        None => Ok(None),
        Some(value) if value.fract() == 0.0 => Ok(Some((value as i64).to_string())),
        Some(_) => Err(error_result(
            "VALIDATION_ERROR",
            "limit must be an integer between 1 and 100.",
            None,
        )),
    }
}

/// Reads one board-cards page through the shared query core.
fn board_cards(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let limit_raw = match limit_arg(args) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let limit = match crate::query_core::parse_limit_value(limit_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return query_tool_error(&error),
    };
    // Blank statusId is a validation error on every surface
    // (HTTP, CLI, WebMCP give 400); never a silent global read.
    let status_id = str_arg(args, "statusId");
    if status_id
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return error_result("VALIDATION_ERROR", "invalid statusId", None);
    }
    let (loaded, _) = match task::load_tasks_card_light(project) {
        Ok(pair) => pair,
        Err(error) => {
            return error_result("STORAGE_ERROR", &error.to_string(), None);
        }
    };
    let configured = crate::query_core::configured_statuses(&project.config);
    let identity = local_query_identity(project);
    let request = crate::query_core::BoardCardsRequest {
        status_id,
        limit,
        after: str_arg(args, "after"),
    };
    match crate::query_core::board_cards_page(
        loaded,
        &configured,
        &project.config,
        &identity,
        &request,
    ) {
        Ok(page) => {
            // Live claim dimension (HDB-378): same local file
            // store enrichment as the CLI and the local HTTP board.
            let mut page = page;
            crate::query_core::enrich_board_claims_file_store(project, &mut page);
            structured_result(
                format!("{} cards (total {})", page.items.len(), page.total_visible),
                crate::query_core::page_json(&page, &identity.root),
            )
        }
        Err(error) => query_tool_error(&error),
    }
}

/// Reads one history-tasks page through the shared query core.
fn history_tasks(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let limit_raw = match limit_arg(args) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let limit = match crate::query_core::parse_limit_value(limit_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return query_tool_error(&error),
    };
    let scope = match crate::query_core::parse_history_scope(str_arg(args, "scope").as_deref()) {
        Ok(value) => value,
        Err(error) => return query_tool_error(&error),
    };
    let unknown_date = match bool_arg(args, "unknownDate") {
        Some(value) => value,
        None => match str_arg(args, "unknownDate") {
            Some(raw) => match crate::query_core::parse_unknown_date(Some(&raw)) {
                Ok(value) => value,
                Err(error) => return query_tool_error(&error),
            },
            None => false,
        },
    };
    let tz_raw = number_arg(args, "tzOffsetMinutes").map(|v| (v as i64).to_string());
    let tz_offset_minutes =
        match crate::query_core::parse_tz_offset_minutes(tz_raw.as_deref()) {
            Ok(value) => value,
            Err(error) => return query_tool_error(&error),
        };
    let mut active_visible: Vec<task::Task> = Vec::new();
    if matches!(
        scope,
        crate::query_core::HistoryScope::Completed | crate::query_core::HistoryScope::All
    ) {
        match task::load_tasks_card_light(project) {
            Ok((tasks, _)) => active_visible = tasks,
            Err(error) => return error_result("STORAGE_ERROR", &error.to_string(), None),
        }
    }
    let mut archived_visible: Vec<task::Task> = Vec::new();
    if matches!(
        scope,
        crate::query_core::HistoryScope::Archived | crate::query_core::HistoryScope::All
    ) {
        match task::load_archived_tasks_card_light(project) {
            Ok((tasks, _)) => archived_visible = tasks,
            Err(error) => return error_result("STORAGE_ERROR", &error.to_string(), None),
        }
    }
    let configured = crate::query_core::configured_statuses(&project.config);
    let identity = local_query_identity(project);
    let text = |name: &str| str_arg(args, name).filter(|v| !v.trim().is_empty());
    let request = crate::query_core::HistoryTasksRequest {
        scope,
        from: text("from"),
        until: text("until"),
        q: text("q"),
        assignee: text("assignee"),
        tag: text("tag"),
        milestone: text("milestone"),
        unknown_date,
        tz_offset_minutes,
        limit,
        after: str_arg(args, "after"),
    };
    match crate::query_core::history_tasks_page(
        active_visible,
        archived_visible,
        &configured,
        &project.config,
        &identity,
        &request,
    ) {
        Ok(page) => structured_result(
            format!("{} tasks (total {})", page.items.len(), page.total_visible),
            crate::query_core::page_json(&page, &identity.root),
        ),
        Err(error) => query_tool_error(&error),
    }
}

/// Creates one task.
fn task_create(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    if args.get("ordinal").is_some_and(Value::is_null) {
        return error_result(
            "VALIDATION_ERROR",
            "Ordinal must be a non-negative number.",
            None,
        );
    }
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
        acceptance_criteria_items: Vec::new(),
        definition_of_done_add: list_arg(args, "definitionOfDoneAdd").unwrap_or_default(),
        disable_definition_of_done_defaults: bool_arg(args, "disableDefinitionOfDoneDefaults")
            .unwrap_or(false),
        implementation_plan: None,
        implementation_notes: None,
        final_summary: str_arg(args, "finalSummary"),
    };
    let intent = str_arg(args, "intentKey").map(|key| {
        mutate::CreateTaskIntent::new(
            key,
            "local-single-user",
            mutate::TASK_CREATE_INTENT_OPERATION,
        )
    });
    match mutate::create_task_with_intent(project, input, None, &[], intent.as_ref()) {
        Ok(created) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(render_task(project, &created.task, &all))
        }
        Err(error) => {
            let code = if matches!(error, mutate::MutationError::IntentConflict { .. }) {
                "CONFLICT"
            } else if matches!(error, mutate::MutationError::IntentIncomplete { .. }) {
                "CREATE_INTENT_INCOMPLETE"
            } else {
                "VALIDATION_ERROR"
            };
            error_result(code, &error.to_string(), None)
        }
    }
}

/// Builds the edit input of the task edit tool.
fn task_edit_input(args: &Map<String, Value>) -> EditTaskInput {
    EditTaskInput {
        title: str_arg(args, "title"),
        description: str_arg(args, "description"),
        status: str_arg(args, "status"),
        assignee: clearable_list_arg(args, "assignee"),
        labels: clearable_list_arg(args, "labels"),
        add_labels: list_arg(args, "addLabels").unwrap_or_default(),
        remove_labels: list_arg(args, "removeLabels").unwrap_or_default(),
        priority: str_arg(args, "priority"),
        task_type: str_arg(args, "type"),
        project: str_arg(args, "project"),
        due_date: Patch::from(
            args.get("dueDate")
                .map(|value| value.as_str().map(str::to_string)),
        ),
        milestone: Patch::from(
            args.get("milestone")
                .map(|value| value.as_str().map(str::to_string)),
        ),
        ordinal: number_arg(args, "ordinal").map(|value| value as i64),
        dependencies: clearable_list_arg(args, "dependencies"),
        add_dependencies: Vec::new(),
        remove_dependencies: Vec::new(),
        references: clearable_list_arg(args, "references"),
        add_references: list_arg(args, "addReferences").unwrap_or_default(),
        remove_references: list_arg(args, "removeReferences").unwrap_or_default(),
        documentation: clearable_list_arg(args, "documentation"),
        add_documentation: list_arg(args, "addDocumentation").unwrap_or_default(),
        remove_documentation: list_arg(args, "removeDocumentation").unwrap_or_default(),
        modified_files: trimmed_list_arg(args, "modifiedFiles"),
        acceptance_criteria_set: list_arg(args, "acceptanceCriteriaSet"),
        acceptance_criteria_items_set: None,
        add_acceptance_criteria: list_arg(args, "acceptanceCriteriaAdd").unwrap_or_default(),
        remove_acceptance_criteria: index_list(args, "acceptanceCriteriaRemove"),
        check_acceptance_criteria: index_list(args, "acceptanceCriteriaCheck"),
        uncheck_acceptance_criteria: index_list(args, "acceptanceCriteriaUncheck"),
        add_definition_of_done: list_arg(args, "definitionOfDoneAdd").unwrap_or_default(),
        remove_definition_of_done: index_list(args, "definitionOfDoneRemove")
            .into_iter()
            .map(|value| value as i64)
            .collect(),
        check_definition_of_done: index_list(args, "definitionOfDoneCheck")
            .into_iter()
            .map(|value| value as i64)
            .collect(),
        uncheck_definition_of_done: index_list(args, "definitionOfDoneUncheck")
            .into_iter()
            .map(|value| value as i64)
            .collect(),
        implementation_plan: str_arg(args, "planSet")
            .or_else(|| str_arg(args, "implementationPlan")),
        append_implementation_plan: list_arg(args, "planAppend").unwrap_or_default(),
        clear_implementation_plan: bool_arg(args, "planClear").unwrap_or(false),
        implementation_notes: str_arg(args, "notesSet")
            .or_else(|| str_arg(args, "implementationNotes")),
        append_implementation_notes: list_arg(args, "notesAppend").unwrap_or_default(),
        clear_implementation_notes: bool_arg(args, "notesClear").unwrap_or(false),
        final_summary: str_arg(args, "finalSummary"),
        append_final_summary: list_arg(args, "finalSummaryAppend").unwrap_or_default(),
        clear_final_summary: bool_arg(args, "finalSummaryClear").unwrap_or(false),
        comments_append: list_arg(args, "commentsAppend").unwrap_or_default(),
        comment_author: str_arg(args, "commentAuthor"),
        ask_question: None,
        answer_question: None,
        question_link: None,
        extension: None,
        expected_revision: str_arg(args, "expectedRevision"),
        frozen_updated_date: None,
    }
}

/// Canonical code for one task-edit mutation failure (HDB-124):
/// a stale `expectedRevision` is `TASK_CHANGED`, the same code
/// the local API and the change preview/apply flow emit, with
/// the shared domain message; every other failure keeps the
/// historical `VALIDATION_ERROR` mapping.
fn task_edit_error_code(error: &mutate::MutationError) -> &'static str {
    if matches!(error, mutate::MutationError::TaskChanged { .. }) {
        hodei_boards_core::CODE_TASK_CHANGED
    } else {
        "VALIDATION_ERROR"
    }
}

/// Canonical code for one lifecycle failure on the edit path: a
/// draft edit rejected for a moved revision is `TASK_CHANGED`
/// exactly like a task edit.
fn lifecycle_edit_error_code(error: &lifecycle::LifecycleError) -> &'static str {
    match error {
        lifecycle::LifecycleError::Mutation(inner) => task_edit_error_code(inner),
        _ => "VALIDATION_ERROR",
    }
}

/// Edits one task or draft.
fn task_edit(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    if args.get("ordinal").is_some_and(Value::is_null) {
        return error_result(
            "VALIDATION_ERROR",
            "Ordinal must be a non-negative number.",
            None,
        );
    }
    let input = task_edit_input(args);
    let draft_reference = lifecycle::resolve_draft_path(project, &requested)
        .ok()
        .flatten();
    if draft_reference.is_some() {
        let requested_status = input.status.clone();
        let wants_draft = is_draft_status(requested_status.as_deref());
        if requested_status.is_some() && !wants_draft {
            let mut draft_input = input.clone();
            draft_input.status = None;
            if let Err(error) = lifecycle::edit_draft(project, &requested, draft_input) {
                return error_result(lifecycle_edit_error_code(&error), &error.to_string(), None);
            }
            let promoted = match lifecycle::promote_draft(project, &requested) {
                Ok(promoted) => promoted,
                Err(error) => return error_result("VALIDATION_ERROR", &error.to_string(), None),
            };
            let status_input = EditTaskInput {
                status: requested_status,
                ..EditTaskInput::default()
            };
            match mutate::edit_task(project, &promoted.id, status_input) {
                Ok(edited) => {
                    let all = task::load_all_tasks(project).unwrap_or_default();
                    return text_result(render_task(project, &edited.task, &all));
                }
                Err(error) => {
                    return error_result(task_edit_error_code(&error), &error.to_string(), None)
                }
            }
        }
        return match lifecycle::edit_draft(project, &requested, input) {
            Ok(edited) => {
                let all = task::load_all_tasks(project).unwrap_or_default();
                text_result(render_task(project, &edited.task, &all))
            }
            Err(error) => error_result(lifecycle_edit_error_code(&error), &error.to_string(), None),
        };
    }
    if is_draft_status(input.status.as_deref()) {
        let mut task_input = input.clone();
        task_input.status = None;
        if let Err(error) = mutate::edit_task(project, &requested, task_input) {
            return error_result(task_edit_error_code(&error), &error.to_string(), None);
        }
        return match lifecycle::demote_task_as_draft(project, &requested) {
            Ok(outcome) => {
                let all = task::load_all_tasks(project).unwrap_or_default();
                let drafts = lifecycle::list_drafts(project);
                let draft = drafts
                    .iter()
                    .find(|candidate| candidate.id.eq_ignore_ascii_case(&outcome.task_id))
                    .or_else(|| drafts.last());
                let summary = if outcome.cleaned_task_ids.is_empty() {
                    None
                } else {
                    Some(format!(
                        "Removed references to {} from {}.",
                        requested,
                        outcome.cleaned_task_ids.join(", ")
                    ))
                };
                match draft {
                    Some(draft) => {
                        let rendered = render_task(project, draft, &all);
                        text_result(match summary {
                            Some(summary) => format!("{summary}\n\n{rendered}"),
                            None => rendered,
                        })
                    }
                    None => error_result(
                        "VALIDATION_ERROR",
                        &format!("Task not found: {requested}"),
                        None,
                    ),
                }
            }
            Err(error) => error_result(lifecycle_edit_error_code(&error), &error.to_string(), None),
        };
    }
    match mutate::edit_task(project, &requested, input) {
        Ok(edited) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(render_task(project, &edited.task, &all))
        }
        Err(error) => {
            let code = task_edit_error_code(&error);
            let message = error.to_string();
            let message = if matches!(error, mutate::MutationError::NotFound { .. }) {
                format!("Task not found: {requested}")
            } else {
                message
            };
            error_result(code, &message, None)
        }
    }
}

/// Moves one task or draft off the board.
fn task_archive(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    if let Ok(draft) = lifecycle::view_draft(project, &requested) {
        return match lifecycle::archive_draft(project, &requested) {
            Ok(_) => {
                let all = task::load_all_tasks(project).unwrap_or_default();
                text_result(format!(
                    "Archived draft {}.\n\n{}",
                    draft.id,
                    render_task(project, &draft, &all)
                ))
            }
            Err(error) => lifecycle_error(&error, &requested),
        };
    }
    let task = match lifecycle::find_task(project, &requested) {
        Ok(task) => task,
        Err(error) => return lifecycle_error(&error, &requested),
    };
    match lifecycle::archive_task(project, &task.id) {
        Ok(archived) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(format!(
                "Archived task {}.\n\n{}",
                archived.id,
                render_task(project, &archived, &all)
            ))
        }
        Err(error) => lifecycle_error(&error, &requested),
    }
}

/// Moves one archived task back to the board.
fn task_restore(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match lifecycle::find_task(project, &requested) {
        Ok(task) => task,
        Err(error) => return lifecycle_error(&error, &requested),
    };
    match lifecycle::restore_task(project, &task.id) {
        Ok(restored) => {
            let all = task::load_all_tasks(project).unwrap_or_default();
            text_result(format!(
                "Restored task {}.\n\n{}",
                restored.id,
                render_task(project, &restored, &all)
            ))
        }
        Err(error) => lifecycle_error(&error, &requested),
    }
}

/// Deletes one archived task.
fn task_delete(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let task = match lifecycle::find_task(project, &requested) {
        Ok(task) => task,
        Err(error) => return lifecycle_error(&error, &requested),
    };
    match lifecycle::delete_task(project, &task.id) {
        Ok(outcome) => {
            let mut lines = vec![format!("Deleted task {}.", outcome.task_id)];
            if !outcome.cleaned_task_ids.is_empty() {
                lines.push(format!(
                    "Removed references to {} from {}.",
                    outcome.task_id,
                    outcome.cleaned_task_ids.join(", ")
                ));
            }
            text_result(lines.join("\n"))
        }
        Err(error) => lifecycle_error(&error, &requested),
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
        Err(_) => error_result(
            "INTERNAL_ERROR",
            "An unexpected error occurred",
            Some(json!({})),
        ),
    }
}

/// Lists the milestones of the project.
fn milestone_list(project: &ProjectContext) -> Value {
    let active = milestones::list_active_milestones(project);
    let archived = milestones::list_archived_milestones(project);
    let mut reserved_id_keys: HashSet<String> = HashSet::new();
    for milestone in active.iter().chain(archived.iter()) {
        reserved_id_keys.extend(milestones::build_milestone_match_keys(&milestone.id, &[]));
    }
    let mut active_title_counts: HashMap<String, usize> = HashMap::new();
    for milestone in &active {
        let title_key = milestones::milestone_key(&milestone.title);
        if title_key.is_empty() {
            continue;
        }
        *active_title_counts.entry(title_key).or_insert(0) += 1;
    }
    let mut file_milestone_keys: HashSet<String> = HashSet::new();
    for milestone in &active {
        file_milestone_keys.extend(milestones::build_milestone_match_keys(&milestone.id, &[]));
        let title_key = milestones::milestone_key(&milestone.title);
        if !title_key.is_empty()
            && !reserved_id_keys.contains(&title_key)
            && active_title_counts.get(&title_key).copied().unwrap_or(0) == 1
        {
            file_milestone_keys.insert(title_key);
        }
    }
    let active_titles: HashSet<String> = active
        .iter()
        .map(|milestone| milestones::milestone_key(&milestone.title))
        .filter(|key| !key.is_empty())
        .collect();
    let mut archived_keys: HashSet<String> = HashSet::new();
    for milestone in &archived {
        let id_key = milestones::milestone_key(&milestone.id);
        if !id_key.is_empty() {
            archived_keys.insert(id_key);
        }
        let title_key = milestones::milestone_key(&milestone.title);
        if !title_key.is_empty() && !active_titles.contains(&title_key) {
            archived_keys.insert(title_key);
        }
    }
    let tasks = task::load_tasks(project).unwrap_or_default();
    let mut discovered: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for task_row in &tasks {
        let normalized =
            milestones::normalize_milestone_name(task_row.milestone.as_deref().unwrap_or_default());
        if normalized.is_empty() {
            continue;
        }
        let canonical_value =
            milestones::resolve_milestone_storage_value(&normalized, &active, &archived);
        let key = milestones::milestone_key(&canonical_value);
        if seen.insert(key.clone()) {
            discovered.push((key, canonical_value));
        }
    }
    let mut unconfigured: Vec<String> = discovered
        .iter()
        .filter(|(key, _)| !file_milestone_keys.contains(key) && !archived_keys.contains(key))
        .map(|(_, value)| value.clone())
        .collect();
    unconfigured.sort_by(|left, right| locale_compare(left, right));
    let mut archived_task_values: Vec<String> = discovered
        .iter()
        .filter(|(key, _)| !file_milestone_keys.contains(key) && archived_keys.contains(key))
        .map(|(_, value)| value.clone())
        .collect();
    archived_task_values.sort_by(|left, right| locale_compare(left, right));

    let milestone_lines: Vec<String> = active
        .iter()
        .map(|milestone| match milestone.due_date.as_deref() {
            Some(due) if !due.trim().is_empty() => format!(
                "{}: {} (due {})",
                milestone.id,
                milestone.title,
                format_utc_date_for_display(due, false)
            ),
            _ => format!("{}: {}", milestone.id, milestone.title),
        })
        .collect();
    let blocks = vec![
        format_list_block(&format!("Milestones ({}):", active.len()), &milestone_lines),
        format_list_block(
            &format!(
                "Milestones found on tasks without files ({}):",
                unconfigured.len()
            ),
            &unconfigured,
        ),
        format_list_block(
            &format!(
                "Archived milestone values still on tasks ({}):",
                archived_task_values.len()
            ),
            &archived_task_values,
        ),
        "Hint: use milestone_add to create milestone files, milestone_rename / milestone_remove to manage, milestone_archive to archive.".to_string(),
    ];
    text_result(blocks.join("\n\n"))
}

/// Compares milestone names with a locale-like ordering.
fn locale_compare(left: &str, right: &str) -> std::cmp::Ordering {
    let lowered = left.to_lowercase().cmp(&right.to_lowercase());
    if lowered == std::cmp::Ordering::Equal {
        left.cmp(right)
    } else {
        lowered
    }
}

/// Formats one list block with a title and indented items.
fn format_list_block(title: &str, items: &[String]) -> String {
    if items.is_empty() {
        return format!("{title}\n  (none)");
    }
    let lines: Vec<String> = items.iter().map(|item| format!("  - {item}")).collect();
    format!("{title}\n{}", lines.join("\n"))
}

/// Formats the task identifiers of a milestone summary, capped at twenty.
fn format_task_id_list(task_ids: &[String]) -> String {
    if task_ids.is_empty() {
        return String::new();
    }
    const LIMIT: usize = 20;
    let shown = task_ids
        .iter()
        .take(LIMIT)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if task_ids.len() > LIMIT {
        format!("{shown} (and {} more)", task_ids.len() - LIMIT)
    } else {
        shown
    }
}

/// Maps a milestone failure to the MCP error surface.
fn milestone_error_result(error: MilestoneError) -> Value {
    match error {
        MilestoneError::NotFound(message) => error_result("NOT_FOUND", &message, None),
        MilestoneError::Validation(message) => error_result("VALIDATION_ERROR", &message, None),
        MilestoneError::Io { .. } => error_result("OPERATION_FAILED", &error.to_string(), None),
    }
}

/// Creates one milestone.
fn milestone_add(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let name = milestones::normalize_milestone_name(&str_arg(args, "name").unwrap_or_default());
    if name.is_empty() {
        return error_result("VALIDATION_ERROR", "Milestone name cannot be empty.", None);
    }
    let due_date = match args.get("dueDate") {
        Some(Value::String(value)) => Some(value.as_str()),
        _ => None,
    };
    match milestones::add_milestone(
        project,
        &name,
        str_arg(args, "description").as_deref(),
        due_date,
    ) {
        Ok(milestone) => {
            let mut text = format!(
                "Created milestone \"{}\" ({}).",
                milestone.title, milestone.id
            );
            if let Some(due) = milestone
                .due_date
                .as_deref()
                .filter(|value| !value.trim().is_empty())
            {
                text.push_str(&format!(
                    "\nDue: {}",
                    format_utc_date_for_display(due, false)
                ));
            }
            text_result(text)
        }
        Err(error) => milestone_error_result(error),
    }
}

/// Renames one milestone.
fn milestone_rename(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let from = milestones::normalize_milestone_name(&str_arg(args, "from").unwrap_or_default());
    let to = milestones::normalize_milestone_name(&str_arg(args, "to").unwrap_or_default());
    if from.is_empty() || to.is_empty() {
        return error_result(
            "VALIDATION_ERROR",
            "Both 'from' and 'to' milestone names are required.",
            None,
        );
    }
    let update_tasks = bool_arg(args, "updateTasks").unwrap_or(true);
    let due_date = match args.get("dueDate") {
        None => DueDateChange::Keep,
        Some(Value::Null) => DueDateChange::Clear,
        Some(Value::String(value)) if value.trim().is_empty() => DueDateChange::Clear,
        Some(Value::String(value)) => DueDateChange::Set(value.clone()),
        _ => DueDateChange::Keep,
    };
    let options = RenameMilestoneOptions {
        update_tasks,
        due_date,
    };
    match milestones::rename_milestone(project, &from, &to, &options) {
        Ok(outcome) => {
            let due_date_display = outcome
                .due_date
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .map(|due| format_utc_date_for_display(due, false));
            let task_list_display = format_task_id_list(&outcome.updated_task_ids);
            text_result(present_rename_outcome(
                &outcome,
                due_date_display,
                &task_list_display,
            ))
        }
        Err(error) => milestone_error_result(error),
    }
}

/// Removes one milestone.
fn milestone_remove(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let name = milestones::normalize_milestone_name(&str_arg(args, "name").unwrap_or_default());
    if name.is_empty() {
        return error_result("VALIDATION_ERROR", "Milestone name cannot be empty.", None);
    }
    let handling = match str_arg(args, "taskHandling").as_deref() {
        Some("keep") => TaskHandling::Keep,
        Some("reassign") => TaskHandling::Reassign,
        _ => TaskHandling::Clear,
    };
    let reassign_to = str_arg(args, "reassignTo");
    match milestones::remove_milestone(project, &name, handling, reassign_to.as_deref()) {
        Ok(outcome) => {
            let mut lines = vec![format!(
                "Removed milestone \"{}\" ({}).",
                outcome.title, outcome.id
            )];
            match outcome.handling {
                TaskHandling::Keep => {
                    lines.push(
                        "Kept task milestone values unchanged (taskHandling=keep).".to_string(),
                    );
                }
                TaskHandling::Reassign => {
                    let count = outcome.updated_task_ids.len();
                    let target_summary = format!(
                        "\"{}\" ({})",
                        outcome.reassign_title.unwrap_or_default(),
                        outcome.reassign_id.unwrap_or_default()
                    );
                    lines.push(format!(
                        "Reassigned {count} local task{} to {target_summary}: {}",
                        if count == 1 { "" } else { "s" },
                        format_task_id_list(&outcome.updated_task_ids)
                    ));
                }
                TaskHandling::Clear => {
                    let count = outcome.updated_task_ids.len();
                    lines.push(format!(
                        "Cleared milestone for {count} local task{}: {}",
                        if count == 1 { "" } else { "s" },
                        format_task_id_list(&outcome.updated_task_ids)
                    ));
                }
            }
            text_result(lines.join("\n"))
        }
        Err(error) => milestone_error_result(error),
    }
}

/// Archives one milestone.
fn milestone_archive(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let name = milestones::normalize_milestone_name(&str_arg(args, "name").unwrap_or_default());
    if name.is_empty() {
        return error_result("VALIDATION_ERROR", "Milestone name cannot be empty.", None);
    }
    match milestones::archive_milestone(project, &name) {
        Ok(outcome) => {
            let id_suffix = if outcome.id.is_empty() {
                String::new()
            } else {
                format!(" ({})", outcome.id)
            };
            text_result(format!(
                "Archived milestone \"{}\"{id_suffix}.",
                outcome.title
            ))
        }
        Err(error) => milestone_error_result(error),
    }
}

/// Normalizes Definition of Done default items as the MCP surface stores them.
fn normalize_dod_items(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

/// Formats normalized Definition of Done default items.
fn format_dod_defaults_items(items: &[String]) -> String {
    if items.is_empty() {
        return "Project Definition of Done defaults (0):\n  (none)".to_string();
    }
    let lines: Vec<String> = items
        .iter()
        .enumerate()
        .map(|(index, item)| format!("  {}. {item}", index + 1))
        .collect();
    format!(
        "Project Definition of Done defaults ({}):\n{}",
        items.len(),
        lines.join("\n")
    )
}

/// Loads a fresh project context so config edits are visible to later calls.
///
/// The reload picks up configuration changes only: the checkout
/// pinned when the session opened (HDB-69) is carried over, so a
/// branch change, detached HEAD, or moved worktree still refuses
/// the next write instead of silently re-pinning the session to
/// whatever the root resolves to now. Reads keep working against
/// the fresh configuration.
fn reload_project(project: &ProjectContext) -> Option<ProjectContext> {
    let mut fresh = ProjectContext::open(&project.root).ok()?;
    if project.checkout.is_some() {
        fresh.checkout = project.checkout.clone();
    }
    Some(fresh)
}

/// Reads the project Definition of Done defaults.
fn dod_get(project: &ProjectContext) -> Value {
    let Some(fresh) = reload_project(project) else {
        return error_result(
            "NOT_FOUND",
            "Backlog config not found. Initialize Backlog.md first.",
            None,
        );
    };
    let items = normalize_dod_items(
        fresh
            .config
            .definition_of_done
            .as_deref()
            .unwrap_or_default(),
    );
    text_result(format_dod_defaults_items(&items))
}

/// Replaces the project Definition of Done defaults.
fn dod_upsert(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let items = normalize_dod_items(&list_arg(args, "items").unwrap_or_default());
    let Some(mut fresh) = reload_project(project) else {
        return error_result(
            "NOT_FOUND",
            "Backlog config not found. Initialize Backlog.md first.",
            None,
        );
    };
    if let Err(error) = fresh.ensure_checkout_unchanged() {
        return error_result("VALIDATION_ERROR", &error.to_string(), None);
    }
    fresh.config.definition_of_done = Some(items.clone());
    match fresh.save_config() {
        Ok(()) => text_result(format!(
            "Updated project Definition of Done defaults.\n\n{}",
            format_dod_defaults_items(&items)
        )),
        Err(error) => error_result("VALIDATION_ERROR", &error.to_string(), None),
    }
}

/// Formats the tags of a document for a metadata line.
fn format_document_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "(none)".to_string()
    } else {
        tags.join(", ")
    }
}

/// Formats the stored path of a document, or a placeholder when unknown.
fn document_display_path(document: &Document) -> String {
    if document.path.trim().is_empty() {
        "(unknown)".to_string()
    } else {
        document.path.clone()
    }
}

/// Formats one document summary line.
fn format_document_summary_line(document: &Document) -> String {
    if document.kind == DocumentKind::File {
        return format!(
            "  {} - {} (path: {})",
            document_selector(document),
            document.title,
            document.path
        );
    }
    let mut metadata = vec![
        format!("type: {}", document.doc_type),
        format!("path: {}", document_display_path(document)),
        format!(
            "created: {}",
            format_utc_date_for_display(&document.created_date, true)
        ),
    ];
    if let Some(updated) = document
        .updated_date
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        metadata.push(format!(
            "updated: {}",
            format_utc_date_for_display(updated, true)
        ));
    }
    metadata.push(format!("tags: {}", format_document_tags(&document.tags)));
    format!(
        "  {} - {} ({})",
        document.id,
        document.title,
        metadata.join(", ")
    )
}

/// Builds the header lines of one document view.
fn document_header_lines(document: &Document) -> Vec<String> {
    if document.kind == DocumentKind::File {
        return vec![
            document.title.clone(),
            format!("Path: {}", document.path),
            format!("Selector: {}", document_selector(document)),
        ];
    }
    let mut lines: Vec<String> = Vec::new();
    if document.archived {
        lines.push(ARCHIVED_DOCUMENT_NOTICE.to_string());
        lines.push(String::new());
    }
    lines.push(format!("Document {} - {}", document.id, document.title));
    lines.push(format!("Type: {}", document.doc_type));
    lines.push(format!("Path: {}", document_display_path(document)));
    lines.push(format!(
        "Created: {}",
        format_utc_date_for_display(&document.created_date, true)
    ));
    if let Some(updated) = document
        .updated_date
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        lines.push(format!(
            "Updated: {}",
            format_utc_date_for_display(updated, true)
        ));
    }
    lines.push(format!("Tags: {}", format_document_tags(&document.tags)));
    lines
}

/// Formats one document with its header and body, optionally after a summary.
fn format_document_call_result(document: &Document, summary: Option<&str>) -> String {
    let mut lines = document_header_lines(document);
    lines.push(String::new());
    if document.raw_content.trim().is_empty() {
        lines.push("(empty document)".to_string());
    } else {
        lines.push(document.raw_content.clone());
    }
    let document_text = lines.join("\n");
    match summary.filter(|line| !line.trim().is_empty()) {
        Some(summary) => format!("{summary}\n\n{document_text}"),
        None => document_text,
    }
}

/// Maps a document lookup failure to the MCP error surface.
fn document_get_error_result(error: DocumentError, requested: &str) -> Value {
    let message = error.to_string();
    match error {
        DocumentError::NotFound { .. } => error_result(
            "DOCUMENT_NOT_FOUND",
            &format!("Document not found: {requested}"),
            None,
        ),
        DocumentError::Ambiguous { candidates, .. } => error_result(
            "AMBIGUOUS_ID",
            &message,
            Some(json!({"candidates": candidates})),
        ),
        DocumentError::Conflict {
            expected_revision,
            current_revision,
            ..
        } => error_result(
            "CONFLICT",
            &message,
            Some(json!({
                "expectedRevision": expected_revision,
                "currentRevision": current_revision,
            })),
        ),
        _ => error_result("VALIDATION_ERROR", &message, None),
    }
}

/// Maps a document change failure to the MCP error surface.
fn document_change_error_result(operation: &str, error: DocumentError, requested: &str) -> Value {
    let message = error.to_string();
    match error {
        DocumentError::NotFound { .. } => error_result(
            "DOCUMENT_NOT_FOUND",
            &format!("Document not found: {requested}"),
            None,
        ),
        DocumentError::Ambiguous { candidates, .. } => error_result(
            "AMBIGUOUS_ID",
            &message,
            Some(json!({"candidates": candidates})),
        ),
        DocumentError::Conflict {
            expected_revision,
            current_revision,
            ..
        } => error_result(
            "CONFLICT",
            &message,
            Some(json!({
                "expectedRevision": expected_revision,
                "currentRevision": current_revision,
            })),
        ),
        DocumentError::Archived { .. }
        | DocumentError::NotArchived { .. }
        | DocumentError::FileExists { .. } => error_result("VALIDATION_ERROR", &message, None),
        _ => error_result(
            "OPERATION_FAILED",
            &format!("Failed to {operation} document: {message}"),
            None,
        ),
    }
}

/// Sanitizes managed document content the way the MCP surface accepts it.
fn sanitize_document_content(input: &str) -> String {
    input
        .replace('\0', "")
        .trim()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

/// Lists the documents of the project.
fn document_list(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let search = str_arg(args, "search").unwrap_or_default().to_lowercase();
    let documents = store.list_documents().unwrap_or_default();
    let filtered: Vec<&Document> = documents
        .iter()
        .filter(|document| {
            if search.is_empty() {
                return true;
            }
            document_selector(document).to_lowercase().contains(&search)
                || document.title.to_lowercase().contains(&search)
        })
        .collect();
    if filtered.is_empty() {
        return text_result("No documents found.");
    }
    let mut lines = vec!["Documents:".to_string()];
    for document in filtered {
        lines.push(format_document_summary_line(document));
    }
    text_result(lines.join("\n"))
}

/// Reads one document.
fn document_view(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let requested = str_arg(args, "id").unwrap_or_default();
    match store.get_document(&requested, None) {
        Ok(Some(document)) => text_result(format_document_call_result(&document, None)),
        Ok(None) => error_result(
            "DOCUMENT_NOT_FOUND",
            &format!("Document not found: {requested}"),
            None,
        ),
        Err(error) => document_get_error_result(error, &requested),
    }
}

/// Creates one document.
fn document_create(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let requested = str_arg(args, "title").unwrap_or_default();
    let input = DocumentCreateInput {
        title: requested.clone(),
        content: str_arg(args, "content"),
        doc_type: str_arg(args, "type"),
        path: str_arg(args, "path"),
        tags: list_arg(args, "tags"),
    };
    match store.create_document(input) {
        Ok(document) => text_result(format_document_call_result(
            &document,
            Some("Document created successfully."),
        )),
        Err(DocumentError::NotFound { .. }) => error_result(
            "DOCUMENT_NOT_FOUND",
            &format!("Document not found: {requested}"),
            None,
        ),
        Err(DocumentError::Ambiguous { candidates, .. }) => error_result(
            "AMBIGUOUS_ID",
            &format!(
                "Document ID {requested} is ambiguous; {} files match.",
                candidates.len()
            ),
            Some(json!({"candidates": candidates})),
        ),
        Err(error) => error_result(
            "OPERATION_FAILED",
            &format!("Failed to create document: {error}"),
            None,
        ),
    }
}

/// Updates one document.
fn document_update(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let requested = str_arg(args, "id").unwrap_or_default();
    let existing = match store.get_document(&requested, None) {
        Ok(Some(document)) => document,
        Ok(None) => {
            return error_result(
                "DOCUMENT_NOT_FOUND",
                &format!("Document not found: {requested}"),
                None,
            )
        }
        Err(error) => return document_get_error_result(error, &requested),
    };
    let content_present = args.contains_key("content");
    if existing.kind != DocumentKind::File && !content_present {
        return error_result(
            "VALIDATION_ERROR",
            "Managed document updates require a content string.",
            None,
        );
    }
    let content = if existing.kind == DocumentKind::File {
        str_arg(args, "content")
    } else {
        Some(sanitize_document_content(
            &str_arg(args, "content").unwrap_or_default(),
        ))
    };
    let input = DocumentUpdateInput {
        id: requested.clone(),
        selector_kind: None,
        title: str_arg(args, "title"),
        content,
        doc_type: str_arg(args, "type"),
        path: str_arg(args, "path"),
        tags: list_arg(args, "tags"),
        expected_revision: None,
    };
    match store.update_document(input) {
        Ok(document) => text_result(format_document_call_result(
            &document,
            Some("Document updated successfully."),
        )),
        Err(error) => {
            let message_text = error.to_string();
            let is_file_refusal = matches!(
                &error,
                DocumentError::Validation(message)
                    if message == "Only the title and body of a Markdown file can be edited."
            );
            if is_file_refusal {
                return error_result("VALIDATION_ERROR", &message_text, None);
            }
            match error {
                DocumentError::NotFound { .. }
                | DocumentError::Ambiguous { .. }
                | DocumentError::Conflict { .. }
                | DocumentError::Archived { .. } => {
                    document_change_error_result("update", error, &requested)
                }
                other => error_result(
                    "OPERATION_FAILED",
                    &format!("Failed to update document: {other}"),
                    None,
                ),
            }
        }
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
            let reported = match operation {
                "archive" => "Archived",
                "restore" => "Restored",
                _ => "Deleted",
            };
            let mut lines = vec![format!("{reported} document {}", change.id)];
            if !change.listed_as_documenting_by.is_empty() {
                lines.push(format!(
                    "Still listed as documentation by: {}",
                    change.listed_as_documenting_by.join(", ")
                ));
            }
            let text = lines
                .into_iter()
                .map(|line| format!("{line}."))
                .collect::<Vec<_>>()
                .join("\n");
            text_result(text)
        }
        Ok(None) => error_result(
            "DOCUMENT_NOT_FOUND",
            &format!("Document not found: {requested}"),
            None,
        ),
        Err(error) => document_change_error_result(operation, error, &requested),
    }
}

/// Searches the documents of the project.
fn document_search(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DocumentStore::from_project(project);
    let query = str_arg(args, "query").unwrap_or_default();
    let limit = number_arg(args, "limit").map(|value| value as usize);
    let documents = store.list_documents().unwrap_or_default();
    let corpus = SearchCorpus {
        tasks: &[],
        documents: &documents,
        decisions: &[],
    };
    let types = SearchTypes {
        task: false,
        document: true,
        decision: false,
    };
    let results = search(&corpus, &query, types, &TaskFilterOptions::default(), limit);
    let matches: Vec<(&Document, Option<f64>)> = results
        .into_iter()
        .filter_map(|result| match result.entity {
            SearchEntity::Document(document) => Some((document, result.score)),
            _ => None,
        })
        .collect();
    if matches.is_empty() {
        return text_result(format!("No documents found for \"{query}\"."));
    }
    let mut lines = vec!["Documents:".to_string()];
    for (document, score) in matches {
        let summary = if document.kind == DocumentKind::File {
            format!(
                "  {} - {} (path: {})",
                document_selector(document),
                document.title,
                document.path
            )
        } else {
            format!(
                "  {} - {} ({})",
                document.id,
                document.title,
                document_display_path(document)
            )
        };
        let score_suffix = match score {
            Some(score) => format!(" [score {:.3}]", 1.0 - score),
            None => String::new(),
        };
        lines.push(format!("{summary}{score_suffix}"));
    }
    text_result(lines.join("\n"))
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

/// Maps a decision failure to the MCP error surface.
fn decision_error_result(error: DecisionError, requested: &str) -> Value {
    let message = error.to_string();
    match error {
        DecisionError::NotFound { .. } => error_result(
            "DECISION_NOT_FOUND",
            &format!("Decision not found: {requested}"),
            None,
        ),
        DecisionError::Ambiguous { candidates, .. } => error_result(
            "AMBIGUOUS_ID",
            &message,
            Some(json!({"candidates": candidates})),
        ),
        _ => error_result("VALIDATION_ERROR", &message, None),
    }
}

/// Reads one decision.
fn decision_view(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let store = DecisionStore::from_project(project);
    let requested = str_arg(args, "id").unwrap_or_default();
    match store.get_decision(&requested) {
        Ok(Some(decision)) => {
            let chain = store.supersession_chain(&decision).unwrap_or_default();
            let statuses = store.configured_statuses();
            let text = hodei_boards_backlog::decisions::format_decision_plain_text_with_chain(
                &decision, &chain,
            );
            let structured = serde_json::from_str::<Value>(
                &hodei_boards_backlog::decisions::render_decision_view_json_with_chain(
                    &decision, &chain, &statuses,
                ),
            )
            .unwrap_or(Value::Null);
            structured_result(text, structured)
        }
        Ok(None) => error_result(
            "DECISION_NOT_FOUND",
            &format!("Decision not found: {requested}"),
            None,
        ),
        Err(error) => decision_error_result(error, &requested),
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
        Err(error) => decision_error_result(error, &str_arg(args, "id").unwrap_or_default()),
    }
}

/// Updates one decision.
fn decision_update(project: &ProjectContext, args: &Map<String, Value>) -> Value {
    let requested = str_arg(args, "id").unwrap_or_default();
    let has_changes = [
        "title",
        "status",
        "supersededBy",
        "resolutionReason",
        "context",
        "decision",
        "consequences",
        "alternatives",
    ]
    .iter()
    .any(|key| args.contains_key(*key));
    if !has_changes {
        return error_result(
            "VALIDATION_ERROR",
            "Provide at least one decision field to update.",
            None,
        );
    }
    let store = DecisionStore::from_project(project);
    let preserve_approval = args
        .get("preserveApproval")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let input = DecisionUpdateInput {
        id: requested.clone(),
        title: str_arg(args, "title"),
        status: str_arg(args, "status"),
        superseded_by: str_arg(args, "supersededBy"),
        resolution_reason: str_arg(args, "resolutionReason"),
        preserve_approval,
        context: str_arg(args, "context"),
        decision: str_arg(args, "decision"),
        consequences: str_arg(args, "consequences"),
        alternatives: str_arg(args, "alternatives"),
        expected_revision: None,
    };
    match store.update_decision(input) {
        Ok(decision) => structured_result(
            format!("Updated decision {}", decision.id),
            json!({
                "id": decision.id,
                "status": decision.status,
                "supersededBy": decision.superseded_by,
                "resolutionReason": decision.resolution_reason
            }),
        ),
        Err(error) => decision_error_result(error, &requested),
    }
}

/// Guide text of the workspace scope, matching the pinned runtime.
const WORKSPACE_GUIDE: &str = "Use workspace_list_projects to find project keys and checkout paths.\nUse workspace_project_tools with the chosen projectId to read its tool names and input schemas.\nCall workspace_project_call with that same projectId, the tool name, and its arguments.\nEach project call targets one checkout. If the intended project is unclear, ask the person requesting the work.\nUse workspace_document_* and workspace_decision_* for documents and decisions owned by this workspace.\nUse workspace_decision_promote with the source project key and its decision ID to move a decision here.";

/// Workspace overview resource text.
pub(crate) const WORKSPACE_OVERVIEW_TEXT: &str = WORKSPACE_GUIDE;

fn workspace_project_id_schema() -> Value {
    json!({"type": "string", "minLength": 1, "description": "Exact project key from workspace_list_projects"})
}

fn renamed_records_entry(source_name: &str, workspace_name: &str) -> Option<Value> {
    let entry = catalog()
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some(source_name))?;
    let mut tool = Map::new();
    tool.insert("name".to_string(), json!(workspace_name));
    let description = match entry.get("description") {
        Some(Value::String(text)) if source_name.starts_with("decision_") => json!(text
            .replace("project decisions", "workspace decisions")
            .replace("project decision", "workspace decision")),
        other => other.cloned().unwrap_or(Value::Null),
    };
    tool.insert("description".to_string(), description);
    tool.insert(
        "inputSchema".to_string(),
        entry.get("schema").cloned().unwrap_or_else(|| json!({})),
    );
    if let Some(annotations) = entry.get("annotations") {
        if !annotations.is_null() {
            tool.insert("annotations".to_string(), annotations.clone());
        }
    }
    Some(Value::Object(tool))
}

/// Lists the tools of the workspace scope.
pub(crate) fn list_workspace_tools() -> Value {
    let mut tools: Vec<Value> = Vec::new();
    for (source, renamed) in [
        ("document_list", "workspace_document_list"),
        ("document_view", "workspace_document_view"),
        ("document_create", "workspace_document_create"),
        ("document_update", "workspace_document_update"),
        ("decision_list", "workspace_decision_list"),
        ("decision_view", "workspace_decision_view"),
        ("decision_create", "workspace_decision_create"),
        ("decision_update", "workspace_decision_update"),
    ] {
        if let Some(entry) = renamed_records_entry(source, renamed) {
            tools.push(entry);
        }
    }
    tools.push(json!({
        "name": "workspace_decision_promote",
        "description": "Move a decision from the named project to this workspace. The project copy is removed.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "projectId": {"type": "string", "minLength": 1, "description": "Project key from the workspace file"},
                "id": {"type": "string", "minLength": 1, "description": "Decision ID in that project"}
            },
            "required": ["projectId", "id"],
            "additionalProperties": false
        },
        "annotations": {"title": "Move Project Decision to Workspace", "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false}
    }));
    tools.push(json!({
        "name": "get_backlog_instructions",
        "description": "Read the workflow for this workspace",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true}
    }));
    tools.push(json!({
        "name": "workspace_list_projects",
        "description": "List project keys and checkout paths from this workspace",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true}
    }));
    tools.push(json!({
        "name": "workspace_project_tools",
        "description": "List tools with the selected project's configured fields and allowed values",
        "inputSchema": {
            "type": "object",
            "properties": {"projectId": workspace_project_id_schema()},
            "required": ["projectId"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true}
    }));
    tools.push(json!({
        "name": "workspace_project_call",
        "description": "Run one of the selected project's tools. Inspect its schema with workspace_project_tools.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "projectId": workspace_project_id_schema(),
                "tool": {"type": "string", "minLength": 1},
                "arguments": {"type": "object"}
            },
            "required": ["projectId", "tool"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false}
    }));
    json!({"tools": tools})
}

fn validate_workspace_args(
    args: &Map<String, Value>,
    schema: &Value,
) -> Result<Map<String, Value>, Value> {
    match schemas::validate(&Value::Object(args.clone()), schema) {
        Ok(sanitized) => Ok(sanitized),
        Err(errors) => {
            let details = Value::Array(errors.iter().map(|error| json!(error)).collect());
            Err(error_result(
                "VALIDATION_ERROR",
                &format!(
                    "Validation failed: {}. Next: correct the named field(s) and resend the call; tools/list announces the accepted schema for this tool.",
                    errors.join(", ")
                ),
                Some(details),
            ))
        }
    }
}

fn workspace_records_project(workspace_file: &std::path::Path) -> Result<ProjectContext, String> {
    let location = hodei_boards_backlog::workspace::workspace_record_location(workspace_file)?;
    Ok(ProjectContext {
        root: location.root.clone(),
        backlog_dir_name: location.records_directory.clone(),
        backlog_path: location.root.join(&location.records_directory),
        config_path: workspace_file.to_path_buf(),
        config_source: hodei_boards_backlog::project::ConfigLocation::Folder,
        config: hodei_boards_backlog::config::BacklogConfig::default(),
        config_written: false,
        checkout: None,
    })
}

fn workspace_project_context(
    workspace_file: &std::path::Path,
    project_id: &str,
) -> Result<ProjectContext, String> {
    let project =
        hodei_boards_backlog::workspace::select_workspace_project(workspace_file, project_id)?;
    ProjectContext::open(&project.path).map_err(|error| error.to_string())
}

/// Calls one tool of the workspace scope.
///
/// Project calls open a fresh context for the selected checkout on every
/// call, so overlapping calls to different projects can never redirect
/// a write to another checkout. Workspace records reopen the manifest
/// on every call for the same reason.
pub(crate) fn call_workspace_tool(
    workspace_file: &std::path::Path,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolFailure> {
    let empty_schema = json!({"type": "object", "properties": {}, "additionalProperties": false});
    match name {
        "get_backlog_instructions" => {
            match validate_workspace_args(args, &empty_schema) {
                Ok(_) => {}
                Err(result) => return Ok(result),
            }
            Ok(text_result(WORKSPACE_GUIDE))
        }
        "workspace_list_projects" => {
            match validate_workspace_args(args, &empty_schema) {
                Ok(_) => {}
                Err(result) => return Ok(result),
            }
            let projects =
                match hodei_boards_backlog::workspace::read_workspace_projects(workspace_file) {
                    Ok(projects) => projects,
                    Err(message) => return Ok(error_result("VALIDATION_ERROR", &message, None)),
                };
            let listed: Vec<Value> = projects
                .iter()
                .map(|project| {
                    let mut entry = Map::new();
                    entry.insert("id".to_string(), json!(project.id));
                    entry.insert(
                        "path".to_string(),
                        json!(project.path.display().to_string()),
                    );
                    if let Some(display) = &project.name {
                        entry.insert("name".to_string(), json!(display));
                    }
                    if let Some(error) = &project.error {
                        entry.insert("error".to_string(), json!(error));
                    }
                    Value::Object(entry)
                })
                .collect();
            Ok(structured_result(
                Value::Array(listed.clone()).to_string(),
                json!({"projects": listed}),
            ))
        }
        "workspace_project_tools" => {
            let schema = json!({
                "type": "object",
                "properties": {"projectId": workspace_project_id_schema()},
                "required": ["projectId"],
                "additionalProperties": false
            });
            let sanitized = match validate_workspace_args(args, &schema) {
                Ok(map) => map,
                Err(result) => return Ok(result),
            };
            let project_id = sanitized
                .get("projectId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let context = match workspace_project_context(workspace_file, project_id) {
                Ok(context) => context,
                Err(message) => return Ok(error_result("VALIDATION_ERROR", &message, None)),
            };
            let listed = list_tools(Some(&context));
            let tools = listed.get("tools").cloned().unwrap_or_else(|| json!([]));
            Ok(structured_result(
                tools.to_string(),
                json!({"tools": tools}),
            ))
        }
        "workspace_project_call" => {
            let schema = json!({
                "type": "object",
                "properties": {
                    "projectId": workspace_project_id_schema(),
                    "tool": {"type": "string", "minLength": 1},
                    "arguments": {"type": "object"}
                },
                "required": ["projectId", "tool"],
                "additionalProperties": false
            });
            let sanitized = match validate_workspace_args(args, &schema) {
                Ok(map) => map,
                Err(result) => return Ok(result),
            };
            let project_id = sanitized
                .get("projectId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let tool = sanitized
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let inner_args = match sanitized.get("arguments") {
                Some(Value::Object(map)) => map.clone(),
                _ => Map::new(),
            };
            let context = match workspace_project_context(workspace_file, &project_id) {
                Ok(context) => context,
                Err(message) => return Ok(error_result("VALIDATION_ERROR", &message, None)),
            };
            call_tool_fresh(&context, &tool, &inner_args)
        }
        "workspace_decision_promote" => {
            let schema = json!({
                "type": "object",
                "properties": {
                    "projectId": {"type": "string", "minLength": 1, "description": "Project key from the workspace file"},
                    "id": {"type": "string", "minLength": 1, "description": "Decision ID in that project"}
                },
                "required": ["projectId", "id"],
                "additionalProperties": false
            });
            let sanitized = match validate_workspace_args(args, &schema) {
                Ok(map) => map,
                Err(result) => return Ok(result),
            };
            let project_id = sanitized
                .get("projectId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let decision_id = sanitized
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            match hodei_boards_backlog::workspace::promote_workspace_decision(
                workspace_file,
                &project_id,
                &decision_id,
                None,
            ) {
                Ok(decision) => Ok(text_result(format!(
                    "Moved {project_id}/{decision_id} to the workspace.\n\n{}",
                    hodei_boards_backlog::decisions::format_decision_plain_text(&decision)
                ))),
                Err(hodei_boards_backlog::workspace::PromotionError::Refused(message)) => {
                    Ok(error_result("VALIDATION_ERROR", &message, None))
                }
                Err(hodei_boards_backlog::workspace::PromotionError::Failed(message)) => {
                    Ok(error_result("PROMOTION_FAILED", &message, None))
                }
            }
        }
        _ => {
            let records_name = name
                .strip_prefix("workspace_document_")
                .map(|suffix| format!("document_{suffix}"))
                .or_else(|| {
                    name.strip_prefix("workspace_decision_")
                        .map(|suffix| format!("decision_{suffix}"))
                });
            let Some(inner) = records_name else {
                return Err(ToolFailure::Rpc(-32602, format!("Tool not found: {name}. Next: call capabilities_discover to list the available tools, their annotations and schemas.")));
            };
            let allowed = matches!(
                inner.as_str(),
                "document_list"
                    | "document_view"
                    | "document_create"
                    | "document_update"
                    | "decision_list"
                    | "decision_view"
                    | "decision_create"
                    | "decision_update"
            );
            if !allowed {
                return Err(ToolFailure::Rpc(-32602, format!("Tool not found: {name}. Next: call capabilities_discover to list the available tools, their annotations and schemas.")));
            }
            let context = match workspace_records_project(workspace_file) {
                Ok(context) => context,
                Err(message) => return Ok(error_result("VALIDATION_ERROR", &message, None)),
            };
            call_tool_fresh(&context, &inner, args)
        }
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    fn fixture_project() -> ProjectContext {
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-hdb362-mcp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let backlog = root.join("backlog");
        for dir in ["tasks", "drafts", "archive/tasks", ".locks"] {
            std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
        }
        std::fs::write(
            backlog.join("config.yml"),
            "project_name: \"MCP Parity Fixture\"\ndefault_status: \"Todo\"\nstatuses: [\"To Do\", \"Doing\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n",
        )
        .expect("config");
        let write = |id: &str, status: &str, extra: &str| {
            let content = format!(
                "---\nid: {id}\ntitle: {id} title\nstatus: {status}\nassignee: [ana]\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: [backend]\ndependencies: []\npriority: medium\n{extra}---\n\n## Description\n\nBody.\n"
            );
            std::fs::write(
                backlog.join("tasks").join(format!("{}.md", id.to_lowercase())),
                content,
            )
            .expect("task file");
        };
        write("TASK-1", "To Do", "ordinal: 20\n");
        write(
            "TASK-2",
            "Done",
            "completed_at: '2026-01-10T10:00:00Z'\ncompleted_at_origin: shared-write\n",
        );
        write(
            "TASK-3",
            "Done",
            "completed_at: '2026-01-20T10:00:00Z'\ncompleted_at_origin: shared-write\n",
        );
        ProjectContext::open(&root).expect("project")
    }

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().expect("args object").clone()
    }

    fn structured_ids(result: &Value) -> Vec<String> {
        result["structuredContent"]["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["taskRef"]["id"].as_str().expect("id").to_string())
            .collect()
    }

    #[test]
    fn board_and_history_tools_page_through_the_shared_core() {
        let project = fixture_project();
        let listed = list_tools(Some(&project));
        let names: Vec<&str> = listed["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"board_cards"), "{names:?}");
        assert!(names.contains(&"history_tasks"), "{names:?}");

        let first = board_cards(&project, &args(json!({ "limit": 2 })));
        assert_eq!(structured_ids(&first), ["TASK-1", "TASK-2"]);
        let cursor = first["structuredContent"]["nextCursor"]
            .as_str()
            .expect("next cursor")
            .to_string();
        let second = board_cards(&project, &args(json!({ "limit": 2, "after": cursor })));
        assert_eq!(structured_ids(&second), ["TASK-3"]);
        assert_eq!(second["structuredContent"]["nextCursor"], Value::Null);
        assert_eq!(second["structuredContent"]["totalVisible"], 3);

        let history = history_tasks(&project, &args(json!({ "scope": "completed", "limit": 10 })));
        assert_eq!(structured_ids(&history), ["TASK-3", "TASK-2"]);

        // A foreign cursor (other variant) is a validation error, not a page.
        let foreign = history_tasks(
            &project,
            &args(json!({ "scope": "archived", "limit": 2, "after": cursor })),
        );
        assert_eq!(foreign["isError"], true);

        // Blank statusId is a validation error here too (400 on
        // HTTP/CLI/WebMCP), never a silent global read.
        for blank in ["", "   "] {
            let blank_result = board_cards(&project, &args(json!({ "statusId": blank })));
            assert_eq!(blank_result["isError"], true, "{blank_result}");
            assert_eq!(
                blank_result["structuredContent"]["code"], "VALIDATION_ERROR",
                "{blank_result}"
            );
            assert_eq!(
                blank_result["content"][0]["text"], "invalid statusId",
                "{blank_result}"
            );
        }
    }
}
