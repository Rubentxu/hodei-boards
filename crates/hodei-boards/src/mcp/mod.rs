//! MCP server for the project surface of Boards.
//!
//! The server speaks JSON-RPC 2.0 over stdin and stdout with one message per
//! line and keeps stdout free of anything but protocol frames. It exposes the
//! project tools and the workflow resources of the pinned Backlog.md snapshot.
//! When the launch directory belongs to a workspace, the server instead
//! exposes the workspace scope: project routing by key and the records
//! owned by the workspace itself.
//!
//! Tool metadata, schemas and workflow guides are versioned assets captured
//! from the pinned oracle, so clients of the original product keep working
//! without a protocol change. The schemas that depend on the project
//! configuration are generated at runtime from the configuration of the
//! selected project; the declared tools (the pilot tools `task_list`/
//! `task_edit` and the coordination tools `task_claim`/`task_renew`/
//! `task_release`) take name, description, annotations and schema
//! generator from their single declaration in `capabilities` (HDB-123,
//! HDB-145).

mod resources;
pub(crate) mod schemas;
mod tools;

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{json, Map, Value};

use hodei_boards_backlog::project::ProjectContext;

/// Protocol version announced during initialize.
pub(crate) const PROTOCOL_VERSION: &str = "2025-06-18";
/// Server name announced during initialize, kept for client compatibility.
pub(crate) const SERVER_NAME: &str = "backlog.md";
/// Server version announced during initialize, matching the pinned oracle.
pub(crate) const SERVER_VERSION: &str = "1.57.4";
/// Session instructions announced during initialize.
pub(crate) const INSTRUCTIONS: &str = "At the beginning of each session, list the available resources and read the first one to understand how to use Backlog.md for task management. Additional detailed guides are available as resources when needed.";

/// Message framing of the stdio transport.
struct Transport {
    reader: BufReader<io::Stdin>,
    writer: io::Stdout,
    queued: VecDeque<Value>,
}

impl Transport {
    fn new() -> Self {
        Self {
            reader: BufReader::new(io::stdin()),
            writer: io::stdout(),
            queued: VecDeque::new(),
        }
    }

    fn read_raw(&mut self) -> Option<Value> {
        let mut line = String::new();
        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(_) => return None,
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(value) => return Some(value),
                Err(error) => {
                    eprintln!("error: invalid JSON-RPC message: {error}");
                }
            }
        }
    }

    fn read_message(&mut self) -> Option<Value> {
        if let Some(value) = self.queued.pop_front() {
            return Some(value);
        }
        self.read_raw()
    }

    /// Moves complete lines already buffered by the reader into the pending queue.
    fn buffer_pending_messages(&mut self) {
        loop {
            let (line, consume_len) = {
                let buffer = self.reader.buffer();
                if buffer.is_empty() {
                    break;
                }
                let Some(position) = buffer.iter().position(|byte| *byte == b'\n') else {
                    break;
                };
                (
                    String::from_utf8_lossy(&buffer[..position])
                        .trim()
                        .to_string(),
                    position + 1,
                )
            };
            self.reader.consume(consume_len);
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(&line) {
                Ok(value) => self.queued.push_back(value),
                Err(error) => eprintln!("error: invalid JSON-RPC message: {error}"),
            }
        }
    }

    /// Reports whether a queued cancellation notification targets a request ID.
    fn has_cancellation_for(&self, id: &Value) -> bool {
        self.queued.iter().any(|message| {
            message.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
                && message.pointer("/params/requestId") == Some(id)
        })
    }

    fn send(&mut self, value: &Value) -> io::Result<()> {
        let mut line = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()
    }

    fn send_notification(&mut self, method: &str) {
        let _ = self.send(&json!({"jsonrpc": "2.0", "method": method}));
    }

    fn send_logging(&mut self, message: &str) {
        let _ = self.send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/message",
            "params": {"level": "info", "logger": "backlog", "data": message}
        }));
    }
}

