//! Per-client MCP stdio configuration and two-client isolation (HDB-290),
//! plus reversible in-place application over personal client
//! profiles: detection, preview, byte-preserving apply/undo,
//! idempotence and stale-hash rejection (HDB-433).
//!
//! The generator (`hodei-boards mcp config`) must emit configurations
//! with absolute paths and an explicitly pinned project or workspace,
//! and two independent clients spawned *from generated
//! configurations* must each see only their own project: initialize,
//! list and re-read a known task on both sides at once, homonym
//! projects included. Negative paths (nonexistent directory,
//! unusable binary, ambiguous target) must fail before anything is
//! emitted, cancelling or closing one client must leave the other
//! working, deleting a generated configuration must not delete
//! project data, and server stdout must carry protocol frames only.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hodei-boards"))
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-mcp-config-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create temporary directory");
    base
}

/// Creates a minimal project (same layout as the MCP contract tests).
fn project(directory: &Path, project_name: &str) -> PathBuf {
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
        format!(
            "project_name: \"{project_name}\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n"
        ),
    )
    .expect("write config");
    directory.to_path_buf()
}

/// Writes one known task file the clients must list and re-read.
fn known_task(root: &Path, title: &str) {
    std::fs::write(
        root.join(format!("backlog/tasks/task-1 - {title}.md")),
        format!(
            "---\nid: TASK-1\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\nSentinel body for {title}.\n"
        ),
    )
    .expect("write task");
}

/// Runs the generator CLI from `cwd` with a clean pinning environment.
fn generate(cwd: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(binary_path());
    command
        .args(["mcp", "config"])
        .args(args)
        .current_dir(cwd)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE");
    command.output().expect("run mcp config")
}

fn generate_json(cwd: &Path, args: &[&str]) -> Value {
    let output = generate(cwd, args);
    assert!(
        output.status.success(),
        "mcp config {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    serde_json::from_str(&text).unwrap_or_else(|error| {
        panic!("generator stdout is not one JSON document ({error}): {text}")
    })
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Extracts the single server entry from a generated document.
fn server_entry(document: &Value, wrapper: &str, name: &str) -> Value {
    document
        .get(wrapper)
        .and_then(|servers| servers.get(name))
        .cloned()
        .unwrap_or_else(|| panic!("no {wrapper}.{name} entry in {document}"))
}

/// Minimal independent MCP client spawned from a generated entry.
///
/// The process environment is cleared except `PATH` (so the server
/// can still resolve its own subprocesses such as git) plus exactly
/// the pinning variables the generated entry declares.
struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    raw_stdout: Arc<Mutex<Vec<String>>>,
    raw_stderr: Arc<Mutex<Vec<String>>>,
    next_id: u64,
}

impl Client {
    fn spawn_from_entry(entry: &Value) -> Self {
        let command_text = entry
            .get("command")
            .and_then(Value::as_str)
            .expect("entry command");
        let mut command = Command::new(command_text);
        if let Some(args) = entry.get("args").and_then(Value::as_array) {
            for arg in args {
                command.arg(arg.as_str().expect("entry arg is a string"));
            }
        }
        if let Some(cwd) = entry.get("cwd").and_then(Value::as_str) {
            command.current_dir(cwd);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear();
        if let Ok(path) = std::env::var("PATH") {
            command.env("PATH", path);
        }
        if let Some(env) = entry.get("env").and_then(Value::as_object) {
            for (key, value) in env {
                if let Some(value) = value.as_str() {
                    command.env(key, value);
                }
            }
        }
        let mut child = command.spawn().expect("spawn server from entry");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        let (sender, lines) = channel();
        let raw_stdout = Arc::new(Mutex::new(Vec::new()));
        let raw_stderr = Arc::new(Mutex::new(Vec::new()));
        let stdout_log = Arc::clone(&raw_stdout);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(mut guard) = stdout_log.lock() {
                    guard.push(line.clone());
                }
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr_log = Arc::clone(&raw_stderr);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if let Ok(mut guard) = stderr_log.lock() {
                    guard.push(line);
                }
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            lines,
            raw_stdout,
            raw_stderr,
            next_id: 1,
        }
    }

