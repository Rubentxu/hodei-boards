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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path as AxPath, Query, Request, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use hodei_boards_backlog::config::ConfigNumber;
use hodei_boards_backlog::decisions::{
    DecisionCreateInput, DecisionError, DecisionStore, DecisionUpdateInput,
};
use hodei_boards_backlog::documents::{
    is_document_file_selector, Document, DocumentCreateInput, DocumentError, DocumentKind,
    DocumentStore, DocumentUpdateInput,
};
use hodei_boards_backlog::lifecycle::{self, LifecycleError};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::milestones::{
    self, DueDateChange, MilestoneError, RenameMilestoneOptions, TaskHandling,
};
use hodei_boards_backlog::mutate::{CreateTaskInput, EditTaskInput, MutationError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::search::{
    self, SearchCorpus, SearchEntity, SearchTypes, TaskFilterOptions,
};
use hodei_boards_backlog::task::{
    self, is_terminal_status, load_archived_tasks, task_readiness, Task,
};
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
    watcher_signal: Arc<(Mutex<bool>, Condvar)>,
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
            watcher_signal: Arc::new((Mutex::new(false), Condvar::new())),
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

    /// Wakes the watcher so it diffs the records right after a local write.
    ///
    /// Handlers do not emit their own events: the watcher is the only emitter,
    /// so a local mutation and the file-system poll that follows it produce a
    /// single event instead of two.
    pub fn request_watch(&self) {
        let (lock, condvar) = &*self.watcher_signal;
        if let Ok(mut pending) = lock.lock() {
            *pending = true;
            condvar.notify_all();
        }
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
        .route("/api/workspace", get(get_workspace))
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
            get(get_document_file).put(put_document_files),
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
        .route("/", get(root_or_websocket))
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
        .route(
            crate::interfaces::web_assets::APP_JS_PATH,
            get(crate::interfaces::web_assets::app_js),
        )
        .route(
            crate::interfaces::web_assets::APP_CSS_PATH,
            get(crate::interfaces::web_assets::app_css),
        )
        .route(
            crate::interfaces::web_assets::FAVICON_PATH,
            get(crate::interfaces::web_assets::favicon),
        )
        .fallback(not_found)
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
        return (
            StatusCode::FORBIDDEN,
            [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
            "Forbidden",
        )
            .into_response();
    }
    next.run(request).await
}

/// Answers an unknown route like the oracle's HTTP router.
async fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "text/plain;charset=utf-8".to_string()),
            (
                header::CACHE_CONTROL,
                "no-store, max-age=0, must-revalidate".to_string(),
            ),
            (header::PRAGMA, "no-cache".to_string()),
            (header::EXPIRES, "0".to_string()),
        ],
        "Not Found",
    )
        .into_response()
}

