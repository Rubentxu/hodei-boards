//! Contract tests of the MCP stdio surface.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Minimal MCP client over stdio used by the contract tests.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    log: Arc<Mutex<Vec<String>>>,
    next_id: u64,
    roots: Vec<String>,
}

impl Session {
    fn start(cwd: &Path) -> Self {
        Self::start_with(cwd, &[], &[])
    }

    fn start_with(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
        command
            .arg("mcp")
            .arg("start")
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn the MCP server");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (sender, lines) = channel();
        let log = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&log);
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if let Ok(mut guard) = writer.lock() {
                    guard.push(line.clone());
                }
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            lines,
            log,
            next_id: 1,
            roots: Vec::new(),
        }
    }

    fn send(&mut self, payload: &Value) {
        let mut line = serde_json::to_string(payload).expect("serialize");
        line.push('\n');
        let stdin = self.stdin.as_mut().expect("an open session");
        stdin.write_all(line.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }));
        loop {
            let line = self.lines.recv().expect("a server message");
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                if let Some(request_id) = message.get("id").cloned() {
                    let roots: Vec<Value> = self
                        .roots
                        .iter()
                        .map(|root| json!({"uri": format!("file://{root}")}))
                        .collect();
                    self.send(&json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {"roots": roots}
                    }));
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }

    fn send_batch(&mut self, payloads: &[Value]) {
        let mut buffer = String::new();
        for payload in payloads {
            buffer.push_str(&serde_json::to_string(payload).expect("serialize"));
            buffer.push('\n');
        }
        let stdin = self.stdin.as_mut().expect("an open session");
        stdin.write_all(buffer.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }

    fn receive_until(&self, id: u64, timeout: Duration) -> Vec<Value> {
        let deadline = Instant::now() + timeout;
        let mut messages = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(line) = self.lines.recv_timeout(remaining) else {
                break;
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let matched = message.get("id").and_then(Value::as_u64) == Some(id);
            messages.push(message);
            if matched {
                break;
            }
        }
        messages
    }

    fn initialize(&mut self) -> Value {
        self.initialize_with_roots(false)
    }

    fn initialize_with_roots(&mut self, roots_capable: bool) -> Value {
        let capabilities = if roots_capable {
            json!({"roots": {"listChanged": true}})
        } else {
            json!({})
        };
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": capabilities,
                "clientInfo": {"name": "hdb17-test", "version": "1"}
            }),
        );
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }));
        result
    }

    fn close_stdin(&mut self) {
        self.stdin.take();
    }

    fn received(&self) -> Vec<String> {
        self.log
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn text(&self, message: &Value) -> String {
        message
            .get("result")
            .and_then(|result| result.get("content"))
            .and_then(Value::as_array)
            .and_then(|content| content.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    fn full_text(&self, message: &Value) -> String {
        message
            .get("result")
            .and_then(|result| result.get("content"))
            .and_then(Value::as_array)
            .map(|content| {
                content
                    .iter()
                    .filter_map(|item| item.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Writes a minimal project configuration and returns the project root.
fn project(directory: &Path) -> PathBuf {
    let backlog = directory.join("backlog");
    for folder in [
        "tasks",
        "drafts",
        "docs",
        "decisions",
        "milestones",
        "archive/tasks",
        "archive/drafts",
        "archive/docs",
        "archive/decisions",
        "archive/milestones",
    ] {
        std::fs::create_dir_all(backlog.join(folder)).expect("create project folder");
    }
    std::fs::write(
        backlog.join("config.yml"),
        "project_name: \"Contract\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    directory.to_path_buf()
}

/// Creates a temporary directory that is removed when it goes out of scope.
fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("hodei-boards-mcp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create temporary directory");
    base
}

/// Creates a project whose configuration uses the given statuses.
fn project_with_statuses(directory: &Path, name: &str, statuses: &[&str]) -> PathBuf {
    let root = project(directory);
    let statuses_json = statuses
        .iter()
        .map(|status| format!("\"{status}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let default_status = statuses.first().copied().unwrap_or("To Do");
    std::fs::write(
        root.join("backlog/config.yml"),
        format!(
            "project_name: \"{name}\"\ndefault_status: \"{default_status}\"\nstatuses: [{statuses_json}]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n"
        ),
    )
    .expect("write config");
    root
}

/// Reads the status enum of one tool schema.
fn status_enum(tools: &Value, tool_name: &str) -> Vec<String> {
    tools
        .get("result")
        .and_then(|result| result.get("tools"))
        .and_then(Value::as_array)
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool.get("name").and_then(Value::as_str) == Some(tool_name))
        })
        .and_then(|tool| tool.get("inputSchema"))
        .and_then(|schema| schema.get("properties"))
        .and_then(|properties| properties.get("status"))
        .and_then(|status| status.get("enum"))
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Reports whether a tool response is an error result.
fn is_error(message: &Value) -> bool {
    message
        .get("result")
        .and_then(|result| result.get("isError"))
        .and_then(Value::as_bool)
        == Some(true)
}

#[path = "mcp_stdio/proposals.rs"]
mod proposals;
#[path = "mcp_stdio/review.rs"]
mod review;
#[path = "mcp_stdio/session.rs"]
mod session;
#[path = "mcp_stdio/stdio.rs"]
mod stdio;
#[path = "mcp_stdio/tools.rs"]
mod tools;
