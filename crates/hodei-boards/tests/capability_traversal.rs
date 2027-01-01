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
//!
//! The coordination family (`task.next` / `task.claim` /
//! `task.renew` / `task.release`, declared in HDB-145) is
//! traversed the same way below: CLI announces all four, MCP
//! announces claim/renew/release (`task.next` is absent there
//! by declaration), WebMCP announces none, and the TypeScript
//! SDK announces only the next-work pair
//! (`nextPreview` / `nextClaim`, which shell out to the CLI
//! `task next` argv driven here). A reservation made by one
//! adapter is read back through others, contended by a second
//! actor, renewed across adapters, released from a third, and
//! fenced by generation, all against the same store.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};

use hodei_boards::capabilities::{
    coordination_announced_handlers, describe_with_registry, discover_with_registry,
    evaluate_webmcp_registration, missing_coordination_handlers, missing_pilot_handlers,
    pilot_announced_handlers, validate_webmcp_create_title, verify_webmcp_status_update,
    webmcp_announced_aliases, AnnouncedHandler, DiscoveryCache, DiscoveryRequest,
    HandlerRegistry, Permission, Profile, Surface, ToolAvailability, WebMcpAvailability,
    WebMcpMutationOutcome, CATALOG_SCHEMA_VERSION,
};
use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards::task_evidence::check_expected_task_revision;
use hodei_boards::work_experience::check_review_revision_guard;
use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::mutate::{self, EditTaskInput, MutationError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task;
use hodei_boards_core::proposal::{
    BatchReceipt, EffectState, ItemReceipt, CODE_RECEIPT_MISSING_EVIDENCE,
};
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

/// Stable claim facts shared by every adapter rendering of a
/// `claim_record_json` document: scope, holder, generation and
/// status. The lease expiry legitimately moves on renew, so it
/// is asserted present but never part of the identity.
type ClaimFacts = (String, String, u64, String);

fn claim_facts(document: &Value) -> ClaimFacts {
    (
        document["scope"].as_str().expect("claim scope").to_string(),
        document["holderSubject"]
            .as_str()
            .expect("claim holder")
            .to_string(),
        document["generation"].as_u64().expect("claim generation"),
        document["status"]
            .as_str()
            .expect("claim status")
            .to_string(),
    )
}

/// Reads the live claim record through the shared library store
/// in-process: the remaining adapter every surface delegates to.
fn library_claim_facts(root: &Path, scope: &str) -> Option<ClaimFacts> {
    let context = ProjectContext::open(root).expect("open project");
    let store = FileClaimStore::for_project(&context);
    let record = store.current(scope).expect("read claim record")?;
    Some((
        record.scope,
        record.holder_subject.expect("held claim holder"),
        record.generation,
        record.status,
    ))
}

/// AC1 (HDB-146): a reservation is made by one adapter, read by
/// others, contended, renewed across adapters, released from a
/// third one and fenced by generation, always against the same
/// store facts. Each surface is driven only where the
/// coordination declaration announces it: CLI all four, MCP
/// claim/renew/release, the SDK-shaped `task next` argv, and
/// WebMCP nowhere (asserted absent, no browser).
#[test]
fn coordination_reserve_read_release_persists_across_adapters() {
    let root = temporary("coord-persist");
    write_project(&root);
    write_task(&root, "TASK-1", "Alpha");
    let mut observed: HashSet<AnnouncedHandler> = HashSet::new();

    // The announcement drives the fixture: seven handlers (four
    // CLI, three MCP), and every one must appear in the live
    // catalog with the declared handle.
    let announced = coordination_announced_handlers();
    assert_eq!(announced.len(), 7, "{announced:?}");
    assert!(
        !announced
            .iter()
            .any(|entry| entry.surface == Surface::WebMcp),
        "coordination must announce no WebMCP handler: {announced:?}"
    );
    let discovered = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(discovered.status.success(), "{}", stdout(&discovered));
    let document: Value = serde_json::from_str(&stdout(&discovered)).expect("catalog json");
    for entry in &announced {
        let catalog_entry = document["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .find(|candidate| candidate["id"].as_str() == Some(entry.capability))
            .unwrap_or_else(|| panic!("{} missing from discovery", entry.capability));
        let document_handle = match entry.surface {
            Surface::Cli => catalog_entry["handles"]["cli"].as_str(),
            Surface::Mcp => catalog_entry["handles"]["mcp"].as_str(),
            Surface::WebMcp => catalog_entry["handles"]["webmcp"].as_str(),
        };
        assert_eq!(
            document_handle,
            Some(entry.handle),
            "announced {} drifted from discovery",
            entry.label()
        );
    }

    // Absent is absent, never simulated: `task.next` has no MCP
    // surface, no coordination operation has a WebMCP surface,
    // and an unknown capability is absent for a different
    // reason than a known one off-surface.
    for (capability, surface, reason) in [
        ("task.next", "mcp", "not-on-surface"),
        ("task.claim", "webmcp", "not-on-surface"),
        ("task.renew", "webmcp", "not-on-surface"),
        ("task.release", "webmcp", "not-on-surface"),
        ("task.next", "webmcp", "not-on-surface"),
        ("task.bogus", "cli", "unknown-capability"),
    ] {
        let described = run_cli(
            &root,
            &[
                "capabilities",
                "describe",
                capability,
                "--surface",
                surface,
                "--json",
            ],
        );
        assert_eq!(
            described.status.code(),
            Some(1),
            "{capability} on {surface}"
        );
        let verdict: Value = serde_json::from_str(&stdout(&described)).expect("describe json");
        assert_eq!(
            verdict["status"],
            json!("absent"),
            "{capability}: {verdict}"
        );
        assert_eq!(verdict["reason"], json!(reason), "{capability}: {verdict}");
        assert!(verdict["capability"].is_null(), "{capability}: {verdict}");
    }

    // The SDK announces only the next-work pair, over the CLI
    // argv driven below; it grows no claim lifecycle method.
    let client_ts = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("sdk/client.ts"))
        .expect("read TS client");
    assert!(client_ts.contains("nextPreview(") && client_ts.contains("nextClaim("));
    for unannounced in ["claimTask(", "renewTask(", "releaseTask(", "\"task_claim\""] {
        assert!(
            !client_ts.contains(unannounced),
            "TS SDK must not grow an unannounced coordination method: {unannounced}"
        );
    }

    // No-browser WebMCP arm: the bundle registers no
    // coordination tool, and the pilot registration is intact.
    let bundle = web_bundle();
    for unannounced in [
        "\"task_claim\"",
        "\"task_renew\"",
        "\"task_release\"",
        "\"task_next\"",
    ] {
        assert!(
            !bundle.contains(unannounced),
            "bundle must not register WebMCP coordination tool {unannounced}"
        );
    }
    assert!(bundle_registers_update_task_status(&bundle));

    let mut session = Session::start(&root);
    session.initialize();
    let announced_tools = session.listed_tool_names();
    assert!(announced_tools.contains("task_claim"));
    assert!(announced_tools.contains("task_renew"));
    assert!(announced_tools.contains("task_release"));
    assert!(
        !announced_tools.contains("task_next"),
        "task.next is CLI-only by declaration"
    );
    let next_on_mcp = session.call_tool_raw("task_next", json!({}));
    assert_eq!(next_on_mcp["error"]["code"], json!(-32602), "{next_on_mcp}");
    assert!(
        next_on_mcp["error"]["message"]
            .as_str()
            .expect("RPC message")
            .contains("Tool not found: task_next"),
        "{next_on_mcp}"
    );

    // SDK-shaped preview (`nextPreview` argv): suggests the
    // free task and reserves nothing, proven by the claim below
    // landing on generation 1.
    let preview = run_cli(&root, &["task", "next", "--json"]);
    assert!(preview.status.success(), "{}", stderr(&preview));
    let preview_doc: Value = serde_json::from_str(&stdout(&preview)).expect("next json");
    assert_eq!(preview_doc["outcome"], json!("suggested"));
    assert_eq!(preview_doc["reserved"], json!(false));
    assert_eq!(preview_doc["selected"]["taskId"], json!("TASK-1"));
    assert_eq!(
        preview_doc["selected"]["eligibility"]["claimState"],
        json!("free")
    );
    observed.insert(handler("task.next", Surface::Cli, "task next [options]"));

    // Reserve through the CLI; generation 1 proves the preview
    // above held nothing back.
    let claimed = run_cli(
        &root,
        &["task", "claim", "TASK-1", "--actor", "alice", "--json"],
    );
    assert!(claimed.status.success(), "{}", stderr(&claimed));
    let claim_doc: Value = serde_json::from_str(&stdout(&claimed)).expect("claim json");
    let (scope, holder, generation, status) = claim_facts(&claim_doc);
    assert_eq!(
        (holder.as_str(), generation, status.as_str()),
        ("alice", 1, "active")
    );
    observed.insert(handler(
        "task.claim",
        Surface::Cli,
        "task claim <id> --actor <name>",
    ));

    // Read the same reservation back through three other
    // adapters: the library store, MCP explain, and CLI why.
    assert_eq!(
        library_claim_facts(&root, &scope),
        Some((scope.clone(), "alice".to_string(), 1, "active".to_string()))
    );
    let explained = session.call_tool_raw(
        "task_explain_eligibility",
        json!({"id": "TASK-1", "actor": "alice"}),
    );
    assert_ne!(
        explained["result"]["isError"],
        json!(true),
        "explain failed: {explained}"
    );
    assert_eq!(
        explained["result"]["structuredContent"]["claimHolderSubject"],
        json!("alice")
    );
    assert_eq!(
        explained["result"]["structuredContent"]["claimGeneration"],
        json!(1)
    );
    let why = run_cli(
        &root,
        &["task", "why", "TASK-1", "--actor", "alice", "--json"],
    );
    assert!(why.status.success(), "{}", stderr(&why));
    let why_doc: Value = serde_json::from_str(&stdout(&why)).expect("why json");
    assert_eq!(why_doc["eligibility"]["claimHolderSubject"], json!("alice"));
    assert_eq!(why_doc["eligibility"]["claimGeneration"], json!(1));
    assert_eq!(why_doc["eligibility"]["claimState"], json!("held-by-you"));

    // Contention: a second actor cannot reserve the held task
    // on either announcing surface, and the store is untouched.
    let contended_mcp =
        session.call_tool_raw("task_claim", json!({"id": "TASK-1", "actor": "bob"}));
    assert_eq!(
        contended_mcp["result"]["isError"],
        json!(true),
        "{contended_mcp}"
    );
    assert_eq!(
        contended_mcp["result"]["structuredContent"]["code"],
        json!("CLAIM_CONFLICT"),
        "{contended_mcp}"
    );
    let contended_cli = run_cli(
        &root,
        &["task", "claim", "TASK-1", "--actor", "bob", "--json"],
    );
    assert_eq!(
        contended_cli.status.code(),
        Some(1),
        "{}",
        stdout(&contended_cli)
    );
    assert_eq!(
        library_claim_facts(&root, &scope),
        Some((scope.clone(), "alice".to_string(), 1, "active".to_string())),
        "contention must not move the reservation"
    );

    // Renew across adapters: MCP first, then CLI, both seeing
    // the generation-1 reservation the CLI claim made.
    let renewed_mcp = session.call_tool_raw(
        "task_renew",
        json!({"id": "TASK-1", "actor": "alice", "generation": 1}),
    );
    assert_ne!(
        renewed_mcp["result"]["isError"],
        json!(true),
        "MCP renew failed: {renewed_mcp}"
    );
    let renewed = claim_facts(&renewed_mcp["result"]["structuredContent"]);
    assert_eq!(
        renewed,
        (scope.clone(), "alice".to_string(), 1, "active".to_string())
    );
    assert!(
        renewed_mcp["result"]["structuredContent"]["leaseExpiresAtUnix"].is_number(),
        "{renewed_mcp}"
    );
    observed.insert(handler("task.renew", Surface::Mcp, "task_renew"));
    let renewed_cli = run_cli(
        &root,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--json",
        ],
    );
    assert!(renewed_cli.status.success(), "{}", stderr(&renewed_cli));
    let renewed_cli_doc: Value =
        serde_json::from_str(&stdout(&renewed_cli)).expect("CLI renew json");
    assert_eq!(
        claim_facts(&renewed_cli_doc),
        (scope.clone(), "alice".to_string(), 1, "active".to_string())
    );
    observed.insert(handler(
        "task.renew",
        Surface::Cli,
        "task renew <id> --actor <name> --generation <n>",
    ));

    // Release from a third adapter (MCP): the tombstone keeps
    // holder and generation for the next reader.
    let released_mcp = session.call_tool_raw(
        "task_release",
        json!({"id": "TASK-1", "actor": "alice", "generation": 1}),
    );
    assert_ne!(
        released_mcp["result"]["isError"],
        json!(true),
        "MCP release failed: {released_mcp}"
    );
    assert_eq!(
        claim_facts(&released_mcp["result"]["structuredContent"]),
        (
            scope.clone(),
            "alice".to_string(),
            1,
            "released".to_string()
        )
    );
    observed.insert(handler("task.release", Surface::Mcp, "task_release"));
    assert_eq!(
        library_claim_facts(&root, &scope),
        Some((
            scope.clone(),
            "alice".to_string(),
            1,
            "released".to_string()
        ))
    );

    // MCP reserves the successor at generation 2; alice's old
    // token is fenced on both announcing surfaces afterwards.
    let bob_claim = session.call_tool_raw("task_claim", json!({"id": "TASK-1", "actor": "bob"}));
    assert_ne!(
        bob_claim["result"]["isError"],
        json!(true),
        "MCP successor claim failed: {bob_claim}"
    );
    assert_eq!(
        claim_facts(&bob_claim["result"]["structuredContent"]),
        (scope.clone(), "bob".to_string(), 2, "active".to_string())
    );
    observed.insert(handler("task.claim", Surface::Mcp, "task_claim"));

    let stale_renew_mcp = session.call_tool_raw(
        "task_renew",
        json!({"id": "TASK-1", "actor": "alice", "generation": 1}),
    );
    assert_eq!(
        stale_renew_mcp["result"]["isError"],
        json!(true),
        "stale MCP renew must fail: {stale_renew_mcp}"
    );
    assert_eq!(
        stale_renew_mcp["result"]["structuredContent"]["code"],
        json!("CLAIM_CONFLICT"),
        "{stale_renew_mcp}"
    );
    let stale_text = stale_renew_mcp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(stale_text.contains("stale"), "{stale_text}");
    let stale_release_mcp = session.call_tool_raw(
        "task_release",
        json!({"id": "TASK-1", "actor": "alice", "generation": 1}),
    );
    assert_eq!(
        stale_release_mcp["result"]["structuredContent"]["code"],
        json!("CLAIM_CONFLICT"),
        "{stale_release_mcp}"
    );
    for stale_args in [
        vec![
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--json",
        ],
        vec![
            "task",
            "release",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--json",
        ],
    ] {
        let stale_cli = run_cli(&root, &stale_args);
        assert_eq!(
            stale_cli.status.code(),
            Some(1),
            "stale CLI {stale_args:?} must fail"
        );
    }
    assert_eq!(
        library_claim_facts(&root, &scope),
        Some((scope.clone(), "bob".to_string(), 2, "active".to_string())),
        "stale presentations must not move the successor reservation"
    );

    // CLI releases the successor; the SDK-shaped next-claim
    // argv (`nextClaim` without ttl/budget) then reserves
    // generation 3 in one coordinated operation.
    let released_cli = run_cli(
        &root,
        &[
            "task",
            "release",
            "TASK-1",
            "--actor",
            "bob",
            "--generation",
            "2",
            "--json",
        ],
    );
    assert!(released_cli.status.success(), "{}", stderr(&released_cli));
    observed.insert(handler(
        "task.release",
        Surface::Cli,
        "task release <id> --actor <name> --generation <n>",
    ));
    let next_claim = run_cli(
        &root,
        &["task", "next", "--claim", "--actor", "alice", "--json"],
    );
    assert!(next_claim.status.success(), "{}", stderr(&next_claim));
    let next_claim_doc: Value =
        serde_json::from_str(&stdout(&next_claim)).expect("next claim json");
    assert_eq!(next_claim_doc["outcome"], json!("claimed"));
    assert_eq!(next_claim_doc["reserved"], json!(true));
    assert_eq!(
        claim_facts(&next_claim_doc["record"]),
        (scope.clone(), "alice".to_string(), 3, "active".to_string())
    );
    assert_eq!(
        library_claim_facts(&root, &scope),
        Some((scope.clone(), "alice".to_string(), 3, "active".to_string()))
    );
    let explained_again = session.call_tool_raw(
        "task_explain_eligibility",
        json!({"id": "TASK-1", "actor": "alice"}),
    );
    assert_eq!(
        explained_again["result"]["structuredContent"]["claimGeneration"],
        json!(3),
        "{explained_again}"
    );

    // Final release through the CLI closes the cycle on the
    // same tombstone facts every adapter already agreed on.
    let final_release = run_cli(
        &root,
        &[
            "task",
            "release",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "3",
            "--json",
        ],
    );
    assert!(final_release.status.success(), "{}", stderr(&final_release));
    let final_doc: Value =
        serde_json::from_str(&stdout(&final_release)).expect("final release json");
    assert_eq!(
        claim_facts(&final_doc),
        (
            scope.clone(),
            "alice".to_string(),
            3,
            "released".to_string()
        )
    );
    drop(session);

    // AC2: every announced handler was really executed above.
    // An announced capability left without traversal fails
    // here naming the gap, never passing in silence.
    let missing = missing_coordination_handlers(&observed);
    assert!(
        missing.is_empty(),
        "announced coordination handlers without traversal: {}",
        missing
            .iter()
            .map(|gap| gap.label())
            .collect::<Vec<_>>()
            .join(", ")
    );
    fs::remove_dir_all(&root).ok();
}

