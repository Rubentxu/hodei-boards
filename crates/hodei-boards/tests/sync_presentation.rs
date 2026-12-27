//! HDB-108 (REV1-CLI1) journeys: sync presentation never promotes a
//! local success to a remote confirmation.
//!
//! AC1: CLI and MCP share the four-state vocabulary (prepared,
//! applied_local, pending_remote, confirmed_by_receipt); a local
//! receipt shows applied_local with remote confirmation pending.
//! AC2: two independent clients observe a published change after
//! publishing and downloading; disconnecting (offline) keeps the
//! item pending. AC3: help text, the executed JSON shape and the
//! library rustdoc agree with the binary's real output.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::sync_presentation::{present_sync_report, SyncItemState};
use hodei_boards::task_changes::{
    local_binding, preview_changes, sync_changes, ChangeEdit, PreloadedClaims, PreviewItemRequest,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{RemoteEvent, SourceRevision, SyncCursorKey, SyncMode, SyncPolicy};
use hodei_boards_store::{sqlite::SqliteOperationStore, SyncStore};
use hodei_hrn::Hrn;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const NOW: i64 = 1_800_000_000;

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb108-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Sync Presentation Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n\n## Acceptance Criteria\n\n- [ ] criterion one\n- [ ] criterion two\n\n## Comments\n\n<!-- COMMENTS:BEGIN -->\nauthor: alice\ncreated: 2026-01-02 10:00\n---\nbase note\n---\n<!-- COMMENTS:END -->\n"
    );
    fs::write(
        root.join(format!("backlog/tasks/{slug} - {title}.md")),
        content,
    )
    .expect("write task");
}

fn project(root: &Path) -> ProjectContext {
    ProjectContext::open(root).expect("project")
}

fn binding(root: &Path) -> hodei_boards_core::ProposalBinding {
    local_binding(&project(root), "alice")
}

fn load(root: &Path, id: &str) -> Task {
    task::load_tasks(&project(root))
        .expect("load tasks")
        .into_iter()
        .find(|candidate| candidate.id == id)
        .expect("task present")
}

fn preview_title(root: &Path, title: &str) -> String {
    let value = preview_changes(
        &project(root),
        &binding(root),
        &[PreviewItemRequest {
            task_id: "TASK-1".to_string(),
            edit: ChangeEdit {
                title: Some(title.to_string()),
                ..ChangeEdit::default()
            },
        }],
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("preview");
    value["token"].as_str().expect("token").to_string()
}

fn run_sync(root: &Path, token: &str, staged: &[RemoteEvent], policy: &SyncPolicy) -> Value {
    sync_changes(
        &project(root),
        token,
        &binding(root),
        staged,
        &PreloadedClaims::new(),
        NOW,
        policy,
        None,
    )
    .expect("sync")
}

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command.env_remove("BACKLOG_CWD");
    command.env_remove("HODEI_BOARDS_WORKSPACE_FILE");
    command.env_remove("HODEI_BOARDS_ASSOCIATION_FILE");
    command
}

fn run_cli(cwd: &Path, args: &[&str]) -> (bool, String, String) {
    let output = binary()
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run binary");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

const VOCABULARY: [&str; 4] = [
    "prepared",
    "applied_local",
    "pending_remote",
    "confirmed_by_receipt",
];

#[test]
fn ac1_cli_distinguishes_local_application_from_remote_confirmation() {
    let root = unique_project("cli");
    write_task(&root, "TASK-1", "Alpha");

    // Publishing run, plain text: applied locally, remote pending,
    // and no bare promotion of the local receipt.
    let token = preview_title(&root, "Beta");
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "automatic",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    assert!(stdout.contains("state=applied_local"), "{stdout}");
    assert!(stdout.contains("remotePending=true"), "{stdout}");
    assert!(stdout.contains("confirmedByReceipt=0"), "{stdout}");
    assert!(stdout.contains("awaitingRemoteConfirmation=1"), "{stdout}");
    assert!(
        stdout.contains("localReceipt (local file writes only; not a remote receipt)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("remoteConfirmation: none presented"),
        "{stdout}"
    );
    assert!(!stdout.contains("published confirmed="), "{stdout}");
    assert_eq!(load(&root, "TASK-1").title, "Beta");

    // Publishing run, JSON: the core local receipt count stays, but
    // the presentation derived from the same executed report claims
    // only applied_local and keeps the item awaiting remote.
    let token = preview_title(&root, "Gamma");
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "automatic",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    assert_eq!(report["published"]["confirmed"], json!(1), "{report}");
    let presentation = &report["presentation"];
    assert_eq!(
        presentation["vocabulary"],
        json!(VOCABULARY),
        "{presentation}"
    );
    assert_eq!(
        presentation["items"][0]["state"],
        json!("applied_local"),
        "{presentation}"
    );
    assert_eq!(
        presentation["items"][0]["remotePending"],
        json!(true),
        "{presentation}"
    );
    assert_eq!(
        presentation["summary"]["confirmedByReceipt"],
        json!(0),
        "{presentation}"
    );
    assert_eq!(
        presentation["summary"]["awaitingRemoteConfirmation"],
        json!(1),
        "{presentation}"
    );
    assert_eq!(
        presentation["remoteReceiptPresent"],
        json!(false),
        "{presentation}"
    );

    // Dry run and offline stay prepared (nothing applied locally).
    let token = preview_title(&root, "Delta");
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--dry-run",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    assert_eq!(
        report["presentation"]["items"][0]["state"],
        json!("prepared"),
        "{report}"
    );

    let token = preview_title(&root, "Delta");
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "offline",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    assert!(stdout.contains("state=prepared"), "{stdout}");
    assert!(stdout.contains("awaitingRemoteConfirmation=1"), "{stdout}");
    assert_eq!(load(&root, "TASK-1").title, "Gamma", "offline wrote");

    // --all plain never says a bare `ok` for a merely local success.
    let token = preview_title(&root, "Epsilon");
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--all",
            "--yes",
            "--actor",
            "alice",
            "--source",
            root.to_str().expect("root"),
            "--token",
            &token,
            "--mode",
            "automatic",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    assert!(stdout.contains("state=applied_local"), "{stdout}");
    assert!(stdout.contains("confirmedByReceipt=0"), "{stdout}");
    assert!(!stdout.contains(": ok\n"), "{stdout}");

    let _ = fs::remove_dir_all(&root);
}

/// Minimal MCP stdio session, mirroring the contract-test harness.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Session {
    fn start(cwd: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
        command
            .arg("mcp")
            .arg("start")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove("BACKLOG_CWD");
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
        self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb108-test", "version": "1"}
            }),
        );
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }));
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

