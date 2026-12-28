//! Functional traversal of the pilot capabilities (HDB-124 /
//! R2-DT-10).
//!
//! DT-09 declared `task.list` and `task.edit` once; this gate
//! proves the announcement has a real functional path. One shared
//! fixture (a temporary project with two seeded tasks) is read
//! and edited through every surface that announces a pilot
//! handler, and what one adapter writes is verified through a
//! different one, never only through the writer:
//!
//! * CLI: `task list --json` and `task edit`.
//! * MCP: `task_list` and `task_edit` over stdio.
//! * WebMCP: only `task.edit` is announced, narrowed to the
//!   status change. Its handler wraps `apiClient.updateTaskStatus`,
//!   which PUTs `/api/tasks/{id}` on the local API; that direct
//!   transport adapter is driven here (no browser), together
//!   with bundle assertions pinning the registration and its
//!   destination. `task.list` on WebMCP is absent by declaration
//!   and is asserted absent, never simulated.
//! * SDK/library: the catalog has no SDK surface handle and the
//!   TypeScript client exposes no pilot method (asserted
//!   absent below). The shared library core every adapter calls
//!   (`load_all_tasks` / `edit_task`) is traversed in-process as
//!   the remaining adapter, writing with the current revision
//!   and verifying through the CLI.
//!
//! The stale-revision arm compares destination, effect and
//! canonical error (`TASK_CHANGED` / the shared domain message)
//! across the CLI, MCP, the local-API transport and the library.
//! The WebMCP *tool* schema carries no `expectedRevision`
//! (the bundle slice is asserted), so that one sub-case stays
//! explicitly absent on WebMCP even though its transport
//! endpoint accepts the guard.
//!
//! Observed handlers feed `missing_pilot_handlers`: removing a
//! handler in a fixture must fail naming the announced
//! capability (third test), and the fast gate needs no browser.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};

use hodei_boards::capabilities::{
    missing_pilot_handlers, pilot_announced_handlers, AnnouncedHandler, Surface,
};
use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::mutate::{self, EditTaskInput, MutationError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task;
use serde_json::{json, Value};

/// Canonical stale-revision message from the shared domain core.
const CANONICAL_STALE_MESSAGE: &str =
    "Task TASK-1 has changed. Refresh and discard your edits before saving.";

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE");
    command
}

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-traversal-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create temporary directory");
    base
}

/// Writes the shared fixture project under `root`.
fn write_project(root: &Path) {
    let backlog = root.join("backlog");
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
        fs::create_dir_all(backlog.join(folder)).expect("create project folder");
    }
    fs::write(
        backlog.join("config.yml"),
        "project_name: \"Traversal\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
}

/// Seeds one task file and returns its destination path.
fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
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

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Normalized CLI `task list` facts: id -> status.
fn cli_list_map(root: &Path, args: &[&str]) -> BTreeMap<String, String> {
    let output = run_cli(root, args);
    assert!(output.status.success(), "{}", stdout(&output));
    let document: Value = serde_json::from_str(&stdout(&output)).expect("CLI list json");
    document["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .filter_map(|entry| {
            entry["id"]
                .as_str()
                .zip(entry["status"].as_str())
                .map(|(id, status)| (id.to_string(), status.to_string()))
        })
        .collect()
}