    fn send(&mut self, payload: &Value) {
        let mut line = serde_json::to_string(payload).expect("serialize");
        line.push('\n');
        let stdin = self.stdin.as_mut().expect("open client");
        stdin.write_all(line.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }));
        loop {
            let line = self.lines.recv().expect("a server message");
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if let Some(request_id) = message
                .get("id")
                .cloned()
                .filter(|_| message.get("method").is_some())
            {
                self.send(&json!({
                    "jsonrpc": "2.0", "id": request_id, "result": {"roots": []}
                }));
                continue;
            }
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
                "clientInfo": {"name": "hdb290-test-client", "version": "1"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        result
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn tool_text(&self, message: &Value) -> String {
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

    /// Every stdout line so far must be one JSON-RPC 2.0 frame.
    fn assert_stdout_is_protocol_only(&self) {
        let lines = self.raw_stdout.lock().expect("stdout log").clone();
        assert!(!lines.is_empty(), "server wrote nothing to stdout");
        for line in &lines {
            let parsed: Value = serde_json::from_str(line)
                .unwrap_or_else(|_| panic!("non-protocol stdout line: {line}"));
            assert_eq!(
                parsed.get("jsonrpc").and_then(Value::as_str),
                Some("2.0"),
                "stdout frame without jsonrpc 2.0: {line}"
            );
        }
    }

    fn stderr_lines(&self) -> Vec<String> {
        self.raw_stderr.lock().expect("stderr log").clone()
    }

    /// Closes stdin (EOF ends the server loop) and reaps the child.
    fn close(mut self) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn generated_config_is_absolute_minimal_and_client_shaped() {
    let base = temporary("shape");
    let root_a = project(&base.join("alpha"), "Alpha");
    let root_abs = canonical(&root_a);
    let bin_abs = canonical(&binary_path());

    let document = generate_json(
        &base,
        &[
            "--cwd",
            root_a.to_str().expect("utf8 path"),
            "--client",
            "claude",
        ],
    );
    let entry = server_entry(&document, "mcpServers", "hodei-boards");
    assert_eq!(
        entry.get("command").and_then(Value::as_str),
        Some(bin_abs.to_str().expect("utf8 bin")),
        "command must be the absolute installed binary: {entry}"
    );
    assert!(Path::new(entry["command"].as_str().expect("command")).is_absolute());
    assert_eq!(
        entry.get("args"),
        Some(&json!([
            "mcp",
            "start",
            "--cwd",
            root_abs.display().to_string()
        ])),
        "args must pin the project explicitly: {entry}"
    );
    assert_eq!(
        entry.get("cwd").and_then(Value::as_str),
        Some(root_abs.to_str().expect("utf8 root"))
    );
    assert_eq!(
        entry.get("env"),
        Some(&json!({"BACKLOG_CWD": root_abs.display().to_string()})),
        "env must hold only the pinning variable: {entry}"
    );
    assert!(
        entry
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|command| {
                !command.contains("sh") || command == bin_abs.display().to_string()
            }),
        "no shell may be involved in spawning: {entry}"
    );

    // VS Code dialect: `servers` wrapper plus stdio type.
    let vscode = generate_json(
        &base,
        &[
            "--cwd",
            root_a.to_str().expect("utf8 path"),
            "--client",
            "vscode",
            "--name",
            "boards-a",
        ],
    );
    let vscode_entry = server_entry(&vscode, "servers", "boards-a");
    assert_eq!(
        vscode_entry.get("type").and_then(Value::as_str),
        Some("stdio")
    );

    // A subdirectory resolves to its exact project root.
    let subdir = root_a.join("backlog/tasks");
    let from_subdir = generate_json(&base, &["--cwd", subdir.to_str().expect("utf8 subdir")]);
    let subdir_entry = server_entry(&from_subdir, "mcpServers", "hodei-boards");
    assert_eq!(
        subdir_entry.get("cwd").and_then(Value::as_str),
        Some(root_abs.to_str().expect("utf8 root")),
        "subdirectory must resolve to the project root: {subdir_entry}"
    );

    // A relative --binary is emitted canonicalized, never relative.
    #[cfg(unix)]
    {
        let link = base.join("hb-link");
        std::os::unix::fs::symlink(&binary_path(), &link).expect("symlink binary");
        let rel = generate_json(
            &base,
            &[
                "--cwd",
                root_a.to_str().expect("utf8 path"),
                "--binary",
                "hb-link",
            ],
        );
        let rel_entry = server_entry(&rel, "mcpServers", "hodei-boards");
        assert_eq!(
            rel_entry.get("command").and_then(Value::as_str),
            Some(bin_abs.to_str().expect("utf8 bin")),
            "relative --binary must be canonicalized: {rel_entry}"
        );
    }
}

#[test]
fn two_generated_clients_stay_on_their_own_homonym_projects() {
    let base = temporary("two-clients");
    // Homonyms: identical project_name, different roots and sentinels.
    let root_a = project(&base.join("same-name-a"), "Same Name");
    let root_b = project(&base.join("same-name-b"), "Same Name");
    known_task(&root_a, "Alpha sentinel");
    known_task(&root_b, "Beta sentinel");

    let doc_a = generate_json(
        &base,
        &[
            "--cwd",
            root_a.to_str().expect("utf8 a"),
            "--client",
            "claude",
        ],
    );
    let doc_b = generate_json(
        &base,
        &[
            "--cwd",
            root_b.to_str().expect("utf8 b"),
            "--client",
            "cursor",
        ],
    );
    let entry_a = server_entry(&doc_a, "mcpServers", "hodei-boards");
    let entry_b = server_entry(&doc_b, "mcpServers", "hodei-boards");

    // Both clients live at once, each spawned from its own config.
    let mut client_a = Client::spawn_from_entry(&entry_a);
    let mut client_b = Client::spawn_from_entry(&entry_b);

    for client in [&mut client_a, &mut client_b] {
        let init = client.initialize();
        let result = init.get("result").expect("initialize result");
        assert_eq!(
            result.get("protocolVersion").and_then(Value::as_str),
            Some("2025-06-18")
        );
        assert_eq!(
            result.pointer("/serverInfo/name").and_then(Value::as_str),
            Some("backlog.md")
        );
        let tools = client.request("tools/list", json!({}));
        let names: Vec<String> = tools
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|tool| tool.get("name").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        assert!(names.contains(&"task_list".to_string()), "tools: {names:?}");
        assert!(names.contains(&"task_view".to_string()), "tools: {names:?}");
    }

    let list_a = client_a.call_tool("task_list", json!({}));
    let text_a = client_a.tool_text(&list_a);
    assert!(
        text_a.contains("Alpha sentinel"),
        "A must list its task: {text_a}"
    );
    assert!(
        !text_a.contains("Beta sentinel"),
        "A must not see B: {text_a}"
    );
    let list_b = client_b.call_tool("task_list", json!({}));
    let text_b = client_b.tool_text(&list_b);
    assert!(
        text_b.contains("Beta sentinel"),
        "B must list its task: {text_b}"
    );
    assert!(
        !text_b.contains("Alpha sentinel"),
        "B must not see A: {text_b}"
    );

    // Same task id in both projects: each re-read returns its own.
    let view_a = client_a.call_tool("task_view", json!({"id": "TASK-1"}));
    let viewed_a = client_a.tool_text(&view_a);
    assert!(viewed_a.contains("Alpha sentinel"), "A re-read: {viewed_a}");
    assert!(
        !viewed_a.contains("Beta sentinel"),
        "A re-read leaked B: {viewed_a}"
    );
    let view_b = client_b.call_tool("task_view", json!({"id": "TASK-1"}));
    let viewed_b = client_b.tool_text(&view_b);
    assert!(viewed_b.contains("Beta sentinel"), "B re-read: {viewed_b}");
    assert!(
        !viewed_b.contains("Alpha sentinel"),
        "B re-read leaked A: {viewed_b}"
    );

    client_a.assert_stdout_is_protocol_only();
    client_b.assert_stdout_is_protocol_only();
    client_a.close();
    client_b.close();
}

#[test]
fn cancelling_and_closing_one_client_leaves_the_other_working() {
    let base = temporary("cancel");
    let root_a = project(&base.join("a"), "Alpha");
    let root_b = project(&base.join("b"), "Beta");
    known_task(&root_a, "Alpha sentinel");
    known_task(&root_b, "Beta sentinel");
    let doc_a = generate_json(&base, &["--cwd", root_a.to_str().expect("utf8 a")]);
    let doc_b = generate_json(&base, &["--cwd", root_b.to_str().expect("utf8 b")]);
    let mut client_a =
        Client::spawn_from_entry(&server_entry(&doc_a, "mcpServers", "hodei-boards"));
    let mut client_b =
        Client::spawn_from_entry(&server_entry(&doc_b, "mcpServers", "hodei-boards"));
    client_a.initialize();
    client_b.initialize();

    // Cancel an in-flight request on A, then prove A still answers.
    client_a.send(&json!({
        "jsonrpc": "2.0", "id": 9000, "method": "tools/call",
        "params": {"name": "task_list", "arguments": {}}
    }));
    client_a.send(&json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled",
        "params": {"requestId": 9000, "reason": "hdb-290 test cancellation"}
    }));
    let after_cancel = client_a.call_tool("task_list", json!({}));
    assert!(
        client_a.tool_text(&after_cancel).contains("Alpha sentinel"),
        "A must keep serving after its own cancellation: {}",
        client_a.tool_text(&after_cancel)
    );

    // Closing A (stdin EOF) must not disturb B at all.
    client_a.close();
    let list_b = client_b.call_tool("task_list", json!({}));
    assert!(client_b.tool_text(&list_b).contains("Beta sentinel"));
    let view_b = client_b.call_tool("task_view", json!({"id": "TASK-1"}));
    assert!(client_b.tool_text(&view_b).contains("Beta sentinel"));
    client_b.assert_stdout_is_protocol_only();
    client_b.close();
}

