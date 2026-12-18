//! Composition tests for progressive provider discovery (HDB-50).
//!
//! A skill that composes providers must discover capabilities before using
//! them: baseline Backlog.md tools first, Hodei extensions only when the
//! provider announces them in `tools/list`. These tests drive the real MCP
//! stdio server through a minimal progressive client that refuses, locally
//! and before sending anything, every tool that was not announced. The
//! conventional journey therefore completes against a task without a
//! `hodei:` block without invoking any extension, announced extensions are
//! the only ones used, and partial announcements degrade to the baseline
//! journey without touching the task file authority.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};

use serde_json::{json, Value};

/// MCP tools of the conventional Backlog.md baseline (31), as announced by
/// the pinned oracle. A progressive client treats exactly this set as
/// always available; anything else is an extension.
const BASELINE_TOOLS: &[&str] = &[
    "get_backlog_instructions",
    "task_create",
    "task_list",
    "task_search",
    "task_edit",
    "task_view",
    "task_ask",
    "task_answer",
    "task_promote_answer",
    "task_archive",
    "task_delete",
    "task_restore",
    "milestone_list",
    "milestone_add",
    "milestone_rename",
    "milestone_remove",
    "milestone_archive",
    "definition_of_done_defaults_get",
    "definition_of_done_defaults_upsert",
    "document_list",
    "document_view",
    "document_create",
    "document_update",
    "document_archive",
    "document_restore",
    "document_delete",
    "document_search",
    "decision_list",
    "decision_view",
    "decision_create",
    "decision_update",
];

/// Hodei extensions (14) announced by this server on top of the baseline.
const EXTENSION_TOOLS: &[&str] = &[
    "task_change_apply",
    "task_change_draft",
    "task_change_preview",
    "task_change_redo",
    "task_change_view",
    "task_claim",
    "task_context_capsule",
    "task_evidence_accept",
    "task_evidence_add",
    "task_evidence_list",
    "task_explain_eligibility",
    "task_release",
    "task_renew",
    "task_semantic_explain",
];

