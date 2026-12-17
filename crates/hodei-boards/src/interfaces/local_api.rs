//! Local HTTP and WebSocket API served for the original Backlog.md client.
//!
//! The server exposes the project operation routes observed in the pinned
//! oracle and routes every effect through the shared domain core: task,
//! draft, document, decision and milestone writes use the same locks and the
//! same atomic-write protocol as the CLI, so the HTTP surface cannot drift
//! from the local corpus.
//!
//! The surface is a single-user local API. It carries no tenant identity and
//! no credentials: the trust boundary is the Host and Origin guard, which
//! only accepts names that resolve to this machine.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as AxPath, Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use hodei_boards_backlog::config::ConfigNumber;
use hodei_boards_backlog::decisions::{DecisionCreateInput, DecisionStore, DecisionUpdateInput};
use hodei_boards_backlog::documents::{DocumentCreateInput, DocumentStore, DocumentUpdateInput};
use hodei_boards_backlog::lifecycle;
use hodei_boards_backlog::milestones::{self, DueDateChange, RenameMilestoneOptions, TaskHandling};
use hodei_boards_backlog::mutate::{CreateTaskInput, EditTaskInput, MutationError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use serde_json::{json, Map, Value};
use tokio::sync::broadcast;

/// Event emitted when the task corpus changed.
pub const EVENT_TASKS_UPDATED: &str = "tasks-updated";
/// Event emitted when a milestone changed.
pub const EVENT_MILESTONES_UPDATED: &str = "milestones-updated";
/// Event emitted when the project configuration changed.
pub const EVENT_CONFIG_UPDATED: &str = "config-updated";

/// Port used when neither the command line nor the configuration names one.
pub const DEFAULT_PORT: u16 = 6420;
/// Hostname used when neither the command line nor the configuration names one.
pub const DEFAULT_HOSTNAME: &str = "127.0.0.1";

/// Interval between two polls of the project records.
const WATCH_INTERVAL: Duration = Duration::from_millis(120);

/// Names accepted by the Host guard.
///
/// The oracle trusts the selected host, the address it resolves to and the
/// loopback names. The port is never compared, so a forwarded port keeps
/// working.
#[derive(Debug, Clone)]
pub struct HostPolicy {
    hostname: String,
    address: IpAddr,
    allowed: BTreeSet<String>,
    wildcard: bool,
}

impl HostPolicy {
    /// Builds the policy of a listener bound to `address` for `hostname`.
    #[must_use]
    pub fn new(hostname: &str, address: IpAddr) -> Self {
        let mut allowed = BTreeSet::new();
        allowed.insert(hostname.to_ascii_lowercase());
        allowed.insert(address.to_string());
        allowed.insert("localhost".to_string());
        allowed.insert("127.0.0.1".to_string());
        allowed.insert("::1".to_string());
        let wildcard = address.is_unspecified();
        Self {
            hostname: hostname.to_ascii_lowercase(),
            address,
            allowed,
            wildcard,
        }
    }

    /// Hostname the server was configured with.
    #[must_use]
    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    /// Address the listener is bound to.
    #[must_use]
    pub fn address(&self) -> IpAddr {
        self.address
    }

    /// Reports whether the request authority may reach this server.
    #[must_use]
    pub fn accepts(&self, host: Option<&str>, origin: Option<&str>) -> bool {
        let Some(host) = host else {
            return false;
        };
        if host.is_empty()
            || host
                .chars()
                .any(|ch| ch.is_whitespace() || "/?#@\\".contains(ch))
        {
            return false;
        }
        let authority = format!("http://{host}");
        let Some(request_hostname) = authority_hostname(&authority) else {
            return false;
        };
        let trusted = self.allowed.contains(&request_hostname)
            || (self.wildcard && request_hostname.parse::<IpAddr>().is_ok());
        if !trusted {
            return false;
        }
        match origin {
            Some(origin) => origin == authority,
            None => true,
        }
    }
}

fn authority_hostname(authority: &str) -> Option<String> {
    let rest = authority.strip_prefix("http://")?;
    let host = rest.split('/').next()?;
    if let Some(stripped) = host.strip_prefix('[') {
        return stripped
            .split(']')
            .next()
            .map(|value| value.to_ascii_lowercase());
    }
    let hostname = host.split(':').next()?;
    if hostname.is_empty() {
        return None;
    }
    Some(hostname.to_ascii_lowercase())
}

/// State shared by the local API handlers.
#[derive(Clone)]
pub struct LocalApiState {
    project: Arc<RwLock<ProjectContext>>,
    events: broadcast::Sender<String>,
    policy: HostPolicy,
    connections: Arc<AtomicUsize>,
}

impl std::fmt::Debug for LocalApiState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalApiState")
            .field("hostname", &self.policy.hostname())
            .field("address", &self.policy.address())
            .finish()
    }
}

impl LocalApiState {
    /// Builds the state of one local project served on `address`.
    #[must_use]
    pub fn new(project: ProjectContext, hostname: &str, address: IpAddr) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            project: Arc::new(RwLock::new(project)),
            events,
            policy: HostPolicy::new(hostname, address),
            connections: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Number of WebSocket connections currently attached.
    #[must_use]
    pub fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Emits one event to every attached client.
    pub fn emit(&self, event: &str) {
        let _ = self.events.send(event.to_string());
    }
}