/// Serves the single-page application shell.
async fn spa_fallback() -> Response {
    crate::interfaces::web_assets::index_response()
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

/// Reports the workspace mode of the local server.
///
/// The local server serves one project and opens no workspace manifest, so
/// the oracle's single-project shape is the one returned here.
async fn get_workspace() -> Response {
    json_response(StatusCode::OK, json!({ "mode": "single" }))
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
            "rootConfigPath": project
                .root
                .join("backlog.config.yml")
                .display()
                .to_string(),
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
    state.request_watch();
    json_response(StatusCode::OK, config_json(&project))
}

fn config_json(project: &ProjectContext) -> Value {
    let config = &project.config;
    let mut map = Map::new();
    map.insert("projectName".to_string(), json!(config.project_name));
    if let Some(value) = &config.default_assignee {
        map.insert("defaultAssignee".to_string(), json!(value));
    }
    if let Some(value) = &config.default_reporter {
        map.insert("defaultReporter".to_string(), json!(value));
    }
    map.insert("statuses".to_string(), json!(config.statuses));
    if let Some(value) = &config.decision_statuses {
        map.insert("decisionStatuses".to_string(), json!(value));
    }
    map.insert("labels".to_string(), json!(config.labels));
    if let Some(value) = &config.task_types {
        map.insert("types".to_string(), json!(value));
    }
    if let Some(value) = &config.priorities {
        map.insert("priorities".to_string(), json!(value));
    }
    if let Some(value) = &config.projects {
        map.insert("projects".to_string(), json!(value));
    }
    if let Some(value) = &config.definition_of_done {
        map.insert("definitionOfDone".to_string(), json!(value));
    }
    if let Some(value) = &config.default_status {
        map.insert("defaultStatus".to_string(), json!(value));
    }
    map.insert("dateFormat".to_string(), json!(config.date_format));
    if let Some(value) = &config.max_column_width {
        map.insert("maxColumnWidth".to_string(), config_number(value));
    }
    if let Some(value) = &config.default_editor {
        map.insert("defaultEditor".to_string(), json!(value));
    }
    if let Some(value) = config.auto_open_browser {
        map.insert("autoOpenBrowser".to_string(), json!(value));
    }
    if let Some(value) = config.hide_empty_columns {
        map.insert("hideEmptyColumns".to_string(), json!(value));
    }
    if let Some(value) = &config.default_port {
        map.insert("defaultPort".to_string(), config_number(value));
    }
    if let Some(value) = &config.browser_hostname {
        map.insert("browserHostname".to_string(), json!(value));
    }
    if let Some(value) = config.remote_operations {
        map.insert("remoteOperations".to_string(), json!(value));
    }
    if let Some(value) = config.auto_commit {
        map.insert("autoCommit".to_string(), json!(value));
    }
    if let Some(value) = config.filesystem_only {
        map.insert("filesystemOnly".to_string(), json!(value));
    }
    if let Some(value) = &config.zero_padded_ids {
        map.insert("zeroPaddedIds".to_string(), config_number(value));
    }
    if let Some(value) = config.bypass_git_hooks {
        map.insert("bypassGitHooks".to_string(), json!(value));
    }
    if let Some(value) = config.check_active_branches {
        map.insert("checkActiveBranches".to_string(), json!(value));
    }
    if let Some(value) = &config.active_branch_days {
        map.insert("activeBranchDays".to_string(), config_number(value));
    }
    if let Some(value) = &config.on_status_change {
        map.insert("onStatusChange".to_string(), json!(value));
    }
    if let Some(prefix) = &config.task_prefix {
        map.insert("prefixes".to_string(), json!({ "task": prefix }));
    }
    if let Some(value) = &config.backlog_directory {
        map.insert("backlogDirectory".to_string(), json!(value));
    }
    Value::Object(map)
}

fn apply_config(project: &mut ProjectContext, payload: &Map<String, Value>) -> Option<Response> {
    let config = &mut project.config;
    let invalid = |field: &str| {
        Some(error_response(
            StatusCode::BAD_REQUEST,
            &format!("Invalid {field}"),
        ))
    };
    let text_field = |value: &Value, allow_empty: bool| -> Option<String> {
        let text = value.as_str()?;
        let illegal = text
            .chars()
            .any(|ch| matches!(ch, '\r' | '\n' | '\u{2028}' | '\u{2029}'));
        if (!allow_empty && text.trim().is_empty()) || illegal {
            return None;
        }
        Some(text.to_string())
    };
    if let Some(value) = payload.get("projectName") {
        match text_field(value, false) {
            Some(text) => config.project_name = text,
            None => return invalid("projectName"),
        }
    }
    if let Some(value) = payload.get("dateFormat") {
        match text_field(value, true) {
            Some(text) => config.date_format = text,
            None => return invalid("dateFormat"),
        }
    }
    if let Some(value) = payload.get("defaultStatus") {
        match text_field(value, true) {
            Some(text) => config.default_status = Some(text),
            None => return invalid("defaultStatus"),
        }
    }
    if let Some(value) = payload.get("definitionOfDone") {
        match string_list(value) {
            Some(list) => config.definition_of_done = Some(list),
            None => return invalid("definitionOfDone"),
        }
    }
    if let Some(value) = payload.get("defaultPort") {
        match value.as_i64() {
            Some(number) if (1..=65535).contains(&number) => {
                config.default_port = Some(ConfigNumber::Int(number));
            }
            _ => return invalid("defaultPort"),
        }
    }
    if let Some(value) = payload.get("maxColumnWidth") {
        match value.as_i64() {
            Some(number) if number > 0 => {
                config.max_column_width = Some(ConfigNumber::Int(number));
            }
            _ => return invalid("maxColumnWidth"),
        }
    }
    if let Some(value) = payload.get("zeroPaddedIds") {
        match value.as_i64() {
            Some(number) if number >= 0 => {
                config.zero_padded_ids = Some(ConfigNumber::Int(number));
            }
            _ => return invalid("zeroPaddedIds"),
        }
    }
    for (key, slot) in [
        ("autoCommit", 0usize),
        ("remoteOperations", 1),
        ("autoOpenBrowser", 2),
        ("hideEmptyColumns", 3),
    ] {
        let Some(value) = payload.get(key) else {
            continue;
        };
        let Some(flag) = value.as_bool() else {
            return invalid(key);
        };
        match slot {
            0 => config.auto_commit = Some(flag),
            1 => config.remote_operations = Some(flag),
            2 => config.auto_open_browser = Some(flag),
            _ => config.hide_empty_columns = Some(flag),
        }
    }
    None
}

fn config_number(value: &ConfigNumber) -> Value {
    match value {
        ConfigNumber::Int(number) => json!(number),
        ConfigNumber::NotANumber => Value::Null,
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

fn parse_list_query(query: &std::collections::HashMap<String, String>) -> TaskListQuery {
    let csv = |names: &[&str]| -> Vec<String> {
        let mut values = Vec::new();
        for name in names {
            if let Some(value) = query.get(*name) {
                values.extend(
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|entry| !entry.is_empty())
                        .map(str::to_string),
                );
            }
        }
        values
    };
    TaskListQuery {
        status: csv(&["status"]),
        exclude_status: csv(&[
            "excludeStatus",
            "exclude-status",
            "excludeStatuses",
            "exclude-statuses",
        ]),
        assignee: csv(&["assignee", "assignees"]),
        priority: csv(&["priority"]),
        labels: csv(&["label", "labels"]),
        label_match_all: query.get("labelMatch").is_some_and(|value| value == "all"),
        parent: query.get("parent").cloned(),
        filtered: !query.is_empty(),
    }
}

#[derive(Default)]
struct TaskListQuery {
    status: Vec<String>,
    exclude_status: Vec<String>,
    assignee: Vec<String>,
    priority: Vec<String>,
    labels: Vec<String>,
    label_match_all: bool,
    parent: Option<String>,
    filtered: bool,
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
    let mut tasks = tasks;
    tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    let filters = parse_list_query(&query);
    let matches_any = |values: &[String], candidate: &str| {
        values.is_empty()
            || values
                .iter()
                .any(|value| value.trim().eq_ignore_ascii_case(candidate.trim()))
    };
    let selected: Vec<&Task> = tasks
        .iter()
        .filter(|task| matches_any(&filters.status, &task.status))
        .filter(|task| {
            filters.exclude_status.is_empty() || !matches_any(&filters.exclude_status, &task.status)
        })
        .filter(|task| {
            filters.assignee.is_empty()
                || task
                    .assignee
                    .iter()
                    .any(|entry| matches_any(&filters.assignee, entry))
        })
        .filter(|task| {
            filters.priority.is_empty()
                || task
                    .priority
                    .as_deref()
                    .is_some_and(|value| matches_any(&filters.priority, &normalize_priority(value)))
        })
        .filter(|task| {
            if filters.labels.is_empty() {
                return true;
            }
            let task_labels: Vec<String> = task
                .labels
                .iter()
                .map(|label| label.to_lowercase())
                .collect();
            let required: Vec<String> = filters
                .labels
                .iter()
                .map(|label| label.to_lowercase())
                .collect();
            if filters.label_match_all {
                required.iter().all(|label| task_labels.contains(label))
            } else {
                required.iter().any(|label| task_labels.contains(label))
            }
        })
        .filter(|task| {
            filters.parent.as_deref().is_none_or(|parent| {
                task.parent_task_id
                    .as_deref()
                    .is_some_and(|value| task::task_ids_equal(value, parent, "task"))
            })
        })
        .collect();
    let options = if filters.filtered {
        TaskJsonOptions::filtered_list()
    } else {
        TaskJsonOptions::list()
    };
    let body: Vec<Value> = selected
        .iter()
        .map(|task| task_json_with(task, options))
        .collect();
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
    // Creating a task waits on the project create lock (up to 30 s of
    // contention). The wait runs on the blocking pool so a contended create
    // never stalls unrelated requests served by the async runtime.
    let project = Arc::clone(&state.project);
    let outcome = tokio::task::spawn_blocking(move || {
        let guard = project.read().expect("project lock");
        hodei_boards_backlog::mutate::create_task(&guard, input)
    })
    .await;
    match outcome {
        Ok(Ok(created)) => {
            state.request_watch();
            json_response(
                StatusCode::CREATED,
                task_json_with(&created.task, TaskJsonOptions::mutation()),
            )
        }
        Ok(Err(error)) => mutation_response(&error),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("the task create stopped unexpectedly: {error}"),
        ),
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
    let archived = load_archived_tasks(&project).unwrap_or_default();
    let mut corpus = tasks.clone();
    corpus.extend(archived.clone());
    if let Some(task) = tasks
        .iter()
        .find(|task| hodei_boards_backlog::task::task_ids_equal(&task.id, &id, "task"))
    {
        return json_response(
            StatusCode::OK,
            task_detail_json(task, &corpus, &project.config, Some("local")),
        );
    }
    if let Some(task) = archived
        .iter()
        .find(|task| hodei_boards_backlog::task::task_ids_equal(&task.id, &id, "task"))
    {
        return json_response(
            StatusCode::OK,
            task_detail_json(task, &corpus, &project.config, Some("archived")),
        );
    }
    if let Some(task) = drafts
        .iter()
        .find(|task| hodei_boards_backlog::task::task_ids_equal(&task.id, &id, "draft"))
    {
        return json_response(
            StatusCode::OK,
            task_detail_json(task, &corpus, &project.config, None),
        );
    }
    error_response(StatusCode::NOT_FOUND, &format!("Task {id} not found"))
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
            state.request_watch();
            json_response(
                StatusCode::OK,
                task_json_with(&updated.task, TaskJsonOptions::updated()),
            )
        }
        Err(error) => mutation_response(&error),
    }
}