#[test]
fn ac1_mcp_uses_the_same_state_vocabulary_as_cli() {
    let root = unique_project("mcp");
    write_task(&root, "TASK-1", "Alpha");
    let mut session = Session::start(&root);
    session.initialize();

    // Preview through MCP: prepared, nothing written.
    let preview = session.call_tool(
        "task_change_preview",
        json!({
            "actor": "alice",
            "items": [{"taskId": "TASK-1", "edit": {"title": "Beta"}}]
        }),
    );
    let text = session.text(&preview);
    assert!(text.contains("state=prepared"), "{text}");
    let structured = &preview["result"]["structuredContent"];
    assert_eq!(
        structured["presentation"]["vocabulary"],
        json!(VOCABULARY),
        "{structured}"
    );
    assert_eq!(
        structured["presentation"]["items"][0]["state"],
        json!("prepared"),
        "{structured}"
    );
    let token = structured["token"].as_str().expect("token").to_string();

    // Apply through MCP: the local receipt is applied_local and
    // still pending remote; MCP must not call it confirmed remotely.
    let applied = session.call_tool(
        "task_change_apply",
        json!({"actor": "alice", "token": token, "batchId": "hdb108-mcp"}),
    );
    let text = session.text(&applied);
    assert!(text.contains("applied locally"), "{text}");
    assert!(text.contains("state=applied_local"), "{text}");
    assert!(text.contains("not confirmed_by_receipt"), "{text}");
    let structured = &applied["result"]["structuredContent"];
    assert_eq!(structured["receipt"]["confirmed"], json!(1), "{structured}");
    assert_eq!(
        structured["presentation"]["items"][0]["state"],
        json!("applied_local"),
        "{structured}"
    );
    assert_eq!(
        structured["presentation"]["summary"]["confirmedByReceipt"],
        json!(0),
        "{structured}"
    );
    assert_eq!(
        structured["presentation"]["summary"]["awaitingRemoteConfirmation"],
        json!(1),
        "{structured}"
    );
    assert_eq!(load(&root, "TASK-1").title, "Beta");

    let _ = fs::remove_dir_all(&root);
}

fn sync_key() -> SyncCursorKey {
    let hrn = Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-a",
    )
    .expect("source hrn");
    SyncCursorKey::new("acme", hrn, "refs/heads/main").expect("sync key")
}

fn rev(n: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
}