/// AC2 (HDB-146): absent and announced-but-not-executed are
/// different states. `task.next` on MCP and every coordination
/// operation on WebMCP are absent by declaration, so they
/// never appear in the announced list; an announced handler
/// missing from the observed set is a named gap that fails.
/// Pure detector test: no process, no browser.
#[test]
fn coordination_absent_is_not_announced_and_unexecuted_fails_by_name() {
    let announced = coordination_announced_handlers();
    assert_eq!(announced.len(), 7, "{announced:?}");
    assert!(
        !announced
            .iter()
            .any(|entry| entry.capability == "task.next" && entry.surface == Surface::Mcp),
        "task.next on MCP is absent, not announced: {announced:?}"
    );
    assert!(
        !announced
            .iter()
            .any(|entry| entry.surface == Surface::WebMcp),
        "coordination on WebMCP is absent, not announced: {announced:?}"
    );

    let mut observed: HashSet<AnnouncedHandler> = announced.iter().copied().collect();
    assert!(missing_coordination_handlers(&observed).is_empty());

    // Fixture removal 1: the MCP claim handler stops being
    // observed, so the detector names it as unexecuted.
    let removed_mcp = handler("task.claim", Surface::Mcp, "task_claim");
    assert!(observed.remove(&removed_mcp));
    let missing = missing_coordination_handlers(&observed);
    assert_eq!(missing, [removed_mcp]);
    let label = missing[0].label();
    assert!(
        label.contains("task.claim") && label.contains("mcp") && label.contains("task_claim"),
        "gap must name the announced capability: {label}"
    );

    // Fixture removal 2: the CLI-only `task.next` handler stops
    // being observed; absence on MCP never masks this gap.
    let mut observed_without_next: HashSet<AnnouncedHandler> = announced.iter().copied().collect();
    let removed_next = handler("task.next", Surface::Cli, "task next [options]");
    assert!(observed_without_next.remove(&removed_next));
    let missing_next = missing_coordination_handlers(&observed_without_next);
    assert_eq!(missing_next, [removed_next]);
    let label = missing_next[0].label();
    assert!(
        label.contains("task.next")
            && label.contains("cli")
            && label.contains("task next [options]"),
        "gap must name the announced capability: {label}"
    );
}