/// Archives one task.
async fn archive_task(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    match lifecycle::archive_task(&project, &id) {
        Ok(task) => {
            state.request_watch();
            json_response(
                StatusCode::OK,
                json!({ "success": true, "task": task_json(&task) }),
            )
        }
        Err(error) => error.http_response(),
    }
}

/// Moves one task back to the drafts.
async fn demote_task(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    match lifecycle::demote_task(&project, &id) {
        Ok(outcome) => {
            state.request_watch();
            json_response(
                StatusCode::OK,
                json!({
                    "success": true,
                    "taskId": outcome.task_id,
                    "cleanedTaskIds": outcome.cleaned_task_ids,
                }),
            )
        }
        Err(error) => error.http_response(),
    }
}

/// Lists the drafts of the project.
async fn list_drafts(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let mut drafts = lifecycle::list_drafts(&project);
    drafts.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    let body: Vec<Value> = drafts
        .iter()
        .map(|task| task_json_with(task, TaskJsonOptions::draft()))
        .collect();
    json_response(StatusCode::OK, Value::Array(body))
}

/// Promotes one draft to a task.
async fn promote_draft(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    match lifecycle::promote_draft(&project, &id) {
        Ok(task) => {
            state.request_watch();
            json_response(
                StatusCode::OK,
                json!({ "success": true, "task": task_json(&task) }),
            )
        }
        Err(error) => error.http_response(),
    }
}

/// Reports the corpus statistics of the project.
async fn get_statistics(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let mut tasks = task::load_tasks(&project).unwrap_or_default();
    tasks.extend(load_archived_tasks(&project).unwrap_or_default());
    tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    let drafts = lifecycle::list_drafts(&project);
    let statuses = project.config.statuses.clone();
    let priorities: Vec<String> = hodei_boards_backlog::config::priority_options(&project.config)
        .into_iter()
        .map(|(_, value)| value.to_string())
        .collect();
    let mut status_counts: Map<String, Value> = Map::new();
    for status in &statuses {
        status_counts.insert(status.clone(), json!(0));
    }
    let mut priority_counts: Map<String, Value> = Map::new();
    for priority in &priorities {
        priority_counts.insert(priority.clone(), json!(0));
    }
    let now_ms = current_unix_millis();
    let week_ms: i64 = 7 * 24 * 60 * 60 * 1000;
    let month_ms: i64 = 30 * 24 * 60 * 60 * 1000;
    let mut no_priority = 0usize;
    let mut completed = 0usize;
    let mut total_age = 0i64;
    let mut age_count = 0i64;
    let mut recent_created: Vec<(&Task, i64)> = Vec::new();
    let mut recent_updated: Vec<(&Task, i64)> = Vec::new();
    let mut stale: Vec<&Task> = Vec::new();
    let mut blocked: Vec<&Task> = Vec::new();
    for task in &tasks {
        let done = is_terminal_status(&task.status, &project.config);
        if task.status.is_empty() || (task.archived && !done) {
            continue;
        }
        let canonical = statuses
            .iter()
            .find(|status| status.trim().eq_ignore_ascii_case(task.status.trim()))
            .cloned()
            .unwrap_or_else(|| task.status.clone());
        let entry = status_counts.entry(canonical).or_insert(json!(0));
        let count = entry.as_u64().unwrap_or_default();
        *entry = json!(count + 1);
        if done {
            completed += 1;
        }
        match task.priority.as_deref().map(normalize_priority) {
            Some(priority) if !priority.is_empty() => {
                let entry = priority_counts.entry(priority).or_insert(json!(0));
                let count = entry.as_u64().unwrap_or_default();
                *entry = json!(count + 1);
            }
            _ => no_priority += 1,
        }
        if !task.created_date.is_empty() {
            if let Some(created_ms) = parse_utc_millis(&task.created_date) {
                if created_ms >= now_ms - week_ms {
                    recent_created.push((task, created_ms));
                }
                let age_days = if done {
                    match task.updated_date.as_deref().and_then(parse_utc_millis) {
                        Some(updated_ms) => {
                            (updated_ms - created_ms).div_euclid(24 * 60 * 60 * 1000)
                        }
                        None => (now_ms - created_ms).div_euclid(24 * 60 * 60 * 1000),
                    }
                } else {
                    (now_ms - created_ms).div_euclid(24 * 60 * 60 * 1000)
                };
                total_age += age_days;
                age_count += 1;
            }
        }
        if let Some(updated_ms) = task.updated_date.as_deref().and_then(parse_utc_millis) {
            if updated_ms >= now_ms - week_ms {
                recent_updated.push((task, updated_ms));
            }
        }
        if !done {
            let last = task
                .updated_date
                .as_deref()
                .or(Some(task.created_date.as_str()))
                .and_then(parse_utc_millis);
            if last.is_some_and(|value| value < now_ms - month_ms) {
                stale.push(task);
            }
            if !task.dependencies.is_empty() {
                let has_blocking = task.dependencies.iter().any(|dependency| {
                    tasks.iter().any(|candidate| {
                        hodei_boards_backlog::task::task_ids_equal(
                            dependency,
                            &candidate.id,
                            project.config.task_prefix.as_deref().unwrap_or("task"),
                        ) && !is_terminal_status(&candidate.status, &project.config)
                    })
                });
                if has_blocking {
                    blocked.push(task);
                }
            }
        }
    }
    recent_created.sort_by(|left, right| right.1.cmp(&left.1));
    recent_updated.sort_by(|left, right| right.1.cmp(&left.1));
    let average_age = if age_count > 0 {
        ((total_age as f64 / age_count as f64).round()) as i64
    } else {
        0
    };
    let total: u64 = status_counts
        .values()
        .map(|value| value.as_u64().unwrap_or_default())
        .sum();
    let completion = if total == 0 {
        0
    } else {
        ((completed as f64 / total as f64) * 100.0).round() as i64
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
            "recentActivity": {
                "created": recent_created
                    .iter()
                    .take(5)
                    .map(|(task, _)| task_json_with(task, TaskJsonOptions::updated()))
                    .collect::<Vec<_>>(),
                "updated": recent_updated
                    .iter()
                    .take(5)
                    .map(|(task, _)| task_json_with(task, TaskJsonOptions::updated()))
                    .collect::<Vec<_>>(),
            },
            "projectHealth": {
                "averageTaskAge": average_age,
                "staleTasks": stale
                    .iter()
                    .take(5)
                    .map(|task| task_json_with(task, TaskJsonOptions::updated()))
                    .collect::<Vec<_>>(),
                "blockedTasks": blocked
                    .iter()
                    .take(5)
                    .map(|task| task_json_with(task, TaskJsonOptions::updated()))
                    .collect::<Vec<_>>(),
            },
        }),
    )
}

