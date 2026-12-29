//! Integration tests for HDB-242 (UXLAB-S05):
//! - AC1: create a subtask, modify AC, DoD, plan, notes, and assignee;
//!        reopen via CLI and MCP and compare Markdown, field order, and
//!        unknown frontmatter fields. Also verify omitted/clear/replace
//!        semantics and deferred Expediente/attachments loading.
//! - AC2: external edits must not overwrite the base when editing with a
//!        stale expected revision, and the revision guard blocks mismatches.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};

use hodei_boards::task_dossier::{
    check_dossier_revision_guard, dossier_tabs_local, DossierTabLoadOptions,
};
use hodei_boards_backlog::claims::task_revision;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_hodei-boards")
}

fn unique_project(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb242-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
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
        "project_name: \"DossierEditTest\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn run_cli(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(bin())
        .current_dir(root)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn run_json(root: &Path, args: &[&str]) -> Value {
    let out = run_cli(root, args);
    assert!(
        out.status.success(),
        "cli {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse cli json")
}

fn find_task_md(root: &Path, id: &str) -> PathBuf {
    let prefix = format!("{} - ", id.to_ascii_lowercase());
    fs::read_dir(root.join("backlog/tasks"))
        .expect("read tasks dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    let lower = name.to_ascii_lowercase();
                    lower.starts_with(&prefix) && lower.ends_with(".md")
                })
        })
        .unwrap_or_else(|| panic!("task markdown not found for {id}"))
}

struct McpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl McpClient {
    fn start(cwd: &Path) -> Self {
        let mut child = Command::new(bin())
            .arg("mcp")
            .arg("start")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mcp server");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            stdin: Some(stdin),
            lines,
            next_id: 1,
        };
        let _ = client.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "hdb242-test", "version": "1.0.0" }
            }),
        );
        client.notify("notifications/initialized", json!({}));
        client
    }

    fn send(&mut self, payload: &Value) {
        let mut line = serde_json::to_string(payload).expect("serialize jsonrpc");
        line.push('\n');
        let stdin = self.stdin.as_mut().expect("open stdin");
        stdin.write_all(line.as_bytes()).expect("write jsonrpc");
        stdin.flush().expect("flush jsonrpc");
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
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
            let line = self.lines.recv().expect("mcp response line");
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_u64) == Some(id) {
                return msg;
            }
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const PARENT_TASK_MD: &str = r#"---
id: TASK-1
title: Parent task
status: To Do
assignee:
  - alice
created_date: '2026-01-01T00:00:00Z'
labels:
  - ux
dependencies: []
custom_field: keep-me
vendor_meta: trace-42
---

## Description

Original description.

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 First criterion
- [x] #2 Second criterion
<!-- AC:END -->

## Definition of Done
<!-- DOD:BEGIN -->
- [ ] #1 Tests pass
<!-- DOD:END -->

## Implementation Plan

<!-- SECTION:PLAN:BEGIN -->
Initial plan
<!-- SECTION:PLAN:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Initial notes
<!-- SECTION:NOTES:END -->
"#;