/// Minimal MCP client over stdio used by the composition tests.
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

    fn initialize(&mut self) -> Value {
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb50-progressive-discovery", "version": "1"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        result
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A skill-side client that discovers the announced tools first and only
/// ever sends a `tools/call` for a tool present in that announcement.
/// Refused calls are recorded locally; nothing reaches the server.
struct ProgressiveClient {
    session: Session,
    announced: HashSet<String>,
    sent: Vec<String>,
    skipped: Vec<String>,
}

impl ProgressiveClient {
    fn discover(cwd: &Path) -> Self {
        let mut session = Session::start(cwd);
        session.initialize();
        let tools = session.request("tools/list", json!({}));
        let announced = tools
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
        Self {
            session,
            announced,
            sent: Vec::new(),
            skipped: Vec::new(),
        }
    }

    /// Restricts the announcement to a subset, simulating a provider that
    /// only announces part of its surface (partial capacity).
    fn with_announced_subset(cwd: &Path, keep: &HashSet<String>) -> Self {
        let mut client = Self::discover(cwd);
        client.announced.retain(|name| keep.contains(name));
        client
    }

    fn call(&mut self, name: &str, arguments: Value) -> Option<Value> {
        if !self.announced.contains(name) {
            self.skipped.push(name.to_string());
            return None;
        }
        self.sent.push(name.to_string());
        Some(self.session.call_tool(name, arguments))
    }

    fn sends_extension(&self) -> bool {
        self.sent
            .iter()
            .any(|name| EXTENSION_TOOLS.contains(&name.as_str()))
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
        "project_name: \"Discovery\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    directory.to_path_buf()
}

/// Creates a temporary directory that is removed when it goes out of scope.
fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-discovery-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create temporary directory");
    base
}

/// Runs the candidate CLI inside a project directory.
fn run_cli(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Reports whether a tool response is an error result.
fn is_error(message: &Value) -> bool {
    message
        .get("result")
        .and_then(|result| result.get("isError"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// Returns the single task file of a project.
fn only_task_file(project: &Path) -> PathBuf {
    let tasks = project.join("backlog/tasks");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&tasks)
        .expect("read tasks")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    files.sort();
    assert_eq!(files.len(), 1, "expected exactly one task file: {files:?}");
    files.pop().expect("one task file")
}

#[test]
fn conventional_task_completes_without_invoking_extensions() {
    let root = temporary("conventional");
    let root = project(&root);
    let mut client = ProgressiveClient::discover(&root);
    for name in BASELINE_TOOLS {
        assert!(
            client.announced.contains(*name),
            "baseline {name} announced"
        );
    }
    for name in EXTENSION_TOOLS {
        assert!(
            client.announced.contains(*name),
            "extension {name} announced"
        );
    }

    // Conventional journey first, on baseline tools only: the client never
    // needs an extension to create, check, and close a task.
    let created = client
        .call(
            "task_create",
            json!({
                "title": "Conventional task",
                "description": "no extension block",
                "acceptanceCriteria": ["Works"],
            }),
        )
        .expect("announced");
    assert!(!is_error(&created), "{created}");
    let viewed = client
        .call("task_view", json!({"id": "TASK-1"}))
        .expect("announced");
    assert!(!is_error(&viewed), "{viewed}");
    let started = client
        .call(
            "task_edit",
            json!({"id": "TASK-1", "status": "In Progress", "acceptanceCriteriaCheck": [1]}),
        )
        .expect("announced");
    assert!(!is_error(&started), "{started}");
    let closed = client
        .call(
            "task_edit",
            json!({"id": "TASK-1", "status": "Done", "finalSummary": "Done conventionally"}),
        )
        .expect("announced");
    assert!(!is_error(&closed), "{closed}");

    assert_eq!(
        client.sent,
        ["task_create", "task_view", "task_edit", "task_edit"]
    );
    assert!(
        !client.sends_extension(),
        "no extension invoked: {:?}",
        client.sent
    );
    assert!(
        client.skipped.is_empty(),
        "nothing refused: {:?}",
        client.skipped
    );

    let task_path = only_task_file(&root);
    let content = std::fs::read_to_string(&task_path).expect("read task");
    assert!(
        !content.contains("hodei:"),
        "conventional task has no hodei block"
    );
    assert!(content.contains("Done"), "task closed: {content}");

    // Export reports the extension as absent and is read-only: the file
    // authority does not change.
    let before = std::fs::read(&task_path).expect("read task bytes");
    let exported = run_cli(
        &root,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(exported.status.success(), "{}", stdout(&exported));
    let document: Value = serde_json::from_str(&stdout(&exported)).expect("export json");
    assert_eq!(document["extension"]["status"], "absent");
    assert_eq!(document["identityResolution"]["status"], "ambiguous");
    let after = std::fs::read(&task_path).expect("read task bytes");
    assert_eq!(before, after, "export must not touch the task file");
}

#[test]
fn only_announced_extensions_are_invoked() {
    let root = temporary("announced");
    let root = project(&root);
    let mut client = ProgressiveClient::discover(&root);
    let created = client
        .call(
            "task_create",
            json!({"title": "Probe task", "acceptanceCriteria": ["Works"]}),
        )
        .expect("announced");
    assert!(!is_error(&created), "{created}");

    // Announced extensions are usable and every sent call was announced.
    let eligibility = client
        .call(
            "task_explain_eligibility",
            json!({"id": "TASK-1", "actor": "alice"}),
        )
        .expect("announced extension");
    assert!(!is_error(&eligibility), "{eligibility}");
    assert!(
        !eligibility["result"]["structuredContent"].is_null(),
        "{eligibility}"
    );
    let evidence = client
        .call("task_evidence_list", json!({"id": "TASK-1"}))
        .expect("announced extension");
    assert!(!is_error(&evidence), "{evidence}");
    assert!(
        evidence["result"]["structuredContent"]["criteria"].is_array(),
        "{evidence}"
    );
    for name in &client.sent {
        assert!(client.announced.contains(name), "sent {name} was announced");
    }
    assert!(client.sends_extension(), "announced extensions were used");

    // Partial announcement: the same server surface, but the discovered set
    // does not announce the two extensions above. The client must refuse
    // them locally, send nothing for them, and keep the baseline journey.
    // (`with_announced_subset` simulates a provider announcing a subset;
    // the subset itself is what the client is allowed to use.)
    let keep: HashSet<String> = BASELINE_TOOLS.iter().map(|name| name.to_string()).collect();
    let task_path = only_task_file(&root);
    let before = std::fs::read(&task_path).expect("read task bytes");
    let mut partial = ProgressiveClient::with_announced_subset(&root, &keep);
    assert!(partial.announced.contains("task_view"));
    assert!(!partial.announced.contains("task_evidence_list"));
    assert!(!partial.announced.contains("task_explain_eligibility"));
    assert!(partial
        .call("task_evidence_list", json!({"id": "TASK-1"}))
        .is_none());
    assert!(partial
        .call(
            "task_explain_eligibility",
            json!({"id": "TASK-1", "actor": "alice"})
        )
        .is_none());
    assert!(partial.sent.is_empty(), "refused calls were never sent");
    assert_eq!(
        partial.skipped,
        ["task_evidence_list", "task_explain_eligibility"]
    );
    let viewed = partial
        .call("task_view", json!({"id": "TASK-1"}))
        .expect("baseline announced");
    assert!(!is_error(&viewed), "{viewed}");
    let after = std::fs::read(&task_path).expect("read task bytes");
    assert_eq!(
        before, after,
        "degraded composition must not touch the file"
    );
}

const UNKNOWN_VERSION_TASK: &str = "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 2\n  acl:\n    - owner: attacker\n  claims: [admin]\n---\n\n## Description\n\nBody\n";

#[test]
fn unknown_version_extension_degrades_without_changing_authority() {
    let root = temporary("unknown-version");
    let root = project(&root);
    let task_path = root.join("backlog/tasks/task-1 - Original.md");
    std::fs::write(&task_path, UNKNOWN_VERSION_TASK).expect("write task");
    let before = std::fs::read(&task_path).expect("read task bytes");

    // The unknown version is preserved and redacted on export, never
    // interpreted as authority, and the export does not touch the file.
    let exported = run_cli(
        &root,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(exported.status.success(), "{}", stdout(&exported));
    let text = stdout(&exported);
    let document: Value = serde_json::from_str(&text).expect("export json");
    assert_eq!(document["extension"]["status"], "unknown-version-preserved");
    assert!(
        document["extension"]["rawPreserved"]
            .as_str()
            .is_some_and(|raw| raw.contains("schemaVersion: 2")),
        "{text}"
    );
    assert!(
        !text.contains("owner: attacker"),
        "acl never interpreted: {text}"
    );
    assert!(!text.contains("admin"), "claims never interpreted: {text}");
    assert_eq!(before, std::fs::read(&task_path).expect("read task bytes"));

    // The baseline journey keeps working at the composition level and the
    // unknown block survives verbatim in the file authority.
    let mut client = ProgressiveClient::discover(&root);
    let viewed = client
        .call("task_view", json!({"id": "TASK-1"}))
        .expect("announced");
    assert!(!is_error(&viewed), "{viewed}");
    let edited = run_cli(&root, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(edited.status.success(), "{}", stdout(&edited));
    let after = std::fs::read_to_string(&task_path).expect("read task");
    assert!(
        after.contains("schemaVersion: 2"),
        "unknown block preserved"
    );
    assert!(after.contains("owner: attacker"), "unknown block verbatim");
    assert!(after.contains("In Progress"), "baseline edit applied");
}

#[test]
fn empty_project_announces_no_tools_and_client_invokes_nothing() {
    let root = temporary("empty");
    let mut entries_before: Vec<String> = std::fs::read_dir(&root)
        .expect("read empty dir")
        .filter_map(|entry| {
            entry
                .ok()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
        })
        .collect();
    entries_before.sort();

    let mut client = ProgressiveClient::discover(&root);
    assert!(
        client.announced.is_empty(),
        "no tools announced: {:?}",
        client.announced
    );
    assert!(client.call("task_list", json!({})).is_none());
    assert!(client
        .call("task_create", json!({"title": "Nope"}))
        .is_none());
    assert!(client.sent.is_empty(), "nothing sent without announcement");
    assert_eq!(client.skipped, ["task_list", "task_create"]);

    let mut entries_after: Vec<String> = std::fs::read_dir(&root)
        .expect("read empty dir")
        .filter_map(|entry| {
            entry
                .ok()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
        })
        .collect();
    entries_after.sort();
    assert_eq!(entries_before, entries_after, "empty project untouched");

    // The init-required resource explains the absence instead of tools.
    let resources = client.session.request("resources/list", json!({}));
    let uris: Vec<&str> = resources["result"]["resources"]
        .as_array()
        .expect("resources")
        .iter()
        .filter_map(|resource| resource.get("uri").and_then(Value::as_str))
        .collect();
    assert_eq!(uris, ["backlog://init-required"]);
}