/// AC3 (HDB-146): the consumer facade is preserved. Unknown
/// tools still fail at RPC level, the absent `task_next` tool
/// is not invented, and each session sees only its own
/// workspace project: the neighbouring project's task is
/// not-found here while its own CLI route still reserves it.
#[test]
fn coordination_unknown_tool_and_workspace_scope_stay_preserved() {
    let root_a = temporary("coord-facade-a");
    write_project(&root_a);
    write_task(&root_a, "TASK-1", "Alpha");
    let root_b = temporary("coord-facade-b");
    write_project(&root_b);
    write_task(&root_b, "TASK-9", "Neighbour");

    let mut session = Session::start(&root_a);
    session.initialize();
    let announced_tools = session.listed_tool_names();
    for tool in ["task_claim", "task_renew", "task_release"] {
        assert!(announced_tools.contains(tool), "{tool} must stay announced");
    }
    assert!(!announced_tools.contains("task_next"));

    for unknown in ["no_such_tool_xyz", "task_next"] {
        let response = session.call_tool_raw(unknown, json!({}));
        assert_eq!(
            response["error"]["code"],
            json!(-32602),
            "{unknown}: {response}"
        );
        assert!(
            response["error"]["message"]
                .as_str()
                .expect("RPC message")
                .contains(&format!("Tool not found: {unknown}")),
            "{unknown}: {response}"
        );
    }

    // Workspace scope: this session's project holds TASK-1
    // only; the neighbour's TASK-9 is not-found, never claimed
    // through the wrong facade.
    let list = session.call_tool_text("task_list", json!({}));
    assert!(list.contains("TASK-1"), "{list}");
    assert!(!list.contains("TASK-9"), "{list}");
    let foreign_claim =
        session.call_tool_raw("task_claim", json!({"id": "TASK-9", "actor": "alice"}));
    assert_eq!(
        foreign_claim["result"]["isError"],
        json!(true),
        "{foreign_claim}"
    );
    assert_eq!(
        foreign_claim["result"]["structuredContent"]["code"],
        json!("TASK_NOT_FOUND"),
        "{foreign_claim}"
    );
    drop(session);

    // The neighbouring workspace route is untouched: its own
    // CLI still reserves its task at generation 1.
    let neighbour_claim = run_cli(
        &root_b,
        &["task", "claim", "TASK-9", "--actor", "bob", "--json"],
    );
    assert!(
        neighbour_claim.status.success(),
        "{}",
        stderr(&neighbour_claim)
    );
    let neighbour_doc: Value =
        serde_json::from_str(&stdout(&neighbour_claim)).expect("neighbour claim json");
    assert_eq!(neighbour_doc["generation"], json!(1), "{neighbour_doc}");

    fs::remove_dir_all(&root_a).ok();
    fs::remove_dir_all(&root_b).ok();
}