#[test]
fn invalid_targets_fail_clearly_and_leave_the_other_project_untouched() {
    let base = temporary("negatives");
    let root_b = project(&base.join("b"), "Beta");
    known_task(&root_b, "Beta sentinel");
    let missing = base.join("does-not-exist");

    let missing_cwd = generate(&base, &["--cwd", missing.to_str().expect("utf8 missing")]);
    assert!(!missing_cwd.status.success(), "missing --cwd must fail");
    assert!(
        stdout_text(&missing_cwd).trim().is_empty(),
        "stdout must stay empty: {:?}",
        stdout_text(&missing_cwd)
    );
    assert!(
        stderr_text(&missing_cwd).contains("Invalid directory from --cwd"),
        "stderr: {}",
        stderr_text(&missing_cwd)
    );

    let empty_dir = base.join("empty");
    std::fs::create_dir_all(&empty_dir).expect("empty dir");
    let no_project = generate(&base, &["--cwd", empty_dir.to_str().expect("utf8 empty")]);
    assert!(!no_project.status.success());
    assert!(stdout_text(&no_project).trim().is_empty());
    assert!(
        stderr_text(&no_project).contains("no Backlog project"),
        "stderr: {}",
        stderr_text(&no_project)
    );

    let bad_binary = generate(
        &base,
        &[
            "--cwd",
            root_b.to_str().expect("utf8 b"),
            "--binary",
            missing.join("hb").to_str().expect("utf8 missing bin"),
        ],
    );
    assert!(!bad_binary.status.success());
    assert!(stdout_text(&bad_binary).trim().is_empty());
    assert!(
        stderr_text(&bad_binary).contains("binary does not exist"),
        "stderr: {}",
        stderr_text(&bad_binary)
    );

    let orphan_key = generate(&base, &["--workspace-project", "alpha"]);
    assert!(!orphan_key.status.success());
    assert!(
        stderr_text(&orphan_key).contains("requires an explicit --workspace-file"),
        "stderr: {}",
        stderr_text(&orphan_key)
    );

    let both_targets = generate(
        &base,
        &[
            "--cwd",
            root_b.to_str().expect("utf8 b"),
            "--workspace-file",
            base.join("backlog-workspace.yml")
                .to_str()
                .expect("utf8 ws"),
        ],
    );
    assert!(!both_targets.status.success());
    assert!(
        stderr_text(&both_targets).contains("choose one explicit target"),
        "stderr: {}",
        stderr_text(&both_targets)
    );

    // The server itself also refuses a nonexistent --cwd before any
    // protocol frame, with the reason on stderr only.
    let server = Command::new(binary_path())
        .args([
            "mcp",
            "start",
            "--cwd",
            missing.to_str().expect("utf8 missing"),
        ])
        .stdin(Stdio::null())
        .env_remove("BACKLOG_CWD")
        .output()
        .expect("run server with missing cwd");
    assert!(!server.status.success());
    assert!(
        stdout_text(&server).trim().is_empty(),
        "server stdout: {:?}",
        stdout_text(&server)
    );
    assert!(
        stderr_text(&server).contains("Invalid directory from --cwd"),
        "stderr: {}",
        stderr_text(&server)
    );

    // B, untouched by every failure above, still serves normally.
    let doc_b = generate_json(&base, &["--cwd", root_b.to_str().expect("utf8 b")]);
    let mut client_b =
        Client::spawn_from_entry(&server_entry(&doc_b, "mcpServers", "hodei-boards"));
    client_b.initialize();
    let list_b = client_b.call_tool("task_list", json!({}));
    assert!(client_b.tool_text(&list_b).contains("Beta sentinel"));
    client_b.close();
}

