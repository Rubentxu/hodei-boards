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
    assert_eq!(
        result
            .get("serverInfo")
            .and_then(|info| info.get("version"))
            .and_then(Value::as_str),
        Some("1.57.4")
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

#[test]
fn protocol_errors_match_the_contract() {
    let root = temporary("protocol-errors");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let unknown = session.request("unknown/method", json!({}));
    let error = unknown.get("error").expect("method error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32601));
    assert_eq!(
        error.get("message").and_then(Value::as_str),
        Some("Method not found")
    );

    let missing_name = session.request("tools/call", json!({"arguments": {}}));
    let error = missing_name.get("error").expect("params error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32603));
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(message.contains("\"params\""), "{message}");
    assert!(message.contains("\"name\""), "{message}");
    assert!(
        message.contains("expected string, received undefined"),
        "{message}"
    );

    let bad_arguments = session.request(
        "tools/call",
        json!({"name": "task_list", "arguments": "bad"}),
    );
    let error = bad_arguments.get("error").expect("arguments error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32603));
    assert!(error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("expected record, received string"));

    let missing_uri = session.request("resources/read", json!({}));
    let error = missing_uri.get("error").expect("uri error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32603));
    assert!(error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("expected string, received undefined"));

    let unknown_uri = session.request("resources/read", json!({"uri": "backlog://nope"}));
    let error = unknown_uri.get("error").expect("resource error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32602));
    assert_eq!(
        error.get("message").and_then(Value::as_str),
        Some("MCP error -32602: Resource not found: backlog://nope")
    );

    let unknown_prompt = session.request("prompts/get", json!({"name": "nope"}));
    let error = unknown_prompt.get("error").expect("prompt error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32602));
    assert_eq!(
        error.get("message").and_then(Value::as_str),
        Some("MCP error -32602: Prompt not found: nope")
    );

    session.send(&json!({
        "jsonrpc": "2.0",
        "id": 999,
        "method": "tools/list",
        "params": "bad"
    }));
    let ping = session.request("ping", json!({}));
    assert_eq!(ping.get("result"), Some(&json!({})));
    assert!(
        !session
            .received()
            .iter()
            .any(|line| line.contains("\"id\":999")),
        "a request with non-object params must be ignored"
    );
}

#[test]
fn task_tools_cover_queries_edits_dependencies_and_errors() {
    let root = temporary("tasks");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let created = session.call_tool(
        "task_create",
        json!({
            "title": "Alpha",
            "description": "First task",
            "status": "To Do",
            "priority": "High",
            "labels": ["backend"],
            "modifiedFiles": ["src/a.rs"]
        }),
    );
    assert!(!is_error(&created));
    assert!(session.text(&created).contains("Task TASK-1 - Alpha"));
    let second = session.call_tool(
        "task_create",
        json!({"title": "Beta", "status": "In Progress"}),
    );
    assert!(session.text(&second).contains("TASK-2"));

    let filtered = session.call_tool("task_list", json!({"status": "To Do"}));
    assert!(session.full_text(&filtered).contains("TASK-1"));
    assert!(!session.full_text(&filtered).contains("TASK-2"));

    let search = session.call_tool("task_search", json!({"query": "alpha"}));
    assert!(session.text(&search).contains("TASK-1"));
    let by_file = session.call_tool("task_search", json!({"modifiedFiles": ["src/a.rs"]}));
    assert!(session.text(&by_file).contains("TASK-1"));
    let by_priority = session.call_tool(
        "task_search",
        json!({"query": "a", "priority": "High", "limit": 1}),
    );
    assert!(session.text(&by_priority).contains("TASK-1"));
    assert!(!session.text(&by_priority).contains("TASK-2"));
    let low_priority =
        session.call_tool("task_search", json!({"query": "alpha", "priority": "Low"}));
    assert!(session
        .text(&low_priority)
        .contains("No tasks found for \"alpha\"."));
    let without_filters = session.call_tool("task_search", json!({"priority": "High"}));
    assert!(is_error(&without_filters));
    assert!(session
        .text(&without_filters)
        .contains("Search query, modifiedFiles, type filter, or project filter is required"));

    let edited = session.call_tool(
        "task_edit",
        json!({
            "id": "task-1",
            "planSet": "Plan body",
            "implementationNotes": "Implementation notes body"
        }),
    );
    assert!(!is_error(&edited));
    assert!(session.text(&edited).contains("Plan body"));
    assert!(session.text(&edited).contains("Implementation notes body"));
    let cleared = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "planClear": true, "notesClear": true}),
    );
    assert!(!is_error(&cleared));
    let cleared_view = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(!session.text(&cleared_view).contains("Plan body"));
    assert!(!session
        .text(&cleared_view)
        .contains("Implementation notes body"));

    let dependency = session.call_tool(
        "task_edit",
        json!({"id": "task-2", "dependencies": ["TASK-1"]}),
    );
    assert!(!is_error(&dependency));
    let cycle = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "dependencies": ["TASK-2"]}),
    );
    assert!(is_error(&cycle));
    assert_eq!(
        session.text(&cycle),
        "These dependencies would create a cycle: TASK-1 -> TASK-2 -> TASK-1"
    );
    let self_dependency = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "dependencies": ["TASK-1"]}),
    );
    assert!(is_error(&self_dependency));
    assert_eq!(
        session.text(&self_dependency),
        "Task TASK-1 cannot depend on itself (\"TASK-1\" names this task)."
    );
    let missing_dependency = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "dependencies": ["TASK-99"]}),
    );
    assert!(is_error(&missing_dependency));
    assert!(session
        .text(&missing_dependency)
        .contains("The following dependencies do not exist: TASK-99"));

    let missing_task = session.call_tool("task_view", json!({"id": "task-99"}));
    assert!(is_error(&missing_task));
    assert!(session
        .text(&missing_task)
        .contains("Task task-99 not found."));

    let archived = session.call_tool("task_archive", json!({"id": "task-2"}));
    assert!(!is_error(&archived));
    let listed = session.call_tool("task_list", json!({}));
    assert!(!session.full_text(&listed).contains("TASK-2"));
    let searched = session.call_tool("task_search", json!({"query": "beta"}));
    assert!(session.text(&searched).contains("TASK-2"));
    assert!(session.text(&searched).contains("archived"));
    let restored = session.call_tool("task_restore", json!({"id": "task-2"}));
    assert!(!is_error(&restored));
    let restored_list = session.call_tool("task_list", json!({}));
    assert!(session.full_text(&restored_list).contains("TASK-2"));

    let demoted = session.call_tool("task_edit", json!({"id": "task-1", "status": "Draft"}));
    assert!(!is_error(&demoted));
    assert!(
        session
            .text(&demoted)
            .starts_with("Removed references to task-1 from TASK-2.\n\n"),
        "{}",
        session.text(&demoted)
    );
    assert!(session.text(&demoted).contains("Task DRAFT-1 - Alpha"));
}

