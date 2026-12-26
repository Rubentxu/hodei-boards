//! Cross-surface parity tests for real reads (HDB-89 / DIST-API1,
//! criterion 2).
//!
//! Two reads run on the CLI, on MCP and on the WebMCP transport (the
//! local API the browser client's `apiClient` calls, which is what
//! the shipped WebMCP tools wrap): a search and a task view. Each
//! read must land on the same destination (the same project file)
//! and produce the same normalized result: the view triple
//! (id, title, status) plus the destination path, and the search
//! hit set. Surface envelopes differ (CLI JSON, MCP plain text from
//! the shared renderer, HTTP JSON); the normalized facts must not.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};

use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::{json, Value};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE");
    command
}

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
        "project_name: \"Parity\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    directory.to_path_buf()
}

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-capparity-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create temporary directory");
    base
}

fn run_cli(project: &Path, args: &[&str]) -> Output {
    binary()
        .current_dir(project)
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Minimal MCP stdio session, as in the other surface tests.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Session {
    fn start(cwd: &Path) -> Self {
        let mut command = binary();
        command
            .arg("mcp")
            .arg("start")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().expect("spawn the MCP server");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            lines,
            next_id: 0,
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
        self.next_id += 1;
        let id = self.next_id;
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
                    self.send(&json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {"roots": []}
                    }));
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }

    fn initialize(&mut self) {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb89-parity", "version": "1"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        assert!(
            response["result"]["isError"] != json!(true),
            "tool {name} failed: {response}"
        );
        response
    }

    fn tool_text(&mut self, name: &str, arguments: Value) -> String {
        let response = self.call_tool(name, arguments);
        response["result"]["content"][0]["text"]
            .as_str()
            .expect("tool text")
            .to_string()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start_server(root: &Path) -> SocketAddr {
    let project = ProjectContext::open(root).expect("project");
    let state = LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router(state)).await;
    });
    address
}