/// Builds the router of the local API.
///
/// The Host and Origin guard runs before every handler, so an untrusted
/// authority never reaches the domain core.
#[must_use]
pub fn router(state: LocalApiState) -> Router {
    let guarded = Router::new()
        .route("/api/version", get(get_version))
        .route("/api/statuses", get(get_statuses))
        .route("/api/status", get(get_status))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/task/{id}", get(get_task))
        .route("/api/tasks/{id}", get(get_task).put(put_task))
        .route("/api/tasks/{id}/archive", post(archive_task))
        .route("/api/tasks/{id}/demote", post(demote_task))
        .route("/api/tasks/{id}/promote-answer", post(promote_answer))
        .route("/api/tasks/reorder", post(reorder_tasks))
        .route("/api/tasks/move", post(move_tasks))
        .route("/api/tasks/cleanup", get(maintenance_route))
        .route("/api/tasks/cleanup/execute", post(maintenance_route))
        .route(
            "/api/tasks/duplicates",
            get(maintenance_route).post(maintenance_route),
        )
        .route("/api/drafts", get(list_drafts))
        .route("/api/drafts/{id}/promote", post(promote_draft))
        .route(
            "/api/milestones",
            get(list_milestones).post(create_milestone),
        )
        .route("/api/milestones/archived", get(list_archived_milestones))
        .route(
            "/api/milestones/{id}",
            get(get_milestone)
                .put(put_milestone)
                .delete(delete_milestone),
        )
        .route("/api/milestones/{id}/archive", post(archive_milestone))
        .route("/api/decision-statuses", get(get_decision_statuses))
        .route("/api/docs", get(list_documents).post(create_document))
        .route("/api/doc/{id}", get(get_document))
        .route("/api/docs/{id}", get(get_document).put(put_document))
        .route("/api/docs/{id}/archive", post(archive_document))
        .route(
            "/api/docs/{id}/open-in-editor",
            post(open_document_in_editor),
        )
        .route(
            "/api/document-files",
            get(list_document_files).put(put_document_files),
        )
        .route(
            "/api/document-files/open-in-editor",
            post(open_document_files_in_editor),
        )
        .route("/api/decisions", get(list_decisions).post(create_decision))
        .route("/api/decision/{id}", get(get_decision))
        .route("/api/decisions/{id}", get(get_decision).put(put_decision))
        .route("/api/decisions/{id}/archive", post(archive_decision))
        .route(
            "/api/decisions/{id}/open-in-editor",
            post(open_decision_in_editor),
        )
        .route("/api/statistics", get(get_statistics))
        .route("/api/search", get(search))
        .route("/api/project-file", get(read_project_file))
        .route(
            "/api/project-file/open-in-editor",
            post(open_project_file_in_editor),
        )
        .route("/ws", get(websocket))
        .route("/", get(spa_fallback))
        .route("/tasks", get(spa_fallback))
        .route("/tasks/{*rest}", get(spa_fallback))
        .route("/board", get(spa_fallback))
        .route("/board/{*rest}", get(spa_fallback))
        .route("/milestones", get(spa_fallback))
        .route("/drafts", get(spa_fallback))
        .route("/documentation", get(spa_fallback))
        .route("/documentation/{*rest}", get(spa_fallback))
        .route("/decisions", get(spa_fallback))
        .route("/decisions/{*rest}", get(spa_fallback))
        .route("/statistics", get(spa_fallback))
        .route("/settings", get(spa_fallback))
        .layer(middleware::from_fn_with_state(state.clone(), guard_host));

    guarded.with_state(state)
}

/// Rejects requests whose authority does not belong to this machine.
async fn guard_host(
    State(state): State<LocalApiState>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    if !state.policy.accepts(host, origin) {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    next.run(request).await
}

/// Serves the single-page application shell.
///
/// The upstream bundle belongs to the UI surface; this server keeps the
/// fallback contract: an HTML document that never carries project data.
async fn spa_fallback() -> Response {
    const SHELL: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Hodei Boards</title></head><body><div id=\"root\"></div></body></html>";
    no_store(SHELL, "text/html; charset=utf-8")
}

fn no_store(body: &str, content_type: &str) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (
                header::CACHE_CONTROL,
                "no-store, max-age=0, must-revalidate".to_string(),
            ),
            (header::PRAGMA, "no-cache".to_string()),
            (header::EXPIRES, "0".to_string()),
        ],
        body.to_string(),
    )
        .into_response()
}

/// Reports the version of the local API.
async fn get_version() -> Response {
    json_response(
        StatusCode::OK,
        json!({ "version": crate::build_info::VERSION }),
    )
}

/// Reports the configured board statuses.
async fn get_statuses(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    json_response(StatusCode::OK, json!(project.config.statuses))
}

/// Names the source of the backlog directory the way the oracle does.
fn backlog_directory_source(directory: &str) -> &'static str {
    match directory {
        "backlog" => "backlog",
        ".backlog" => ".backlog",
        _ => "custom",
    }
}

/// Reports the configured decision statuses.
async fn get_decision_statuses(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let statuses = project.config.decision_statuses.clone().unwrap_or_else(|| {
        hodei_boards_backlog::config::DEFAULT_DECISION_STATUSES
            .iter()
            .map(|value| (*value).to_string())
            .collect()
    });
    json_response(StatusCode::OK, json!(statuses))
}

/// Reports the state of the project served by this server.
async fn get_status(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    json_response(
        StatusCode::OK,
        json!({
            "initialized": true,
            "projectPath": project.root.display().to_string(),
            "backlogDirectory": project.backlog_dir_name,
            "backlogDirectorySource": backlog_directory_source(&project.backlog_dir_name),
            "configLocation": match project.config_source {
                hodei_boards_backlog::project::ConfigLocation::Root => "root",
                hodei_boards_backlog::project::ConfigLocation::Folder => "folder",
            },
            "rootConfigPath": project.root.join("config.yml").display().to_string(),
        }),
    )
}

/// Reports the project configuration.
async fn get_config(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    json_response(StatusCode::OK, config_json(&project))
}

/// Updates the project configuration with the supplied fields.
async fn put_config(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(object) = payload.as_object() else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid configuration");
    };
    let mut project = state.project.write().expect("project lock");
    if let Some(response) = apply_config(&mut project, object) {
        return response;
    }
    if let Err(error) = project.save_config() {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to update configuration: {error}"),
        );
    }
    state.emit(EVENT_CONFIG_UPDATED);
    json_response(StatusCode::OK, config_json(&project))
}