#[test]
fn document_tools_cover_formats_search_and_errors() {
    let root = temporary("documents");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let created = session.call_tool(
        "document_create",
        json!({"title": "Contract Doc", "content": "Hello doc", "type": "guide", "tags": ["a"]}),
    );
    assert!(!is_error(&created));
    assert!(session
        .text(&created)
        .contains("Document created successfully."));
    assert!(session.text(&created).contains("doc-1 - Contract Doc"));
    let listed = session.call_tool("document_list", json!({}));
    assert!(session.text(&listed).contains("doc-1 - Contract Doc"));
    assert!(session
        .text(&listed)
        .contains("path: doc-1 - Contract-Doc.md"));
    let viewed = session.call_tool("document_view", json!({"id": "doc-1"}));
    assert!(session.text(&viewed).contains("Hello doc"));
    let searched = session.call_tool("document_search", json!({"query": "hello"}));
    assert!(session.text(&searched).contains("doc-1 - Contract Doc"));
    assert!(session.text(&searched).contains("[score "));
    let updated = session.call_tool(
        "document_update",
        json!({"id": "doc-1", "content": "Updated body"}),
    );
    assert!(session
        .text(&updated)
        .contains("Document updated successfully."));
    assert!(session.text(&updated).contains("Updated body"));

    let delete_active = session.call_tool("document_delete", json!({"id": "doc-1"}));
    assert!(is_error(&delete_active));
    assert!(session
        .text(&delete_active)
        .contains("Document doc-1 is not archived."));
    let archived = session.call_tool("document_archive", json!({"id": "doc-1"}));
    assert!(session.text(&archived).contains("Archived document doc-1."));
    let archived_view = session.call_tool("document_view", json!({"id": "doc-1"}));
    assert!(session
        .text(&archived_view)
        .contains("This document is archived and read-only."));
    let restored = session.call_tool("document_restore", json!({"id": "doc-1"}));
    assert!(session.text(&restored).contains("Restored document doc-1."));
    let archived_again = session.call_tool("document_archive", json!({"id": "doc-1"}));
    assert!(!is_error(&archived_again));
    let deleted = session.call_tool("document_delete", json!({"id": "doc-1"}));
    assert!(!is_error(&deleted));
    let gone = session.call_tool("document_view", json!({"id": "doc-1"}));
    assert!(is_error(&gone));
    let missing = session.call_tool("document_view", json!({"id": "doc-99"}));
    assert!(is_error(&missing));
    assert_eq!(session.text(&missing), "Document not found: doc-99");
}