#[test]
fn deleting_the_generated_config_preserves_project_data() {
    let base = temporary("delete-config");
    let root_a = project(&base.join("a"), "Alpha");
    known_task(&root_a, "Alpha sentinel");
    let config_dir = base.join("client-configs");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    let config_path = config_dir.join("alpha-mcp.json");

    let output = generate(
        &base,
        &[
            "--cwd",
            root_a.to_str().expect("utf8 a"),
            "--output",
            config_path.to_str().expect("utf8 output"),
        ],
    );
    assert!(output.status.success(), "stderr: {}", stderr_text(&output));
    assert!(
        stdout_text(&output).trim().is_empty(),
        "--output keeps stdout empty"
    );
    let written: Value = serde_json::from_str(
        &std::fs::read_to_string(&config_path).expect("read generated config"),
    )
    .expect("generated file is JSON");

    let task_path = root_a.join("backlog/tasks/task-1 - Alpha sentinel.md");
    let task_bytes_before = std::fs::read(&task_path).expect("task bytes before");
    let config_bytes_before =
        std::fs::read(root_a.join("backlog/config.yml")).expect("project config before");

    std::fs::remove_file(&config_path).expect("delete generated config");
    assert!(!config_path.exists());
    assert_eq!(
        std::fs::read(&task_path).expect("task bytes after"),
        task_bytes_before
    );
    assert_eq!(
        std::fs::read(root_a.join("backlog/config.yml")).expect("project config after"),
        config_bytes_before
    );

    // The project still serves from a fresh direct spawn.
    let mut client =
        Client::spawn_from_entry(&server_entry(&written, "mcpServers", "hodei-boards"));
    client.initialize();
    let viewed = client.call_tool("task_view", json!({"id": "TASK-1"}));
    assert!(client.tool_text(&viewed).contains("Alpha sentinel"));
    client.close();
}

#[test]
fn workspace_targets_are_explicit_and_spawnable() {
    let base = temporary("workspace");
    let alpha = project(&base.join("alpha"), "Alpha");
    known_task(&alpha, "Workspace alpha sentinel");
    let _beta = project(&base.join("beta"), "Beta");
    let manifest = base.join("backlog-workspace.yml");
    std::fs::write(
        &manifest,
        "projects:\n  alpha: {path: alpha}\n  beta: {path: beta}\n",
    )
    .expect("manifest");
    let manifest_abs = canonical(&manifest);
    let alpha_abs = canonical(&alpha);

    let document = generate_json(
        &base,
        &[
            "--workspace-file",
            manifest.to_str().expect("utf8 manifest"),
            "--workspace-project",
            "alpha",
            "--client",
            "claude",
        ],
    );
    let entry = server_entry(&document, "mcpServers", "hodei-boards");
    assert_eq!(
        entry.get("args"),
        Some(&json!([
            "mcp",
            "start",
            "--workspace-file",
            manifest_abs.display().to_string(),
            "--workspace-project",
            "alpha"
        ])),
        "args must pin manifest and key: {entry}"
    );
    assert_eq!(
        entry.get("cwd").and_then(Value::as_str),
        Some(alpha_abs.to_str().expect("utf8 alpha"))
    );
    assert_eq!(
        entry.get("env"),
        Some(&json!({"HODEI_BOARDS_WORKSPACE_FILE": manifest_abs.display().to_string()}))
    );

    let mut client = Client::spawn_from_entry(&entry);
    let init = client.initialize();
    assert_eq!(
        init.pointer("/result/protocolVersion")
            .and_then(Value::as_str),
        Some("2025-06-18")
    );
    let list = client.call_tool("task_list", json!({}));
    assert!(
        client.tool_text(&list).contains("Workspace alpha sentinel"),
        "workspace-project client must serve alpha: {}",
        client.tool_text(&list)
    );
    client.assert_stdout_is_protocol_only();
    client.close();

    // Whole-workspace target and unknown key.
    let whole = generate_json(
        &base,
        &[
            "--workspace-file",
            manifest.to_str().expect("utf8 manifest"),
        ],
    );
    let whole_entry = server_entry(&whole, "mcpServers", "hodei-boards");
    assert_eq!(
        whole_entry.get("args"),
        Some(&json!([
            "mcp",
            "start",
            "--workspace-file",
            manifest_abs.display().to_string()
        ]))
    );
    assert_eq!(
        whole_entry.get("cwd").and_then(Value::as_str),
        Some(canonical(&base).to_str().expect("utf8 base"))
    );
    let unknown_key = generate(
        &base,
        &[
            "--workspace-file",
            manifest.to_str().expect("utf8 manifest"),
            "--workspace-project",
            "nope",
        ],
    );
    assert!(!unknown_key.status.success());
    assert!(stdout_text(&unknown_key).trim().is_empty());
}