/// State of the MCP server.
pub(crate) struct Server {
    /// Directory the process was launched from.
    launch_root: PathBuf,
    /// Project root of the launch directory, kept for reverting roots changes.
    initial_project_root: PathBuf,
    /// Whether the root is pinned and client roots are never consulted.
    pinned: bool,
    /// Whether debug logging is enabled.
    debug: bool,
    /// Selected project, absent while no project is initialized.
    project: Option<ProjectContext>,
    /// Workspace manifest selecting the workspace scope, when launched in one.
    workspace_file: Option<PathBuf>,
    /// Whether the launch directory was an initialized project.
    startup_has_project: bool,
    /// Whether the server upgraded from fallback to a project.
    upgraded: bool,
    /// Whether the client announced the roots capability.
    client_supports_roots: bool,
    /// Whether the cached roots resolution is stale.
    roots_dirty: bool,
    /// Error that persisted from the last roots resolution.
    roots_error: Option<String>,
    /// Debug lines collected during roots discovery.
    debug_log: Vec<String>,
    /// Log messages deferred until after root-change notifications.
    pending_logs: Vec<String>,
    /// Identifier of the next server initiated request.
    next_request_id: u64,
}

impl Server {
    /// Builds the server for a launch directory and a pinned root.
    pub(crate) fn new(
        launch_root: PathBuf,
        pinned: bool,
        debug: bool,
    ) -> Result<Self, hodei_boards_backlog::project::ProjectError> {
        let project = match ProjectContext::open(&launch_root) {
            Ok(project) => Some(project),
            Err(hodei_boards_backlog::project::ProjectError::NotFound) => None,
            Err(error) => return Err(error),
        };
        let startup_has_project = project.is_some();
        let initial_project_root = project
            .as_ref()
            .map(|project| project.root.clone())
            .unwrap_or_else(|| launch_root.clone());
        Ok(Self {
            launch_root,
            initial_project_root,
            pinned,
            debug,
            project,
            workspace_file: None,
            startup_has_project,
            upgraded: false,
            client_supports_roots: false,
            roots_dirty: true,
            roots_error: None,
            debug_log: Vec::new(),
            pending_logs: Vec::new(),
            next_request_id: 1,
        })
    }

    fn log(&mut self, transport: Option<&mut Transport>, message: &str) {
        self.debug_log.push(message.to_string());
        if self.debug {
            eprintln!("{message}");
        }
        if let Some(transport) = transport {
            transport.send_logging(message);
        }
    }

    fn capabilities(&self) -> Value {
        json!({
            "tools": {"listChanged": true},
            "resources": {"listChanged": true},
            "prompts": {"listChanged": true},
            "logging": {}
        })
    }