/// Searches the corpus of the project.
async fn search(
    State(state): State<LocalApiState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let mut tasks = task::load_tasks(&project).unwrap_or_default();
    tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    let store = DocumentStore::from_project(&project);
    let documents = store.list_documents().unwrap_or_default();
    let decisions = DecisionStore::from_project(&project)
        .list_decisions()
        .unwrap_or_default();
    let term = query.get("query").cloned().unwrap_or_default();
    let mut limit: Option<usize> = None;
    if let Some(raw) = query.get("limit") {
        match raw.parse::<usize>() {
            Ok(value) if value > 0 => limit = Some(value),
            _ => {
                return error_response(StatusCode::BAD_REQUEST, "limit must be a positive integer")
            }
        }
    }
    let mut types = SearchTypes {
        task: false,
        document: false,
        decision: false,
    };
    let raw_types: Vec<String> = ["type", "types"]
        .iter()
        .filter_map(|name| query.get(*name))
        .flat_map(|value| value.split(','))
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .collect();
    if !raw_types.is_empty() {
        for value in &raw_types {
            match value.as_str() {
                "task" => types.task = true,
                "document" => types.document = true,
                "decision" => types.decision = true,
                _ => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "type must be task, document, or decision",
                    )
                }
            }
        }
    }
    let mut filters = TaskFilterOptions::default();
    for name in [
        "status",
        "excludeStatus",
        "exclude-status",
        "excludeStatuses",
        "exclude-statuses",
    ] {
        if let Some(value) = query.get(name) {
            for entry in value.split(',') {
                let entry = entry.trim();
                if entry.is_empty() {
                    continue;
                }
                if name == "status" {
                    filters.status.push(entry.to_string());
                } else {
                    filters.exclude_status.push(entry.to_string());
                }
            }
        }
    }
    for name in ["priority"] {
        if let Some(value) = query.get(name) {
            for entry in value.split(',') {
                let entry = entry.trim();
                if !entry.is_empty() {
                    filters.priority.push(entry.to_string());
                }
            }
        }
    }
    for name in ["assignee", "assignees"] {
        if let Some(value) = query.get(name) {
            for entry in value.split(',') {
                let entry = entry.trim();
                if !entry.is_empty() {
                    filters.assignee.push(entry.to_string());
                }
            }
        }
    }
    for name in ["label", "labels"] {
        if let Some(value) = query.get(name) {
            for entry in value.split(',') {
                let entry = entry.trim();
                if !entry.is_empty() {
                    filters.labels.push(entry.to_string());
                }
            }
        }
    }
    for name in ["project", "projects"] {
        if let Some(value) = query.get(name) {
            for entry in value.split(',') {
                let entry = entry.trim();
                if !entry.is_empty() {
                    filters.project.push(entry.to_string());
                }
            }
        }
    }
    for name in ["modifiedFile", "modifiedFiles"] {
        if let Some(value) = query.get(name) {
            for entry in value.split(',') {
                let entry = entry.trim();
                if !entry.is_empty() {
                    filters.modified_files.push(entry.to_string());
                }
            }
        }
    }
    let corpus = SearchCorpus {
        tasks: &tasks,
        documents: &documents,
        decisions: &decisions,
    };
    let results = search::search(&corpus, &term, types, &filters, limit);
    // The double scores are written with the number format of JSON.stringify
    // (decimal inside [1e-6, 1e21), exponent outside) so the body matches the
    // oracle byte for byte; serde_json would print small values in exponent form.
    const SCORE_PLACEHOLDER: &str = "\"score\":\"__hdb16_raw_score__\"";
    let mut body = Vec::with_capacity(results.len());
    for result in &results {
        let marker = match result.score {
            Some(_) => json!("__hdb16_raw_score__"),
            None => Value::Null,
        };
        let entity = match result.entity {
            SearchEntity::Task(task) => json!({
                "type": "task",
                "score": marker,
                "task": task_json_with(task, TaskJsonOptions::list()),
            }),
            SearchEntity::Document(document) => json!({
                "type": "document",
                "score": marker,
                "document": document_read_json(document),
            }),
            SearchEntity::Decision(decision) => json!({
                "type": "decision",
                "score": marker,
                "decision": decision_full_json(decision),
            }),
        };
        let mut entry = entity;
        if let Some(matches) = &result.matches {
            if let Value::Object(map) = &mut entry {
                map.insert(
                    "matches".to_string(),
                    Value::Array(
                        matches
                            .iter()
                            .map(|found| {
                                json!({
                                    "key": found.key,
                                    "indices": found.indices,
                                    "value": found.value,
                                })
                            })
                            .collect(),
                    ),
                );
            }
        }
        let mut rendered = entry.to_string();
        if let Some(score) = result.score {
            rendered = rendered.replacen(
                SCORE_PLACEHOLDER,
                &format!("\"score\":{}", json_number(score)),
                1,
            );
        }
        body.push(rendered);
    }
    let payload = format!("[{}]", body.join(","));
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json;charset=utf-8")],
        payload,
    )
        .into_response()
}