#[test]
fn debug_logging_goes_to_stderr_never_to_stdout() {
    let base = temporary("debug");
    let root_a = project(&base.join("a"), "Alpha");
    known_task(&root_a, "Alpha sentinel");
    let document = generate_json(&base, &["--cwd", root_a.to_str().expect("utf8 a")]);
    let mut entry = server_entry(&document, "mcpServers", "hodei-boards");
    entry
        .get_mut("args")
        .and_then(Value::as_array_mut)
        .expect("args array")
        .push(json!("--debug"));
    let mut client = Client::spawn_from_entry(&entry);
    client.initialize();
    let list = client.call_tool("task_list", json!({}));
    assert!(client.tool_text(&list).contains("Alpha sentinel"));
    client.assert_stdout_is_protocol_only();
    // The debug banner must be on stderr, never on stdout.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !client
        .stderr_lines()
        .iter()
        .any(|line| line.contains("MCP server started"))
    {
        assert!(
            Instant::now() < deadline,
            "debug banner never reached stderr: {:?}",
            client.stderr_lines()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    client.close();
}

// -----------------------------------------------------------------
// HDB-433: detection and reversible in-place application.
// -----------------------------------------------------------------

/// Runs `mcp config` with extra child environment overrides and a
/// clean client-config-home environment by default.
fn generate_with_env(cwd: &Path, args: &[&str], envs: &[(&str, &Path)]) -> Output {
    let mut command = Command::new(binary_path());
    command
        .args(["mcp", "config"])
        .args(args)
        .current_dir(cwd)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME");
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run mcp config")
}

fn write_text(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create fixture directory");
    }
    std::fs::write(path, content).expect("write fixture");
}

/// Extracts the `sha256-before:` value printed by `--preview`.
fn preview_hash(stdout: &str) -> String {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("sha256-before: "))
        .expect("preview prints sha256-before")
        .trim()
        .to_string()
}

#[test]
fn detect_lists_only_personal_profiles() {
    let base = temporary("detect433");
    let home = base.join("home");
    write_text(&home.join(".claude.json"), "{\"mcpServers\": {}}\n");
    write_text(&home.join(".codex/config.toml"), "[features]\n");
    let root = project(&base.join("proj"), "DetectProj");

    let output = generate_with_env(&base, &["--detect"], &[("HOME", home.as_path())]);
    assert!(
        output.status.success(),
        "detect failed: {}",
        stderr_text(&output)
    );
    let document: Value =
        serde_json::from_str(&stdout_text(&output)).expect("detect stdout is JSON");
    let profiles = document
        .get("profiles")
        .and_then(Value::as_array)
        .expect("profiles array");
    assert_eq!(profiles.len(), 5, "profiles: {profiles:?}");
    let by_client: std::collections::HashMap<&str, &Value> = profiles
        .iter()
        .filter_map(|profile| {
            profile
                .get("client")
                .and_then(Value::as_str)
                .map(|client| (client, profile))
        })
        .collect();
    for client in ["claude-code", "codex", "qwen", "cursor", "vscode"] {
        assert!(by_client.contains_key(client), "missing {client}");
    }
    assert_eq!(
        by_client["claude-code"]
            .get("exists")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        by_client["codex"].get("exists").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        by_client["qwen"].get("exists").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        by_client["vscode"].get("path"),
        Some(&Value::Null),
        "vscode has no detected path: {:?}",
        by_client["vscode"]
    );
    assert_eq!(
        by_client["vscode"].get("support").and_then(Value::as_str),
        Some("explicit-path-only")
    );
    for profile in profiles {
        if let Some(path) = profile.get("path").and_then(Value::as_str) {
            assert!(
                !Path::new(path).starts_with(&root),
                "profile path inside project: {path}"
            );
            assert!(
                Path::new(path).starts_with(&home),
                "profile path outside personal home: {path}"
            );
        }
    }
    let filtered = generate_with_env(
        &base,
        &["--detect", "--client", "codex"],
        &[("HOME", home.as_path())],
    );
    assert!(filtered.status.success());
    let filtered_doc: Value = serde_json::from_str(&stdout_text(&filtered)).expect("json");
    let names: Vec<&str> = filtered_doc
        .get("profiles")
        .and_then(Value::as_array)
        .expect("profiles")
        .iter()
        .filter_map(|profile| profile.get("client").and_then(Value::as_str))
        .collect();
    assert_eq!(names, vec!["codex"]);
}

