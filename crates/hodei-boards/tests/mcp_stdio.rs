//! Contract tests of the MCP stdio surface.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

/// Minimal MCP client over stdio used by the contract tests.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    log: Arc<Mutex<Vec<String>>>,
    next_id: u64,
}

impl Session {
    fn start(cwd: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
            .arg("mcp")
            .arg("start")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the MCP server");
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
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }

    fn initialize(&mut self) -> Value {
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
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

#[test]
fn initialize_announces_the_protocol_and_the_project_surface() {
    let root = temporary("initialize");
    let root = project(&root);
    let mut session = Session::start(&root);
    let response = session.initialize();
    let result = response.get("result").expect("initialize result");
    assert_eq!(
        result.get("protocolVersion").and_then(Value::as_str),
        Some("2025-06-18")
    );
    assert_eq!(
        result
            .get("serverInfo")
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str),
        Some("backlog.md")
    );
    assert!(result
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("list the available resources"));

    let tools = session.request("tools/list", json!({}));
    let names: Vec<String> = tools
        .get("result")
        .and_then(|result| result.get("tools"))
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool.get("name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    assert!(names.contains(&"task_create".to_string()));
    assert!(names.contains(&"document_view".to_string()));
    assert!(names.contains(&"get_backlog_instructions".to_string()));
    assert!(
        !names.iter().any(|name| name.starts_with("workspace_")),
        "the workspace scope belongs to PAR-17"
    );
}

#[test]
fn the_task_schema_follows_the_configuration_of_the_project() {
    let root = temporary("schema");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let tools = session.request("tools/list", json!({}));
    let enum_values = tools
        .get("result")
        .and_then(|result| result.get("tools"))
        .and_then(Value::as_array)
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool.get("name").and_then(Value::as_str) == Some("task_create"))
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
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    assert!(enum_values.contains(&"Draft".to_string()));
    assert!(enum_values.contains(&"To Do".to_string()));
}

#[test]
fn a_tool_call_creates_a_task_and_reads_it_back() {
    let root = temporary("create");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let created = session.call_tool(
        "task_create",
        json!({"title": "Contract task", "description": "created by the contract test"}),
    );
    assert!(session.text(&created).contains("TASK-1"));
    let viewed = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&viewed).contains("Contract task"));
}

#[test]
fn an_unknown_tool_fails_with_a_protocol_error() {
    let root = temporary("unknown");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let response = session.call_tool("nope_tool", json!({}));
    let error = response.get("error").expect("protocol error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32602));
    assert!(error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("Tool not found: nope_tool"));
}

#[test]
fn invalid_arguments_fail_with_a_validation_error() {
    let root = temporary("invalid");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let response = session.call_tool("task_view", json!({}));
    assert_eq!(
        response
            .get("result")
            .and_then(|result| result.get("isError"))
            .and_then(Value::as_bool),
        Some(true)
    );
    assert!(session.text(&response).contains("Validation failed"));
}

#[test]
fn a_project_without_configuration_exposes_init_required() {
    let root = temporary("fallback");
    let mut session = Session::start(&root);
    session.initialize();
    let tools = session.request("tools/list", json!({}));
    assert_eq!(
        tools
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let resources = session.request("resources/list", json!({}));
    let uris: Vec<String> = resources
        .get("result")
        .and_then(|result| result.get("resources"))
        .and_then(Value::as_array)
        .map(|resources| {
            resources
                .iter()
                .filter_map(|resource| resource.get("uri").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(uris, vec!["backlog://init-required".to_string()]);
    let read = session.request("resources/read", json!({"uri": "backlog://init-required"}));
    assert!(read
        .get("result")
        .and_then(|result| result.get("contents"))
        .and_then(Value::as_array)
        .map(|contents| !contents.is_empty())
        .unwrap_or(false));
}

#[test]
fn closing_stdin_ends_the_process_with_exit_code_zero() {
    let root = temporary("close");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    session.close_stdin();
    let status = session.child.wait().expect("wait for the server");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn stdout_carries_protocol_messages_only() {
    let root = temporary("stdout");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    session.request("tools/list", json!({}));
    session.close_stdin();
    for line in session
        .received()
        .iter()
        .filter(|line| !line.trim().is_empty())
    {
        assert!(
            serde_json::from_str::<Value>(line).is_ok(),
            "stdout must carry protocol messages only: {line}"
        );
    }
}

#[test]
fn a_termination_signal_ends_the_process_with_exit_code_zero() {
    let root = temporary("signal");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let pid = session.child.id().to_string();
    let _ = Command::new("kill").arg("-TERM").arg(&pid).status();
    let status = session.child.wait().expect("wait for the server");
    assert_eq!(status.code(), Some(0));
}
