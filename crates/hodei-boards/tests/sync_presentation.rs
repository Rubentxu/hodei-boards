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

#[test]
fn hdb127_local_and_remote_receipt_examples_are_distinct_and_explicit() {
    let local_receipt = confirming_receipt_json("TASK-1", 'a');
    let items = json!([{ "taskId": "TASK-1", "disposition": "publish" }]);

    // Local only: applied_local, still pending remote, headline says so.
    let local_only = json!({
        "published": { "items": [local_receipt.clone()] },
        "items": items.clone(),
    });
    let local = present_sync_report(&local_only);
    assert_eq!(local.items[0].state, SyncItemState::AppliedLocal);
    assert!(local.items[0].local_receipt_confirmed);
    assert!(!local.items[0].remote_receipt_confirmed);
    assert!(local.items[0].remote_pending());
    assert_eq!(local.applied_local, 1);
    assert_eq!(local.confirmed_by_receipt, 0);
    assert_eq!(local.awaiting_remote_confirmation, 1);
    assert!(!local.remote_receipt_present);
    assert_eq!(local.headline_state(), SyncItemState::AppliedLocal);

    // With a presented remote receipt for the same item: a different,
    // explicit state — confirmed_by_receipt, nothing awaiting.
    let with_remote = json!({
        "published": { "items": [local_receipt.clone()] },
        "remoteReceipt": { "items": [confirming_receipt_json("TASK-1", 'b')] },
        "items": items.clone(),
    });
    let remote = present_sync_report(&with_remote);
    assert_eq!(remote.items[0].state, SyncItemState::ConfirmedByReceipt);
    assert!(remote.items[0].local_receipt_confirmed);
    assert!(remote.items[0].remote_receipt_confirmed);
    assert!(!remote.items[0].remote_pending());
    assert_eq!(remote.confirmed_by_receipt, 1);
    assert_eq!(remote.awaiting_remote_confirmation, 0);
    assert!(remote.remote_receipt_present);
    assert_eq!(remote.headline_state(), SyncItemState::ConfirmedByReceipt);
    assert_ne!(local.items[0].state, remote.items[0].state);

    // A malformed remote receipt (no receipt identity/revision)
    // confirms nothing: present but not confirming.
    let malformed_remote = json!({
        "published": { "items": [local_receipt.clone()] },
        "remoteReceipt": { "items": [{
            "operationId": "op-0123456789abcdef0123456789abcdef",
            "taskId": "TASK-1", "state": "confirmed",
        }]},
        "items": items.clone(),
    });
    let malformed = present_sync_report(&malformed_remote);
    assert_eq!(malformed.items[0].state, SyncItemState::AppliedLocal);
    assert!(malformed.remote_receipt_present);
    assert!(!malformed.items[0].remote_receipt_confirmed);
    assert_eq!(malformed.confirmed_by_receipt, 0);
    assert_eq!(malformed.awaiting_remote_confirmation, 1);

    // A remote receipt for another task confirms nothing here.
    let other_task = json!({
        "remoteReceipt": { "items": [confirming_receipt_json("TASK-2", 'b')] },
        "items": items.clone(),
    });
    let other = present_sync_report(&other_task);
    assert_eq!(other.items[0].state, SyncItemState::PendingRemote);
    assert_eq!(other.confirmed_by_receipt, 0);

    // Derivation and enrichment are pure and idempotent; enrichment
    // preserves the original fields and embeds the same presentation.
    assert_eq!(present_sync_report(&with_remote), remote);
    let enriched = enrich_sync_report(&with_remote);
    assert_eq!(enriched["published"], with_remote["published"]);
    assert_eq!(enriched["remoteReceipt"], with_remote["remoteReceipt"]);
    assert_eq!(enriched["presentation"], remote.to_json());
    assert_eq!(enrich_sync_report(&enriched), enriched);
    let enriched_apply = enrich_apply_value(&json!({
        "receipt": { "items": [local_receipt] },
    }));
    assert_eq!(
        enriched_apply["presentation"],
        present_apply_value(&json!({
            "receipt": { "items": [confirming_receipt_json("TASK-1", 'a')] },
        }))
        .to_json()
    );

    // The vocabulary stays exactly the four documented states: no
    // cancelled/conflict/error state was invented.
    assert_eq!(
        SyncItemState::vocabulary().map(|state| state.as_str()),
        VOCABULARY
    );
}