#[test]
fn apply_preserves_comments_other_servers_and_is_idempotent() {
    let base = temporary("apply433");
    let root = project(&base.join("proj"), "ApplyProj");
    known_task(&root, "Apply sentinel");
    let profile = base.join("home/.claude.json");
    let fixture = "{\n  // personal servers below; do not delete\n  \"theme\": \"dark\",\n  /* block note */\n  \"mcpServers\": {\n    \"other-server\": {\n      \"command\": \"/bin/other\",\n      \"args\": [\"serve\"]\n    }\n  }\n}\n";
    write_text(&profile, fixture);
    let root_text = root.to_str().expect("utf8 root");
    let profile_text = profile.to_str().expect("utf8 profile");

    // Preview writes nothing and reports the hash to guard with.
    let preview = generate(
        &base,
        &[
            "--client",
            "claude",
            "--cwd",
            root_text,
            "--in-place",
            profile_text,
            "--preview",
        ],
    );
    assert!(
        preview.status.success(),
        "preview: {}",
        stderr_text(&preview)
    );
    let preview_out = stdout_text(&preview);
    assert!(
        preview_out.contains("action: apply"),
        "preview: {preview_out}"
    );
    let hash = preview_hash(&preview_out);
    assert_eq!(
        std::fs::read_to_string(&profile).expect("read fixture"),
        fixture,
        "preview must not write"
    );

    // Apply guarded by the previewed hash.
    let applied = generate(
        &base,
        &[
            "--client",
            "claude",
            "--cwd",
            root_text,
            "--in-place",
            profile_text,
            "--if-match-sha256",
            &hash,
        ],
    );
    assert!(applied.status.success(), "apply: {}", stderr_text(&applied));
    let after = std::fs::read_to_string(&profile).expect("read applied");
    assert!(
        after.contains("// personal servers below; do not delete"),
        "comment lost: {after}"
    );
    assert!(
        after.contains("/* block note */"),
        "block comment lost: {after}"
    );
    assert!(
        after.contains("\"theme\": \"dark\""),
        "other key lost: {after}"
    );
    assert!(
        after.contains("\"other-server\""),
        "other server lost: {after}"
    );
    assert!(after.contains("/bin/other"), "other command lost: {after}");
    assert_eq!(
        after.matches("\"hodei-boards\"").count(),
        1,
        "exactly one own entry: {after}"
    );

    // Repeating the apply is a no-op and never duplicates the entry.
    let again = generate(
        &base,
        &[
            "--client",
            "claude",
            "--cwd",
            root_text,
            "--in-place",
            profile_text,
        ],
    );
    assert!(again.status.success(), "re-apply: {}", stderr_text(&again));
    assert!(
        stderr_text(&again).contains("unchanged"),
        "re-apply must report unchanged: {}",
        stderr_text(&again)
    );
    assert_eq!(
        std::fs::read_to_string(&profile).expect("read again"),
        after
    );
}

#[test]
fn stale_hash_rejects_concurrent_change_without_writing() {
    let base = temporary("stale433");
    let root = project(&base.join("proj"), "StaleProj");
    let profile = base.join("home/settings.json");
    write_text(&profile, "{\n  \"mcpServers\": {}\n}\n");
    let root_text = root.to_str().expect("utf8 root");
    let profile_text = profile.to_str().expect("utf8 profile");

    let preview = generate(
        &base,
        &[
            "--client",
            "claude",
            "--cwd",
            root_text,
            "--in-place",
            profile_text,
            "--preview",
        ],
    );
    assert!(
        preview.status.success(),
        "preview: {}",
        stderr_text(&preview)
    );
    let stale_hash = preview_hash(&stdout_text(&preview));

    // A concurrent edit lands after the preview.
    let concurrent = "{\n  \"mcpServers\": {},\n  \"edited\": true\n}\n";
    write_text(&profile, concurrent);

    let rejected = generate(
        &base,
        &[
            "--client",
            "claude",
            "--cwd",
            root_text,
            "--in-place",
            profile_text,
            "--if-match-sha256",
            &stale_hash,
        ],
    );
    assert!(!rejected.status.success(), "stale apply must fail");
    assert!(
        stderr_text(&rejected).contains("changed since preview"),
        "rejection reason: {}",
        stderr_text(&rejected)
    );
    assert_eq!(
        std::fs::read_to_string(&profile).expect("read profile"),
        concurrent,
        "rejected apply must not write"
    );
}

#[test]
fn undo_removes_only_own_entry_and_is_idempotent() {
    let base = temporary("undo433");
    let root = project(&base.join("proj"), "UndoProj");
    let profile = base.join("home/mcp.json");
    write_text(
        &profile,
        "{\n  \"mcpServers\": {\n    \"other\": {\"command\": \"/bin/other\"}\n  }\n}\n",
    );
    let root_text = root.to_str().expect("utf8 root");
    let profile_text = profile.to_str().expect("utf8 profile");
    let common: [&str; 6] = [
        "--client",
        "cursor",
        "--cwd",
        root_text,
        "--in-place",
        profile_text,
    ];

    let mut with_undo: Vec<&str> = common.to_vec();
    with_undo.push("--undo");
    let applied = generate(&base, &common);
    assert!(applied.status.success(), "apply: {}", stderr_text(&applied));
    let undone = generate(&base, &with_undo);
    assert!(undone.status.success(), "undo: {}", stderr_text(&undone));
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&profile).expect("read"))
        .expect("valid json");
    let servers = after.get("mcpServers").expect("wrapper remains");
    assert!(servers.get("other").is_some(), "other server kept: {after}");
    assert!(
        servers.get("hodei-boards").is_none(),
        "own entry removed: {after}"
    );

    let again = generate(&base, &with_undo);
    assert!(
        again.status.success(),
        "second undo: {}",
        stderr_text(&again)
    );
    assert!(
        stderr_text(&again).contains("nothing to undo"),
        "second undo reports no-op: {}",
        stderr_text(&again)
    );
}