#[test]
fn milestone_decision_and_dod_tools_keep_parity() {
    let root = temporary("families");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let added = session.call_tool(
        "milestone_add",
        json!({"name": "Release", "dueDate": "2026-12-31"}),
    );
    assert!(session
        .text(&added)
        .contains("Created milestone \"Release\" (m-0)."));
    assert!(session.text(&added).contains("Due: 2026-12-31"));
    let listed = session.call_tool("milestone_list", json!({}));
    assert!(session
        .text(&listed)
        .contains("  - m-0: Release (due 2026-12-31)"));
    let renamed = session.call_tool(
        "milestone_rename",
        json!({"from": "Release", "to": "Release 2", "dueDate": null}),
    );
    assert!(session
        .text(&renamed)
        .contains("Renamed milestone \"Release\" (m-0) → \"Release 2\" (m-0)."));
    assert!(session
        .text(&renamed)
        .contains("Cleared milestone due date."));
    let archived = session.call_tool("milestone_archive", json!({"name": "Release 2"}));
    assert!(session
        .text(&archived)
        .contains("Archived milestone \"Release 2\" (m-0)."));
    let missing_milestone = session.call_tool("milestone_remove", json!({"name": "Nope"}));
    assert!(is_error(&missing_milestone));

    let created = session.call_tool("decision_create", json!({"title": "D3"}));
    assert!(session
        .text(&created)
        .contains("Created decision decision-1"));
    let viewed = session.call_tool("decision_view", json!({"id": "decision-1"}));
    assert!(session.text(&viewed).contains("D3"));
    let updated = session.call_tool(
        "decision_update",
        json!({"id": "decision-1", "title": "D3b"}),
    );
    assert!(session
        .text(&updated)
        .contains("Updated decision decision-1"));
    let empty_update = session.call_tool("decision_update", json!({"id": "decision-1"}));
    assert!(is_error(&empty_update));
    assert_eq!(
        session.text(&empty_update),
        "Provide at least one decision field to update."
    );
    let missing_decision = session.call_tool("decision_view", json!({"id": "decision-99"}));
    assert!(is_error(&missing_decision));
    assert_eq!(
        session.text(&missing_decision),
        "Decision not found: decision-99"
    );

    let upserted = session.call_tool(
        "definition_of_done_defaults_upsert",
        json!({"items": [" one ", "", " two "]}),
    );
    assert!(session
        .text(&upserted)
        .contains("Updated project Definition of Done defaults."));
    assert!(session.text(&upserted).contains("  1. one\n  2. two"));
    let fetched = session.call_tool("definition_of_done_defaults_get", json!({}));
    assert!(session
        .text(&fetched)
        .contains("Project Definition of Done defaults (2):"));
    assert!(session.text(&fetched).contains("  1. one\n  2. two"));
    let created_task = session.call_tool("task_create", json!({"title": "After defaults"}));
    assert!(!is_error(&created_task));
    assert!(session.text(&created_task).contains("TASK-1"));
    let viewed_task = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&viewed_task).contains("- [ ] #1 one"));
}

