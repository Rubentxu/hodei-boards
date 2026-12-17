//! MCP server for the project surface of Boards.
//!
//! The server speaks JSON-RPC 2.0 over stdin and stdout with one message per
//! line and keeps stdout free of anything but protocol frames. It exposes the
//! project tools and the workflow resources of the pinned Backlog.md snapshot;
//! the workspace scope belongs to PAR-17 and is not announced here.
//!
//! Tool metadata, schemas and workflow guides are versioned assets captured
//! from the pinned oracle, so clients of the original product keep working
//! without a protocol change. The four schemas that depend on the project
//! configuration are generated at runtime from the configuration of the
//! selected project.

mod resources;
mod schemas;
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
            startup_has_project,
            upgraded: false,
            client_supports_roots: false,
            roots_dirty: true,
            roots_error: None,
            debug_log: Vec::new(),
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
    fn switch_to_project(&mut self, project: ProjectContext, transport: &mut Transport) -> bool {
        let same = self
            .project
            .as_ref()
            .is_some_and(|current| same_dir(&current.root, &project.root));
        if same && (self.upgraded || self.startup_has_project) {
            return false;
        }
        let root = project.root.display().to_string();
        self.project = Some(project);
        self.upgraded = true;
        self.log(
            Some(transport),
            &format!("MCP server upgraded to project: {root}"),
        );
        true
    }

    /// Reverts to the init-required fallback, reporting changed registrations.
    fn downgrade_to_fallback(&mut self, transport: &mut Transport) -> bool {
        self.project = None;
        self.upgraded = false;
        self.log(
            Some(transport),
            "MCP server reverted to fallback mode (workspace no longer has a backlog project).",
        );
        true
    }

    /// Resolves the project from the client roots when discovery is enabled.
    fn ensure_roots(&mut self, transport: &mut Transport) -> Result<bool, String> {
        if self.pinned {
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
                Ok(None) => {}
                Err(error) => {
                    let message = format!("Skipping root {}: {error}", root_path.display());
                    self.log(Some(transport), &message);
                }
            }
        }
        self.roots_error = None;
        if candidates.len() > 1 {
            let message = "Several Backlog roots are open. Start backlog mcp start --cwd <path> in the intended project or workspace.";
            self.roots_error = Some(message.to_string());
            return Err(message.to_string());
        }
        if let Some((_, project)) = candidates.into_iter().next() {
            return Ok(self.switch_to_project(project, transport));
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
        self.log(
            Some(transport),
            &format!("No valid backlog project found in MCP roots: {checked_roots}"),
        );
        Ok(changed)
    }

    fn project(&self) -> Option<&ProjectContext> {
        self.project.as_ref()
    }
}

/// Whether two paths name the same directory.
fn same_dir(left: &Path, right: &Path) -> bool {
    match (
        std::fs::canonicalize(left),
        std::fs::canonicalize(right),
    ) {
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
            if transport.send(&response).is_err() {
                return ExitCode::SUCCESS;
            }
        }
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
    let params = message.get("params").cloned().unwrap_or(Value::Null);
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
        "tools/list" | "tools/call" | "resources/list" | "resources/read" | "prompts/list"
        | "resources/templates/list" | "prompts/get" => {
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
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32602, "message": format!("MCP error -32602: {message}")}
                    }));
                }
            }
            let result = match method.as_str() {
                "tools/list" => tools::list_tools(server.project()),
                "tools/call" => {
                    let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
                    let arguments = match params.get("arguments") {
                        Some(Value::Object(map)) => map.clone(),
                        _ => Map::new(),
                    };
                    match tools::call_tool(server.project(), name, &arguments) {
                        Ok(result) => result,
                        Err(tools::ToolFailure::Rpc(code, text)) => {
                            return Some(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {"code": code, "message": format!("MCP error {code}: {text}")}
                            }));
                        }
                        Err(tools::ToolFailure::Tool(result)) => return Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {"code": -32603, "message": result}
                        })),
                    }
                }
                "resources/list" => {
                    resources::list_resources(server.project(), &server.launch_root)
                }
                "resources/read" => {
                    let uri = params.get("uri").and_then(Value::as_str).unwrap_or_default();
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
                    let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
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
    let pinned = cwd.is_some() || std::env::var_os("BACKLOG_CWD").is_some();
    let resolved = match hodei_boards_backlog::project::resolve_runtime_cwd(cwd.as_deref()) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let launch_root = hodei_boards_backlog::project::find_project_root(&resolved)
        .unwrap_or(resolved);
    let mut server = match Server::new(launch_root, pinned, debug) {
        Ok(server) => server,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    if debug {
        eprintln!("Backlog.md MCP server started (stdio transport)");
    }
    install_signal_handlers();
    let mut transport = Transport::new();
    serve(&mut server, &mut transport)
}

/// Ends the server with a success code when the platform asks for a shutdown.
fn install_signal_handlers() {
    std::thread::spawn(|| {
        let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
        else {
            return;
        };
        runtime.block_on(async {
            use tokio::signal::unix::{signal, SignalKind};
            let mut interrupt = signal(SignalKind::interrupt()).ok();
            let mut terminate = signal(SignalKind::terminate()).ok();
            let mut hangup = signal(SignalKind::hangup()).ok();
            tokio::select! {
                _ = wait_for_signal(interrupt.as_mut()) => {}
                _ = wait_for_signal(terminate.as_mut()) => {}
                _ = wait_for_signal(hangup.as_mut()) => {}
            }
            std::process::exit(0);
        });
    });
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