    fn initialize_result(&self) -> Value {
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": self.capabilities(),
            "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
            "instructions": INSTRUCTIONS
        })
    }

    /// Switches to a discovered project, reporting whether registrations changed.
    fn switch_to_project(&mut self, project: ProjectContext, _transport: &mut Transport) -> bool {
        let same = self
            .project
            .as_ref()
            .is_some_and(|current| same_dir(&current.root, &project.root));
        if same && (self.upgraded || self.startup_has_project) {
            return false;
        }
        let root = project.root.display().to_string();
        self.workspace_file = None;
        self.project = Some(project);
        self.upgraded = true;
        self.pending_logs
            .push(format!("MCP server upgraded to project: {root}"));
        true
    }

    /// Reverts to the init-required fallback, reporting changed registrations.
    fn downgrade_to_fallback(&mut self, _transport: &mut Transport) -> bool {
        self.project = None;
        self.upgraded = false;
        self.pending_logs.push(
            "MCP server reverted to fallback mode (workspace no longer has a backlog project)."
                .to_string(),
        );
        true
    }

    /// Resolves the project from the client roots when discovery is enabled.
    fn ensure_roots(&mut self, transport: &mut Transport) -> Result<bool, String> {
        if self.pinned || self.workspace_file.is_some() {
            return Ok(false);
        }
        if !self.roots_dirty {
            if let Some(error) = &self.roots_error {
                return Err(error.clone());
            }
            return Ok(false);
        }
        self.roots_dirty = false;
        if !self.client_supports_roots {
            self.log(
                Some(transport),
                "Client does not support MCP roots capability, staying in fallback mode.",
            );
            return Ok(false);
        }
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        if transport
            .send(&json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "method": "roots/list"
            }))
            .is_err()
        {
            let message =
                "Could not resolve current MCP roots: the client closed the connection".to_string();
            self.log(Some(transport), &message);
            self.roots_dirty = true;
            return Err(message);
        }
        let roots = loop {
            let Some(message) = transport.read_raw() else {
                let message =
                    "Could not resolve current MCP roots: the client closed the connection"
                        .to_string();
                self.log(Some(transport), &message);
                self.roots_dirty = true;
                return Err(message);
            };
            if message.get("id").and_then(Value::as_u64) == Some(request_id) {
                if let Some(error) = message.get("error") {
                    let detail = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("client error")
                        .to_string();
                    let message = format!("Could not resolve current MCP roots: {detail}");
                    self.log(Some(transport), &message);
                    self.roots_dirty = true;
                    return Err(message);
                }
                break message
                    .get("result")
                    .and_then(|result| result.get("roots"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
            }
            if message.get("method").is_some() {
                transport.queued.push_back(message);
            }
        };
        self.log(
            Some(transport),
            &format!("Received {} root(s) from client.", roots.len()),
        );
        let mut candidates: Vec<(PathBuf, ProjectContext)> = Vec::new();
        let mut workspace_candidates: Vec<PathBuf> = Vec::new();
        let mut checked: Vec<String> = Vec::new();
        for root in &roots {
            let Some(uri) = root.get("uri").and_then(Value::as_str) else {
                continue;
            };
            let Some(root_path) = file_uri_path(uri) else {
                continue;
            };
            let Ok(identity) = std::fs::canonicalize(&root_path) else {
                continue;
            };
            let identity_label = identity.display().to_string();
            if checked.contains(&identity_label) {
                continue;
            }
            checked.push(identity_label.clone());
            match context_project_at(&root_path) {
                Ok(Some(project)) => candidates.push((identity, project)),
                Ok(None) => {
                    if let Ok(Some(file)) =
                        hodei_boards_backlog::workspace::workspace_file_at(&root_path)
                    {
                        workspace_candidates.push(file);
                    }
                }
                Err(error) => {
                    let message = format!("Skipping root {}: {error}", root_path.display());
                    self.log(Some(transport), &message);
                }
            }
        }
        self.roots_error = None;
        if candidates.len() + workspace_candidates.len() > 1 {
            let message = "Several Backlog roots are open. Start backlog mcp start --cwd <path> in the intended project or workspace.";
            self.roots_error = Some(message.to_string());
            return Err(message.to_string());
        }
        if let Some((_, project)) = candidates.into_iter().next() {
            return Ok(self.switch_to_project(project, transport));
        }
        if let Some(file) = workspace_candidates.into_iter().next() {
            if self.workspace_file.as_deref() == Some(file.as_path()) {
                return Ok(false);
            }
            self.workspace_file = Some(file);
            self.project = None;
            self.upgraded = true;
            return Ok(true);
        }
        if self.workspace_file.is_some() {
            return Ok(false);
        }
        let mut changed = false;
        if self.startup_has_project {
            match ProjectContext::open(&self.initial_project_root) {
                Ok(project) => changed = self.switch_to_project(project, transport),
                Err(error) => {
                    let message = format!("Could not resolve current MCP roots: {error}");
                    self.log(Some(transport), &message);
                    self.roots_dirty = true;
                    return Err(message);
                }
            }
        } else if self.upgraded {
            changed = self.downgrade_to_fallback(transport);
        }
        let checked_roots = if checked.is_empty() {
            "no usable file roots".to_string()
        } else {
            checked
                .iter()
                .map(|path| format!("`{path}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        self.pending_logs.push(format!(
            "No valid backlog project found in MCP roots: {checked_roots}"
        ));
        Ok(changed)
    }

    fn project(&self) -> Option<&ProjectContext> {
        self.project.as_ref()
    }

    /// Workspace manifest of the active workspace scope, when any.
    pub(crate) fn workspace_file(&self) -> Option<&Path> {
        self.workspace_file.as_deref()
    }
}

/// Whether two paths name the same directory.
fn same_dir(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// Resolves a project that lives exactly at a directory, without walking up.
fn context_project_at(
    path: &Path,
) -> Result<Option<ProjectContext>, hodei_boards_backlog::project::ProjectError> {
    match ProjectContext::open(path) {
        Ok(project) => {
            if same_dir(&project.root, path) {
                Ok(Some(project))
            } else {
                Ok(None)
            }
        }
        Err(hodei_boards_backlog::project::ProjectError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Decodes a file URI into a local path.
fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let decoded = percent_decode(rest);
    if decoded.is_empty() {
        return None;
    }
    let path = PathBuf::from(decoded);
    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_dir() => Some(path),
        Ok(metadata) if metadata.is_file() => path.parent().map(Path::to_path_buf),
        _ => None,
    }
}

/// Decodes the percent escapes of a URI path.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Runs the stdio server until the client closes the connection.
pub(crate) fn serve(server: &mut Server, transport: &mut Transport) -> ExitCode {
    loop {
        let Some(message) = transport.read_message() else {
            return ExitCode::SUCCESS;
        };
        if let Some(response) = handle_message(server, transport, message) {
            transport.buffer_pending_messages();
            let cancelled = response
                .get("id")
                .is_some_and(|id| transport.has_cancellation_for(id));
            if cancelled {
                continue;
            }
            if transport.send(&response).is_err() {
                return ExitCode::SUCCESS;
            }
        }
    }
}

/// Returns the JSON type label zod reports for a received value.
fn received_type(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// Builds one invalid_type issue of the oracle validation output.
fn invalid_type_issue(expected: &str, path: &[&str], received: &str) -> String {
    let mut issue = String::from("  {\n");
    issue.push_str(&format!("    \"expected\": \"{expected}\",\n"));
    issue.push_str("    \"code\": \"invalid_type\",\n");
    issue.push_str("    \"path\": [\n");
    for (index, segment) in path.iter().enumerate() {
        let comma = if index + 1 < path.len() { "," } else { "" };
        issue.push_str(&format!("      \"{segment}\"{comma}\n"));
    }
    issue.push_str("    ],\n");
    issue.push_str(&format!(
        "    \"message\": \"Invalid input: expected {expected}, received {received}\"\n"
    ));
    issue.push_str("  }");
    issue
}

/// Formats the issues array of a validation failure.
fn validation_message(issues: Vec<String>) -> String {
    format!("[\n{}\n]", issues.join(",\n"))
}

/// Checks a required string field and records an issue when it is missing or mistyped.
fn check_string(object: &Map<String, Value>, key: &str, path: &[&str], issues: &mut Vec<String>) {
    match object.get(key) {
        Some(Value::String(_)) => {}
        other => {
            let mut full = path.to_vec();
            full.push(key);
            issues.push(invalid_type_issue("string", &full, received_type(other)));
        }
    }
}

/// Checks an optional string field and records an issue when it is mistyped.
fn check_optional_string(
    object: &Map<String, Value>,
    key: &str,
    path: &[&str],
    issues: &mut Vec<String>,
) {
    if let Some(value) = object.get(key) {
        if !value.is_string() {
            let mut full = path.to_vec();
            full.push(key);
            issues.push(invalid_type_issue(
                "string",
                &full,
                received_type(Some(value)),
            ));
        }
    }
}

/// Checks an optional object field and returns it when it is an object.
fn check_optional_object<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    expected: &str,
    path: &[&str],
    issues: &mut Vec<String>,
) -> Option<&'a Map<String, Value>> {
    match object.get(key) {
        None => None,
        Some(Value::Object(value)) => Some(value),
        Some(other) => {
            let mut full = path.to_vec();
            full.push(key);
            issues.push(invalid_type_issue(
                expected,
                &full,
                received_type(Some(other)),
            ));
            None
        }
    }
}

/// Checks a required object field and returns it when it is an object.
fn check_object<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    path: &[&str],
    issues: &mut Vec<String>,
) -> Option<&'a Map<String, Value>> {
    match object.get(key) {
        Some(Value::Object(value)) => Some(value),
        other => {
            let mut full = path.to_vec();
            full.push(key);
            issues.push(invalid_type_issue("object", &full, received_type(other)));
            None
        }
    }
}