#[test]
fn questions_decisions_and_delete_tools_keep_parity() {
    let root = temporary("questions-delete");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let created = session.call_tool("task_create", json!({"title": "Probe questions"}));
    assert!(!is_error(&created));
    assert!(session.text(&created).contains("TASK-1"));

    let empty_decisions = session.call_tool("decision_list", json!({}));
    assert!(!is_error(&empty_decisions));
    assert_eq!(session.text(&empty_decisions), "No decisions found.");

    let asked = session.call_tool("task_ask", json!({"id": "TASK-1", "body": "Which store?"}));
    assert!(!is_error(&asked));
    assert!(session.text(&asked).contains("Which store?"));

    let answered = session.call_tool(
        "task_answer",
        json!({"id": "TASK-1", "number": 1, "body": "Shared store."}),
    );
    assert!(!is_error(&answered));
    assert!(session.text(&answered).contains("Shared store."));

    let promoted = session.call_tool("task_promote_answer", json!({"id": "TASK-1", "number": 1}));
    assert!(!is_error(&promoted));
    assert!(session
        .text(&promoted)
        .contains("decision-1 - Which store?"));

    let viewed_promoted = session.call_tool("task_view", json!({"id": "TASK-1"}));
    assert!(!is_error(&viewed_promoted));
    assert!(session
        .text(&viewed_promoted)
        .contains("Project decision: decision-1"));

    let listed = session.call_tool("decision_list", json!({}));
    assert!(!is_error(&listed));
    assert_eq!(
        session.text(&listed),
        "decision-1 - Which store? (proposed)"
    );

    let delete_active = session.call_tool("task_delete", json!({"id": "TASK-1"}));
    assert!(is_error(&delete_active));
    assert!(session.text(&delete_active).contains(
        "Task TASK-1 is not archived. A task must be archived before it can be deleted."
    ));

    let archived = session.call_tool("task_archive", json!({"id": "TASK-1"}));
    assert!(!is_error(&archived));

    let deleted = session.call_tool("task_delete", json!({"id": "TASK-1"}));
    assert!(!is_error(&deleted));
    assert_eq!(session.text(&deleted), "Deleted task TASK-1.");

    let gone = session.call_tool("task_view", json!({"id": "TASK-1"}));
    assert!(is_error(&gone));
    assert_eq!(session.text(&gone), "Task TASK-1 not found.");
}