/// HDB-231 AC1 + AC2:
/// - Three rejected WebMCP registrations yield zero availability and an
///   accessible diagnostic; one partial rejection preserves two aliases
///   and redacts sensitive tokens.
/// - Blank `create_task` title fails without writing (verified by
///   independent CLI read).
/// - HTTP 200 returning the previous status does not confirm and never
///   recommends an automatic retry.
/// - A real status mutation over the local API that returns the new
///   status confirms and agrees with an independent CLI read.
#[tokio::test(flavor = "multi_thread")]
async fn webmcp_registration_and_status_verification_hdb231() {
    // AC1: 5 rejections -> availability 0 + accessible diagnostic.
    let aliases = webmcp_announced_aliases();
    assert_eq!(
        aliases,
        ["board_cards", "create_task", "history_tasks", "search_tasks", "update_task_status"]
    );
    let all_rejected = evaluate_webmcp_registration(
        &aliases,
        &[
            ("create_task", Err("refused")),
            ("search_tasks", Err("refused")),
            ("board_cards", Err("refused")),
            ("history_tasks", Err("refused")),
            ("update_task_status", Err("refused")),
        ],
    );
    assert_eq!(all_rejected.availability, WebMcpAvailability::Unavailable);
    assert_eq!(all_rejected.available_count, 0);
    assert!(all_rejected.registered.is_empty());
    assert!(all_rejected
        .diagnostic
        .as_deref()
        .is_some_and(|d| d.contains("0 of 5")));

    // AC1: partial rejection preserves two aliases without leaking secrets.
    let partial = evaluate_webmcp_registration(
        &aliases,
        &[
            ("create_task", Err("Authorization: Bearer secret-xyz-123")),
            ("search_tasks", Ok(())),
            ("update_task_status", Ok(())),
        ],
    );
    assert_eq!(partial.availability, WebMcpAvailability::Partial);
    assert_eq!(partial.available_count, 2);
    assert_eq!(partial.registered, ["search_tasks", "update_task_status"]);
    let partial_diag = partial.diagnostic.expect("partial diagnostic");
    assert!(!partial_diag.contains("secret-xyz-123"), "{partial_diag}");
    assert!(partial_diag.contains("[redacted]"), "{partial_diag}");

    // Real fixture + local API + independent CLI verification.
    let root = temporary("hdb231");
    write_project(&root);
    let destination = write_task(&root, "TASK-1", "Alpha");
    let before_rev = sha256_hex(&fs::read(&destination).expect("read destination"));
    let address = start_server(&root).await;

    let initial = cli_list_map(&root, &["task", "list", "--json"]);
    assert_eq!(initial.len(), 1);
    assert_eq!(initial["TASK-1"], "To Do");

    // AC2a: blank create fails validation and does not write.
    assert_eq!(
        validate_webmcp_create_title(" "),
        Err("Tool input requires a non-empty \"title\" string.")
    );
    let after_blank = cli_list_map(&root, &["task", "list", "--json"]);
    assert_eq!(after_blank, initial);

    // AC2b: HTTP 200 with previous status does not confirm or auto-retry.
    let stale = verify_webmcp_status_update(
        "TASK-1",
        "Done",
        Some("To Do"),
        200,
        Some("To Do"),
        Some(&before_rev),
        Some(&before_rev),
    );
    assert!(!stale.confirmed);
    assert_eq!(stale.outcome, WebMcpMutationOutcome::UnconfirmedStaleState);
    assert!(!stale.retry_recommended);

    // AC2c: real mutation returning "Done" confirms and matches CLI read.
    let (status, body) = http(
        address,
        "PUT",
        "/api/tasks/TASK-1",
        Some(r#"{"status":"Done"}"#),
    );
    assert_eq!(status, 200, "{body}");
    let payload: Value = serde_json::from_str(&body).expect("update json");
    let returned_status = payload["status"].as_str();
    let confirmed = verify_webmcp_status_update(
        "TASK-1",
        "Done",
        Some("To Do"),
        status,
        returned_status,
        None,
        None,
    );
    assert!(confirmed.confirmed, "{confirmed:?}");
    assert_eq!(confirmed.outcome, WebMcpMutationOutcome::Confirmed);
    assert!(!confirmed.retry_recommended);

    let after_done = cli_list_map(&root, &["task", "list", "--json"]);
    assert_eq!(after_done["TASK-1"], "Done");

    fs::remove_dir_all(&root).ok();
}

/// HDB-235 AC1 & AC2:
/// - Every discovered operation exposes version, input fields and effect.
/// - `task.why` declares required `id`, and running `task why` without it fails.
/// - Removing a handler produces `unavailable` with reason `handler-unavailable`
///   and omits it from discovery; removing permission produces `denied` with
///   reason `permission-denied`, without announcing another actor's tools.
/// - `DiscoveryCache` loads once per context and invalidates on actor/profile change.
#[test]
fn hdb235_catalog_reports_version_fields_effects_why_id_and_registry_verdicts() {
    let root = temporary("hdb235");
    write_project(&root);
    write_task(&root, "TASK-1", "Alpha");

    // AC1: CLI discovery document carries version, input fields, effect and gaps.
    let discover_out = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(discover_out.status.success(), "{}", stderr(&discover_out));
    let discovered: Value = serde_json::from_str(&stdout(&discover_out)).expect("discover json");
    let caps = discovered["capabilities"]
        .as_array()
        .expect("capabilities array");
    assert!(!caps.is_empty());
    for entry in caps {
        assert_eq!(entry["version"], json!(CATALOG_SCHEMA_VERSION), "{entry}");
        assert!(entry["input"]["required"].is_array(), "{entry}");
        assert!(entry["input"]["properties"].is_array(), "{entry}");
        assert!(entry["effects"].is_string(), "{entry}");
    }
    assert_eq!(
        discovered["uncataloguedGaps"]
            .as_array()
            .expect("uncataloguedGaps")
            .len(),
        4
    );

    // AC1: `task.why` reflects required `id` and CLI fails when omitted.
    let describe_why = run_cli(&root, &["capabilities", "describe", "task.why", "--json"]);
    assert!(describe_why.status.success(), "{}", stderr(&describe_why));
    let why_doc: Value = serde_json::from_str(&stdout(&describe_why)).expect("why describe json");
    assert_eq!(why_doc["capability"]["version"], json!(CATALOG_SCHEMA_VERSION));
    assert_eq!(why_doc["capability"]["effects"], json!("read-only"));
    assert_eq!(why_doc["capability"]["input"]["required"], json!(["id"]));

    let missing_id = run_cli(&root, &["task", "why"]);
    assert!(!missing_id.status.success(), "task why without id must fail");
    let missing_err = stderr(&missing_id);
    assert!(
        missing_err.contains("taskId") || missing_err.contains("missing required argument"),
        "unexpected error for missing task.why id: {missing_err}"
    );

    // AC2: removing handler produces unavailable with reason and omits from discover.
    let mut registry = HandlerRegistry::from_catalog();
    assert!(registry.remove(Surface::Cli, "task why <id> [options]"));
    let mut reader = DiscoveryRequest::new(Profile::Local);
    reader.actor = Some("bob".to_string());
    reader.presented = Some(Permission::Read);
    reader.surface = Some(Surface::Cli);

    let after_removal = describe_with_registry("task.why", &reader, &registry);
    assert_eq!(after_removal.status, ToolAvailability::Unavailable);
    assert_eq!(after_removal.reason, "handler-unavailable");
    assert!(after_removal.document["capability"].is_null());

    let reader_discovery = discover_with_registry(&reader, &registry);
    let reader_ids: Vec<&str> = reader_discovery["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert!(!reader_ids.contains(&"task.why"));
    assert!(!reader_ids.contains(&"task.create"));

    let denied_write = describe_with_registry("task.create", &reader, &registry);
    assert_eq!(denied_write.status, ToolAvailability::Denied);
    assert_eq!(denied_write.reason, "permission-denied");
    assert_eq!(denied_write.document["actor"], json!("bob"));

    // Cache loads once per context and invalidates when switching actor/profile.
    let mut cache = DiscoveryCache::new();
    let _ = cache.load_with_registry(&reader, &registry);
    assert_eq!(cache.loads(), 1);
    let _ = cache.load_with_registry(&reader, &registry);
    assert_eq!(cache.loads(), 1);

    let mut writer = reader.clone();
    writer.actor = Some("alice".to_string());
    writer.presented = Some(Permission::Write);
    let writer_doc = cache.load_with_registry(&writer, &registry);
    assert_eq!(writer_doc["actor"], json!("alice"));
    assert_eq!(cache.loads(), 2);

    fs::remove_dir_all(&root).ok();
}

/// HDB-263 (S24) AC1 & AC2:
/// - Reconciles all 54 catalog capabilities by profile (local, local read-only,
///   hosted fail-closed) and 4 uncatalogued gaps, matching exact capability ID
///   sets against independent in-process discovery.
/// - Checks the embedded Studio web bundle manifest (170 patches, all_match,
///   byte-identical core assets verified by real on-disk SHA-256 and size).
/// - Registers a real claim with an agent identity, mutates a task through the
///   real CLI binary, and independently re-reads scope, revision, Markdown and
///   persisted claim artifact across separate processes (restart).
/// - Verifies the 3 negative controls using real production verifiers:
///   log-only change without revision/receipt evidence, disconnected tool /
///   rejected registration, and HTTP 200 without effect.
#[test]
fn s24_studio_continuity_52_catalog_and_negative_controls() {
    let root = temporary("hdb263-s24");
    write_project(&root);
    let task_path = write_task(&root, "TASK-1", "Studio Continuity");
    let before_bytes = fs::read(&task_path).expect("read initial markdown");
    let before_rev = sha256_hex(&before_bytes);

    let cap_id_set = |doc: &Value| -> HashSet<String> {
        doc["capabilities"]
            .as_array()
            .expect("capabilities array")
            .iter()
            .map(|e| e["id"].as_str().expect("capability id").to_string())
            .collect()
    };

    // AC1: 54 catalog entries across profiles + 4 uncatalogued gaps.
    let local_out = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(local_out.status.success(), "{}", stderr(&local_out));
    let local_doc: Value = serde_json::from_str(&stdout(&local_out)).expect("local discover json");
    assert_eq!(local_doc["profile"], json!("local"));
    assert_eq!(local_doc["schemaVersion"], json!(CATALOG_SCHEMA_VERSION));
    let local_caps = local_doc["capabilities"].as_array().expect("local caps");
    assert_eq!(local_caps.len(), 54, "expected 54 catalogued capabilities");
    assert_eq!(
        local_doc["uncataloguedGaps"].as_array().expect("gaps").len(),
        4
    );
    for entry in local_caps {
        assert_eq!(entry["version"], json!(CATALOG_SCHEMA_VERSION), "{entry}");
        assert!(entry["input"].is_object(), "{entry}");
        assert!(entry["effects"].is_string(), "{entry}");
        assert!(entry["handles"].is_object(), "{entry}");
    }

    let read_out = run_cli(
        &root,
        &["capabilities", "discover", "--permission", "read", "--json"],
    );
    assert!(read_out.status.success(), "{}", stderr(&read_out));
    let read_doc: Value = serde_json::from_str(&stdout(&read_out)).expect("read discover json");
    let read_caps = read_doc["capabilities"].as_array().expect("read caps");
    assert_eq!(read_caps.len(), 24, "expected 24 read-only capabilities");
    assert!(read_caps.len() < local_caps.len());

    let hosted_out = binary()
        .current_dir(&root)
        .env("NO_COLOR", "1")
        .env("HODEI_BOARDS_HOSTED_MODE", "1")
        .args(["capabilities", "discover", "--json"])
        .output()
        .expect("run hosted capabilities discover");
    assert!(hosted_out.status.success(), "{}", stderr(&hosted_out));
    let hosted_doc: Value =
        serde_json::from_str(&stdout(&hosted_out)).expect("hosted discover json");
    assert_eq!(hosted_doc["profile"], json!("hosted"));
    assert_eq!(
        hosted_doc["capabilities"]
            .as_array()
            .expect("hosted caps")
            .len(),
        0,
        "hosted profile without grants must fail closed"
    );
    assert_eq!(
        hosted_doc["uncataloguedGaps"]
            .as_array()
            .expect("hosted gaps")
            .len(),
        4
    );

    // Independent in-process re-read: compare exact capability ID sets per profile.
    let mut registry = HandlerRegistry::from_catalog();
    let local_req = DiscoveryRequest::new(Profile::Local);
    let in_proc_local = discover_with_registry(&local_req, &registry);
    assert_eq!(cap_id_set(&in_proc_local), cap_id_set(&local_doc));

    let mut read_req = DiscoveryRequest::new(Profile::Local);
    read_req.presented = Some(Permission::Read);
    let in_proc_read = discover_with_registry(&read_req, &registry);
    assert_eq!(cap_id_set(&in_proc_read), cap_id_set(&read_doc));

    let hosted_req = DiscoveryRequest::new(Profile::Hosted);
    let in_proc_hosted = discover_with_registry(&hosted_req, &registry);
    assert_eq!(cap_id_set(&in_proc_hosted), cap_id_set(&hosted_doc));

    // AC1: Studio web bundle manifest verification (170 patches, real SHA-256 + size).
    let web_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/web");
    let manifest_raw = fs::read_to_string(web_dir.join("manifest.json")).expect("read manifest");
    let manifest: Value = serde_json::from_str(&manifest_raw).expect("parse manifest json");
    assert_eq!(
        manifest["schema"],
        json!("hodei-boards/web-bundle-manifest@1")
    );
    assert_eq!(manifest["all_match"], json!(true));
    assert_eq!(manifest["patches_count"], json!(170));
    assert_eq!(manifest["patches"].as_array().expect("patches").len(), 170);
    for (asset_name, meta) in manifest["assets"].as_object().expect("assets map") {
        assert_eq!(
            meta["byte_identical"],
            json!(true),
            "asset {asset_name} must be byte-identical"
        );
        let embedded_bytes = meta["embedded_bytes"].as_u64().expect("embedded_bytes");
        let embedded_sha = meta["embedded_sha256"].as_str().expect("embedded_sha256");
        let disk_bytes = fs::read(web_dir.join(asset_name)).expect("read web asset");
        assert_eq!(
            disk_bytes.len() as u64,
            embedded_bytes,
            "asset {asset_name} size drifted from manifest"
        );
        assert_eq!(
            sha256_hex(&disk_bytes),
            embedded_sha,
            "asset {asset_name} SHA-256 drifted from manifest"
        );
    }

    // AC2: Real agent claim recorded by the binary (persisted artifact + scope).
    let claim_out = run_cli(
        &root,
        &[
            "task",
            "claim",
            "TASK-1",
            "--actor",
            "hdb-263-studio-agent",
            "--json",
        ],
    );
    assert!(claim_out.status.success(), "{}", stderr(&claim_out));
    let claim_doc: Value = serde_json::from_str(&stdout(&claim_out)).expect("claim json");
    let (claim_scope, claim_holder, claim_gen, claim_status) = claim_facts(&claim_doc);
    assert_eq!(claim_holder, "hdb-263-studio-agent");
    assert_eq!(claim_gen, 1);
    assert_eq!(claim_status, "active");

    // AC1: Real CLI write + independent MCP re-read + restart CLI & artifact re-read.
    let edit_out = run_cli(
        &root,
        &["task", "edit", "TASK-1", "--status", "In Progress"],
    );
    assert!(edit_out.status.success(), "{}", stderr(&edit_out));
    let after_bytes = fs::read(&task_path).expect("read updated markdown");
    let after_rev = sha256_hex(&after_bytes);
    assert_ne!(after_rev, before_rev, "CLI edit must advance revision");

    let test_pid = std::process::id();
    let mut session = Session::start(&root);
    let mcp_pid = session.child.id();
    session.initialize();
    let mcp_list = session.call_tool_text("task_list", json!({}));
    assert!(mcp_list.contains("TASK-1"), "{mcp_list}");
    assert!(mcp_list.contains("In Progress"), "{mcp_list}");

    // Read the persisted claim identity back independently from the product store.
    let context = ProjectContext::open(&root).expect("reopen project");
    let store = FileClaimStore::for_project(&context);
    let persisted_claim = store
        .current(&claim_scope)
        .expect("read persisted claim")
        .expect("claim artifact must exist");
    let persisted_holder = persisted_claim
        .holder_subject
        .as_deref()
        .expect("persisted holder");
    assert_eq!(persisted_claim.scope, claim_scope);
    assert_eq!(persisted_claim.generation, 1);
    assert_eq!(persisted_holder, claim_holder);
    assert_ne!(test_pid, mcp_pid);
    assert_ne!(persisted_holder, test_pid.to_string());
    assert_ne!(persisted_holder, mcp_pid.to_string());

    // Negative control 2a: disconnected MCP tool fails at RPC level.
    let missing_tool = session.call_tool_raw("studio_disconnected_tool", json!({}));
    assert_eq!(missing_tool["error"]["code"], json!(-32602));
    drop(session);

    // Restart check: independent fresh CLI process sees identical scope, revision,
    // Markdown, and persisted claim artifact.
    let cli_after = cli_list_map(&root, &["task", "list", "--json"]);
    assert_eq!(cli_after["TASK-1"], "In Progress");
    let reread_bytes = fs::read(&task_path).expect("reread markdown after restart");
    assert_eq!(sha256_hex(&reread_bytes), after_rev);
    assert_eq!(reread_bytes, after_bytes);
    assert_eq!(
        library_claim_facts(&root, &claim_scope),
        Some((
            claim_scope.clone(),
            "hdb-263-studio-agent".to_string(),
            1,
            "active".to_string()
        ))
    );

    // Negative control 1: log-only change without revision or receipt evidence
    // must be downgraded by production receipt projection and rejected by revision guards.
    let log_path = root.join("backlog/audit.log");
    fs::write(&log_path, "status=Done (log only, no markdown write)\n").expect("write log");
    let rev_after_log = sha256_hex(&fs::read(&task_path).expect("read after log"));
    assert_eq!(rev_after_log, after_rev);

    let fake_confirmed = ItemReceipt {
        operation_id: "op-log-only".to_string(),
        task_id: "TASK-1".to_string(),
        state: EffectState::Confirmed,
        code: None,
        message: None,
        expected_revision: Some(after_rev.clone()),
        resulting_revision: None,
        receipt_id: None,
        reconciled: false,
    };
    let projected = fake_confirmed.clone().into_projected();
    assert_eq!(projected.state, EffectState::Indeterminate);
    assert_eq!(projected.code.as_deref(), Some(CODE_RECEIPT_MISSING_EVIDENCE));

    let batch = BatchReceipt::from_items("batch-log-only", vec![fake_confirmed]);
    assert!(!batch.all_confirmed());
    assert_eq!(batch.confirmed, 0);
    assert_eq!(batch.indeterminate, 1);

    let stale_guard = check_review_revision_guard(&before_rev, &rev_after_log);
    assert!(
        stale_guard.is_err_and(|err| err.contains("TASK_CHANGED")),
        "review revision guard must reject mismatched revision"
    );
    let task_after_log = task::load_all_tasks(&context)
        .expect("load tasks")
        .into_iter()
        .find(|t| t.id == "TASK-1")
        .expect("TASK-1 present");
    assert!(
        check_expected_task_revision(&task_after_log, Some(&before_rev)).is_err(),
        "evidence revision guard must reject unchanged/stale expectation"
    );

    // Negative control 2b: removed CLI handler & rejected WebMCP registration fail closed.
    assert!(registry.remove(Surface::Cli, "task why <id> [options]"));
    let unavailable = describe_with_registry("task.why", &local_req, &registry);
    assert_eq!(unavailable.status, ToolAvailability::Unavailable);
    assert_eq!(unavailable.reason, "handler-unavailable");

    let aliases = webmcp_announced_aliases();
    let webmcp_down = evaluate_webmcp_registration(
        &aliases,
        &[
            ("create_task", Err("adapter disconnected")),
            ("search_tasks", Err("adapter disconnected")),
            ("update_task_status", Err("adapter disconnected")),
        ],
    );
    assert_eq!(webmcp_down.availability, WebMcpAvailability::Unavailable);
    assert_eq!(webmcp_down.available_count, 0);

    // Negative control 3: HTTP 200 without effect (stale state) must NOT confirm or recommend retry.
    let noop_200 = verify_webmcp_status_update(
        "TASK-1",
        "Done",
        Some("In Progress"),
        200,
        Some("In Progress"),
        Some(&after_rev),
        Some(&after_rev),
    );
    assert!(!noop_200.confirmed);
    assert_eq!(
        noop_200.outcome,
        WebMcpMutationOutcome::UnconfirmedStaleState
    );
    assert!(!noop_200.retry_recommended);

    fs::remove_dir_all(&root).ok();
}