/// Validates the request params of a method like the oracle MCP layer does.
fn validate_request_params(method: &str, params: Option<&Value>) -> Option<String> {
    let requires_object = matches!(
        method,
        "initialize" | "tools/call" | "resources/read" | "prompts/get"
    );
    if requires_object && params.is_none() {
        return Some(validation_message(vec![invalid_type_issue(
            "object",
            &["params"],
            "undefined",
        )]));
    }
    let Some(Value::Object(object)) = params else {
        return None;
    };
    let mut issues = Vec::new();
    match method {
        "initialize" => {
            check_string(object, "protocolVersion", &["params"], &mut issues);
            if let Some(capabilities) =
                check_object(object, "capabilities", &["params"], &mut issues)
            {
                for key in ["roots", "sampling", "elicitation"] {
                    if let Some(nested) = check_optional_object(
                        capabilities,
                        key,
                        "object",
                        &["params", "capabilities"],
                        &mut issues,
                    ) {
                        if key == "roots" {
                            if let Some(value) = nested.get("listChanged") {
                                if !value.is_boolean() {
                                    issues.push(invalid_type_issue(
                                        "boolean",
                                        &["params", "capabilities", "roots", "listChanged"],
                                        received_type(Some(value)),
                                    ));
                                }
                            }
                        }
                    }
                }
                check_optional_object(
                    capabilities,
                    "experimental",
                    "record",
                    &["params", "capabilities"],
                    &mut issues,
                );
            }
            if let Some(client) = check_object(object, "clientInfo", &["params"], &mut issues) {
                check_string(client, "name", &["params", "clientInfo"], &mut issues);
                check_string(client, "version", &["params", "clientInfo"], &mut issues);
                check_optional_string(client, "title", &["params", "clientInfo"], &mut issues);
            }
        }
        "tools/call" => {
            check_string(object, "name", &["params"], &mut issues);
            if let Some(value) = object.get("arguments") {
                if !value.is_object() {
                    issues.push(invalid_type_issue(
                        "record",
                        &["params", "arguments"],
                        received_type(Some(value)),
                    ));
                }
            }
        }
        "resources/read" => {
            check_string(object, "uri", &["params"], &mut issues);
        }
        "prompts/get" => {
            check_string(object, "name", &["params"], &mut issues);
        }
        "tools/list" | "resources/list" | "prompts/list" | "resources/templates/list" => {
            check_optional_string(object, "cursor", &["params"], &mut issues);
        }
        _ => {}
    }
    if issues.is_empty() {
        None
    } else {
        Some(validation_message(issues))
    }
}