#[test]
fn mcp_view_and_dossier_capsule_agree_on_promoted_decision_links() {
    // (tag, question promotion, decision source, decision promotion,
    // archived duplicate, linked)
    let scenarios: [(&str, &str, &str, &str, bool, bool); 3] = [
        (
            "promoted-link",
            "promo-mcp-linked",
            "TASK-1#q1",
            "promo-mcp-linked",
            false,
            true,
        ),
        (
            "reused-decision-id",
            "promo-mcp-mine",
            "TASK-2#q1",
            "promo-mcp-other",
            false,
            false,
        ),
        (
            "ambiguous-decision-id",
            "promo-mcp-ambiguous",
            "TASK-1#q1",
            "promo-mcp-ambiguous",
            true,
            false,
        ),
    ];
    for (tag, question_promo, source, decision_promo, archived_duplicate, linked) in scenarios {
        let root = temporary(tag);
        let root = project(&root);
        std::fs::write(
            root.join("backlog/config.yml"),
            "project_name: \"Contract\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\nauto_commit: false\nfilesystem_only: true\n",
        )
        .expect("write config");
        std::fs::write(
            root.join("backlog/tasks/task-1 - Export-dates.md"),
            format!(
                "---\nid: TASK-1\ntitle: Export dates\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which timezone?\n\nAnswered 2026-01-02T00:00:00Z\n\n> Use UTC.\n\nDecision: decision-1 <!-- promotion: {question_promo} -->\n<!-- SECTION:QUESTIONS:END -->\n"
            ),
        )
        .expect("write task");
        let decision_text = format!(
            "---\nid: decision-1\ntitle: The new rule\nstatus: proposed\ndate: '2026-01-01T00:00:00Z'\nsource_question: {source}\nanswer_promotion: {decision_promo}\n---\n\n## Context\n\n<!-- SECTION:CONTEXT:BEGIN -->\nCtx.\n<!-- SECTION:CONTEXT:END -->\n\n## Decision\n\n<!-- SECTION:DECISION:BEGIN -->\nUse UTC.\n<!-- SECTION:DECISION:END -->\n\n## Consequences\n\n<!-- SECTION:CONSEQUENCES:BEGIN -->\n<!-- SECTION:CONSEQUENCES:END -->\n"
        );
        std::fs::write(
            root.join("backlog/decisions/decision-1 - The-new-rule.md"),
            &decision_text,
        )
        .expect("write decision");
        if archived_duplicate {
            std::fs::write(
                root.join("backlog/archive/decisions/decision-1 - The-new-rule.md"),
                &decision_text,
            )
            .expect("write archived duplicate");
        }

        let mut session = Session::start(&root);
        session.initialize();
        let viewed = session.call_tool("task_view", json!({"id": "TASK-1"}));
        assert!(!is_error(&viewed), "{tag}: {viewed}");
        let view_text = session.text(&viewed);
        let capsule = session.call_tool("task_context_capsule", json!({"id": "TASK-1"}));
        assert!(!is_error(&capsule), "{tag}: {capsule}");
        drop(session);

        let dossier_output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
            .current_dir(&root)
            .env_remove("BACKLOG_CWD")
            .env("NO_COLOR", "1")
            .args(["dossier", "TASK-1", "--json"])
            .output()
            .expect("run dossier");
        assert!(
            dossier_output.status.success(),
            "{tag}: {}",
            String::from_utf8_lossy(&dossier_output.stderr)
        );
        let dossier: Value = serde_json::from_slice(&dossier_output.stdout).expect("dossier JSON");
        let dossier_linked = dossier["observed"]["questions"][0]["decisionId"].as_str();
        let dossier_decisions = dossier["observed"]["decisions"]
            .as_array()
            .expect("dossier decisions");
        if linked {
            assert!(
                view_text.contains("Project decision: decision-1"),
                "{tag}: {view_text}"
            );
            assert_eq!(dossier_linked, Some("decision-1"), "{tag}");
            assert_eq!(dossier_decisions.len(), 1, "{tag}");
        } else {
            assert!(
                view_text.contains("Project decision unavailable"),
                "{tag}: {view_text}"
            );
            assert_eq!(dossier_linked, None, "{tag}");
            assert!(dossier_decisions.is_empty(), "{tag}: {dossier_decisions:?}");
        }
    }
}