fn config_json(project: &ProjectContext) -> Value {
    let config = &project.config;
    json!({
        "projectName": config.project_name,
        "defaultAssignee": config.default_assignee,
        "defaultReporter": config.default_reporter,
        "defaultStatus": config.default_status,
        "statuses": config.statuses,
        "decisionStatuses": config.decision_statuses,
        "labels": config.labels,
        "taskTypes": config.task_types,
        "priorities": config.priorities,
        "projects": config.projects,
        "definitionOfDone": config.definition_of_done,
        "dateFormat": config.date_format,
        "maxColumnWidth": config_number(&config.max_column_width),
        "defaultEditor": config.default_editor,
        "autoOpenBrowser": config.auto_open_browser,
        "hideEmptyColumns": config.hide_empty_columns,
        "defaultPort": config_number(&config.default_port),
        "browserHostname": config.browser_hostname,
        "remoteOperations": config.remote_operations,
        "autoCommit": config.auto_commit,
        "filesystemOnly": config.filesystem_only,
        "zeroPaddedIds": config_number(&config.zero_padded_ids),
        "bypassGitHooks": config.bypass_git_hooks,
        "checkActiveBranches": config.check_active_branches,
        "activeBranchDays": config_number(&config.active_branch_days),
        "onStatusChange": config.on_status_change,
        "taskPrefix": config.task_prefix,
        "backlogDirectory": config.backlog_directory,
    })
}

fn apply_config(project: &mut ProjectContext, payload: &Map<String, Value>) -> Option<Response> {
    let config = &mut project.config;
    if let Some(value) = payload.get("projectName") {
        match value.as_str() {
            Some(text) => config.project_name = text.to_string(),
            None => {
                return Some(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid projectName",
                ))
            }
        }
    }
    if let Some(value) = payload.get("defaultStatus") {
        match value.as_str() {
            Some(text) => config.default_status = Some(text.to_string()),
            None => {
                return Some(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid defaultStatus",
                ))
            }
        }
    }
    if let Some(value) = payload.get("defaultAssignee") {
        match string_list(value) {
            Some(list) => config.default_assignee = Some(list),
            None => {
                return Some(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid defaultAssignee",
                ))
            }
        }
    }
    if let Some(value) = payload.get("statuses") {
        match string_list(value) {
            Some(list) if !list.is_empty() => config.statuses = list,
            _ => return Some(error_response(StatusCode::BAD_REQUEST, "Invalid statuses")),
        }
    }
    if let Some(value) = payload.get("decisionStatuses") {
        match string_list(value) {
            Some(list) => config.decision_statuses = Some(list),
            None => {
                return Some(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid decisionStatuses",
                ))
            }
        }
    }
    if let Some(value) = payload.get("labels") {
        match string_list(value) {
            Some(list) => config.labels = list,
            None => return Some(error_response(StatusCode::BAD_REQUEST, "Invalid labels")),
        }
    }
    if let Some(value) = payload.get("taskTypes") {
        match string_list(value) {
            Some(list) => config.task_types = Some(list),
            None => return Some(error_response(StatusCode::BAD_REQUEST, "Invalid taskTypes")),
        }
    }
    if let Some(value) = payload.get("priorities") {
        match string_list(value) {
            Some(list) => config.priorities = Some(list),
            None => {
                return Some(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid priorities",
                ))
            }
        }
    }
    if let Some(value) = payload.get("projects") {
        match string_list(value) {
            Some(list) => config.projects = Some(list),
            None => return Some(error_response(StatusCode::BAD_REQUEST, "Invalid projects")),
        }
    }
    if let Some(value) = payload.get("definitionOfDone") {
        match string_list(value) {
            Some(list) => config.definition_of_done = Some(list),
            None => {
                return Some(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid definitionOfDone",
                ))
            }
        }
    }
    if let Some(value) = payload.get("defaultEditor") {
        match value.as_str() {
            Some(text) => config.default_editor = Some(text.to_string()),
            None => {
                return Some(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid defaultEditor",
                ))
            }
        }
    }
    if let Some(value) = payload.get("browserHostname") {
        match value.as_str() {
            Some(text) => {
                if hodei_boards_backlog::browser_host::normalize_browser_hostname(text).is_err() {
                    return Some(error_response(
                        StatusCode::BAD_REQUEST,
                        "Invalid browserHostname",
                    ));
                }
                config.browser_hostname = Some(text.to_string());
            }
            None => {
                return Some(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid browserHostname",
                ))
            }
        }
    }
    if let Some(value) = payload.get("defaultPort") {
        match value.as_u64() {
            Some(number) if (1..=65535).contains(&number) => {
                config.default_port = Some(ConfigNumber::Int(number as i64));
            }
            _ => {
                return Some(error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid defaultPort",
                ))
            }
        }
    }
    for (key, slot) in [
        ("autoOpenBrowser", 0usize),
        ("hideEmptyColumns", 1),
        ("remoteOperations", 2),
        ("autoCommit", 3),
        ("filesystemOnly", 4),
        ("bypassGitHooks", 5),
        ("checkActiveBranches", 6),
    ] {
        let Some(value) = payload.get(key) else {
            continue;
        };
        let Some(flag) = value.as_bool() else {
            return Some(error_response(
                StatusCode::BAD_REQUEST,
                &format!("Invalid {key}"),
            ));
        };
        match slot {
            0 => config.auto_open_browser = Some(flag),
            1 => config.hide_empty_columns = Some(flag),
            2 => config.remote_operations = Some(flag),
            3 => config.auto_commit = Some(flag),
            4 => config.filesystem_only = Some(flag),
            5 => config.bypass_git_hooks = Some(flag),
            _ => config.check_active_branches = Some(flag),
        }
    }
    None
}

fn config_number(value: &Option<ConfigNumber>) -> Value {
    match value {
        Some(ConfigNumber::Int(number)) => json!(number),
        Some(ConfigNumber::NotANumber) => Value::Null,
        None => Value::Null,
    }
}

fn string_list(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array()?;
    let mut list = Vec::with_capacity(items.len());
    for item in items {
        list.push(item.as_str()?.to_string());
    }
    Some(list)
}

/// Lists the tasks of the project.
async fn list_tasks(
    State(state): State<LocalApiState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let tasks = match task::load_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    };
    let status = query.get("status").map(String::as_str);
    let assignee = query.get("assignee").map(String::as_str);
    let priority = query.get("priority").map(String::as_str);
    let labels: Vec<String> = query
        .get("labels")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let selected: Vec<&Task> = tasks
        .iter()
        .filter(|task| status.is_none_or(|value| task.status == value))
        .filter(|task| {
            assignee.is_none_or(|value| task.assignee.iter().any(|entry| entry == value))
        })
        .filter(|task| priority.is_none_or(|value| task.priority.as_deref() == Some(value)))
        .filter(|task| {
            labels.is_empty()
                || labels
                    .iter()
                    .all(|label| task.labels.iter().any(|entry| entry == label))
        })
        .collect();
    let body: Vec<Value> = selected.iter().map(|task| task_json(task)).collect();
    json_response(StatusCode::OK, Value::Array(body))
}