#[test]
fn apply_creates_wrapper_when_absent() {
    let base = temporary("wrap433");
    let root = project(&base.join("proj"), "WrapProj");
    let profile = base.join("home/claude.json");
    write_text(&profile, "{\"theme\": \"dark\"}\n");
    let root_text = root.to_str().expect("utf8 root");
    let profile_text = profile.to_str().expect("utf8 profile");

    let applied = generate(
        &base,
        &[
            "--client",
            "qwen",
            "--cwd",
            root_text,
            "--in-place",
            profile_text,
        ],
    );
    assert!(applied.status.success(), "apply: {}", stderr_text(&applied));
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&profile).expect("read"))
        .expect("valid json");
    assert_eq!(after.get("theme").and_then(Value::as_str), Some("dark"));
    assert!(
        after.pointer("/mcpServers/hodei-boards/command").is_some(),
        "wrapper created with entry: {after}"
    );
}

#[test]
fn vscode_wrapper_and_codex_toml_roundtrip() {
    let base = temporary("dialects433");
    let root = project(&base.join("proj"), "DialectProj");
    let root_text = root.to_str().expect("utf8 root");

    // VS Code: servers wrapper with explicit stdio type.
    let vscode_profile = base.join("home/Code/User/settings.json");
    write_text(
        &vscode_profile,
        "{\n  \"servers\": {\n    \"other\": {\"command\": \"/bin/other\"}\n  },\n  \"editor\": {\"fontSize\": 13}\n}\n",
    );
    let vscode_text = vscode_profile.to_str().expect("utf8 profile");
    let applied = generate(
        &base,
        &[
            "--client",
            "vscode",
            "--cwd",
            root_text,
            "--in-place",
            vscode_text,
        ],
    );
    assert!(
        applied.status.success(),
        "vscode apply: {}",
        stderr_text(&applied)
    );
    let after: Value =
        serde_json::from_str(&std::fs::read_to_string(&vscode_profile).expect("read"))
            .expect("valid json");
    assert_eq!(
        after
            .pointer("/servers/hodei-boards/type")
            .and_then(Value::as_str),
        Some("stdio")
    );
    assert!(
        after.get("servers").and_then(|s| s.get("other")).is_some(),
        "other kept"
    );
    assert_eq!(
        after.pointer("/editor/fontSize").and_then(Value::as_i64),
        Some(13)
    );
    let undone = generate(
        &base,
        &[
            "--client",
            "vscode",
            "--cwd",
            root_text,
            "--in-place",
            vscode_text,
            "--undo",
        ],
    );
    assert!(
        undone.status.success(),
        "vscode undo: {}",
        stderr_text(&undone)
    );
    let after_undo: Value =
        serde_json::from_str(&std::fs::read_to_string(&vscode_profile).expect("read"))
            .expect("valid json");
    assert!(
        after_undo.pointer("/servers/hodei-boards").is_none(),
        "vscode entry removed"
    );

    // Codex: generated snippet and in-place TOML table round-trip.
    let snippet = generate(&base, &["--client", "codex", "--cwd", root_text]);
    assert!(
        snippet.status.success(),
        "codex snippet: {}",
        stderr_text(&snippet)
    );
    let snippet_text = stdout_text(&snippet);
    assert!(
        snippet_text.contains("[mcp_servers.hodei-boards]"),
        "snippet: {snippet_text}"
    );
    assert!(
        snippet_text.contains("command = \""),
        "snippet command: {snippet_text}"
    );

    let codex_profile = base.join("home/.codex/config.toml");
    let fixture = "# personal codex config\nmodel = \"example\"\n\n[features]\nweb_search = true\n";
    write_text(&codex_profile, fixture);
    let codex_text = codex_profile.to_str().expect("utf8 codex profile");
    let applied = generate(
        &base,
        &[
            "--client",
            "codex",
            "--cwd",
            root_text,
            "--in-place",
            codex_text,
        ],
    );
    assert!(
        applied.status.success(),
        "codex apply: {}",
        stderr_text(&applied)
    );
    let after_toml = std::fs::read_to_string(&codex_profile).expect("read toml");
    assert!(
        after_toml.contains("# personal codex config"),
        "comment kept: {after_toml}"
    );
    assert!(
        after_toml.contains("[features]"),
        "other section kept: {after_toml}"
    );
    assert!(
        after_toml.contains("[mcp_servers.hodei-boards]"),
        "own section: {after_toml}"
    );
    assert!(
        after_toml.contains("args = ["),
        "args rendered: {after_toml}"
    );

    let again = generate(
        &base,
        &[
            "--client",
            "codex",
            "--cwd",
            root_text,
            "--in-place",
            codex_text,
        ],
    );
    assert!(
        again.status.success(),
        "codex re-apply: {}",
        stderr_text(&again)
    );
    assert!(
        stderr_text(&again).contains("unchanged"),
        "codex re-apply no-op"
    );
    assert_eq!(
        std::fs::read_to_string(&codex_profile).expect("read"),
        after_toml
    );

    let undone = generate(
        &base,
        &[
            "--client",
            "codex",
            "--cwd",
            root_text,
            "--in-place",
            codex_text,
            "--undo",
        ],
    );
    assert!(
        undone.status.success(),
        "codex undo: {}",
        stderr_text(&undone)
    );
    let after_undo_toml = std::fs::read_to_string(&codex_profile).expect("read toml");
    assert!(
        !after_undo_toml.contains("mcp_servers.hodei-boards"),
        "own section removed: {after_undo_toml}"
    );
    assert!(
        after_undo_toml.contains("[features]"),
        "other section kept after undo"
    );
    assert!(
        after_undo_toml.contains("# personal codex config"),
        "comment kept after undo"
    );
}