#[test]
fn roots_reconfigure_the_project_and_refresh_schemas() {
    let base = temporary("roots");
    let uninit = base.join("uninit");
    std::fs::create_dir_all(&uninit).expect("create launch dir");
    let project_a = project_with_statuses(
        &base.join("proj-a"),
        "Project A",
        &["To Do", "In Progress", "Done"],
    );
    let project_b = project_with_statuses(&base.join("proj-b"), "Project B", &["Open", "Closed"]);

    let mut session = Session::start(&uninit);
    session.initialize_with_roots(true);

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
    assert_eq!(
        resources
            .get("result")
            .and_then(|result| result.get("resources"))
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("uri"))
            .and_then(Value::as_str),
        Some("backlog://init-required")
    );

    session.roots = vec![project_b.display().to_string()];
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}));
    let tools = session.request("tools/list", json!({}));
    let statuses = status_enum(&tools, "task_create");
    assert!(statuses.contains(&"Open".to_string()), "{statuses:?}");
    assert!(statuses.contains(&"Closed".to_string()), "{statuses:?}");
    assert!(
        session
            .received()
            .iter()
            .any(|line| line.contains("notifications/tools/list_changed")),
        "root changes announce the new registrations"
    );

    session.roots = vec![project_a.display().to_string()];
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}));
    let tools = session.request("tools/list", json!({}));
    let statuses = status_enum(&tools, "task_create");
    assert!(statuses.contains(&"To Do".to_string()), "{statuses:?}");
    assert!(!statuses.contains(&"Open".to_string()), "{statuses:?}");

    session.roots = Vec::new();
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}));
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
    assert_eq!(
        resources
            .get("result")
            .and_then(|result| result.get("resources"))
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("uri"))
            .and_then(Value::as_str),
        Some("backlog://init-required")
    );
}

#[test]
fn multiple_roots_fail_persistently_and_recover() {
    let base = temporary("multi-roots");
    let uninit = base.join("uninit");
    std::fs::create_dir_all(&uninit).expect("create launch dir");
    let project_a = project_with_statuses(&base.join("proj-a"), "Project A", &["To Do", "Done"]);
    let project_b = project_with_statuses(&base.join("proj-b"), "Project B", &["Open", "Closed"]);

    let mut session = Session::start(&uninit);
    session.initialize_with_roots(true);
    session.roots = vec![
        project_a.display().to_string(),
        project_b.display().to_string(),
    ];
    let first = session.request("tools/list", json!({}));
    let error = first.get("error").expect("multi-root error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32602));
    assert!(error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("Several Backlog roots are open."));
    let second = session.request("tools/list", json!({}));
    assert_eq!(second.get("error"), first.get("error"));

    session.roots = vec![project_b.display().to_string()];
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}));
    let recovered = session.request("tools/list", json!({}));
    let statuses = status_enum(&recovered, "task_create");
    assert!(statuses.contains(&"Open".to_string()), "{statuses:?}");
}

#[test]
fn explicit_pin_ignores_client_roots() {
    let base = temporary("pinned");
    let launch = project_with_statuses(&base.join("launch"), "Launch", &["Ready"]);
    let pinned = project_with_statuses(&base.join("pinned"), "Pinned", &["Todo", "Doing"]);
    let pinned_arg = pinned.display().to_string();

    let mut session = Session::start_with(&launch, &["--cwd", pinned_arg.as_str()], &[]);
    session.initialize_with_roots(true);
    session.roots = vec![launch.display().to_string()];
    let tools = session.request("tools/list", json!({}));
    let statuses = status_enum(&tools, "task_create");
    assert!(statuses.contains(&"Todo".to_string()), "{statuses:?}");
    assert!(statuses.contains(&"Doing".to_string()), "{statuses:?}");
    assert!(!statuses.contains(&"Ready".to_string()), "{statuses:?}");

    let mut env_session =
        Session::start_with(&launch, &[], &[("BACKLOG_CWD", pinned_arg.as_str())]);
    env_session.initialize_with_roots(true);
    env_session.roots = vec![launch.display().to_string()];
    let tools = env_session.request("tools/list", json!({}));
    let statuses = status_enum(&tools, "task_create");
    assert!(statuses.contains(&"Todo".to_string()), "{statuses:?}");
    assert!(!statuses.contains(&"Ready".to_string()), "{statuses:?}");
}

