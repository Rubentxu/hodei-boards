//! Pilot single-declaration tests (HDB-123 / R2-DT-09).
//!
//! `task.list` and `task.edit` declare identifier, aliases,
//! schema, effects and version once in
//! `capabilities::PILOT_CAPABILITIES`; the catalog and the MCP
//! announcement must both derive from it. These tests pin the
//! declaration against the live catalog (CLI), the live MCP
//! `tools/list` schemas, the pinned asset, and the real handlers,
//! and prove execution revalidates profile and schema per call.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};

use serde_json::{json, Value};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE");
    command
}

/// Writes a minimal project configuration and returns the root.
fn project(directory: &Path, extra_config: &str) -> PathBuf {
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
            "project_name: \"Pilot\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n{extra_config}"
        ),
    )
    .expect("write config");
    directory.to_path_buf()
}

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-cappilot-{name}-{}-{}",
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

/// Minimal MCP stdio session, as in the discovery tests.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Session {
    fn start(cwd: &Path, hosted: bool) -> Self {
        let mut command = binary();
        command
            .arg("mcp")
            .arg("start")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if hosted {
            command.env("HODEI_BOARDS_HOSTED_MODE", "1");
        }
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
                "clientInfo": {"name": "hdb123-pilot", "version": "1"}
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

#[test]
fn pilot_announcement_matches_catalog_pinned_asset_and_handlers() {
    let root = project(&temporary("match"), "");
    let discovered = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(discovered.status.success(), "{}", stdout(&discovered));
    let document: Value = serde_json::from_str(&stdout(&discovered)).expect("catalog json");

    // No duplicate capability ids or MCP aliases anywhere, and
    // each pilot appears exactly once.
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
    for pilot_id in ["task.list", "task.edit"] {
        assert!(ids.contains(pilot_id), "{pilot_id} missing");
    }

    let mut session = Session::start(&root, false);
    session.initialize();
    let tools: std::collections::HashMap<String, Value> = session
        .listed_tools()
        .into_iter()
        .filter_map(|tool| {
            tool["name"]
                .as_str()
                .map(|name| (name.to_string(), tool.clone()))
        })
        .collect();

    // The pinned asset is the compatibility record of the pilots:
    // name, description and title must equal the declaration that
    // both live surfaces now derive from.
    let pinned_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mcp/tools.json");
    let pinned: Value =
        serde_json::from_str(&std::fs::read_to_string(pinned_path).expect("pinned asset"))
            .expect("pinned json");

    for (capability_id, tool_name) in [("task.list", "task_list"), ("task.edit", "task_edit")] {
        let entry = catalog_entry(&document, capability_id);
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

        // Description: MCP carries the declared text; the catalog
        // carries the same text plus only the declared narrower
        // WebMCP note (task.edit), never a different description.
        let mcp_description = tool["description"].as_str().expect("mcp description");
        let catalog_description = entry["description"].as_str().expect("description");
        assert!(
            catalog_description.starts_with(mcp_description),
            "{capability_id} descriptions diverged: {catalog_description:?} vs {mcp_description:?}"
        );
        assert_eq!(
            tool["annotations"]["title"], entry["title"],
            "{capability_id} title drifted"
        );
        // Every hint is published explicitly and equals the
        // annotations `describe` derives for this capability.
        for hint in ["readOnlyHint", "destructiveHint", "idempotentHint"] {
            assert_eq!(
                tool["annotations"][hint], entry["annotations"][hint],
                "{capability_id} {hint} drifted"
            );
        }

        let pinned_entry = pinned["tools"]
            .as_array()
            .expect("pinned tools")
            .iter()
            .find(|tool| tool["name"].as_str() == Some(tool_name))
            .unwrap_or_else(|| panic!("{tool_name} missing from pinned asset"));
        assert_eq!(
            pinned_entry["description"].as_str(),
            Some(mcp_description),
            "{tool_name} pinned description drifted from declaration"
        );
        assert_eq!(
            pinned_entry["annotations"]["title"], entry["title"],
            "{tool_name} pinned title drifted from declaration"
        );
    }

    // Handlers exist: a minimal valid call per pilot reaches
    // dispatch (never protocol "Tool not found", never stopped
    // at pre-dispatch schema validation).
    for (tool_name, arguments) in [
        ("task_list", json!({})),
        ("task_edit", json!({"id": "TASK-1"})),
    ] {
        let response = session.call_tool(tool_name, arguments);
        assert_ne!(
            response["error"]["code"].as_i64(),
            Some(-32602),
            "{tool_name} has no handler: {response}"
        );
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            !text.starts_with("Validation failed:"),
            "{tool_name} probe stopped at validation: {response}"
        );
    }
    drop(session);

    // CLI handlers exist behind the declared help probes.
    for probe in [["task", "list"], ["task", "edit"]] {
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
fn pilot_project_property_is_a_declared_conditional_not_drift() {
    let root = project(&temporary("projects"), "projects: [\"Core\", \"Web\"]\n");

    let mut session = Session::start(&root, false);
    session.initialize();
    let tools: std::collections::HashMap<String, Value> = session
        .listed_tools()
        .into_iter()
        .filter_map(|tool| {
            tool["name"]
                .as_str()
                .map(|name| (name.to_string(), tool.clone()))
        })
        .collect();
    drop(session);

    // The catalog is configuration-free: it publishes the base
    // property set and declares `project` as conditional.
    let discovered = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(discovered.status.success(), "{}", stdout(&discovered));
    let document: Value = serde_json::from_str(&stdout(&discovered)).expect("catalog json");
    for (capability_id, tool_name) in [("task.list", "task_list"), ("task.edit", "task_edit")] {
        let entry = catalog_entry(&document, capability_id);
        assert_eq!(
            entry["input"]["conditionalProperties"],
            json!(["project"]),
            "{capability_id} must declare the conditional property"
        );
        assert!(
            entry["input"]["conditionalNote"]
                .as_str()
                .is_some_and(|note| note.contains("project")),
            "{capability_id} conditional note missing"
        );
        let base = string_set(&entry["input"]["properties"]);
        assert!(
            !base.contains("project"),
            "{capability_id} base must exclude project"
        );
        let mut expected = base;
        expected.insert("project".to_string());
        let tool = tools.get(tool_name).expect("pilot tool announced");
        assert_eq!(
            property_names(&tool["inputSchema"]),
            expected,
            "{tool_name} live schema must equal base plus declared conditional"
        );
    }
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn pilot_execution_revalidates_schema_and_profile_per_call() {
    let root = project(&temporary("revalidate"), "");
    let mut session = Session::start(&root, false);
    session.initialize();

    // Schema validation re-runs at execution from the fresh
    // project configuration: a call without the required `id`
    // fails validation here even though discovery describes
    // task.edit as available.
    let invalid = session.call_tool("task_edit", json!({}));
    assert_eq!(
        invalid["result"]["structuredContent"]["code"],
        json!("VALIDATION_ERROR"),
        "execution must revalidate schema per call: {invalid}"
    );
    drop(session);

    // The hosted profile gate re-checks before serving anything:
    // the local MCP entry point refuses to start in hosted mode,
    // so no cached local description can be executed there. (In
    // an already-running local server the same gate refuses each
    // non-discovery tool call; see `call_tool_inner`.)
    let mut hosted = binary();
    hosted
        .arg("mcp")
        .arg("start")
        .current_dir(&root)
        .env("HODEI_BOARDS_HOSTED_MODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = hosted.spawn().expect("spawn hosted MCP");
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"hdb123-pilot\",\"version\":\"1\"}}}\n");
        let _ = stdin.flush();
    }
    let output = child.wait_with_output().expect("hosted MCP output");
    assert!(
        !output.status.success(),
        "hosted MCP must refuse to serve: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("hosted profile"),
        "hosted refusal must be explicit: {stderr}"
    );
    std::fs::remove_dir_all(&root).ok();
}