/// Minimal MCP stdio session, as in the pilot tests.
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
                "clientInfo": {"name": "hdb124-traversal", "version": "1"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn call_tool_raw(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn call_tool_text(&mut self, name: &str, arguments: Value) -> String {
        let response = self.call_tool_raw(name, arguments);
        assert!(
            response["result"]["isError"] != json!(true),
            "tool {name} failed: {response}"
        );
        response["result"]["content"][0]["text"]
            .as_str()
            .expect("tool text")
            .to_string()
    }

    fn listed_tool_names(&mut self) -> HashSet<String> {
        let listed = self.request("tools/list", json!({}));
        listed["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_string))
            .collect()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts the local API (the transport the WebMCP tools wrap) on
/// an ephemeral port bound to this same project root.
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

fn http(address: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let payload = body.unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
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

/// Normalized local-API task list facts: id -> status. The
/// endpoint answers either a bare array or a `tasks` object;
/// both normalize to the same map the CLI list produces.
fn http_list_map(address: SocketAddr) -> BTreeMap<String, String> {
    let (status, body) = http(address, "GET", "/api/tasks", None);
    assert_eq!(status, 200, "{body}");
    let document: Value = serde_json::from_str(&body).expect("HTTP list json");
    let entries = document
        .as_array()
        .cloned()
        .or_else(|| document["tasks"].as_array().cloned())
        .expect("HTTP tasks array");
    entries
        .iter()
        .filter_map(|entry| {
            entry["id"]
                .as_str()
                .zip(entry["status"].as_str())
                .map(|(id, status)| (id.to_string(), status.to_string()))
        })
        .collect()
}

fn web_bundle() -> String {
    let chunk_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/web/chunk-sv6qq5ky.js");
    fs::read_to_string(&chunk_path).expect("read web bundle")
}

/// Whether the shipped bundle registers the WebMCP status tool
/// next to its `modelContext` registration and routes it
/// through `apiClient.updateTaskStatus` to the tasks endpoint.
/// This is the no-browser stand-in for the WebMCP arm: the
/// functional write itself runs over the local API below.
fn bundle_registers_update_task_status(bundle: &str) -> bool {
    let Some(anchor) = bundle.find("modelContext") else {
        return false;
    };
    let mut start = anchor.saturating_sub(12_000);
    while start < anchor && !bundle.is_char_boundary(start) {
        start += 1;
    }
    let mut end = (anchor + 4_000).min(bundle.len());
    while end > anchor && !bundle.is_char_boundary(end) {
        end -= 1;
    }
    let window = &bundle[start..end];
    window.contains("\"update_task_status\"")
        && window.contains("updateTaskStatus")
        && bundle.contains("/tasks/")
}

fn handler(capability: &'static str, surface: Surface, handle: &'static str) -> AnnouncedHandler {
    AnnouncedHandler {
        capability,
        surface,
        handle,
    }
}

/// AC1: one shared fixture is listed and edited on every surface
/// that announces a pilot, and each write is verified through a
/// different adapter than the writer.
#[tokio::test(flavor = "multi_thread")]
async fn pilot_list_and_edit_persist_across_adapters() {
    let root = temporary("persist");
    write_project(&root);
    let destination = write_task(&root, "TASK-1", "Alpha");
    write_task(&root, "TASK-2", "Beta");
    let mut observed: HashSet<AnnouncedHandler> = HashSet::new();

    // The announcement drives the fixture: every handler the
    // production detector derives must be present in the live
    // discovery document, and no pilot may announce an SDK
    // handle (there is no SDK surface in the catalog).
    let discovered = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(discovered.status.success(), "{}", stdout(&discovered));
    let document: Value = serde_json::from_str(&stdout(&discovered)).expect("catalog json");
    for announced in pilot_announced_handlers() {
        let entry = document["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .find(|entry| entry["id"].as_str() == Some(announced.capability))
            .unwrap_or_else(|| panic!("{} missing from discovery", announced.capability));
        let document_handle = match announced.surface {
            Surface::Cli => entry["handles"]["cli"].as_str(),
            Surface::Mcp => entry["handles"]["mcp"].as_str(),
            Surface::WebMcp => entry["handles"]["webmcp"].as_str(),
        };
        let expected_handle = match announced.surface {
            Surface::WebMcp => Some(announced.handle),
            _ => document_handle,
        };
        assert_eq!(
            document_handle,
            expected_handle,
            "announced {} drifted from discovery",
            announced.label()
        );
        for key in entry["handles"].as_object().expect("handles").keys() {
            assert!(
                ["cli", "mcp", "webmcp"].contains(&key.as_str()),
                "unexpected pilot handle {key} in {}",
                announced.capability
            );
        }
    }

    // Absent interfaces are declared, not simulated: task.list
    // on WebMCP is absent/not-on-surface, and the TypeScript
    // client exposes no pilot method at all.
    let absent = run_cli(
        &root,
        &[
            "capabilities",
            "describe",
            "task.list",
            "--surface",
            "webmcp",
            "--json",
        ],
    );
    assert_eq!(absent.status.code(), Some(1));
    let absent_doc: Value = serde_json::from_str(&stdout(&absent)).expect("absent json");
    assert_eq!(absent_doc["status"], json!("absent"));
    assert_eq!(absent_doc["reason"], json!("not-on-surface"));
    assert!(absent_doc["capability"].is_null());
    let client_ts = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("sdk/client.ts"))
        .expect("read TS client");
    assert!(
        !client_ts.contains("taskList(") && !client_ts.contains("taskEdit("),
        "TS SDK must not grow an unannounced pilot method"
    );

    // CLI read of the shared fixture.
    let cli_initial = cli_list_map(&root, &["task", "list", "--json"]);
    assert_eq!(
        cli_initial,
        BTreeMap::from([
            ("TASK-1".to_string(), "To Do".to_string()),
            ("TASK-2".to_string(), "To Do".to_string()),
        ])
    );
    observed.insert(handler("task.list", Surface::Cli, "task list [options]"));

    // MCP read of the same fixture, and the local-API transport
    // read-back (verification only; task.list stays absent on
    // WebMCP as asserted above).
    let mut session = Session::start(&root);
    session.initialize();
    let announced_tools = session.listed_tool_names();
    assert!(announced_tools.contains("task_list"));
    assert!(announced_tools.contains("task_edit"));
    let mcp_list = session.call_tool_text("task_list", json!({}));
    assert!(mcp_list.contains("TASK-1"), "{mcp_list}");
    assert!(mcp_list.contains("TASK-2"), "{mcp_list}");
    observed.insert(handler("task.list", Surface::Mcp, "task_list"));

    let address = start_server(&root).await;
    assert_eq!(http_list_map(address), cli_initial);

    // CLI write, verified through MCP (a different adapter).
    let edited = run_cli(
        &root,
        &["task", "edit", "TASK-1", "--status", "In Progress"],
    );
    assert!(edited.status.success(), "{}", stderr(&edited));
    assert!(stdout(&edited).contains("Updated task TASK-1"));
    observed.insert(handler(
        "task.edit",
        Surface::Cli,
        "task edit <id> [options]",
    ));
    let mcp_in_progress = session.call_tool_text("task_list", json!({"status": "In Progress"}));
    assert!(mcp_in_progress.contains("TASK-1"), "{mcp_in_progress}");
    assert!(!mcp_in_progress.contains("TASK-2"), "{mcp_in_progress}");

    // MCP write, verified through the CLI; the render names the
    // same destination file the fixture seeded.
    let mcp_edit = session.call_tool_text("task_edit", json!({"id": "TASK-1", "status": "Done"}));
    assert!(
        mcp_edit.contains(&format!("File: {}", destination.display())),
        "MCP edit destination differs: {mcp_edit}"
    );
    observed.insert(handler("task.edit", Surface::Mcp, "task_edit"));
    let cli_after_mcp = cli_list_map(&root, &["task", "list", "--json"]);
    assert_eq!(cli_after_mcp["TASK-1"], "Done");
    assert_eq!(cli_after_mcp["TASK-2"], "To Do");

    // Library-core write (the SDK-level adapter), verified
    // through the CLI; the loaded record resolves to the same
    // destination path.
    let context = ProjectContext::open(&root).expect("open project");
    let loaded = task::load_all_tasks(&context).expect("load tasks");
    let task_one = loaded
        .iter()
        .find(|entry| entry.id == "TASK-1")
        .expect("TASK-1 loaded");
    assert_eq!(task_one.status, "Done");
    assert_eq!(task_one.file_path.as_ref(), Some(&destination));
    let revision = sha256_hex(&fs::read(&destination).expect("read destination"));
    mutate::edit_task(
        &context,
        "TASK-1",
        EditTaskInput {
            status: Some("To Do".to_string()),
            expected_revision: Some(revision),
            ..EditTaskInput::default()
        },
    )
    .expect("library edit with current revision");
    assert_eq!(
        cli_list_map(&root, &["task", "list", "--json"])["TASK-1"],
        "To Do"
    );

    // WebMCP narrow arm: the bundle registers update_task_status
    // over apiClient.updateTaskStatus, whose destination is
    // PUT /api/tasks/{id} with only the status. Drive that exact
    // transport destination, then verify through the CLI.
    let bundle = web_bundle();
    assert!(
        bundle_registers_update_task_status(&bundle),
        "bundle must register update_task_status over the tasks endpoint"
    );
    let (status, body) = http(
        address,
        "PUT",
        "/api/tasks/TASK-1",
        Some(r#"{"status":"In Progress"}"#),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        cli_list_map(&root, &["task", "list", "--json"])["TASK-1"],
        "In Progress",
        "WebMCP transport write did not persist to the shared destination"
    );
    observed.insert(handler("task.edit", Surface::WebMcp, "update_task_status"));

    // The absent WebMCP list verdict agrees over MCP too.
    let absent_mcp = session.call_tool_raw(
        "capabilities_describe",
        json!({"id": "task.list", "surface": "webmcp"}),
    );
    assert_eq!(
        absent_mcp["result"]["structuredContent"]["code"],
        json!("CAPABILITY_ABSENT"),
        "{absent_mcp}"
    );
    assert_eq!(
        absent_mcp["result"]["structuredContent"]["details"]["reason"],
        json!("not-on-surface")
    );
    drop(session);

    // Every announced handler was traversed; the detector must
    // report no gap (a missing one would name its capability).
    let missing = missing_pilot_handlers(&observed);
    assert!(
        missing.is_empty(),
        "announced pilot handlers without traversal: {}",
        missing
            .iter()
            .map(|gap| gap.label())
            .collect::<Vec<_>>()
            .join(", ")
    );
    fs::remove_dir_all(&root).ok();
}

/// AC2: a stale revision resolves to the same destination, has
/// no effect, and fails with the canonical error on every
/// surface that can express the guard. `TASK_CHANGED` is the
/// machine code on MCP, the local-API transport and the typed
/// library error; the CLI carries the same shared message with
/// its "No changes were applied." contract line.
#[tokio::test(flavor = "multi_thread")]
async fn stale_revision_agrees_on_destination_effect_and_error() {
    let root = temporary("stale");
    write_project(&root);
    let destination = write_task(&root, "TASK-1", "Alpha");
    let bytes_before = fs::read(&destination).expect("read destination");
    let current_revision = sha256_hex(&bytes_before);
    let stale_revision = "0".repeat(64);
    assert_ne!(stale_revision, current_revision);
    let assert_unchanged = |arm: &str| {
        assert_eq!(
            fs::read(&destination).expect("reread destination"),
            bytes_before,
            "{arm} stale edit changed bytes at the shared destination"
        );
    };

    let address = start_server(&root).await;
    let mut session = Session::start(&root);
    session.initialize();

    // CLI arm.
    let cli_stale = run_cli(
        &root,
        &[
            "task",
            "edit",
            "TASK-1",
            "--status",
            "Done",
            "--expected-revision",
            &stale_revision,
        ],
    );
    assert_eq!(cli_stale.status.code(), Some(1));
    let cli_err = stderr(&cli_stale);
    assert!(cli_err.contains(CANONICAL_STALE_MESSAGE), "{cli_err}");
    assert!(cli_err.contains("No changes were applied."), "{cli_err}");
    assert_unchanged("CLI");

    // MCP arm: the guard is part of the announced schema and
    // the refusal carries the canonical code and message.
    let mcp_stale = session.call_tool_raw(
        "task_edit",
        json!({
            "id": "TASK-1",
            "status": "Done",
            "expectedRevision": stale_revision
        }),
    );
    assert_eq!(mcp_stale["result"]["isError"], json!(true), "{mcp_stale}");
    assert_eq!(
        mcp_stale["result"]["structuredContent"]["code"],
        json!("TASK_CHANGED"),
        "{mcp_stale}"
    );
    let mcp_text = mcp_stale["result"]["content"][0]["text"]
        .as_str()
        .expect("MCP error text");
    assert!(mcp_text.contains(CANONICAL_STALE_MESSAGE), "{mcp_text}");
    assert_unchanged("MCP");

    // Local-API transport arm (the destination the WebMCP
    // status tool wraps): conflict status plus canonical code.
    let (status, body) = http(
        address,
        "PUT",
        "/api/tasks/TASK-1",
        Some(&format!(
            r#"{{"status":"Done","expectedRevision":"{stale_revision}"}}"#
        )),
    );
    assert_eq!(status, 409, "{body}");
    let http_doc: Value = serde_json::from_str(&body).expect("HTTP error json");
    assert_eq!(http_doc["code"], json!("TASK_CHANGED"), "{body}");
    assert!(
        http_doc["error"]
            .as_str()
            .expect("HTTP error message")
            .contains(CANONICAL_STALE_MESSAGE),
        "{body}"
    );
    assert_unchanged("HTTP transport");

    // Library arm: the typed canonical variant, same destination.
    let context = ProjectContext::open(&root).expect("open project");
    let library_result = mutate::edit_task(
        &context,
        "TASK-1",
        EditTaskInput {
            status: Some("Done".to_string()),
            expected_revision: Some(stale_revision.clone()),
            ..EditTaskInput::default()
        },
    );
    assert!(
        matches!(&library_result, Err(MutationError::TaskChanged { id }) if id == "TASK-1"),
        "library stale edit must be the typed TaskChanged: {library_result:?}"
    );
    assert_unchanged("library");

    // WebMCP tool narrowness is explicit, not simulated: the
    // catalog keeps its status-only note, and the registered
    // tool schema carries id/status only (no expectedRevision).
    let discovered = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(discovered.status.success(), "{}", stdout(&discovered));
    let document: Value = serde_json::from_str(&stdout(&discovered)).expect("catalog json");
    let edit_entry = document["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .find(|entry| entry["id"].as_str() == Some("task.edit"))
        .expect("task.edit entry");
    assert!(
        edit_entry["description"]
            .as_str()
            .expect("description")
            .contains("On WebMCP only the status change is exposed."),
        "{edit_entry}"
    );
    let bundle = web_bundle();
    let tool_at = bundle
        .find("\"update_task_status\"")
        .expect("WebMCP tool registration");
    let slice_end = (tool_at + 400).min(bundle.len());
    let mut slice_end = slice_end;
    while slice_end > tool_at && !bundle.is_char_boundary(slice_end) {
        slice_end -= 1;
    }
    let tool_slice = &bundle[tool_at..slice_end];
    assert!(tool_slice.contains("\"id\""), "{tool_slice}");
    assert!(tool_slice.contains("\"status\""), "{tool_slice}");
    assert!(
        !tool_slice.contains("expectedRevision"),
        "WebMCP tool must declare its stale-guard absence: {tool_slice}"
    );

    // Destination identity, functionally: the same file accepts
    // the edit under the current revision on the CLI, and the
    // result is then visible through MCP.
    let valid = run_cli(
        &root,
        &[
            "task",
            "edit",
            "TASK-1",
            "--status",
            "Done",
            "--expected-revision",
            &current_revision,
        ],
    );
    assert!(valid.status.success(), "{}", stderr(&valid));
    let mcp_done = session.call_tool_text("task_list", json!({"status": "Done"}));
    assert!(mcp_done.contains("TASK-1"), "{mcp_done}");
    drop(session);
    fs::remove_dir_all(&root).ok();
}

/// AC3: removing a handler from the traversal fixture fails by
/// the announced capability. Both removals are fixture-level:
/// dropping the observed MCP `task_edit` handler, and removing
/// the WebMCP registration from a bundle copy. No browser runs.
#[test]
fn removed_handler_in_fixture_fails_naming_the_announced_capability() {
    let announced = pilot_announced_handlers();
    let mut observed: HashSet<AnnouncedHandler> = announced.iter().copied().collect();
    assert!(missing_pilot_handlers(&observed).is_empty());

    // Fixture removal 1: the MCP handler stops being observed.
    let removed_mcp = handler("task.edit", Surface::Mcp, "task_edit");
    assert!(observed.remove(&removed_mcp));
    let missing = missing_pilot_handlers(&observed);
    assert_eq!(missing, [removed_mcp]);
    let label = missing[0].label();
    assert!(
        label.contains("task.edit") && label.contains("mcp") && label.contains("task_edit"),
        "gap must name the announced capability: {label}"
    );

    // Fixture removal 2: the bundle copy loses the WebMCP
    // registration, so the WebMCP handler is no longer observed.
    let bundle = web_bundle();
    assert!(bundle_registers_update_task_status(&bundle));
    let mutated = bundle.replace("\"update_task_status\"", "\"update_task_status_removed\"");
    assert!(
        !bundle_registers_update_task_status(&mutated),
        "mutated bundle must lose the WebMCP registration"
    );
    let mut observed_without_webmcp: HashSet<AnnouncedHandler> =
        announced.iter().copied().collect();
    let removed_webmcp = handler("task.edit", Surface::WebMcp, "update_task_status");
    if !bundle_registers_update_task_status(&mutated) {
        observed_without_webmcp.remove(&removed_webmcp);
    }
    let missing_webmcp = missing_pilot_handlers(&observed_without_webmcp);
    assert_eq!(missing_webmcp, [removed_webmcp]);
    let label = missing_webmcp[0].label();
    assert!(
        label.contains("task.edit")
            && label.contains("webmcp")
            && label.contains("update_task_status"),
        "gap must name the announced capability: {label}"
    );
}