#[test]
fn init_required_reports_the_launch_root_and_one_debug_block() {
    let root = temporary("init-required");
    let mut session = Session::start(&root);
    session.initialize_with_roots(true);
    let resources = session.request("resources/list", json!({}));
    let name = resources
        .get("result")
        .and_then(|result| result.get("resources"))
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    assert!(
        name.contains(&format!("[{}]", root.display())),
        "unexpected name: {name}"
    );
    let read = session.request("resources/read", json!({"uri": "backlog://init-required"}));
    let text = read
        .get("result")
        .and_then(|result| result.get("contents"))
        .and_then(Value::as_array)
        .and_then(|contents| contents.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    assert_eq!(text.matches("## Debug").count(), 1, "{text}");
    assert_eq!(text.matches("Resolved directory:").count(), 1, "{text}");
    assert!(text.contains("No valid backlog project found"), "{text}");
}

#[test]
fn cancelling_a_pipelined_request_suppresses_its_response() {
    let root = temporary("cancel");
    let root = project(&root);
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "hdb17-test", "version": "1"}
        }
    });
    let call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {"name": "task_list", "arguments": {}}
    });
    let ping = json!({"jsonrpc": "2.0", "id": 3, "method": "ping", "params": {}});

    let mut cancelled = Session::start(&root);
    cancelled.send_batch(&[
        initialize.clone(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        call.clone(),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 2, "reason": "test"}
        }),
        ping.clone(),
    ]);
    let messages = cancelled.receive_until(3, Duration::from_secs(5));
    assert!(
        messages
            .iter()
            .any(|message| message.get("id") == Some(&json!(3))),
        "the session stays usable after cancelling"
    );
    assert!(
        !messages
            .iter()
            .any(|message| message.get("id") == Some(&json!(2))),
        "the cancelled request must not produce a response: {messages:?}"
    );

    let mut control = Session::start(&root);
    control.send_batch(&[
        initialize,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        call,
        ping,
    ]);
    let messages = control.receive_until(3, Duration::from_secs(5));
    assert!(
        messages
            .iter()
            .any(|message| message.get("id") == Some(&json!(2))),
        "the control request must answer normally: {messages:?}"
    );
}

#[test]
fn closing_stdout_ends_the_server_with_exit_code_zero() {
    let root = temporary("stdout-close");
    let root = project(&root);
    let mut child = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .arg("mcp")
        .arg("start")
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the MCP server");
    let payload = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb17-test", "version": "1"}
            }
        }),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}}),
    ];
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        let mut buffer = String::new();
        for message in &payload {
            buffer.push_str(&serde_json::to_string(message).expect("serialize"));
            buffer.push('\n');
        }
        stdin.write_all(buffer.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read stdout");
        assert!(read > 0, "the server closed stdout before answering");
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message.get("id").and_then(Value::as_u64) == Some(2) {
            break;
        }
    }
    drop(reader);
    if let Some(stdin) = child.stdin.as_mut() {
        let _ =
            stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\",\"params\":{}}\n");
        let _ = stdin.flush();
    }
    let status = child.wait().expect("wait for the server");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn hangup_interrupt_and_pipe_end_the_process_with_exit_code_zero() {
    let root = temporary("signals-extra");
    let root = project(&root);
    for signal in ["INT", "HUP", "PIPE"] {
        let mut session = Session::start(&root);
        session.initialize();
        let pid = session.child.id().to_string();
        let _ = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(&pid)
            .status();
        let status = session.child.wait().expect("wait for the server");
        assert_eq!(status.code(), Some(0), "signal {signal}");
    }
}

