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
}

/// State of the MCP server.
pub(crate) struct Server {
    /// Directory the process was launched from.
    launch_root: PathBuf,
    /// Whether the root is pinned and client roots are never consulted.
    pinned: bool,
    /// Whether debug logging is enabled.
    debug: bool,
    /// Selected project, absent while no project is initialized.
    project: Option<ProjectContext>,
    /// Whether the launch directory was an initialized project.
    startup_has_project: bool,
    /// Whether the client announced the roots capability.
    client_supports_roots: bool,
    /// Whether the cached roots resolution is stale.
    roots_dirty: bool,
    /// Debug lines collected during roots discovery.
    debug_log: Vec<String>,
    /// Identifier of the next server initiated request.
    next_request_id: u64,
}

impl Server {
    /// Builds the server for a launch directory and a pinned root.
    pub(crate) fn new(launch_root: PathBuf, pinned: bool, debug: bool) -> Self {
        let project = ProjectContext::open(&launch_root).ok();
        let startup_has_project = project.is_some();
        Self {
            launch_root,
            pinned,
            debug,
            project,
            startup_has_project,
            client_supports_roots: false,
            roots_dirty: true,
            debug_log: Vec::new(),
            next_request_id: 1,
        }
    }

    fn log(&mut self, message: &str) {
        self.debug_log.push(message.to_string());
        if self.debug {
            eprintln!("{message}");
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
            "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
            "instructions": INSTRUCTIONS
        })
    }

    /// Resolves the project from the client roots when discovery is enabled.
    fn ensure_roots(&mut self, transport: &mut Transport) -> Result<bool, String> {
        if self.pinned || !self.client_supports_roots || !self.roots_dirty {
            return Ok(false);
        }
        self.roots_dirty = false;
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
            return Err(
                "Could not resolve current MCP roots: the client closed the connection".to_string(),
            );
        }
        let roots = loop {
            let Some(message) = transport.read_raw() else {
                return Err(
                    "Could not resolve current MCP roots: the client closed the connection"
                        .to_string(),
                );
            };
            if message.get("id").and_then(Value::as_u64) == Some(request_id) {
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
        self.log(&format!("Received {} root(s) from client.", roots.len()));
        let mut candidates: Vec<PathBuf> = Vec::new();
        for root in &roots {
            let Some(uri) = root.get("uri").and_then(Value::as_str) else {
                continue;
            };
            let Some(path) = file_uri_path(uri) else {
                continue;
            };
            if let Some(project_root) = hodei_boards_backlog::project::find_project_root(&path) {
                if !candidates.contains(&project_root) {
                    candidates.push(project_root);
                }
            }
        }
        if candidates.len() > 1 {
            return Err("Several Backlog roots are open. Start backlog mcp start --cwd <path> in the intended project or workspace.".to_string());
        }
        let Some(candidate) = candidates.first().cloned() else {
            self.log("No valid backlog project found in MCP roots.");
            return Ok(false);
        };
        if self.project.as_ref().map(|project| project.root.clone()) == Some(candidate.clone()) {
            return Ok(false);
        }
        let Ok(project) = ProjectContext::open(&candidate) else {
            self.log(&format!("Skipping root {}", candidate.display()));
            return Ok(false);
        };
        self.project = Some(project);
        self.log(&format!(
            "MCP server upgraded to project: {}",
            candidate.display()
        ));
        Ok(true)
    }

    fn project(&self) -> Option<&ProjectContext> {
        self.project.as_ref()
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
    if path.is_dir() {
        return Some(path);
    }
    path.parent().map(Path::to_path_buf)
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
        "notifications/cancelled" => {
            server.log("Received a cancellation notification.");
            None
        }
        "notifications/roots/list_changed" => {
            server.roots_dirty = true;
            None
        }
        "tools/list" | "tools/call" | "resources/list" | "resources/read" | "prompts/list"
        | "resources/templates/list" => {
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
                "resources/list" => resources::list_resources(server.project()),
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
                _ => json!({"resourceTemplates": []}),
            };
            Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
        }
        other => id.map(|id| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("MCP error -32601: Method not found: {other}")}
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
    let launch_root = match hodei_boards_backlog::project::resolve_runtime_cwd(cwd.as_deref()) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut server = Server::new(launch_root, pinned, debug);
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
