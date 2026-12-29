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
//!
//! HDB-127 journeys appended below pin the documented guarantees:
//! local vs remote-receipt examples stay distinct and explicit,
//! conflicts are retained and present as prepared, retrying with the
//! same token/batch converges or reuses receipts without upgrading
//! local success, permission holds fail closed and stay reusable
//! after the grant, run errors abort without a report, and the real
//! `sync --help` text matches the executed binary output.
//!
//! The cases are split by responsibility under `sync_presentation/`:
//! presentation (the HDB-108 CLI, MCP and two-clients journeys),
//! help (the help/JSON/rustdoc agreement), receipts (local vs remote
//! receipt examples and retry reuse), conflicts (retained conflicts
//! presented as prepared, library and CLI), errors (fail-closed holds
//! and run errors aborting without a report) and boundary (the HDB-140
//! previous-version fixture). The shared fixtures stay in this root
//! module.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::sync_presentation::{
    enrich_apply_value, enrich_sync_report, present_apply_value, present_sync_report,
    SyncItemState, SyncReportPresentation,
};
use hodei_boards::task_changes::{
    apply_change, local_binding, preview_changes, sync_changes, ChangeEdit, PreloadedClaims,
    PreviewItemRequest,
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

// ---- HDB-127: documented sync guarantees, executed ----

fn preview_edit(root: &Path, edit: ChangeEdit) -> String {
    let value = preview_changes(
        &project(root),
        &binding(root),
        &[PreviewItemRequest {
            task_id: "TASK-1".to_string(),
            edit,
        }],
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("preview edit");
    value["token"].as_str().expect("token").to_string()
}

fn task_file_content(root: &Path, id: &str) -> String {
    let path = load(root, id).file_path.expect("task path");
    fs::read_to_string(path).expect("task content")
}

/// A core-valid confirming receipt item, as a remote surface would
/// present it under `remoteReceipt` (local fixture, never a network).
fn confirming_receipt_json(task_id: &str, revision_char: char) -> Value {
    json!({
        "operationId": "op-0123456789abcdef0123456789abcdef",
        "taskId": task_id,
        "state": "confirmed",
        "receiptId": "rcpt-0123456789abcdef0123456789abcdef",
        "resultingRevision": revision_char.to_string().repeat(64),
    })
}

/// Loads the shared HDB-140 boundary fixture (data only; the Python
/// selector reads its own validation section from the same file).
fn hdb140_boundary() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/fixtures/hdb140-boundary.json");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).expect("boundary fixture is valid JSON")
}

#[path = "sync_presentation/boundary.rs"]
mod boundary;
#[path = "sync_presentation/conflicts.rs"]
mod conflicts;
#[path = "sync_presentation/errors.rs"]
mod errors;
#[path = "sync_presentation/help.rs"]
mod help;
#[path = "sync_presentation/presentation.rs"]
mod presentation;
#[path = "sync_presentation/receipts.rs"]
mod receipts;
#[path = "sync_presentation/workspace_snapshot.rs"]
mod workspace_snapshot;