fn http_get(address: SocketAddr, path: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .unwrap_or((response.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, body.to_string())
}

/// The WebMCP surface is the shipped browser bundle registering its
/// tools over `navigator.modelContext`; its `search_tasks` handler
/// calls the same `apiClient.search` this test drives over HTTP.
fn assert_webmcp_search_destination() {
    let chunk_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/web/chunk-sv6qq5ky.js");
    let chunk = std::fs::read_to_string(&chunk_path).expect("read web bundle");
    let anchor = chunk.find("modelContext").expect("WebMCP registration");
    let mut start = anchor.saturating_sub(12_000);
    while start < anchor && !chunk.is_char_boundary(start) {
        start += 1;
    }
    let window = &chunk[start..anchor];
    assert!(
        window.contains("\"search_tasks\""),
        "bundle registers search_tasks"
    );
    assert!(
        window.contains("\"create_task\""),
        "bundle registers create_task"
    );
    assert!(
        window.contains("\"update_task_status\""),
        "bundle registers update_task_status"
    );
    // The apiClient search destination the WebMCP tool wraps.
    assert!(
        chunk.contains("/search"),
        "apiClient search destination present"
    );
    assert!(
        chunk.contains("/task/"),
        "apiClient fetchTask destination present"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_reads_agree_across_cli_mcp_and_webmcp_transport() {
    let root = project(&temporary("parity"));
    let created = run_cli(
        &root,
        &[
            "task",
            "create",
            "Alpha parity task",
            "--description",
            "needlexyz body",
        ],
    );
    assert!(created.status.success(), "{}", stdout(&created));
    let created = run_cli(
        &root,
        &[
            "task",
            "create",
            "Beta other task",
            "--description",
            "unrelated body",
        ],
    );
    assert!(created.status.success(), "{}", stdout(&created));

    assert_webmcp_search_destination();
    let address = start_server(&root).await;
    let mut session = Session::start(&root);
    session.initialize();

    // --- Read 1: search for the needle term -------------------------
    let cli_search = run_cli(&root, &["search", "needlexyz", "--json"]);
    assert!(cli_search.status.success(), "{}", stdout(&cli_search));
    let cli_document: Value = serde_json::from_str(&stdout(&cli_search)).expect("cli search json");
    let cli_ids: BTreeSet<String> = cli_document["results"]
        .as_array()
        .expect("results")
        .iter()
        .filter(|result| result["type"] == json!("task"))
        .filter_map(|result| result["data"]["id"].as_str().map(str::to_string))
        .collect();
    assert_eq!(cli_ids, BTreeSet::from(["TASK-1".to_string()]));

    let mcp_text = session.tool_text("task_search", json!({"query": "needlexyz"}));
    assert!(mcp_text.contains("TASK-1"), "MCP search text: {mcp_text}");
    assert!(mcp_text.contains("Alpha parity task"), "{mcp_text}");
    assert!(
        !mcp_text.contains("TASK-2"),
        "MCP search leaked: {mcp_text}"
    );

    // The exact destination apiClient.search builds for WebMCP:
    // GET /api/search?query=...
    let (status, body) = http_get(address, "/api/search?query=needlexyz");
    assert_eq!(status, 200, "{body}");
    let http_document: Value = serde_json::from_str(&body).expect("http search json");
    let http_ids: BTreeSet<String> = http_document
        .as_array()
        .expect("search array")
        .iter()
        .filter(|result| result["type"] == json!("task"))
        .filter_map(|result| result["task"]["id"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        http_ids, cli_ids,
        "WebMCP transport search diverged from CLI"
    );

    // --- Read 2: view TASK-1 ---------------------------------------
    let cli_view = run_cli(&root, &["task", "view", "TASK-1", "--json"]);
    assert!(cli_view.status.success(), "{}", stdout(&cli_view));
    let cli_view_doc: Value = serde_json::from_str(&stdout(&cli_view)).expect("cli view json");
    let cli_task = &cli_view_doc["task"];
    let normalized_cli = (
        cli_task["id"].as_str().expect("id").to_string(),
        cli_task["title"].as_str().expect("title").to_string(),
        cli_task["status"].as_str().expect("status").to_string(),
    );
    let destination = cli_task["path"]
        .as_str()
        .expect("destination path")
        .to_string();
    assert_eq!(
        normalized_cli,
        (
            "TASK-1".to_string(),
            "Alpha parity task".to_string(),
            "To Do".to_string()
        )
    );

    let mcp_view_text = session.tool_text("task_view", json!({"id": "TASK-1"}));
    assert!(
        mcp_view_text.contains(&format!("Task {} - {}", normalized_cli.0, normalized_cli.1)),
        "MCP view header: {mcp_view_text}"
    );
    assert!(
        mcp_view_text.contains(&normalized_cli.2),
        "MCP view status: {mcp_view_text}"
    );
    // Same destination: the MCP plain rendering names the absolute
    // file the CLI JSON path resolves to inside this project.
    let absolute_destination = root.join(&destination);
    assert!(
        mcp_view_text.contains(&absolute_destination.display().to_string()),
        "MCP view destination differs: {mcp_view_text}"
    );

    // The exact destination apiClient.fetchTask builds:
    // GET /api/task/{id} on the server bound to this same project.
    let (status, body) = http_get(address, "/api/task/TASK-1");
    assert_eq!(status, 200, "{body}");
    let http_task: Value = serde_json::from_str(&body).expect("http task json");
    let normalized_http = (
        http_task["id"].as_str().expect("id").to_string(),
        http_task["title"].as_str().expect("title").to_string(),
        http_task["status"].as_str().expect("status").to_string(),
    );
    assert_eq!(
        normalized_http, normalized_cli,
        "WebMCP transport view diverged from CLI"
    );

    // The destination file really is the one CLI created.
    assert!(
        absolute_destination.is_file(),
        "destination missing: {absolute_destination:?}"
    );
    let on_disk = std::fs::read_to_string(&absolute_destination).expect("read destination");
    assert!(on_disk.contains("Alpha parity task"), "{on_disk}");

    drop(session);
    std::fs::remove_dir_all(&root).ok();
}