/// Handles one client message and returns the response to send, if any.
fn handle_message(server: &mut Server, transport: &mut Transport, message: Value) -> Option<Value> {
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let id = message.get("id").cloned();
    let raw_params = message.get("params");
    if raw_params.is_some_and(|value| !value.is_object()) {
        return None;
    }
    if id.is_some() {
        if let Some(issues) = validate_request_params(&method, raw_params) {
            return id.map(|id| {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32603, "message": issues}
                })
            });
        }
    }
    let params = raw_params.cloned().unwrap_or(Value::Null);
    if method.is_empty() {
        return None;
    }
    match method.as_str() {
        "initialize" => {
            let roots = params
                .get("capabilities")
                .and_then(|capabilities| capabilities.get("roots"))
                .is_some();
            server.client_supports_roots = roots;
            id.map(|id| json!({"jsonrpc": "2.0", "id": id, "result": server.initialize_result()}))
        }
        "ping" => id.map(|id| json!({"jsonrpc": "2.0", "id": id, "result": {}})),
        "notifications/initialized" => None,
        "notifications/cancelled" => None,
        "notifications/roots/list_changed" => {
            if !server.pinned {
                server.roots_dirty = true;
            }
            None
        }
        "tools/list"
        | "tools/call"
        | "resources/list"
        | "resources/read"
        | "prompts/list"
        | "resources/templates/list"
        | "prompts/get" => {
            let id = id?;
            match server.ensure_roots(transport) {
                Ok(switched) => {
                    if switched {
                        transport.send_notification("notifications/tools/list_changed");
                        transport.send_notification("notifications/resources/list_changed");
                        transport.send_notification("notifications/prompts/list_changed");
                    }
                }
                Err(message) => {
                    let pending = std::mem::take(&mut server.pending_logs);
                    for entry in pending {
                        server.log(Some(transport), &entry);
                    }
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32602, "message": format!("MCP error -32602: {message}")}
                    }));
                }
            }
            let pending = std::mem::take(&mut server.pending_logs);
            for entry in pending {
                server.log(Some(transport), &entry);
            }
            let result = match method.as_str() {
                "tools/list" => {
                    if server.workspace_file().is_some() {
                        tools::list_workspace_tools()
                    } else {
                        tools::list_tools(server.project())
                    }
                }
                "tools/call" => {
                    let name = params
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let arguments = match params.get("arguments") {
                        Some(Value::Object(map)) => map.clone(),
                        _ => Map::new(),
                    };
                    let outcome = if let Some(file) = server.workspace_file() {
                        tools::call_workspace_tool(file, name, &arguments)
                    } else {
                        tools::call_tool(server.project(), name, &arguments)
                    };
                    match outcome {
                        Ok(result) => result,
                        Err(tools::ToolFailure::Rpc(code, text)) => {
                            return Some(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {"code": code, "message": format!("MCP error {code}: {text}")}
                            }));
                        }
                        Err(tools::ToolFailure::Tool(result)) => {
                            return Some(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {"code": -32603, "message": result}
                            }))
                        }
                    }
                }
                "resources/list" => resources::list_resources(
                    server.project(),
                    &server.launch_root,
                    server.workspace_file(),
                ),
                "resources/read" => {
                    let uri = params
                        .get("uri")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    match resources::read_resource(server, uri) {
                        Ok(result) => result,
                        Err(message) => {
                            return Some(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {"code": -32602, "message": format!("MCP error -32602: {message}")}
                            }));
                        }
                    }
                }
                "prompts/list" => json!({"prompts": []}),
                "prompts/get" => {
                    let name = params
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32602,
                            "message": format!("MCP error -32602: Prompt not found: {name}")
                        }
                    }));
                }
                _ => json!({"resourceTemplates": []}),
            };
            Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
        }
        _ => id.map(|id| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": "Method not found"}
            })
        }),
    }
}