/// Formats a finite number as JSON.stringify does: decimal inside
/// [1e-6, 1e21) and exponent notation outside, with the sign of the exponent.
fn json_number(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let magnitude = value.abs();
    if (1e-6..1e21).contains(&magnitude) {
        return format!("{value}");
    }
    let scientific = format!("{value:e}");
    match scientific.split_once('e') {
        Some((mantissa, exponent)) if !exponent.starts_with('-') && !exponent.starts_with('+') => {
            format!("{mantissa}e+{exponent}")
        }
        _ => scientific,
    }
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

/// Reads a project-relative file confined to the canonical project root.
///
/// The resolution mirrors the oracle: the candidate path is canonicalized
/// (which follows symbolic links and normalizes ".."), the canonical project
/// root must contain it, and the file must be a small text file.
fn read_project_text(project: &ProjectContext, path: &str) -> Result<String, ProjectFileError> {
    if path.is_empty() || path.contains('\0') {
        return Err(ProjectFileError {
            status: StatusCode::BAD_REQUEST,
            message: "The file path is empty or not valid.".to_string(),
        });
    }
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        project.root.join(path)
    };
    let resolved = match std::fs::canonicalize(&candidate) {
        Ok(resolved) => resolved,
        Err(error) => {
            return Err(match error.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
                    ProjectFileError {
                        status: StatusCode::NOT_FOUND,
                        message: format!("{path} is not in this checkout."),
                    }
                }
                _ => {
                    // Symbolic link loops surface as ELOOP on Unix.
                    if error.raw_os_error() == Some(40) {
                        ProjectFileError {
                            status: StatusCode::UNPROCESSABLE_ENTITY,
                            message: format!(
                                "{path} cannot be opened: its symbolic links form a loop."
                            ),
                        }
                    } else {
                        ProjectFileError {
                            status: StatusCode::INTERNAL_SERVER_ERROR,
                            message: format!("{path} could not be read."),
                        }
                    }
                }
            });
        }
    };
    let root = match std::fs::canonicalize(&project.root) {
        Ok(root) => root,
        Err(_) => project.root.clone(),
    };
    if !resolved.starts_with(&root) {
        return Err(ProjectFileError {
            status: StatusCode::FORBIDDEN,
            message: format!("{path} is outside the project folder."),
        });
    }
    let metadata = match std::fs::metadata(&resolved) {
        Ok(metadata) => metadata,
        Err(_) => {
            return Err(ProjectFileError {
                status: StatusCode::NOT_FOUND,
                message: format!("{path} is not in this checkout."),
            });
        }
    };
    if metadata.is_dir() {
        return Err(ProjectFileError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!("{path} is a folder, not a file."),
        });
    }
    if !metadata.is_file() {
        return Err(ProjectFileError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!("{path} is not a regular file."),
        });
    }
    const LIMIT: u64 = 1024 * 1024;
    if metadata.len() > LIMIT {
        return Err(ProjectFileError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!(
                "{path} is {} MB. The viewer shows files up to 1 MB.",
                format_megabytes(metadata.len())
            ),
        });
    }
    let bytes = match std::fs::read(&resolved) {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(ProjectFileError {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message: format!("{path} could not be read."),
            });
        }
    };
    if bytes.iter().take(8000).any(|byte| *byte == 0) {
        return Err(ProjectFileError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!("{path} is a binary file, so the viewer does not show it."),
        });
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn format_megabytes(bytes: u64) -> String {
    let value = ((bytes as f64 / (1024.0 * 1024.0)) * 10.0).ceil() / 10.0;
    if (value - value.round()).abs() < f64::EPSILON {
        format!("{}", value.round() as i64)
    } else {
        format!("{value}")
    }
}

/// Failure of a project file read, with the status of the oracle.
struct ProjectFileError {
    status: StatusCode,
    message: String,
}

/// Current time in milliseconds since the Unix epoch.
fn current_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_default()
}

/// Parses the stored date forms into UTC milliseconds.
fn parse_utc_millis(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = trimmed[0..4].parse().ok()?;
    let month: i64 = trimmed[5..7].parse().ok()?;
    let day: i64 = trimmed[8..10].parse().ok()?;
    let days = days_from_civil(year, month, day);
    let mut seconds = days * 86_400;
    let rest = trimmed[10..].trim_start_matches(['T', ' ']);
    let rest = rest.trim_end_matches(['Z', 'z']);
    if !rest.is_empty() {
        let time = rest.split('.').next().unwrap_or(rest);
        let parts: Vec<&str> = time.split(':').collect();
        if parts.len() >= 2 {
            let hours: i64 = parts[0].parse().ok()?;
            let minutes: i64 = parts[1].parse().ok()?;
            let secs: i64 = parts.get(2).and_then(|part| part.parse().ok()).unwrap_or(0);
            seconds += hours * 3600 + minutes * 60 + secs;
        }
    }
    Some(seconds * 1000)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let adjustment = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * adjustment + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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
            state.request_watch();
            json_response(StatusCode::CREATED, milestone_json(&milestone))
        }
        Err(error) => error.http_response(),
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
            state.request_watch();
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
        Err(error) => error.http_response(),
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
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Err(error) => error.http_response(),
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
            state.request_watch();
            json_response(
                StatusCode::OK,
                json!({
                    "success": true,
                    "milestone": { "id": outcome.id, "title": outcome.title },
                }),
            )
        }
        Err(error) => error.http_response(),
    }
}

/// Lists the documents of the project.
async fn list_documents(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.list_documents() {
        Ok(documents) => {
            let body: Vec<Value> = documents.iter().map(document_list_json).collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(_) => json_response(StatusCode::OK, Value::Array(Vec::new())),
    }
}

/// Reads one ordinary Markdown file by its exact docs-relative path.
async fn get_document_file(
    State(state): State<LocalApiState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let path = query.get("path").cloned().unwrap_or_default();
    if !is_document_file_selector(&path) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Provide an exact Markdown path relative to the Docs folder.",
        );
    }
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.get_document(
        &path,
        Some(hodei_boards_backlog::documents::DocumentSelectorKind::File),
    ) {
        Ok(Some(document)) => json_response(StatusCode::OK, file_document_json(&document)),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Document not found"),
        Err(_) => error_response(StatusCode::NOT_FOUND, "Document not found"),
    }
}

/// Reads one managed document.
async fn get_document(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.get_document(
        &id,
        Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed),
    ) {
        Ok(Some(document)) => json_response(StatusCode::OK, managed_document_json(&document)),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Document not found"),
        Err(error) => error.http_response(),
    }
}

/// Creates one managed document.
async fn create_document(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let title = match payload.get("title").and_then(Value::as_str) {
        Some(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => match payload.get("filename").and_then(Value::as_str) {
            Some(filename) => filename
                .trim_end_matches(".md")
                .trim_end_matches(".MD")
                .to_string(),
            None => String::new(),
        },
    };
    if title.trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Document title is required");
    }
    let input = DocumentCreateInput {
        title,
        content: payload
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string),
        doc_type: payload
            .get("type")
            .or_else(|| payload.get("docType"))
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
            state.request_watch();
            let mut response = Map::new();
            response.insert("success".to_string(), json!(true));
            if let Value::Object(fields) = managed_document_json(&document) {
                for (key, value) in fields {
                    response.insert(key, value);
                }
            }
            json_response(StatusCode::CREATED, Value::Object(response))
        }
        Err(error) => error.http_response(),
    }
}