/// Creates one task through the shared write protocol.
async fn create_task(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(object) = payload.as_object() else {
        return error_response(StatusCode::BAD_REQUEST, "Title is required");
    };
    let title = object
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Title is required");
    }
    let input = CreateTaskInput {
        title,
        description: object
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
        status: object
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string),
        assignee: object.get("assignee").and_then(string_list),
        labels: object
            .get("labels")
            .and_then(string_list)
            .unwrap_or_default(),
        priority: object
            .get("priority")
            .and_then(Value::as_str)
            .map(str::to_string),
        task_type: object
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string),
        project: object
            .get("project")
            .and_then(Value::as_str)
            .map(str::to_string),
        due_date: object
            .get("dueDate")
            .and_then(Value::as_str)
            .map(str::to_string),
        milestone: object
            .get("milestone")
            .and_then(Value::as_str)
            .map(str::to_string),
        parent: object
            .get("parentTaskId")
            .and_then(Value::as_str)
            .map(str::to_string),
        dependencies: object
            .get("dependencies")
            .and_then(string_list)
            .unwrap_or_default(),
        references: object
            .get("references")
            .and_then(string_list)
            .unwrap_or_default(),
        documentation: Vec::new(),
        modified_files: object
            .get("modifiedFiles")
            .and_then(string_list)
            .unwrap_or_default(),
        ordinal: None,
        acceptance_criteria: Vec::new(),
        definition_of_done_add: Vec::new(),
        disable_definition_of_done_defaults: object
            .get("disableDefinitionOfDoneDefaults")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        implementation_plan: object
            .get("implementationPlan")
            .and_then(Value::as_str)
            .map(str::to_string),
        implementation_notes: object
            .get("implementationNotes")
            .and_then(Value::as_str)
            .map(str::to_string),
        final_summary: object
            .get("finalSummary")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    let project = state.project.read().expect("project lock");
    match hodei_boards_backlog::mutate::create_task(&project, input) {
        Ok(created) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(StatusCode::CREATED, task_json(&created.task))
        }
        Err(error) => mutation_response(&error),
    }
}

/// Reads one task or draft.
async fn get_task(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    let tasks = match task::load_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    };
    let drafts = lifecycle::list_drafts(&project);
    let selected = tasks
        .iter()
        .chain(drafts.iter())
        .find(|task| hodei_boards_backlog::task::task_ids_equal(&task.id, &id, "task"));
    match selected {
        Some(task) => json_response(StatusCode::OK, task_json(task)),
        None => error_response(StatusCode::NOT_FOUND, &format!("Task {id} not found")),
    }
}

/// Updates one task through the shared write protocol.
async fn put_task(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(object) = payload.as_object() else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid task update");
    };
    if let Some(revision) = object.get("expectedRevision") {
        if !revision.as_str().is_some_and(|value| !value.is_empty()) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "expectedRevision must be a non-empty string.",
            );
        }
    }
    let input = EditTaskInput {
        title: object
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        description: object
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
        status: object
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string),
        assignee: object.get("assignee").and_then(string_list),
        labels: object.get("labels").and_then(string_list),
        priority: object
            .get("priority")
            .and_then(Value::as_str)
            .map(str::to_string),
        task_type: object
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string),
        project: object
            .get("project")
            .and_then(Value::as_str)
            .map(str::to_string),
        due_date: match object.get("dueDate") {
            Some(Value::String(value)) => Some(Some(value.clone())),
            Some(Value::Null) => Some(None),
            _ => None,
        },
        expected_revision: object
            .get("expectedRevision")
            .and_then(Value::as_str)
            .map(str::to_string),
        ..EditTaskInput::default()
    };
    let project = state.project.read().expect("project lock");
    match hodei_boards_backlog::mutate::edit_task(&project, &id, input) {
        Ok(updated) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(StatusCode::OK, task_json(&updated.task))
        }
        Err(error) => mutation_response(&error),
    }
}