/// Starts the MCP server for the launch directory.
pub(crate) fn run(args: &[String]) -> ExitCode {
    let mut cwd: Option<String> = None;
    let mut workspace_file_option: Option<String> = None;
    let mut workspace_project_option: Option<String> = None;
    let mut debug = false;
    let mut index = 0usize;
    if args.first().map(String::as_str) == Some("start") {
        index = 1;
    }
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => {
                print!("{}", crate::cli::MCP_HELP);
                return ExitCode::SUCCESS;
            }
            "--debug" => debug = true,
            "--workspace-file" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("error: --workspace-file requires a path");
                    return ExitCode::FAILURE;
                };
                workspace_file_option = Some(value.clone());
            }
            "--workspace-project" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("error: --workspace-project requires a key");
                    return ExitCode::FAILURE;
                };
                workspace_project_option = Some(value.clone());
            }
            "--cwd" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("error: --cwd requires a path");
                    return ExitCode::FAILURE;
                };
                cwd = Some(value.clone());
            }
            other => {
                eprintln!("error: unknown option '{other}'");
                return ExitCode::FAILURE;
            }
        }
        index += 1;
    }
    if cwd.is_some() && workspace_project_option.is_some() {
        eprintln!("Choose either --cwd or --workspace-project.");
        return ExitCode::FAILURE;
    }
    let pinned = cwd.is_some()
        || workspace_project_option.is_some()
        || std::env::var_os("BACKLOG_CWD").is_some();
    let resolved = match hodei_boards_backlog::project::resolve_runtime_cwd(cwd.as_deref()) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    // An explicit project key pins the server to that one checkout; an
    // explicit manifest or a workspace launch directory selects the
    // workspace scope instead of any enclosing project.
    let mut launch_dir = resolved.clone();
    let mut workspace_file: Option<PathBuf> = None;
    if let Some(project_key) = &workspace_project_option {
        let manifest = match hodei_boards_backlog::workspace::resolve_workspace_file(
            &resolved,
            workspace_file_option.as_deref(),
        ) {
            Ok(path) => path,
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::FAILURE;
            }
        };
        match hodei_boards_backlog::workspace::select_workspace_project(&manifest, project_key) {
            Ok(project) => launch_dir = project.path,
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let explicit = workspace_file_option.or_else(|| {
            std::env::var("HODEI_BOARDS_WORKSPACE_FILE")
                .ok()
                .filter(|value| !value.trim().is_empty())
        });
        let context = match hodei_boards_backlog::workspace::find_backlog_context(
            &resolved,
            explicit.as_deref(),
        ) {
            Ok(context) => context,
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::FAILURE;
            }
        };
        if let Some(hodei_boards_backlog::workspace::BacklogContext::Workspace(file)) = context {
            launch_dir = file
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| resolved.clone());
            workspace_file = Some(file);
        }
    }
    // The launch directory pins the session through the same strict
    // resolution the CLI uses (HDB-67/HDB-69): several incompatible
    // candidates refuse startup instead of silently fixing the
    // legacy nearest ancestor, while a launch directory that is
    // itself a candidate root counts as explicit selection. No
    // candidate keeps the fallback mode (no project yet).
    let launch_root = if workspace_file.is_some() {
        launch_dir
    } else {
        match hodei_boards_backlog::project::resolve_project_root_for_open(&launch_dir) {
            Ok(root) => root,
            Err(hodei_boards_backlog::project::ProjectError::NotFound) => launch_dir,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        }
    };
    let mut server = match Server::new(launch_root, pinned, debug) {
        Ok(server) => server,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    if workspace_file.is_some() {
        server.workspace_file = workspace_file;
        server.project = None;
    }
    if debug {
        eprintln!("Backlog.md MCP server started (stdio transport)");
    }
    install_signal_handlers();
    let mut transport = Transport::new();
    serve(&mut server, &mut transport)
}

/// Ends the server with a success code when the platform asks for a shutdown.
fn install_signal_handlers() {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let (ready_sender, ready_receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut interrupt, mut terminate, mut hangup, mut pipe) = runtime.block_on(async {
            use tokio::signal::unix::{signal, SignalKind};
            (
                signal(SignalKind::interrupt()).ok(),
                signal(SignalKind::terminate()).ok(),
                signal(SignalKind::hangup()).ok(),
                signal(SignalKind::pipe()).ok(),
            )
        });
        let _ = ready_sender.send(());
        runtime.block_on(async move {
            tokio::select! {
                _ = wait_for_signal(interrupt.as_mut()) => {}
                _ = wait_for_signal(terminate.as_mut()) => {}
                _ = wait_for_signal(hangup.as_mut()) => {}
                _ = wait_for_signal(pipe.as_mut()) => {}
            }
            std::process::exit(0);
        });
    });
    let _ = ready_receiver.recv();
}

/// Waits for one signal of the platform.
async fn wait_for_signal(stream: Option<&mut tokio::signal::unix::Signal>) {
    match stream {
        Some(stream) => {
            stream.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}