#[test]
fn applied_entry_spawns_stdio_initialize_tools_and_read() {
    let base = temporary("spawn433");
    let root = project(&base.join("proj"), "SpawnProj");
    known_task(&root, "Spawn sentinel");
    let profile = base.join("home/.claude.json");
    write_text(
        &profile,
        "{\n  \"mcpServers\": {\n    \"other\": {\"command\": \"/bin/other\"}\n  }\n}\n",
    );
    let root_text = root.to_str().expect("utf8 root");
    let profile_text = profile.to_str().expect("utf8 profile");
    let applied = generate(
        &base,
        &[
            "--client",
            "claude",
            "--cwd",
            root_text,
            "--in-place",
            profile_text,
        ],
    );
    assert!(applied.status.success(), "apply: {}", stderr_text(&applied));

    let document: Value = serde_json::from_str(&std::fs::read_to_string(&profile).expect("read"))
        .expect("valid json");
    let entry = server_entry(&document, "mcpServers", "hodei-boards");
    // Separate stdio from remote HTTP: a direct spawn, no URL, no
    // token or header anywhere in the applied entry.
    let args: Vec<&str> = entry
        .get("args")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    assert_eq!(&args[..2], &["mcp", "start"], "stdio spawn args: {args:?}");
    assert!(args.contains(&"--cwd"), "project pinned by args: {args:?}");
    for forbidden in ["token", "url", "headers", "httpUrl"] {
        assert!(
            entry.get(forbidden).is_none(),
            "entry carries {forbidden}: {entry}"
        );
    }
    let env_keys: Vec<&str> = entry
        .get("env")
        .and_then(Value::as_object)
        .map(|env| env.keys().map(String::as_str).collect())
        .unwrap_or_default();
    assert_eq!(
        env_keys,
        vec!["BACKLOG_CWD"],
        "only the pinning variable: {env_keys:?}"
    );

    let mut client = Client::spawn_from_entry(&entry);
    let init = client.initialize();
    let result = init.get("result").expect("initialize result");
    assert_eq!(
        result.get("protocolVersion").and_then(Value::as_str),
        Some("2025-06-18")
    );
    let tools = client.request("tools/list", json!({}));
    let tool_names: Vec<String> = tools
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|tool| tool.get("name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    assert!(
        tool_names.contains(&"task_list".to_string()),
        "tools: {tool_names:?}"
    );
    let list = client.call_tool("task_list", json!({}));
    let text = client.tool_text(&list);
    assert!(
        text.contains("Spawn sentinel"),
        "read through applied entry: {text}"
    );
    client.assert_stdout_is_protocol_only();
    client.close();
}

#[test]
fn in_place_refuses_project_paths_missing_files_and_bad_combos() {
    let base = temporary("refuse433");
    let root = project(&base.join("proj"), "RefuseProj");
    let inside = root.join("client-config.json");
    write_text(&inside, "{\"mcpServers\": {}}\n");
    let root_text = root.to_str().expect("utf8 root");

    let inside_text = inside.to_str().expect("utf8 inside");
    let refused = generate(
        &base,
        &[
            "--client",
            "claude",
            "--cwd",
            root_text,
            "--in-place",
            inside_text,
        ],
    );
    assert!(
        !refused.status.success(),
        "project-internal apply must fail"
    );
    assert!(
        stderr_text(&refused).contains("inside the project repository"),
        "reason: {}",
        stderr_text(&refused)
    );
    assert_eq!(
        std::fs::read_to_string(&inside).expect("read"),
        "{\"mcpServers\": {}}\n"
    );

    let missing = base.join("home/absent.json");
    let missing_text = missing.to_str().expect("utf8 missing");
    let refused_missing = generate(
        &base,
        &[
            "--client",
            "claude",
            "--cwd",
            root_text,
            "--in-place",
            missing_text,
        ],
    );
    assert!(!refused_missing.status.success());
    assert!(
        stderr_text(&refused_missing).contains("does not exist"),
        "reason: {}",
        stderr_text(&refused_missing)
    );

    let bad_combo = generate(&base, &["--preview"]);
    assert!(
        !bad_combo.status.success(),
        "preview without in-place must fail"
    );
    assert!(
        stderr_text(&bad_combo).contains("--in-place"),
        "reason: {}",
        stderr_text(&bad_combo)
    );
}