#[test]
fn change_proposal_tools_preview_apply_view_draft_and_redo_share_use_cases() {
    let root = temporary("change-tools");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let created = session.call_tool(
        "task_create",
        json!({"title": "Alpha", "description": "change body"}),
    );
    assert!(!is_error(&created), "{}", session.full_text(&created));

    // The catalog advertises the additive Hodei change-proposal tools.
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
    for name in [
        "task_change_preview",
        "task_change_apply",
        "task_change_view",
        "task_change_draft",
        "task_change_redo",
    ] {
        assert!(names.contains(&name.to_string()), "missing {name}");
    }

    // Preview is deterministic and writes nothing.
    let preview = session.call_tool(
        "task_change_preview",
        json!({
            "actor": "alice",
            "items": [{"taskId": "task-1", "edit": {"title": "CLI Planned"}}]
        }),
    );
    assert!(!is_error(&preview), "{}", session.full_text(&preview));
    let preview_json = preview["result"]["structuredContent"].clone();
    assert_eq!(
        preview_json["capability"],
        json!("hodei-boards/change-proposal@1")
    );
    assert_eq!(
        preview_json["baselineBatchContract"],
        json!("backlog.md/batch@baseline")
    );
    let token = preview_json["token"].as_str().expect("token").to_string();
    assert!(token.starts_with("hdbprev1-"), "{token}");
    let before = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&before).contains("Alpha"));

    // Re-read and draft preservation through the same use cases.
    let viewed = session.call_tool(
        "task_change_view",
        json!({"actor": "alice", "token": token}),
    );
    assert!(!is_error(&viewed), "{}", session.full_text(&viewed));
    assert!(viewed["result"]["structuredContent"]["items"][0]["conflict"].is_null());
    let draft = session.call_tool(
        "task_change_draft",
        json!({
            "actor": "alice",
            "token": token,
            "taskId": "TASK-1",
            "proposedContent": "candidate content",
            "reason": "manual"
        }),
    );
    assert!(!is_error(&draft), "{}", session.full_text(&draft));
    assert_eq!(
        draft["result"]["structuredContent"]["preserved"],
        json!(true)
    );

    // Redo builds a fresh token bound to the same actor.
    let redone = session.call_tool(
        "task_change_redo",
        json!({"actor": "alice", "token": token}),
    );
    assert!(!is_error(&redone), "{}", session.full_text(&redone));
    let redone_json = redone["result"]["structuredContent"].clone();
    assert_eq!(redone_json["replacesToken"], json!(token));
    let new_token = redone_json["token"]
        .as_str()
        .expect("new token")
        .to_string();
    assert_ne!(new_token, token);

    // A token cannot be moved to another actor surface.
    let stolen = session.call_tool(
        "task_change_apply",
        json!({"actor": "bob", "token": new_token}),
    );
    assert!(is_error(&stolen));
    assert_eq!(
        stolen["result"]["structuredContent"]["code"],
        json!("PREVIEW_TOKEN_NOT_TRANSFERABLE")
    );

    // Apply reports a confirmed receipt and writes the proposal once.
    let applied = session.call_tool(
        "task_change_apply",
        json!({"actor": "alice", "token": new_token, "batchId": "mcp-batch"}),
    );
    assert!(!is_error(&applied), "{}", session.full_text(&applied));
    let applied_json = applied["result"]["structuredContent"].clone();
    assert_eq!(applied_json["receipt"]["confirmed"], json!(1));
    let entry = &applied_json["receipt"]["items"][0];
    assert_eq!(entry["state"], json!("confirmed"));
    assert!(entry["receiptId"]
        .as_str()
        .expect("receipt id")
        .starts_with("rcpt-"));
    let after = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&after).contains("CLI Planned"));

    // Baseline batch edit contract stays intact.
    let created_two = session.call_tool("task_create", json!({"title": "Beta"}));
    assert!(
        !is_error(&created_two),
        "{}",
        session.full_text(&created_two)
    );
    let baseline = session.call_tool("task_edit", json!({"id": "task-1", "status": "Done"}));
    assert!(!is_error(&baseline), "{}", session.full_text(&baseline));
    let done = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&done).contains("Done"));

    let _ = std::fs::remove_dir_all(&root);
}