#[tokio::test]
async fn ac2_two_clients_observe_published_change_and_disconnect_keeps_pending() {
    // Two independent local clients with the same starting task.
    let root_a = unique_project("client-a");
    let root_b = unique_project("client-b");
    write_task(&root_a, "TASK-1", "Alpha");
    write_task(&root_b, "TASK-1", "Alpha");

    // Client A publishes locally: its report proves a local write
    // only (applied_local, remote still pending).
    let token_a = preview_title(&root_a, "Beta");
    let ordered = SyncPolicy::new(SyncMode::Manual);
    let report_a = run_sync(&root_a, &token_a, &[], &ordered);
    let presented_a = present_sync_report(&report_a);
    assert_eq!(presented_a.items[0].state, SyncItemState::AppliedLocal);
    assert_eq!(presented_a.confirmed_by_receipt, 0);
    assert_eq!(presented_a.awaiting_remote_confirmation, 1);
    assert_eq!(load(&root_a, "TASK-1").title, "Beta");

    // The published file content becomes the downloaded replica for
    // client B, staged through B's own sync store (the SYN1
    // download artifact the local surface merges against).
    let published_path = load(&root_a, "TASK-1").file_path.expect("task path");
    let published_content = fs::read_to_string(&published_path).expect("published content");
    let store_b = Arc::new(SqliteOperationStore::in_memory().expect("store b"));
    let key_b = sync_key();
    store_b
        .persist_fetch(
            &key_b,
            &[RemoteEvent::upsert(1, "TASK-1", published_content).expect("event")],
            &rev(1),
            None,
            NOW,
            true,
            false,
        )
        .await
        .expect("stage download");
    let staged_b = store_b.staged_events(&key_b).await.expect("staged events");

    // Client B downloads and merges: it observes A's published
    // title together with its own status change, as an independent
    // client. Its local write is likewise only applied_local.
    let value_b = preview_changes(
        &project(&root_b),
        &binding(&root_b),
        &[PreviewItemRequest {
            task_id: "TASK-1".to_string(),
            edit: ChangeEdit {
                status: Some("In Progress".to_string()),
                ..ChangeEdit::default()
            },
        }],
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("preview b");
    let token_b = value_b["token"].as_str().expect("token b").to_string();
    let report_b = run_sync(&root_b, &token_b, &staged_b, &ordered);
    let presented_b = present_sync_report(&report_b);
    assert_eq!(presented_b.items[0].state, SyncItemState::AppliedLocal);
    assert_eq!(presented_b.awaiting_remote_confirmation, 1);
    let task_b = load(&root_b, "TASK-1");
    assert_eq!(task_b.title, "Beta", "client B observes A's publication");
    assert_eq!(
        load(&root_a, "TASK-1").title,
        "Beta",
        "client A observes it too"
    );

    // Disconnecting keeps the change pending: an offline run writes
    // nothing and every item stays prepared awaiting remote
    // confirmation.
    let token_off = preview_title(&root_b, "Gamma");
    let before = fs::read_to_string(load(&root_b, "TASK-1").file_path.expect("path"))
        .expect("before offline");
    let report_off = run_sync(
        &root_b,
        &token_off,
        &[],
        &SyncPolicy::new(SyncMode::Offline),
    );
    let presented_off = present_sync_report(&report_off);
    assert_eq!(presented_off.items[0].state, SyncItemState::Prepared);
    assert_eq!(presented_off.awaiting_remote_confirmation, 1);
    assert_eq!(presented_off.confirmed_by_receipt, 0);
    let after = fs::read_to_string(load(&root_b, "TASK-1").file_path.expect("path"))
        .expect("after offline");
    assert_eq!(before, after, "offline run wrote a byte");
    assert_eq!(load(&root_b, "TASK-1").title, "Beta");

    let _ = fs::remove_dir_all(&root_a);
    let _ = fs::remove_dir_all(&root_b);
}

#[test]
fn ac3_help_executed_json_and_lib_rustdoc_agree() {
    // Help executed from the real binary names the four states and
    // the JSON keys that carry them.
    let (ok, stdout, stderr) = run_cli(Path::new("."), &["sync", "--help"]);
    assert!(ok, "stderr: {stderr}");
    for word in VOCABULARY {
        assert!(stdout.contains(word), "help missing {word}: {stdout}");
    }
    assert!(stdout.contains("presentation.items[].state"), "{stdout}");
    assert!(stdout.contains("presentation.summary"), "{stdout}");
    assert!(stdout.contains("never claim this state"), "{stdout}");

    // Executed JSON carries exactly the documented vocabulary and
    // summary keys (compared against the binary, not against text).
    let root = unique_project("ac3");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "offline",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    let presentation = &report["presentation"];
    assert_eq!(
        presentation["vocabulary"],
        json!(VOCABULARY),
        "{presentation}"
    );
    for key in [
        "prepared",
        "appliedLocal",
        "pendingRemote",
        "confirmedByReceipt",
        "awaitingRemoteConfirmation",
    ] {
        assert!(presentation["summary"].get(key).is_some(), "missing {key}");
    }
    // The doctest-covered library derivation agrees with the binary
    // output for the same report shape.
    let derived = present_sync_report(&report);
    assert_eq!(
        derived.items[0].state.as_str(),
        presentation["items"][0]["state"].as_str().expect("state")
    );

    // The lib rustdoc no longer denies the implemented board
    // behaviour and names what the crate actually exposes.
    let lib_rs = include_str!("../src/lib.rs");
    assert!(
        !lib_rs.contains("No board behaviour is implemented yet"),
        "lib rustdoc still claims bootstrap-only behaviour"
    );
    assert!(lib_rs.contains("sync_presentation"), "{lib_rs}");
    assert!(lib_rs.contains("Code Mode"), "{lib_rs}");

    let _ = fs::remove_dir_all(&root);
}