/// Archives one task.
async fn archive_task(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    match lifecycle::archive_task(&project, &id) {
        Ok(task) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(
                StatusCode::OK,
                json!({ "success": true, "task": task_json(&task) }),
            )
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Moves one task back to the drafts.
async fn demote_task(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    match lifecycle::demote_task(&project, &id) {
        Ok(outcome) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(
                StatusCode::OK,
                json!({
                    "success": true,
                    "taskId": outcome.task_id,
                    "cleanedTaskIds": outcome.cleaned_task_ids,
                }),
            )
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Lists the drafts of the project.
async fn list_drafts(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let drafts = lifecycle::list_drafts(&project);
    let body: Vec<Value> = drafts.iter().map(task_json).collect();
    json_response(StatusCode::OK, Value::Array(body))
}

/// Promotes one draft to a task.
async fn promote_draft(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    match lifecycle::promote_draft(&project, &id) {
        Ok(task) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(
                StatusCode::OK,
                json!({ "success": true, "task": task_json(&task) }),
            )
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Reports the corpus statistics of the project.
async fn get_statistics(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let tasks = task::load_tasks(&project).unwrap_or_default();
    let drafts = lifecycle::list_drafts(&project);
    let statuses = project.config.statuses.clone();
    let mut status_counts: Map<String, Value> = Map::new();
    for status in &statuses {
        status_counts.insert(status.clone(), json!(0));
    }
    let mut priority_counts: Map<String, Value> = Map::new();
    let priorities = project.config.priorities.clone().unwrap_or_else(|| {
        hodei_boards_backlog::config::DEFAULT_PRIORITIES
            .iter()
            .map(|(_, value)| (*value).to_string())
            .collect()
    });
    for priority in priorities {
        priority_counts.insert(priority, json!(0));
    }
    let mut no_priority = 0usize;
    let mut completed = 0usize;
    for task in &tasks {
        let status = status_counts.entry(task.status.clone()).or_insert(json!(0));
        let count = status.as_u64().unwrap_or_default();
        *status = json!(count + 1);
        match task.priority.clone() {
            Some(priority) => {
                let entry = priority_counts.entry(priority).or_insert(json!(0));
                let count = entry.as_u64().unwrap_or_default();
                *entry = json!(count + 1);
            }
            None => no_priority += 1,
        }
        if Some(task.status.as_str()) == statuses.last().map(String::as_str) {
            completed += 1;
        }
    }
    let total = tasks.len();
    let completion = if total == 0 {
        0.0
    } else {
        (completed as f64 / total as f64) * 100.0
    };
    json_response(
        StatusCode::OK,
        json!({
            "statusCounts": status_counts,
            "priorityCounts": priority_counts,
            "noPriorityCount": no_priority,
            "totalTasks": total,
            "completedTasks": completed,
            "completionPercentage": completion,
            "draftCount": drafts.len(),
        }),
    )
}

/// Searches the corpus of the project.
async fn search(
    State(state): State<LocalApiState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let tasks = task::load_tasks(&project).unwrap_or_default();
    let store = DocumentStore::from_project(&project);
    let documents = store.list_documents().unwrap_or_default();
    let decisions = DecisionStore::from_project(&project)
        .list_decisions()
        .unwrap_or_default();
    let term = query.get("query").cloned().unwrap_or_default();
    let lowered = term.to_lowercase();
    let mut results: Vec<Value> = Vec::new();
    for task in &tasks {
        if term.is_empty()
            || task.title.to_lowercase().contains(&lowered)
            || task.id.to_lowercase().contains(&lowered)
        {
            results.push(json!({
                "type": "task",
                "id": task.id,
                "title": task.title,
                "status": task.status,
            }));
        }
    }
    for document in &documents {
        if term.is_empty() || document.title.to_lowercase().contains(&lowered) {
            results.push(json!({
                "type": "document",
                "id": document.id,
                "title": document.title,
                "path": document.path,
            }));
        }
    }
    for decision in &decisions {
        if term.is_empty() || decision.title.to_lowercase().contains(&lowered) {
            results.push(json!({
                "type": "decision",
                "id": decision.id,
                "title": decision.title,
                "status": decision.status,
            }));
        }
    }
    json_response(StatusCode::OK, Value::Array(results))
}

/// Reads one file of the project, inside the project boundary.
async fn read_project_file(
    State(state): State<LocalApiState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let path = query.get("path").cloned().unwrap_or_default();
    match read_project_text(&project, &path) {
        Ok(content) => json_response(StatusCode::OK, json!({ "path": path, "content": content })),
        Err(error) => error_response(error.status, &error.message),
    }
}

/// Opens one file of the project in the configured editor.
async fn open_project_file_in_editor(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let path = payload
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let project = state.project.read().expect("project lock");
    match read_project_text(&project, &path) {
        Ok(_) => json_response(
            StatusCode::OK,
            json!({
                "success": true,
                "path": path,
                "editor": project.config.default_editor,
                "opened": false,
                "message": "No editor command is configured for this project.",
            }),
        ),
        Err(error) => error_response(error.status, &error.message),
    }
}

/// Reads a project-relative file without leaving the project root.
fn read_project_text(project: &ProjectContext, path: &str) -> Result<String, ProjectFileError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(ProjectFileError {
            status: StatusCode::BAD_REQUEST,
            message: "A project-relative path is required.".to_string(),
        });
    }
    if Path::new(trimmed).is_absolute() {
        return Err(ProjectFileError::outside(trimmed));
    }
    let mut resolved = project.root.clone();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(ProjectFileError::outside(trimmed));
        }
        resolved.push(segment);
    }
    if !resolved.starts_with(&project.root) {
        return Err(ProjectFileError::outside(trimmed));
    }
    std::fs::read_to_string(&resolved).map_err(|error| ProjectFileError {
        status: StatusCode::NOT_FOUND,
        message: format!("{trimmed} could not be read: {error}"),
    })
}

/// Failure of a project file read, with the status of the oracle.
struct ProjectFileError {
    status: StatusCode,
    message: String,
}

impl ProjectFileError {
    fn outside(path: &str) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: format!("{path} could not be read."),
        }
    }
}

/// Lists the milestones of the project.
async fn list_milestones(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let milestones = milestones::list_active_milestones(&project);
    let body: Vec<Value> = milestones.iter().map(milestone_json).collect();
    json_response(StatusCode::OK, Value::Array(body))
}

/// Lists the archived milestones of the project.
async fn list_archived_milestones(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let milestones = milestones::list_archived_milestones(&project);
    let body: Vec<Value> = milestones.iter().map(milestone_json).collect();
    json_response(StatusCode::OK, Value::Array(body))
}

/// Reads one milestone.
async fn get_milestone(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    let all = milestones::list_active_milestones(&project);
    let archived = milestones::list_archived_milestones(&project);
    let selected = all
        .iter()
        .chain(archived.iter())
        .find(|milestone| milestone.id == id || milestone.title == id);
    match selected {
        Some(milestone) => json_response(StatusCode::OK, milestone_json(milestone)),
        None => error_response(StatusCode::NOT_FOUND, "Milestone not found"),
    }
}

