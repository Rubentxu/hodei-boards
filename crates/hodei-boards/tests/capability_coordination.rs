//! Coordination single-declaration tests (HDB-145 / R3-14).
//!
//! `task.next`, `task.claim`, `task.renew` and `task.release`
//! declare identifier, aliases, schema, effects and version once
//! in `capabilities::COORDINATION_CAPABILITIES`, reusing the
//! HDB-123 pilot mechanism; the catalog and the MCP announcement
//! must both derive from it. These tests pin the declaration
//! against the live catalog (CLI), the live MCP `tools/list`
//! schemas, the pinned asset and the real handlers, prove a
//! read-only actor receives none of the family, and prove
//! execution revalidates destination, holder and generation per
//! call. The unit detector for a duplicated alias lives in
//! `capabilities.rs` (`a_duplicated_alias_fails_the_detector_by_name`).

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};

use hodei_boards::capabilities::{missing_coordination_handlers, AnnouncedHandler, Surface};
use serde_json::{json, Value};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE");
    command
}

/// Writes a minimal project with one eligible task and returns the root.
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
        "\"project_name\": \"Coordination\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    std::fs::write(
        backlog.join("tasks/task-1 - Title TASK-1.md"),
        "---\nid: TASK-1\ntitle: Title TASK-1\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n",
    )
    .expect("write task");
    directory.to_path_buf()
}

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-capcoord-{name}-{}-{}",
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

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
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
                "clientInfo": {"name": "hdb145-coordination", "version": "1"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn listed_tools(&mut self) -> Vec<Value> {
        let listed = self.request("tools/list", json!({}));
        listed["result"]["tools"]
            .as_array()
            .expect("tools array")
            .clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn catalog_entry<'a>(document: &'a Value, id: &str) -> &'a Value {
    document["capabilities"]
        .as_array()
        .expect("capabilities array")
        .iter()
        .find(|entry| entry["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("{id} missing from catalog"))
}

fn listed_ids(document: &Value) -> HashSet<String> {
    document["capabilities"]
        .as_array()
        .expect("capabilities array")
        .iter()
        .filter_map(|entry| entry["id"].as_str().map(str::to_string))
        .collect()
}

fn string_set(value: &Value) -> HashSet<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn property_names(schema: &Value) -> HashSet<String> {
    schema["properties"]
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default()
}

const COORDINATION: [(&str, Option<&str>); 4] = [
    ("task.next", None),
    ("task.claim", Some("task_claim")),
    ("task.renew", Some("task_renew")),
    ("task.release", Some("task_release")),
];

#[test]
fn coordination_announcement_matches_catalog_pinned_asset_and_handlers() {
    let root = project(&temporary("match"));
    let discovered = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(discovered.status.success(), "{}", stdout(&discovered));
    let document: Value = serde_json::from_str(&stdout(&discovered)).expect("catalog json");

    // No duplicate capability ids or MCP aliases anywhere, and
    // each coordination operation appears exactly once.
    let entries = document["capabilities"].as_array().expect("entries");
    let mut ids = HashSet::new();
    let mut aliases = HashSet::new();
    for entry in entries {
        assert!(
            ids.insert(entry["id"].as_str().expect("id").to_string()),
            "duplicate capability id {}",
            entry["id"]
        );
        if let Some(alias) = entry["handles"]["mcp"].as_str() {
            assert!(aliases.insert(alias.to_string()), "duplicate alias {alias}");
        }
    }
    for (capability_id, _) in COORDINATION {
        assert!(ids.contains(capability_id), "{capability_id} missing");
    }

    let mut session = Session::start(&root);
    session.initialize();
    let tools: HashMap<String, Value> = session
        .listed_tools()
        .into_iter()
        .filter_map(|tool| {
            tool["name"]
                .as_str()
                .map(|name| (name.to_string(), tool.clone()))
        })
        .collect();

    let pinned_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mcp/tools.json");
    let pinned: Value =
        serde_json::from_str(&std::fs::read_to_string(pinned_path).expect("pinned asset"))
            .expect("pinned json");

    for (capability_id, tool_name) in COORDINATION {
        let entry = catalog_entry(&document, capability_id);
        assert_eq!(entry["permission"], json!("write"), "{capability_id}");
        assert_eq!(entry["effects"], json!("write"), "{capability_id}");
        assert_eq!(entry["idempotent"], json!(false), "{capability_id}");
        assert!(
            entry["handles"]["webmcp"].is_null(),
            "{capability_id} on webmcp"
        );

        match tool_name {
            None => {
                // task.next: CLI-only by declaration, unchanged.
                assert_eq!(entry["handles"]["cli"], json!("task next [options]"));
                assert!(
                    entry["handles"]["mcp"].is_null(),
                    "task.next must announce no MCP tool: {entry}"
                );
                assert!(
                    !tools.contains_key("task_next"),
                    "task_next must not be announced"
                );
                assert_eq!(entry["input"]["required"], json!([]));
                assert_eq!(
                    string_set(&entry["input"]["properties"]),
                    HashSet::from(["actor".to_string(), "claim".to_string()])
                );
            }
            Some(tool_name) => {
                let tool = tools
                    .get(tool_name)
                    .unwrap_or_else(|| panic!("{tool_name} not announced by MCP"));
                assert_eq!(entry["handles"]["mcp"], json!(tool_name), "{capability_id}");

                // Schema: catalog input and live MCP schema agree.
                assert_eq!(
                    string_set(&entry["input"]["required"]),
                    string_set(&tool["inputSchema"]["required"]),
                    "{capability_id} required drifted"
                );
                assert_eq!(
                    string_set(&entry["input"]["properties"]),
                    property_names(&tool["inputSchema"]),
                    "{capability_id} properties drifted"
                );

                // Description and title: one text, no narrower
                // WebMCP surface to declare for this family.
                assert_eq!(
                    entry["description"], tool["description"],
                    "{capability_id} descriptions diverged"
                );
                assert_eq!(
                    tool["annotations"]["title"], entry["title"],
                    "{capability_id} title drifted"
                );
                // Every hint is published explicitly (write tools
                // state readOnlyHint=false) and equals the
                // annotations `describe` derives for the capability.
                for hint in ["readOnlyHint", "destructiveHint", "idempotentHint"] {
                    assert_eq!(
                        tool["annotations"][hint], entry["annotations"][hint],
                        "{capability_id} {hint} drifted"
                    );
                }

                // The pinned asset is the compatibility record:
                // description, title and schema must equal what
                // the single declaration now announces live.
                let pinned_entry = pinned["tools"]
                    .as_array()
                    .expect("pinned tools")
                    .iter()
                    .find(|tool| tool["name"].as_str() == Some(tool_name))
                    .unwrap_or_else(|| panic!("{tool_name} missing from pinned asset"));
                assert_eq!(
                    pinned_entry["description"], tool["description"],
                    "{tool_name} pinned description drifted from declaration"
                );
                assert_eq!(
                    pinned_entry["annotations"]["title"], entry["title"],
                    "{tool_name} pinned title drifted from declaration"
                );
                assert_eq!(
                    pinned_entry["schema"], tool["inputSchema"],
                    "{tool_name} pinned schema drifted from declaration"
                );
            }
        }
    }
    drop(session);

    // CLI handlers exist behind the declared help probes.
    for probe in [
        ["task", "next"],
        ["task", "claim"],
        ["task", "renew"],
        ["task", "release"],
    ] {
        let output = run_cli(&root, &[probe[0], probe[1], "--help"]);
        assert!(
            output.status.success(),
            "CLI help probe {probe:?} failed: {}",
            stdout(&output)
        );
    }
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn coordination_restricted_profile_receives_no_family_capability() {
    let root = project(&temporary("restricted"));

    // Read-only actor: discover excludes the whole family and
    // describe denies each operation by permission.
    let read_only = run_cli(
        &root,
        &["capabilities", "discover", "--json", "--permission", "read"],
    );
    assert!(read_only.status.success(), "{}", stdout(&read_only));
    let read_document: Value = serde_json::from_str(&stdout(&read_only)).expect("catalog json");
    let read_ids = listed_ids(&read_document);
    for (capability_id, _) in COORDINATION {
        assert!(
            !read_ids.contains(capability_id),
            "{capability_id} leaked to a read-only actor"
        );
    }
    for (capability_id, _) in COORDINATION {
        let described = run_cli(
            &root,
            &[
                "capabilities",
                "describe",
                capability_id,
                "--json",
                "--permission",
                "read",
            ],
        );
        assert!(!described.status.success(), "{capability_id} must deny");
        let document: Value = serde_json::from_str(&stdout(&described)).expect("describe json");
        assert_eq!(
            document["status"],
            json!("denied"),
            "{capability_id}: {document}"
        );
        assert_eq!(document["reason"], json!("permission-denied"), "{document}");
    }

    // Write actor: the whole family is announced on its surfaces.
    let write = run_cli(
        &root,
        &[
            "capabilities",
            "discover",
            "--json",
            "--permission",
            "write",
        ],
    );
    assert!(write.status.success(), "{}", stdout(&write));
    let write_document: Value = serde_json::from_str(&stdout(&write)).expect("catalog json");
    let write_ids = listed_ids(&write_document);
    for (capability_id, _) in COORDINATION {
        assert!(
            write_ids.contains(capability_id),
            "{capability_id} missing for write"
        );
    }

    // task.next on the MCP surface is absent, not denied: it has
    // no MCP handler to announce, before and after the extension.
    let absent = run_cli(
        &root,
        &[
            "capabilities",
            "describe",
            "task.next",
            "--json",
            "--surface",
            "mcp",
        ],
    );
    assert!(!absent.status.success());
    let document: Value = serde_json::from_str(&stdout(&absent)).expect("describe json");
    assert_eq!(document["status"], json!("absent"), "{document}");
    assert_eq!(document["reason"], json!("not-on-surface"), "{document}");

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn coordination_execution_revalidates_destination_holder_and_generation() {
    let root = project(&temporary("revalidate"));
    let mut observed: HashSet<AnnouncedHandler> = HashSet::new();
    let mut probe = |capability: &'static str, surface: Surface, handle: &'static str| {
        observed.insert(AnnouncedHandler {
            capability,
            surface,
            handle,
        });
    };

    // CLI next-work preview reaches its handler (announced CLI).
    let next = run_cli(&root, &["task", "next", "--json"]);
    assert!(next.status.success(), "{} {}", stdout(&next), stderr(&next));
    probe("task.next", Surface::Cli, "task next [options]");

    let mut session = Session::start(&root);
    session.initialize();

    // Unknown destination revalidates at execution: no such task
    // in the project corpus, however valid the announcement is.
    let unknown = session.call_tool("task_claim", json!({"id": "TASK-99", "actor": "alice"}));
    assert_eq!(unknown["result"]["isError"], json!(true), "{unknown}");

    // MCP claim reserves TASK-1 for alice at generation 1.
    let claimed = session.call_tool("task_claim", json!({"id": "TASK-1", "actor": "alice"}));
    assert_ne!(claimed["result"]["isError"], json!(true), "{claimed}");
    assert_eq!(
        claimed["result"]["structuredContent"]["generation"],
        json!(1),
        "{claimed}"
    );
    probe("task.claim", Surface::Mcp, "task_claim");

    // Execution revalidates the schema from the declaration per
    // call: release without the required generation never reaches
    // the handler, even though discovery describes it available.
    let no_generation =
        session.call_tool("task_release", json!({"id": "TASK-1", "actor": "alice"}));
    assert_eq!(
        no_generation["result"]["structuredContent"]["code"],
        json!("VALIDATION_ERROR"),
        "{no_generation}"
    );

    // Wrong holder and wrong generation both fail at execution
    // while alice holds generation 1.
    let wrong_holder = session.call_tool(
        "task_release",
        json!({"id": "TASK-1", "actor": "bob", "generation": 1}),
    );
    assert_eq!(
        wrong_holder["result"]["isError"],
        json!(true),
        "{wrong_holder}"
    );
    let wrong_generation = session.call_tool(
        "task_renew",
        json!({"id": "TASK-1", "actor": "alice", "generation": 9}),
    );
    assert_eq!(
        wrong_generation["result"]["isError"],
        json!(true),
        "{wrong_generation}"
    );
    assert_eq!(
        wrong_generation["result"]["structuredContent"]["code"],
        json!("CLAIM_CONFLICT"),
        "{wrong_generation}"
    );

    // CLI renew observes the same reservation the MCP claim made.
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
    let renewed_record: Value = serde_json::from_str(&stdout(&renewed_cli)).expect("renew json");
    assert_eq!(renewed_record["generation"], json!(1), "{renewed_record}");
    probe(
        "task.renew",
        Surface::Cli,
        "task renew <id> --actor <name> --generation <n>",
    );

    // MCP renew with the held generation succeeds, same store.
    let renewed_mcp = session.call_tool(
        "task_renew",
        json!({"id": "TASK-1", "actor": "alice", "generation": 1}),
    );
    assert_ne!(
        renewed_mcp["result"]["isError"],
        json!(true),
        "{renewed_mcp}"
    );
    assert_eq!(
        renewed_mcp["result"]["structuredContent"]["generation"],
        json!(1),
        "{renewed_mcp}"
    );
    probe("task.renew", Surface::Mcp, "task_renew");

    // MCP release frees the task; the CLI claim by bob then lands
    // on generation 2 fencing alice's token.
    let released_mcp = session.call_tool(
        "task_release",
        json!({"id": "TASK-1", "actor": "alice", "generation": 1}),
    );
    assert_ne!(
        released_mcp["result"]["isError"],
        json!(true),
        "{released_mcp}"
    );
    probe("task.release", Surface::Mcp, "task_release");

    let bob_claim = run_cli(
        &root,
        &["task", "claim", "TASK-1", "--actor", "bob", "--json"],
    );
    assert!(bob_claim.status.success(), "{}", stderr(&bob_claim));
    let bob_record: Value = serde_json::from_str(&stdout(&bob_claim)).expect("claim json");
    assert_eq!(bob_record["generation"], json!(2), "{bob_record}");
    probe("task.claim", Surface::Cli, "task claim <id> --actor <name>");

    // Stale generation revalidates at execution on MCP too: the
    // generation-1 token alice presents after succession fails.
    let stale = session.call_tool(
        "task_renew",
        json!({"id": "TASK-1", "actor": "alice", "generation": 1}),
    );
    assert_eq!(stale["result"]["isError"], json!(true), "{stale}");
    assert_eq!(
        stale["result"]["structuredContent"]["code"],
        json!("CLAIM_CONFLICT"),
        "{stale}"
    );
    let stale_text = stale["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(stale_text.contains("stale"), "{stale_text}");

    // CLI release completes the cross-interface lifecycle.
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
    probe(
        "task.release",
        Surface::Cli,
        "task release <id> --actor <name> --generation <n>",
    );
    drop(session);

    // Every handler the coordination declarations announce was
    // reached through a real call above.
    let missing = missing_coordination_handlers(&observed);
    assert!(
        missing.is_empty(),
        "announced coordination handlers without traversal: {missing:?}"
    );
    std::fs::remove_dir_all(&root).ok();
}