/// Updates one managed document.
async fn put_document(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let Some(content) = payload.get("content") {
        if !content.is_null() && !content.is_string() {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Document content must be a string.",
            );
        }
    }
    if let Some(title) = payload.get("title") {
        if title.as_str().is_some_and(|value| value.trim().is_empty()) {
            return error_response(StatusCode::BAD_REQUEST, "Document title cannot be empty");
        }
    }
    let input = DocumentUpdateInput {
        id: id.clone(),
        selector_kind: Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed),
        title: payload
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        content: payload
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string),
        doc_type: payload
            .get("type")
            .or_else(|| payload.get("docType"))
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
            state.request_watch();
            let mut response = Map::new();
            response.insert("success".to_string(), json!(true));
            if let Value::Object(fields) = managed_document_json(&document) {
                for (key, value) in fields {
                    response.insert(key, value);
                }
            }
            json_response(StatusCode::OK, Value::Object(response))
        }
        Err(error) => error.http_response(),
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
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true, "id": change.id }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Document not found"),
        Err(error) => error.http_response(),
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
        Err(error) => error.http_response(),
    }
}

/// Updates one ordinary Markdown file by its exact docs-relative path.
async fn put_document_files(
    State(state): State<LocalApiState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let path = query.get("path").cloned().unwrap_or_default();
    if !is_document_file_selector(&path) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Provide an exact Markdown path relative to the Docs folder.",
        );
    }
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(object) = payload.as_object() else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid request payload");
    };
    let content = object.get("content").and_then(Value::as_str);
    let title = object.get("title").and_then(Value::as_str);
    if content.is_none() && title.is_none() && object.get("path").is_none() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Provide at least one document field to update.",
        );
    }
    let input = DocumentUpdateInput {
        id: path.clone(),
        selector_kind: Some(hodei_boards_backlog::documents::DocumentSelectorKind::File),
        title: title.map(str::to_string),
        content: content.map(str::to_string),
        path: object
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string),
        ..DocumentUpdateInput::default()
    };
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.update_document(input) {
        Ok(document) => {
            state.request_watch();
            let mut response = Map::new();
            response.insert("success".to_string(), json!(true));
            if let Value::Object(fields) = document_read_json(&document) {
                for (key, value) in fields {
                    response.insert(key, value);
                }
            }
            json_response(StatusCode::OK, Value::Object(response))
        }
        Err(error) => error.http_response(),
    }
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
            let body: Vec<Value> = decisions.iter().map(decision_list_json).collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(error) => error.http_response(),
    }
}

/// Reads one decision.
async fn get_decision(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.get_decision(&id) {
        Ok(Some(decision)) => json_response(StatusCode::OK, decision_full_json(&decision)),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Decision not found"),
        Err(error) => error.http_response(),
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
            state.request_watch();
            json_response(StatusCode::CREATED, decision_json(&decision))
        }
        Err(error) => error.http_response(),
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
        Ok(_) => {
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Err(error) => error.http_response(),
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
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true, "id": change.id }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Decision not found"),
        Err(error) => error.http_response(),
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
        Err(error) => error.http_response(),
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
    state.request_watch();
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
    state.request_watch();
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
            state.request_watch();
            json_response(StatusCode::OK, decision_json(&decision))
        }
        Err(error) => error.http_response(),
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