/// Creates one milestone.
async fn create_milestone(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Milestone title is required");
    }
    let description = payload
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_string);
    let due_date = payload
        .get("dueDate")
        .and_then(Value::as_str)
        .map(str::to_string);
    let project = state.project.read().expect("project lock");
    match milestones::add_milestone(
        &project,
        &title,
        description.as_deref(),
        due_date.as_deref(),
    ) {
        Ok(milestone) => {
            state.emit(EVENT_MILESTONES_UPDATED);
            json_response(StatusCode::CREATED, milestone_json(&milestone))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Renames one milestone.
async fn put_milestone(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Milestone title is required");
    }
    let update_tasks = payload
        .get("updateTasks")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let due_date = match payload.get("dueDate") {
        Some(Value::String(value)) => DueDateChange::Set(value.clone()),
        Some(Value::Null) => DueDateChange::Clear,
        _ => DueDateChange::Keep,
    };
    let options = RenameMilestoneOptions {
        update_tasks,
        due_date,
    };
    let project = state.project.read().expect("project lock");
    match milestones::rename_milestone(&project, &id, &title, &options) {
        Ok(outcome) => {
            state.emit(EVENT_MILESTONES_UPDATED);
            json_response(
                StatusCode::OK,
                json!({
                    "success": true,
                    "milestone": {
                        "id": outcome.id,
                        "title": outcome.title,
                        "dueDate": outcome.due_date,
                    },
                }),
            )
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Removes one milestone.
async fn delete_milestone(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = parse_body(&body).unwrap_or(Value::Null);
    let raw = payload.get("taskHandling").and_then(Value::as_str);
    let handling = match raw {
        Some("clear") => TaskHandling::Clear,
        Some("keep") => TaskHandling::Keep,
        Some("reassign") => TaskHandling::Reassign,
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "taskHandling must be clear, keep, or reassign",
            )
        }
    };
    let reassign_to = payload
        .get("reassignTo")
        .and_then(Value::as_str)
        .map(str::to_string);
    let project = state.project.read().expect("project lock");
    match milestones::remove_milestone(&project, &id, handling, reassign_to.as_deref()) {
        Ok(_) => {
            state.emit(EVENT_MILESTONES_UPDATED);
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Archives one milestone.
async fn archive_milestone(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    match milestones::archive_milestone(&project, &id) {
        Ok(outcome) => {
            state.emit(EVENT_MILESTONES_UPDATED);
            json_response(
                StatusCode::OK,
                json!({
                    "success": true,
                    "milestone": { "id": outcome.id, "title": outcome.title },
                }),
            )
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Lists the documents of the project.
async fn list_documents(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.list_documents() {
        Ok(documents) => {
            let body: Vec<Value> = documents.iter().map(document_json).collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Lists the ordinary Markdown files of the project.
async fn list_document_files(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.list_documents() {
        Ok(documents) => {
            let body: Vec<Value> = documents
                .iter()
                .filter(|document| !document.is_managed())
                .map(document_json)
                .collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Reads one document.
async fn get_document(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.get_document(&id, None) {
        Ok(Some(document)) => json_response(StatusCode::OK, document_json(&document)),
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Document {id} not found")),
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Creates one managed document.
async fn create_document(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Document title is required");
    }
    let input = DocumentCreateInput {
        title,
        content: payload
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string),
        doc_type: payload
            .get("docType")
            .and_then(Value::as_str)
            .map(str::to_string),
        path: payload
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string),
        tags: payload.get("tags").and_then(string_list),
    };
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.create_document(input) {
        Ok(document) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(StatusCode::CREATED, document_json(&document))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Updates one document.
async fn put_document(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let input = DocumentUpdateInput {
        id: id.clone(),
        selector_kind: None,
        title: payload
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        content: payload
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string),
        doc_type: payload
            .get("docType")
            .and_then(Value::as_str)
            .map(str::to_string),
        path: payload
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string),
        tags: payload.get("tags").and_then(string_list),
    };
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.update_document(input) {
        Ok(document) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(StatusCode::OK, document_json(&document))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Archives one document.
async fn archive_document(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.archive_document(&id) {
        Ok(Some(change)) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(StatusCode::OK, json!({ "success": true, "id": change.id }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Document {id} not found")),
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Opens one document in the configured editor.
async fn open_document_in_editor(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.get_document(&id, None) {
        Ok(Some(document)) => json_response(
            StatusCode::OK,
            json!({
                "success": true,
                "path": document.path,
                "editor": project.config.default_editor,
                "opened": false,
                "message": "No editor command is configured for this project.",
            }),
        ),
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Document {id} not found")),
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Updates the ordinary Markdown files of the project.
async fn put_document_files(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(object) = payload.as_object() else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid document files payload");
    };
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    let mut changed = Vec::new();
    for (selector, value) in object {
        let Some(content) = value.as_str() else {
            return error_response(StatusCode::BAD_REQUEST, "Document content must be text");
        };
        let input = DocumentUpdateInput {
            id: selector.clone(),
            selector_kind: None,
            content: Some(content.to_string()),
            ..DocumentUpdateInput::default()
        };
        match store.update_document(input) {
            Ok(document) => changed.push(document.path),
            Err(error) => return core_error_response(&error.to_string()),
        }
    }
    state.emit(EVENT_TASKS_UPDATED);
    json_response(
        StatusCode::OK,
        json!({ "success": true, "updated": changed }),
    )
}

/// Opens the ordinary Markdown files of the project in the editor.
async fn open_document_files_in_editor(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    json_response(
        StatusCode::OK,
        json!({
            "success": true,
            "editor": project.config.default_editor,
            "opened": false,
            "message": "No editor command is configured for this project.",
        }),
    )
}

/// Lists the decisions of the project.
async fn list_decisions(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.list_decisions() {
        Ok(decisions) => {
            let body: Vec<Value> = decisions.iter().map(decision_json).collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Reads one decision.
async fn get_decision(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.get_decision(&id) {
        Ok(Some(decision)) => json_response(StatusCode::OK, decision_json(&decision)),
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Decision {id} not found")),
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Creates one decision.
async fn create_decision(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Decision title is required");
    }
    let input = DecisionCreateInput {
        title,
        status: payload
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string),
        context: payload
            .get("context")
            .and_then(Value::as_str)
            .map(str::to_string),
        decision: payload
            .get("decision")
            .and_then(Value::as_str)
            .map(str::to_string),
        consequences: payload
            .get("consequences")
            .and_then(Value::as_str)
            .map(str::to_string),
        alternatives: payload
            .get("alternatives")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.create_decision(input) {
        Ok(decision) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(StatusCode::CREATED, decision_json(&decision))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Updates one decision.
async fn put_decision(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let input = DecisionUpdateInput {
        id: id.clone(),
        title: payload
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        status: payload
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string),
        superseded_by: payload
            .get("supersededBy")
            .and_then(Value::as_str)
            .map(str::to_string),
        context: payload
            .get("context")
            .and_then(Value::as_str)
            .map(str::to_string),
        decision: payload
            .get("decision")
            .and_then(Value::as_str)
            .map(str::to_string),
        consequences: payload
            .get("consequences")
            .and_then(Value::as_str)
            .map(str::to_string),
        alternatives: payload
            .get("alternatives")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.update_decision(input) {
        Ok(decision) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(StatusCode::OK, decision_json(&decision))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Archives one decision.
async fn archive_decision(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.archive_decision(&id) {
        Ok(Some(change)) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(StatusCode::OK, json!({ "success": true, "id": change.id }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Decision {id} not found")),
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Opens one decision in the configured editor.
async fn open_decision_in_editor(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.get_decision(&id) {
        Ok(Some(decision)) => json_response(
            StatusCode::OK,
            json!({
                "success": true,
                "path": decision.path,
                "editor": project.config.default_editor,
                "opened": false,
                "message": "No editor command is configured for this project.",
            }),
        ),
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Decision {id} not found")),
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Reorders the tasks of one board lane.
async fn reorder_tasks(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let task_id = payload
        .get("taskId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let target_status = payload
        .get("targetStatus")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ordered = payload
        .get("orderedTaskIds")
        .and_then(string_list)
        .unwrap_or_default();
    if task_id.is_empty() || target_status.is_empty() || ordered.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Missing required fields: taskId, targetStatus, and orderedTaskIds",
        );
    }
    let project = state.project.read().expect("project lock");
    let mut updated = Vec::new();
    for (index, id) in ordered.iter().enumerate() {
        let input = EditTaskInput {
            status: Some(target_status.clone()),
            ordinal: Some(index as i64),
            ..EditTaskInput::default()
        };
        match hodei_boards_backlog::mutate::edit_task(&project, id, input) {
            Ok(mutated) => updated.push(task_json(&mutated.task)),
            Err(error) => return mutation_response(&error),
        }
    }
    state.emit(EVENT_TASKS_UPDATED);
    json_response(
        StatusCode::OK,
        json!({ "success": true, "task": updated.first(), "changedTasks": updated }),
    )
}

/// Moves tasks to one board lane.
async fn move_tasks(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let ids = payload
        .get("taskIds")
        .and_then(string_list)
        .unwrap_or_default();
    let target_status = payload
        .get("targetStatus")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if ids.is_empty() || target_status.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Missing required fields: taskIds and targetStatus",
        );
    }
    let project = state.project.read().expect("project lock");
    let mut moved = Vec::new();
    for id in &ids {
        let input = EditTaskInput {
            status: Some(target_status.clone()),
            ..EditTaskInput::default()
        };
        match hodei_boards_backlog::mutate::edit_task(&project, id, input) {
            Ok(mutated) => moved.push(task_json(&mutated.task)),
            Err(error) => return mutation_response(&error),
        }
    }
    state.emit(EVENT_TASKS_UPDATED);
    json_response(
        StatusCode::OK,
        json!({ "success": true, "tasks": moved, "changedTasks": moved, "failures": [] }),
    )
}

/// Promotes one answered question to a project decision.
async fn promote_answer(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let index = match payload.get("index").and_then(Value::as_u64) {
        Some(value) if value >= 1 => value as u32,
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Expected a question number and decision fields.",
            )
        }
    };
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Expected a question number and decision fields.",
        );
    }
    let edits = hodei_boards_backlog::promotion::PromoteAnswerEdits {
        title: Some(title.clone()),
        decision: payload
            .get("decision")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    let project = state.project.read().expect("project lock");
    match hodei_boards_backlog::promotion::promote_answer(&project, &id, index, edits) {
        Ok(decision) => {
            state.emit(EVENT_TASKS_UPDATED);
            json_response(StatusCode::OK, decision_json(&decision))
        }
        Err(error) => core_error_response(&error.to_string()),
    }
}

/// Refuses the maintenance routes owned by the repair surface.
///
/// The routes answer with an explicit error instead of an empty success, so
/// a client never believes that a repair ran when it did not.
async fn maintenance_route() -> Response {
    error_response(
        StatusCode::NOT_IMPLEMENTED,
        "This maintenance route belongs to the repair surface and is not served by the local API.",
    )
}

/// Upgrades one request to the project WebSocket.
async fn websocket(ws: WebSocketUpgrade, State(state): State<LocalApiState>) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: axum::extract::ws::WebSocket, state: LocalApiState) {
    let mut events = state.events.subscribe();
    state.connections.fetch_add(1, Ordering::SeqCst);
    let loading = json!({ "type": "loading", "message": Value::Null }).to_string();
    let loaded = json!({ "type": "loaded" }).to_string();
    if socket
        .send(axum::extract::ws::Message::Text(loading.into()))
        .await
        .is_err()
    {
        state.connections.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    if socket
        .send(axum::extract::ws::Message::Text(loaded.into()))
        .await
        .is_err()
    {
        state.connections.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(message) => {
                    if socket
                        .send(axum::extract::ws::Message::Text(message.into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(axum::extract::ws::Message::Text(_))) => {
                    if socket
                        .send(axum::extract::ws::Message::Text("pong".to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Some(Ok(axum::extract::ws::Message::Close(_))) | None => break,
                Some(Ok(_)) => {}
                Some(Err(_)) => break,
            },
        }
    }
    state.connections.fetch_sub(1, Ordering::SeqCst);
}

/// Watches the project records and emits the events of the oracle.
pub fn spawn_watcher(state: LocalApiState) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut previous = records_signature(&state);
        loop {
            std::thread::sleep(WATCH_INTERVAL);
            let current = records_signature(&state);
            if current == previous {
                continue;
            }
            let event = if current.config != previous.config {
                EVENT_CONFIG_UPDATED
            } else if current.milestones != previous.milestones {
                EVENT_MILESTONES_UPDATED
            } else {
                EVENT_TASKS_UPDATED
            };
            previous = current;
            state.emit(event);
        }
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordsSignature {
    config: Vec<FileSignature>,
    milestones: Vec<FileSignature>,
    records: Vec<FileSignature>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSignature {
    path: String,
    length: u64,
    modified: i64,
}

fn records_signature(state: &LocalApiState) -> RecordsSignature {
    let project = match state.project.read() {
        Ok(project) => project,
        Err(_) => {
            return RecordsSignature {
                config: Vec::new(),
                milestones: Vec::new(),
                records: Vec::new(),
            }
        }
    };
    let config = vec![file_signature(&project.config_path)];
    let milestones = collect_signatures(&project.backlog_path.join("milestones"));
    let mut records = Vec::new();
    for directory in ["tasks", "drafts", "docs", "decisions", "archive"] {
        records.extend(collect_signatures(&project.backlog_path.join(directory)));
    }
    RecordsSignature {
        config,
        milestones,
        records,
    }
}

fn collect_signatures(directory: &Path) -> Vec<FileSignature> {
    let mut signatures = Vec::new();
    let Ok(entries) = std::fs::read_dir(directory) else {
        return signatures;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            signatures.extend(collect_signatures(&path));
            continue;
        }
        signatures.push(file_signature(&path));
    }
    signatures.sort_by(|left, right| left.path.cmp(&right.path));
    signatures
}

fn file_signature(path: &Path) -> FileSignature {
    let metadata = std::fs::metadata(path).ok();
    let modified = metadata
        .as_ref()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|delta| delta.as_secs() as i64)
        .unwrap_or_default();
    FileSignature {
        path: path.display().to_string(),
        length: metadata
            .as_ref()
            .map(|metadata| metadata.len())
            .unwrap_or_default(),
        modified,
    }
}

fn parse_body(body: &Bytes) -> Result<Value, Response> {
    let text = std::str::from_utf8(body)
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, "Request body must be valid JSON."))?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text)
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, "Request body must be valid JSON."))
}

fn json_response(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn error_response(status: StatusCode, message: &str) -> Response {
    json_response(status, json!({ "error": message }))
}

/// Maps a core mutation failure onto the status of the oracle.
fn mutation_response(error: &MutationError) -> Response {
    match error {
        MutationError::NotFound { .. } | MutationError::InvalidId { .. } => {
            error_response(StatusCode::NOT_FOUND, &error.to_string())
        }
        MutationError::Ambiguous { .. }
        | MutationError::TaskChanged { .. }
        | MutationError::Lock(_) => error_response(StatusCode::CONFLICT, &error.to_string()),
        MutationError::Validation(_) | MutationError::FrontmatterReference { .. } => {
            error_response(StatusCode::BAD_REQUEST, &error.to_string())
        }
        MutationError::Parse(_) | MutationError::Io { .. } => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string())
        }
    }
}

/// Maps a core failure reported as text onto the status of the oracle.
///
/// The core reports the reasons in its contract messages, so the HTTP layer
/// classifies them without re-implementing the domain rules.
fn core_error_response(message: &str) -> Response {
    let lowered = message.to_lowercase();
    let status = if lowered.contains("not found") {
        StatusCode::NOT_FOUND
    } else if lowered.contains("ambiguous")
        || lowered.contains("has changed")
        || lowered.contains("lock")
    {
        StatusCode::CONFLICT
    } else if lowered.contains("required")
        || lowered.contains("invalid")
        || lowered.contains("must be")
        || lowered.contains("cannot be empty")
        || lowered.contains("conflict")
    {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    error_response(status, message)
}

/// Renders one task with the field names of the oracle.
fn task_json(task: &Task) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), json!(task.id));
    map.insert("title".to_string(), json!(task.title));
    map.insert("status".to_string(), json!(task.status));
    map.insert("assignee".to_string(), json!(task.assignee));
    map.insert("createdDate".to_string(), json!(task.created_date));
    map.insert("labels".to_string(), json!(task.labels));
    map.insert("dependencies".to_string(), json!(task.dependencies));
    if let Some(value) = &task.reporter {
        map.insert("reporter".to_string(), json!(value));
    }
    if let Some(value) = &task.updated_date {
        map.insert("updatedDate".to_string(), json!(value));
    }
    if let Some(value) = &task.due_date {
        map.insert("dueDate".to_string(), json!(value));
    }
    if let Some(value) = &task.milestone {
        map.insert("milestone".to_string(), json!(value));
    }
    if !task.references.is_empty() {
        map.insert("references".to_string(), json!(task.references));
    }
    if !task.documentation.is_empty() {
        map.insert("documentation".to_string(), json!(task.documentation));
    }
    if !task.modified_files.is_empty() {
        map.insert("modifiedFiles".to_string(), json!(task.modified_files));
    }
    if !task.description.is_empty() {
        map.insert("description".to_string(), json!(task.description));
    }
    if let Some(value) = &task.implementation_plan {
        map.insert("implementationPlan".to_string(), json!(value));
    }
    if let Some(value) = &task.implementation_notes {
        map.insert("implementationNotes".to_string(), json!(value));
    }
    if let Some(value) = &task.final_summary {
        map.insert("finalSummary".to_string(), json!(value));
    }
    if let Some(value) = &task.parent_task_id {
        map.insert("parentTaskId".to_string(), json!(value));
    }
    if !task.subtasks.is_empty() {
        map.insert("subtasks".to_string(), json!(task.subtasks));
    }
    if let Some(value) = &task.priority {
        map.insert("priority".to_string(), json!(value));
    }
    if let Some(value) = &task.task_type {
        map.insert("type".to_string(), json!(value));
    }
    if let Some(value) = &task.project {
        map.insert("project".to_string(), json!(value));
    }
    if let Some(value) = task.ordinal {
        map.insert("ordinal".to_string(), json!(value));
    }
    if let Some(value) = &task.file_path {
        map.insert("filePath".to_string(), json!(value));
    }
    Value::Object(map)
}

/// Renders one milestone with the field names of the oracle.
fn milestone_json(milestone: &milestones::Milestone) -> Value {
    json!({
        "id": milestone.id,
        "title": milestone.title,
        "dueDate": milestone.due_date,
        "description": milestone.description,
    })
}

/// Renders one document with the field names of the oracle.
fn document_json(document: &hodei_boards_backlog::documents::Document) -> Value {
    json!({
        "id": document.id,
        "title": document.title,
        "path": document.path,
        "type": document.doc_type,
        "tags": document.tags,
        "createdDate": document.created_date,
        "updatedDate": document.updated_date,
        "archived": document.archived,
    })
}

/// Renders one decision with the field names of the oracle.
fn decision_json(decision: &hodei_boards_backlog::decisions::Decision) -> Value {
    json!({
        "id": decision.id,
        "title": decision.title,
        "status": decision.status,
        "date": decision.date,
        "updatedDate": decision.updated_date,
        "supersededBy": decision.superseded_by,
    })
}