#[test]
fn hdb127_conflict_is_retained_presented_prepared_and_retry_is_stable() {
    let root = unique_project("hdb127-conflict");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    // Staged remote replica diverged on the same field: title Gamma.
    let remote_content = task_file_content(&root, "TASK-1").replace("title: Alpha", "title: Gamma");
    let staged = vec![RemoteEvent::upsert(1, "TASK-1", remote_content).expect("event")];
    let policy = SyncPolicy::new(SyncMode::Automatic);

    let report = run_sync(&root, &token, &staged, &policy);
    let item = &report["items"][0];
    assert_eq!(item["outcome"], json!("conflicted"), "{report}");
    assert_eq!(item["disposition"], json!("conflict-retained"), "{report}");
    assert_eq!(item["conflicts"][0]["field"], json!("title"), "{report}");
    assert_eq!(
        item["conflicts"][0]["kind"],
        json!("value-diverged"),
        "{report}"
    );
    assert_eq!(item["conflicts"][0]["base"], json!("Alpha"), "{report}");
    assert_eq!(item["conflicts"][0]["local"], json!("Beta"), "{report}");
    assert_eq!(item["conflicts"][0]["remote"], json!("Gamma"), "{report}");
    assert_eq!(item["preservedCandidate"], json!(true), "{report}");
    assert!(report["published"].is_null(), "{report}");
    // Nothing was applied locally or remotely; file untouched.
    assert_eq!(load(&root, "TASK-1").title, "Alpha");
    let presented = present_sync_report(&report);
    assert_eq!(presented.items[0].state, SyncItemState::Prepared);
    assert_eq!(
        presented.items[0].disposition.as_deref(),
        Some("conflict-retained")
    );
    assert!(presented.items[0].remote_pending());
    assert_eq!(presented.confirmed_by_receipt, 0);
    assert_eq!(presented.awaiting_remote_confirmation, 1);

    // Retrying the same token against the same staged replica is
    // stable: same conflict, candidate still preserved, no overwrite.
    let retried = run_sync(&root, &token, &staged, &policy);
    assert_eq!(
        retried["items"][0]["outcome"],
        json!("conflicted"),
        "{retried}"
    );
    assert_eq!(
        retried["items"][0]["disposition"],
        json!("conflict-retained"),
        "{retried}"
    );
    assert_eq!(
        retried["items"][0]["conflicts"],
        report["items"][0]["conflicts"]
    );
    assert_eq!(retried["items"][0]["preservedCandidate"], json!(true));
    assert_eq!(load(&root, "TASK-1").title, "Alpha");
    assert_eq!(
        present_sync_report(&retried).items[0].state,
        SyncItemState::Prepared
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hdb127_retry_same_token_converges_and_apply_reuses_receipt_without_upgrade() {
    // Sync retry: second run is a no-change confirmed local receipt
    // at the same resulting revision; still never remote-confirmed.
    let root = unique_project("hdb127-retry-sync");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    let policy = SyncPolicy::new(SyncMode::Automatic);
    let first = run_sync(&root, &token, &[], &policy);
    let first_revision = first["published"]["items"][0]["resultingRevision"]
        .as_str()
        .expect("first revision")
        .to_string();
    let content_after_first = task_file_content(&root, "TASK-1");
    assert_eq!(
        present_sync_report(&first).items[0].state,
        SyncItemState::AppliedLocal
    );

    let second = run_sync(&root, &token, &[], &policy);
    assert_eq!(
        second["items"][0]["outcome"],
        json!("converged"),
        "{second}"
    );
    assert_eq!(
        second["items"][0]["disposition"],
        json!("publish"),
        "{second}"
    );
    assert_eq!(
        second["published"]["items"][0]["resultingRevision"],
        json!(first_revision),
        "{second}"
    );
    assert_eq!(
        second["published"]["items"][0]["expectedRevision"],
        json!(first_revision),
        "{second}"
    );
    assert_eq!(task_file_content(&root, "TASK-1"), content_after_first);
    let presented_second = present_sync_report(&second);
    assert_eq!(presented_second.items[0].state, SyncItemState::AppliedLocal);
    assert_eq!(presented_second.confirmed_by_receipt, 0);
    assert_eq!(presented_second.awaiting_remote_confirmation, 1);
    assert_eq!(
        presented_second.headline_state(),
        SyncItemState::AppliedLocal
    );
    let _ = fs::remove_dir_all(&root);

    // Apply retry with the same batch: identical receipt, never replayed.
    let root = unique_project("hdb127-retry-apply");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    let apply = |root: &Path| {
        apply_change(
            &project(root),
            &token,
            &binding(root),
            Some("hdb127-retry-batch"),
            &PreloadedClaims::new(),
            NOW,
            None,
        )
        .expect("apply")
    };
    let first_apply = apply(&root);
    let content_after_apply = task_file_content(&root, "TASK-1");
    let second_apply = apply(&root);
    assert_eq!(second_apply["receipt"], first_apply["receipt"]);
    assert_eq!(
        second_apply["receipt"]["items"][0]["receiptId"],
        first_apply["receipt"]["items"][0]["receiptId"]
    );
    assert_eq!(task_file_content(&root, "TASK-1"), content_after_apply);
    let presented_apply = present_apply_value(&second_apply);
    assert_eq!(presented_apply.items[0].state, SyncItemState::AppliedLocal);
    assert_eq!(presented_apply.confirmed_by_receipt, 0);
    assert_eq!(presented_apply.awaiting_remote_confirmation, 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hdb127_permissions_hold_fail_closed_and_token_stays_reusable() {
    // Sensitive decision without its specific grant: held, nothing
    // written, and the same token publishes once the grant is given.
    let root = unique_project("hdb127-sensitive");
    write_task(&root, "TASK-1", "Alpha");
    let before = task_file_content(&root, "TASK-1");
    let token = preview_edit(
        &root,
        ChangeEdit {
            check_acceptance_criteria: vec![1],
            ..ChangeEdit::default()
        },
    );
    let held = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Automatic));
    let item = &held["items"][0];
    assert_eq!(item["disposition"], json!("hold-sensitive"), "{held}");
    assert_eq!(
        item["sensitiveDecisions"],
        json!(["accept-criteria"]),
        "{held}"
    );
    assert_eq!(
        item["missingAuthority"],
        json!(["accept-criteria"]),
        "{held}"
    );
    assert!(held["published"].is_null(), "{held}");
    assert_eq!(task_file_content(&root, "TASK-1"), before, "held run wrote");
    let presented_held = present_sync_report(&held);
    assert_eq!(presented_held.items[0].state, SyncItemState::Prepared);
    assert_eq!(presented_held.applied_local, 0);
    assert_eq!(presented_held.confirmed_by_receipt, 0);

    let granted = SyncPolicy::new(SyncMode::Automatic)
        .with_decisions(hodei_boards_core::DecisionAuthority::none().grant_accept_criteria());
    let published = run_sync(&root, &token, &[], &granted);
    assert_eq!(
        published["items"][0]["disposition"],
        json!("publish"),
        "{published}"
    );
    assert_eq!(
        published["items"][0]["missingAuthority"],
        json!([]),
        "{published}"
    );
    assert_eq!(
        present_sync_report(&published).items[0].state,
        SyncItemState::AppliedLocal
    );
    let granted_content = task_file_content(&root, "TASK-1");
    assert!(
        granted_content.contains("[x]") && granted_content.contains("criterion one"),
        "{granted_content}"
    );
    assert!(
        !granted_content.contains("- [ ] criterion one"),
        "{granted_content}"
    );
    let _ = fs::remove_dir_all(&root);

    // Assisted mode publishes only the allow-listed: unlisted is held.
    let root = unique_project("hdb127-assisted");
    write_task(&root, "TASK-1", "Alpha");
    let before = task_file_content(&root, "TASK-1");
    let token = preview_title(&root, "Beta");
    let unlisted = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Assisted));
    assert_eq!(
        unlisted["items"][0]["disposition"],
        json!("hold-not-listed"),
        "{unlisted}"
    );
    assert_eq!(
        unlisted["items"][0]["allowListed"],
        json!(false),
        "{unlisted}"
    );
    assert!(unlisted["published"].is_null(), "{unlisted}");
    assert_eq!(task_file_content(&root, "TASK-1"), before);
    assert_eq!(
        present_sync_report(&unlisted).items[0].state,
        SyncItemState::Prepared
    );
    let listed_policy = SyncPolicy::new(SyncMode::Assisted).with_allow("TASK-1");
    let listed = run_sync(&root, &token, &[], &listed_policy);
    assert_eq!(
        listed["items"][0]["disposition"],
        json!("publish"),
        "{listed}"
    );
    assert_eq!(load(&root, "TASK-1").title, "Beta");
    let _ = fs::remove_dir_all(&root);

    // Visible scope fails closed: an invisible task never publishes
    // or confirms, whatever the mode and grants say.
    let root = unique_project("hdb127-visible");
    write_task(&root, "TASK-1", "Alpha");
    let before = task_file_content(&root, "TASK-1");
    let token = preview_title(&root, "Beta");
    let invisible = sync_changes(
        &project(&root),
        &token,
        &binding(&root),
        &[],
        &PreloadedClaims::new(),
        NOW,
        &SyncPolicy::new(SyncMode::Automatic),
        Some(&std::collections::BTreeSet::new()),
    )
    .expect("sync with empty visible scope still reports");
    assert_ne!(
        invisible["items"][0]["outcome"],
        json!("converged"),
        "{invisible}"
    );
    assert!(invisible["published"].is_null(), "{invisible}");
    assert_eq!(task_file_content(&root, "TASK-1"), before);
    let presented_invisible = present_sync_report(&invisible);
    assert_eq!(presented_invisible.items[0].state, SyncItemState::Prepared);
    assert_eq!(presented_invisible.applied_local, 0);
    assert_eq!(presented_invisible.confirmed_by_receipt, 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hdb127_run_errors_abort_without_report_and_help_matches_real_binary() {
    // Library: an unknown preview token is a run error (Err with a
    // stable code), not a report, and writes nothing.
    let root = unique_project("hdb127-errors");
    write_task(&root, "TASK-1", "Alpha");
    let before = task_file_content(&root, "TASK-1");
    let error = sync_changes(
        &project(&root),
        "hdbprev1-00000000000000000000000000000000",
        &binding(&root),
        &[],
        &PreloadedClaims::new(),
        NOW,
        &SyncPolicy::new(SyncMode::Automatic),
        None,
    )
    .expect_err("unknown token must abort");
    assert_eq!(error.code(), "NOT_FOUND", "{error:?}");
    assert_eq!(task_file_content(&root, "TASK-1"), before);

    // CLI: the same failure prints the stable code and exits 1.
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            "hdbprev1-00000000000000000000000000000000",
            "--mode",
            "automatic",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(!ok, "stdout: {stdout} stderr: {stderr}");
    assert!(
        stderr.contains("NOT_FOUND"),
        "stderr: {stderr} stdout: {stdout}"
    );
    let _ = fs::remove_dir_all(&root);

    // Help executed from the real binary documents every guarantee
    // this task pins, using the same JSON keys the runs below emit.
    let (ok, help, stderr) = run_cli(Path::new("."), &["sync", "--help"]);
    assert!(ok, "stderr: {stderr}");
    for word in [
        "prepared",
        "applied_local",
        "pending_remote",
        "confirmed_by_receipt",
        "never claim this state",
        "conflict-retained",
        "items[].conflicts",
        "preservedCandidate",
        "hold-sensitive",
        "hold-not-listed",
        "missingAuthority",
        "sensitiveDecisions",
        "Retry:",
        "Cancellation:",
        "no cancel flag or token",
        "Errors and exit status:",
        "NOT_FOUND",
    ] {
        assert!(help.contains(word), "sync --help missing {word}: {help}");
    }

    // Executed JSON carries the documented conflict/hold keys.
    let root = unique_project("hdb127-help-json");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_edit(
        &root,
        ChangeEdit {
            check_acceptance_criteria: vec![1],
            ..ChangeEdit::default()
        },
    );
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
    let item = &report["items"][0];
    assert_eq!(item["disposition"], json!("hold-sensitive"), "{report}");
    assert_eq!(
        item["missingAuthority"],
        json!(["accept-criteria"]),
        "{report}"
    );
    assert_eq!(
        item["sensitiveDecisions"],
        json!(["accept-criteria"]),
        "{report}"
    );
    assert!(item.get("conflicts").is_some(), "{report}");
    assert!(item.get("preservedCandidate").is_some(), "{report}");
    assert_eq!(
        report["presentation"]["items"][0]["state"],
        json!("prepared"),
        "{report}"
    );

    // Retry through the real binary with the missing grant on the
    // same token: publishes locally, still pending remote.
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
            "--authorize-accept-criteria",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    assert_eq!(
        report["presentation"]["items"][0]["state"],
        json!("applied_local"),
        "{report}"
    );
    assert_eq!(
        report["presentation"]["summary"]["confirmedByReceipt"],
        json!(0),
        "{report}"
    );
    let granted_content = task_file_content(&root, "TASK-1");
    assert!(
        granted_content.contains("[x]") && granted_content.contains("criterion one"),
        "{granted_content}"
    );
    assert!(
        !granted_content.contains("- [ ] criterion one"),
        "{granted_content}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hdb127_cli_conflict_report_exits_zero_and_presents_prepared() {
    // A completed report listing a conflict is not a run failure:
    // single-run CLI exits 0 and presents the item as prepared.
    let root = unique_project("hdb127-cli-conflict");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    // The current file moves after the preview: local race.
    let path = load(&root, "TASK-1").file_path.expect("path");
    let raced = fs::read_to_string(&path)
        .expect("content")
        .replace("title: Alpha", "title: Gamma");
    fs::write(&path, raced).expect("race the file");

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
    assert!(
        ok,
        "conflict report must exit 0; stderr: {stderr} stdout: {stdout}"
    );
    assert!(stdout.contains("outcome=conflicted"), "{stdout}");
    assert!(stdout.contains("disposition=conflict-retained"), "{stdout}");
    assert!(stdout.contains("state=prepared"), "{stdout}");
    assert!(stdout.contains("remotePending=true"), "{stdout}");
    assert!(stdout.contains("confirmedByReceipt=0"), "{stdout}");
    // The newer current file is never overwritten by the conflict.
    assert_eq!(load(&root, "TASK-1").title, "Gamma");

    // JSON form carries the documented conflict keys verbatim.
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
    assert_eq!(
        report["items"][0]["outcome"],
        json!("conflicted"),
        "{report}"
    );
    assert_eq!(
        report["items"][0]["preservedCandidate"],
        json!(true),
        "{report}"
    );
    assert_eq!(
        report["items"][0]["conflicts"][0]["remote"],
        json!("Gamma"),
        "{report}"
    );
    assert_eq!(
        report["presentation"]["items"][0]["state"],
        json!("prepared"),
        "{report}"
    );
    let _ = fs::remove_dir_all(&root);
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

#[test]
fn hdb140_previous_version_fixture_reads_with_distinct_states() {
    // HDB-140 AC1: the presentation JSON emitted before this change
    // still reads back, prepared / applied_local / pending_remote /
    // confirmed_by_receipt stay distinct, and a local application
    // never reads as a remote receipt.
    let fixture = hdb140_boundary();
    let cases = fixture["syncPresentation"]["previousVersion"]
        .as_array()
        .expect("previousVersion cases");
    assert_eq!(cases.len(), 4);
    let expected_states = [
        SyncItemState::Prepared,
        SyncItemState::AppliedLocal,
        SyncItemState::PendingRemote,
        SyncItemState::ConfirmedByReceipt,
    ];
    for (case, expected) in cases.iter().zip(expected_states) {
        assert_eq!(case["name"], json!(expected.as_str()), "{case}");
        let presentation = SyncReportPresentation::from_json(&case["presentation"])
            .unwrap_or_else(|| panic!("previous version reads: {}", case["name"]));
        assert_eq!(presentation.items[0].state, expected, "{case}");
        assert_eq!(
            presentation.items[0].remote_pending(),
            expected != SyncItemState::ConfirmedByReceipt,
            "{case}"
        );
        // The candidate still emits exactly the previous wire shape.
        assert_eq!(presentation.to_json(), case["presentation"], "{case}");
    }
    let local_case = &cases[1];
    let local = SyncReportPresentation::from_json(&local_case["presentation"])
        .expect("applied_local fixture reads");
    assert_eq!(local.confirmed_by_receipt, 0);
    assert_eq!(local.awaiting_remote_confirmation, 1);
    assert!(!local.remote_receipt_present);
    assert!(!local.items[0].remote_receipt_confirmed);
}

#[test]
fn hdb140_inconsistent_fixture_cases_are_rejected() {
    // HDB-140 AC1: no reading path invents a remote receipt for a
    // merely local change, serialized or deserialized.
    let fixture = hdb140_boundary();
    let cases = fixture["syncPresentation"]["inconsistent"]
        .as_array()
        .expect("inconsistent cases");
    assert_eq!(cases.len(), 2);
    for case in cases {
        assert_eq!(
            SyncReportPresentation::from_json(&case["presentation"]),
            None,
            "{}",
            case["name"]
        );
    }
}