/// Serves the single-page app, or upgrades the root WebSocket.
///
/// The original client opens its socket at the project root when the server
/// runs a single project, and the oracle upgrades there; the route keeps the
/// shell for ordinary requests and upgrades only an explicit WebSocket ask.
async fn root_or_websocket(State(state): State<LocalApiState>, request: Request) -> Response {
    let asks_websocket = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    if asks_websocket {
        let (mut parts, _body) = request.into_parts();
        return match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(upgrade) => upgrade.on_upgrade(move |socket| handle_socket(socket, state)),
            Err(rejection) => rejection.into_response(),
        };
    }
    spa_fallback().await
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
    let signal = Arc::clone(&state.watcher_signal);
    std::thread::spawn(move || {
        let mut previous = records_signature(&state);
        loop {
            let (lock, condvar) = &*signal;
            if let Ok(mut pending) = lock.lock() {
                if !*pending {
                    match condvar.wait_timeout(pending, WATCH_INTERVAL) {
                        Ok((guard, _)) => pending = guard,
                        Err(poisoned) => pending = poisoned.into_inner().0,
                    }
                }
                *pending = false;
            }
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
    modified: u128,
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
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|delta| delta.as_nanos())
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
    (
        status,
        [(header::CONTENT_TYPE, "application/json;charset=utf-8")],
        body.to_string(),
    )
        .into_response()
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

/// Maps a typed core failure onto the status of the oracle.
///
/// The classification is by error variant, never by message text: a wording
/// change in a contract message cannot silently change the HTTP status.
trait CoreErrorResponse {
    /// Builds the JSON error response with the oracle status of this failure.
    fn http_response(&self) -> Response;
}

impl CoreErrorResponse for LifecycleError {
    fn http_response(&self) -> Response {
        match self {
            Self::TaskNotFound { .. } | Self::DraftNotFound { .. } => {
                error_response(StatusCode::NOT_FOUND, &self.to_string())
            }
            Self::AmbiguousDraft { .. } | Self::Lock(_) => {
                error_response(StatusCode::CONFLICT, &self.to_string())
            }
            Self::Mutation(inner) => mutation_response(inner),
            Self::ArchivedReadOnly { .. }
            | Self::NotArchived { .. }
            | Self::HasSubtasks { .. }
            | Self::FileExists { .. }
            | Self::Validation(_)
            | Self::DraftUnreadable { .. }
            | Self::DraftIdentity { .. } => {
                error_response(StatusCode::BAD_REQUEST, &self.to_string())
            }
            Self::Applied { .. } | Self::Io { .. } => {
                error_response(StatusCode::INTERNAL_SERVER_ERROR, &self.to_string())
            }
        }
    }
}

impl CoreErrorResponse for MilestoneError {
    fn http_response(&self) -> Response {
        let status = match self {
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::Io { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        error_response(status, &self.to_string())
    }
}

impl CoreErrorResponse for DocumentError {
    fn http_response(&self) -> Response {
        let status = match self {
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::Ambiguous { .. } | Self::Lock(_) => StatusCode::CONFLICT,
            Self::Archived { .. }
            | Self::NotArchived { .. }
            | Self::FileExists { .. }
            | Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::Io { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        error_response(status, &self.to_string())
    }
}

impl CoreErrorResponse for DecisionError {
    fn http_response(&self) -> Response {
        let status = match self {
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::Ambiguous { .. } | Self::Lock(_) => StatusCode::CONFLICT,
            Self::Archived { .. }
            | Self::NotArchived { .. }
            | Self::FileExists { .. }
            | Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::Io { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        error_response(status, &self.to_string())
    }
}

/// Rendering switches of one task record.
#[derive(Clone, Copy)]
struct TaskJsonOptions {
    /// Include the last-modified timestamp (list and search reads).
    last_modified: bool,
    /// Source marker reported by the oracle, when the read carries one.
    source: Option<&'static str>,
}

impl TaskJsonOptions {
    fn mutation() -> Self {
        Self {
            last_modified: false,
            source: None,
        }
    }

    fn updated() -> Self {
        Self {
            last_modified: false,
            source: Some("local"),
        }
    }

    fn list() -> Self {
        Self {
            last_modified: true,
            source: Some("local"),
        }
    }

    fn filtered_list() -> Self {
        Self {
            last_modified: false,
            source: Some("local"),
        }
    }

    fn detail(source: Option<&'static str>) -> Self {
        Self {
            last_modified: false,
            source,
        }
    }

    fn draft() -> Self {
        Self {
            last_modified: false,
            source: None,
        }
    }
}

fn task_json(task: &Task) -> Value {
    task_json_with(task, TaskJsonOptions::mutation())
}

fn task_json_with(task: &Task, options: TaskJsonOptions) -> Value {
    let mut map = Map::new();
    map.insert("revision".to_string(), json!(task_revision(task)));
    map.insert("id".to_string(), json!(task.id));
    map.insert("title".to_string(), json!(task.title));
    map.insert("status".to_string(), json!(task.status));
    map.insert("assignee".to_string(), json!(task.assignee));
    if let Some(value) = &task.reporter {
        map.insert("reporter".to_string(), json!(value));
    }
    map.insert("createdDate".to_string(), json!(task.created_date));
    if let Some(value) = &task.updated_date {
        map.insert("updatedDate".to_string(), json!(value));
    }
    if let Some(value) = &task.due_date {
        map.insert("dueDate".to_string(), json!(value));
    }
    map.insert("labels".to_string(), json!(task.labels));
    if let Some(value) = &task.milestone {
        map.insert("milestone".to_string(), json!(value));
    }
    map.insert("dependencies".to_string(), json!(task.dependencies));
    map.insert("references".to_string(), json!(task.references));
    map.insert("documentation".to_string(), json!(task.documentation));
    map.insert("modifiedFiles".to_string(), json!(task.modified_files));
    map.insert("rawContent".to_string(), json!(task.raw_content));
    map.insert(
        "acceptanceCriteriaItems".to_string(),
        Value::Array(
            task.acceptance_criteria_items
                .iter()
                .map(checklist_json)
                .collect(),
        ),
    );
    map.insert(
        "definitionOfDoneItems".to_string(),
        Value::Array(
            task.definition_of_done_items
                .iter()
                .map(checklist_json)
                .collect(),
        ),
    );
    map.insert("description".to_string(), json!(task.description));
    if let Some(value) = &task.implementation_plan {
        map.insert("implementationPlan".to_string(), json!(value));
    }
    if let Some(value) = &task.implementation_notes {
        map.insert("implementationNotes".to_string(), json!(value));
    }
    map.insert(
        "comments".to_string(),
        Value::Array(task.comments.iter().map(comment_json).collect()),
    );
    if !task.questions.is_empty() {
        map.insert(
            "questions".to_string(),
            Value::Array(task.questions.iter().map(question_json).collect()),
        );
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
        map.insert("priority".to_string(), json!(normalize_priority(value)));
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
    if let Some(value) = &task.on_status_change {
        map.insert("onStatusChange".to_string(), json!(value));
    }
    if let Some(value) = &task.file_path {
        map.insert("filePath".to_string(), json!(value.display().to_string()));
        if options.last_modified {
            if let Some(modified) = file_modified_iso(Path::new(value)) {
                map.insert("lastModified".to_string(), json!(modified));
            }
        }
    }
    if let Some(source) = options.source {
        map.insert("source".to_string(), json!(source));
    }
    Value::Object(map)
}

/// Adds the derived relationships to a detail task read.
fn task_detail_json(
    task: &Task,
    corpus: &[Task],
    config: &hodei_boards_backlog::BacklogConfig,
    source: Option<&'static str>,
) -> Value {
    let mut body = task_json_with(task, TaskJsonOptions::detail(source));
    if let Value::Object(map) = &mut body {
        map.insert(
            "dependencyGraph".to_string(),
            hodei_boards_backlog::render::api_dependency_graph_json(task, corpus, config),
        );
        let readiness = task_readiness(task, corpus, config);
        map.insert(
            "readiness".to_string(),
            json!({
                "isReady": readiness.is_ready,
                "isBlocked": readiness.is_blocked,
                "blockingDependencies": readiness.blocking_dependencies,
                "missingDependencies": readiness.missing_dependencies,
            }),
        );
    }
    body
}

fn task_revision(task: &Task) -> String {
    if let Some(path) = &task.file_path {
        if let Ok(bytes) = std::fs::read(path) {
            return sha256_hex(&bytes);
        }
    }
    sha256_hex(task.raw_content.as_bytes())
}

fn normalize_priority(value: &str) -> String {
    value
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn checklist_json(item: &task::ChecklistItem) -> Value {
    json!({
        "checked": item.checked,
        "text": item.text,
        "index": item.index,
    })
}

fn comment_json(comment: &hodei_boards_backlog::structured::TaskComment) -> Value {
    let mut map = Map::new();
    map.insert("index".to_string(), json!(comment.index));
    map.insert("body".to_string(), json!(comment.body));
    map.insert("createdDate".to_string(), json!(comment.created_date));
    if let Some(author) = &comment.author {
        map.insert("author".to_string(), json!(author));
    }
    Value::Object(map)
}

fn question_message_json(message: &hodei_boards_backlog::questions::TaskQuestionMessage) -> Value {
    let mut map = Map::new();
    map.insert("body".to_string(), json!(message.body));
    map.insert("createdDate".to_string(), json!(message.created_date));
    if let Some(author) = &message.author {
        map.insert("author".to_string(), json!(author));
    }
    Value::Object(map)
}

fn question_json(question: &hodei_boards_backlog::questions::TaskQuestion) -> Value {
    let mut map = Map::new();
    map.insert("index".to_string(), json!(question.index));
    map.insert("body".to_string(), json!(question.body));
    map.insert("createdDate".to_string(), json!(question.created_date));
    if let Some(author) = &question.author {
        map.insert("author".to_string(), json!(author));
    }
    if let Some(answer) = &question.answer {
        map.insert("answer".to_string(), question_message_json(answer));
    }
    if let Some(promotion) = &question.promotion_id {
        map.insert("promotionId".to_string(), json!(promotion));
    }
    if let Some(decision) = &question.decision_id {
        map.insert("decisionId".to_string(), json!(decision));
    }
    if let Some(pending) = &question.pending_decision_id {
        map.insert("pendingDecisionId".to_string(), json!(pending));
    }
    Value::Object(map)
}

fn file_modified_iso(path: &Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(format_iso_millis(duration.as_millis()))
}

fn format_iso_millis(total_ms: u128) -> String {
    let millis = (total_ms % 1000) as u32;
    let total_seconds = total_ms / 1000;
    let seconds = (total_seconds % 60) as u32;
    let minutes = ((total_seconds / 60) % 60) as u32;
    let hours = ((total_seconds / 3600) % 24) as u32;
    let days = (total_seconds / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z")
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month, day)
}

/// Renders one milestone with the field names of the oracle.
fn milestone_json(milestone: &milestones::Milestone) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), json!(milestone.id));
    map.insert("title".to_string(), json!(milestone.title));
    if let Some(due) = &milestone.due_date {
        map.insert("dueDate".to_string(), json!(due));
    }
    map.insert("description".to_string(), json!(milestone.description));
    map.insert("rawContent".to_string(), json!(milestone.raw_content));
    Value::Object(map)
}

fn document_name(document: &Document) -> String {
    document
        .path
        .rsplit(['/', '\\'])
        .next()
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}.md", document.title))
}

/// Renders one managed document read with the field names of the oracle.
fn managed_document_json(document: &Document) -> Value {
    let mut map = Map::new();
    map.insert("path".to_string(), json!(document.path));
    map.insert("id".to_string(), json!(document.id));
    map.insert("title".to_string(), json!(document.title));
    map.insert("type".to_string(), json!(document.doc_type));
    map.insert("createdDate".to_string(), json!(document.created_date));
    if let Some(updated) = &document.updated_date {
        map.insert("updatedDate".to_string(), json!(updated));
    }
    map.insert("rawContent".to_string(), json!(document.raw_content));
    if !document.tags.is_empty() {
        map.insert("tags".to_string(), json!(document.tags));
    }
    Value::Object(map)
}

/// Renders one ordinary Markdown file read with the field names of the oracle.
fn file_document_json(document: &Document) -> Value {
    json!({
        "kind": "file",
        "id": document.id,
        "path": document.path,
        "title": document.title,
        "rawContent": document.raw_content,
        "type": document.doc_type,
        "createdDate": document.created_date,
    })
}

fn document_read_json(document: &Document) -> Value {
    if document.kind == DocumentKind::File {
        file_document_json(document)
    } else {
        managed_document_json(document)
    }
}

/// Renders one document list row with the field names of the oracle.
fn document_list_json(document: &Document) -> Value {
    let mut map = Map::new();
    if document.kind == DocumentKind::File {
        map.insert("kind".to_string(), json!("file"));
    }
    map.insert("name".to_string(), json!(document_name(document)));
    map.insert("id".to_string(), json!(document.id));
    map.insert("title".to_string(), json!(document.title));
    map.insert("type".to_string(), json!(document.doc_type));
    map.insert("path".to_string(), json!(document.path));
    map.insert("createdDate".to_string(), json!(document.created_date));
    if let Some(updated) = &document.updated_date {
        map.insert("updatedDate".to_string(), json!(updated));
    }
    let last_modified = document
        .updated_date
        .clone()
        .unwrap_or_else(|| document.created_date.clone());
    map.insert("lastModified".to_string(), json!(last_modified));
    map.insert("tags".to_string(), json!(document.tags));
    Value::Object(map)
}

/// Renders one decision list row with the field names of the oracle.
fn decision_list_json(decision: &hodei_boards_backlog::decisions::Decision) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), json!(decision.id));
    map.insert("title".to_string(), json!(decision.title));
    map.insert("status".to_string(), json!(decision.status));
    map.insert("date".to_string(), json!(decision.date));
    if let Some(updated) = &decision.updated_date {
        map.insert("updatedDate".to_string(), json!(updated));
    }
    if let Some(superseded) = &decision.superseded_by {
        map.insert("supersededBy".to_string(), json!(superseded));
    }
    map.insert("context".to_string(), json!(decision.context));
    map.insert("decision".to_string(), json!(decision.decision));
    map.insert("consequences".to_string(), json!(decision.consequences));
    if let Some(alternatives) = &decision.alternatives {
        map.insert("alternatives".to_string(), json!(alternatives));
    }
    Value::Object(map)
}

/// Renders one decision read with the field names of the oracle.
fn decision_full_json(decision: &hodei_boards_backlog::decisions::Decision) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), json!(decision.id));
    map.insert("title".to_string(), json!(decision.title));
    map.insert("date".to_string(), json!(decision.date));
    if let Some(updated) = &decision.updated_date {
        map.insert("updatedDate".to_string(), json!(updated));
    }
    if let Some(superseded) = &decision.superseded_by {
        map.insert("supersededBy".to_string(), json!(superseded));
    }
    map.insert("status".to_string(), json!(decision.status));
    map.insert("context".to_string(), json!(decision.context));
    map.insert("decision".to_string(), json!(decision.decision));
    map.insert("consequences".to_string(), json!(decision.consequences));
    if let Some(alternatives) = &decision.alternatives {
        map.insert("alternatives".to_string(), json!(alternatives));
    }
    map.insert("rawContent".to_string(), json!(decision.raw_content));
    map.insert("path".to_string(), json!(decision.path));
    Value::Object(map)
}

fn decision_json(decision: &hodei_boards_backlog::decisions::Decision) -> Value {
    decision_full_json(decision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_core_errors_map_to_oracle_statuses() {
        // These messages carry none of the old keyword list: classification by
        // variant still lands on the oracle status.
        let bad_requests = [
            MilestoneError::Validation(
                "A milestone with this title or ID already exists".to_string(),
            )
            .http_response(),
            DocumentError::Archived {
                id: "doc-1".to_string(),
            }
            .http_response(),
            DecisionError::Archived {
                id: "decision-1".to_string(),
            }
            .http_response(),
            LifecycleError::ArchivedReadOnly {
                id: "task-1".to_string(),
            }
            .http_response(),
        ];
        for response in &bad_requests {
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            MilestoneError::NotFound("Milestone not found".to_string())
                .http_response()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            DocumentError::Ambiguous {
                id: "doc-1".to_string(),
                candidates: Vec::new(),
            }
            .http_response()
            .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            DecisionError::Io {
                path: "backlog/decisions".to_string(),
                message: "boom".to_string(),
            }
            .http_response()
            .status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