#[test]
fn ac1_subtask_edit_preserves_order_unknown_fields_across_cli_and_mcp() {
    let root = unique_project("ac1");
    let parent_path = root.join("backlog/tasks/task-1 - Parent-task.md");
    fs::write(&parent_path, PARENT_TASK_MD).expect("write parent task");

    // 1. Create a subtask linked to TASK-1.
    let created = run_cli(&root, &["task", "create", "Child subtask", "-p", "TASK-1"]);
    assert!(
        created.status.success(),
        "subtask create failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );

    // 2. Edit AC, DoD, plan, notes, and assignee (ordered) while omitting unknown fields & description.
    let edited = run_cli(
        &root,
        &[
            "task",
            "edit",
            "TASK-1",
            "--ac",
            "Third criterion",
            "--check-ac",
            "1",
            "--dod",
            "Docs updated",
            "--check-dod",
            "1",
            "--plan",
            "Updated plan step 1\nUpdated plan step 2",
            "--notes",
            "Updated notes preserved",
            "-a",
            "carol,bob",
        ],
    );
    assert!(
        edited.status.success(),
        "task edit failed: {}",
        String::from_utf8_lossy(&edited.stderr)
    );

    // 3. Reopen Markdown and verify exact content, ordering, and unknown fields.
    let md_path = find_task_md(&root, "TASK-1");
    let md = fs::read_to_string(&md_path).expect("read edited markdown");
    assert!(md.contains("custom_field: keep-me"), "unknown field lost: {md}");
    assert!(md.contains("vendor_meta: trace-42"), "unknown field lost: {md}");
    assert!(md.contains("Original description."), "omitted description lost: {md}");
    assert!(md.contains("- [x] #1 First criterion\n- [x] #2 Second criterion\n- [ ] #3 Third criterion"));
    assert!(md.contains("- [x] #1 Tests pass\n- [ ] #2 Docs updated"));
    assert!(md.contains("Updated plan step 1\nUpdated plan step 2"));
    assert!(md.contains("Updated notes preserved"));

    // 4. Reopen via CLI JSON.
    let cli_view = run_json(&root, &["task", "view", "TASK-1", "--json"]);
    let cli_task = cli_view.get("task").unwrap_or(&cli_view);
    assert_eq!(cli_task["assignees"], json!(["carol", "bob"]));

    // 5. Reopen via real MCP stdio server (`task_view`).
    let mut mcp = McpClient::start(&root);
    let mcp_resp = mcp.request(
        "tools/call",
        json!({
            "name": "task_view",
            "arguments": { "id": "TASK-1" }
        }),
    );
    assert!(mcp_resp.get("error").is_none(), "mcp error: {mcp_resp}");
    let mcp_text = mcp_resp["result"]["content"][0]["text"]
        .as_str()
        .expect("mcp task_view text");
    assert!(mcp_text.contains("First criterion"), "mcp missing AC1: {mcp_text}");
    assert!(mcp_text.contains("Second criterion"), "mcp missing AC2: {mcp_text}");
    assert!(mcp_text.contains("Third criterion"), "mcp missing AC3: {mcp_text}");
    assert!(mcp_text.contains("Docs updated"), "mcp missing DoD2: {mcp_text}");
    assert!(mcp_text.contains("Updated plan step 1"), "mcp missing plan: {mcp_text}");
    assert!(mcp_text.contains("Updated notes preserved"), "mcp missing notes: {mcp_text}");
    assert!(mcp_text.contains("carol"), "mcp missing assignee carol: {mcp_text}");
    assert!(mcp_text.contains("bob"), "mcp missing assignee bob: {mcp_text}");
    drop(mcp);

    // 6. Verify 5-tab dossier projection defers Expediente & attachments by default.
    let evidence_dir = root.join("backlog/.evidence");
    fs::create_dir_all(&evidence_dir).expect("mkdir evidence");
    fs::write(evidence_dir.join("TASK-1.json"), "{corrupt-json").expect("write corrupt evidence");
    let attachments_dir = root.join("backlog/attachments/TASK-1");
    fs::create_dir_all(&attachments_dir).expect("mkdir attachments");
    fs::write(attachments_dir.join("diagram.txt"), "sample").expect("write attachment");

    let project = ProjectContext::open(&root).expect("open project");
    let deferred = dossier_tabs_local(
        &project,
        "TASK-1",
        Some("carol"),
        DossierTabLoadOptions::deferred(),
    )
    .expect("deferred tabs");
    assert_eq!(deferred.active_tab, "detail");
    assert_eq!(deferred.detail.assignee, vec!["carol", "bob"]);
    assert_eq!(
        deferred.detail.unknown_field_keys,
        vec!["custom_field", "vendor_meta"]
    );
    assert_eq!(deferred.detail.acceptance_criteria.len(), 3);
    assert_eq!(deferred.detail.definition_of_done.len(), 2);
    assert!(
        deferred
            .relations
            .subtasks
            .iter()
            .any(|id| id.starts_with("TASK-1.") || id == "TASK-2"),
        "expected created subtask in relations, got {:?}",
        deferred.relations.subtasks
    );
    assert!(!deferred.dossier.loaded);
    assert_eq!(deferred.dossier.status, "deferred");
    assert!(!deferred.dossier.evidence_loaded);
    assert!(!deferred.dossier.attachments_loaded);
    assert_eq!(
        deferred.deferred_sections,
        vec!["dossier".to_string(), "attachments".to_string()]
    );

    // Opening the Expediente tab loads evidence (surfacing corrupt store as unknown) and attachments.
    let opened = dossier_tabs_local(
        &project,
        "TASK-1",
        Some("carol"),
        DossierTabLoadOptions::from_query(Some("dossier"), None),
    )
    .expect("opened dossier tab");
    assert_eq!(opened.active_tab, "dossier");
    assert!(opened.dossier.loaded);
    assert!(opened.dossier.evidence_loaded);
    assert_eq!(opened.dossier.evidence_status, "unknown");
    assert!(opened.dossier.attachments_loaded);
    assert_eq!(opened.dossier.attachments_count, Some(1));
    assert!(opened.deferred_sections.is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_external_edit_does_not_overwrite_base_on_stale_revision() {
    let root = unique_project("ac2");
    let path = root.join("backlog/tasks/task-1 - Parent-task.md");
    fs::write(&path, PARENT_TASK_MD).expect("write task");

    let project = ProjectContext::open(&root).expect("open project");
    let loaded = task::load_all_tasks(&project).expect("load tasks");
    let base_rev = task_revision(&loaded[0]).expect("base revision");

    // Simulate an external edit on disk (e.g. another agent or editor).
    let external = PARENT_TASK_MD.replace("Initial notes", "External notes update");
    fs::write(&path, &external).expect("write external edit");
    let refreshed = task::load_all_tasks(&project).expect("reload tasks");
    let current_rev = task_revision(&refreshed[0]).expect("current revision");
    assert_ne!(base_rev, current_rev);

    // Dossier revision guard must reject the stale revision.
    assert!(check_dossier_revision_guard(&base_rev, &current_rev)
        .unwrap_err()
        .contains("TASK_CHANGED"));
    assert!(check_dossier_revision_guard(&current_rev, &current_rev).is_ok());

    // CLI edit with stale --expected-revision must fail and leave external Markdown intact.
    let attempt = run_cli(
        &root,
        &[
            "task",
            "edit",
            "TASK-1",
            "--notes",
            "Stale overwrite attempt",
            "--expected-revision",
            &base_rev,
        ],
    );
    assert!(
        !attempt.status.success(),
        "expected stale edit to fail, but succeeded"
    );
    let after = fs::read_to_string(&path).expect("read after rejected edit");
    assert_eq!(
        after, external,
        "stale edit must never overwrite external Markdown"
    );

    let _ = fs::remove_dir_all(&root);
}
