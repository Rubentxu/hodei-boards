//! Discovery and catalog-detector tests (HDB-89 / DIST-API1).
//!
//! Criterion 1 drives `discover`/`describe` on the CLI, MCP and the
//! local API (the transport WebMCP uses): only capabilities available
//! to the actor, surface and version are announced, and an absent
//! capability (unknown, not on that surface, unsupported version) is
//! never conflated with a denied one (hosted profile or insufficient
//! presented permission). Criterion 3 is the detector: every declared
//! capability must have a real handler on each surface it claims
//! (MCP tools/call, CLI --help, the WebMCP bundle registration), the
//! announced MCP set must equal the catalog set, live input schemas
//! must match the catalog, and a golden snapshot pins the contract
//! so any change is deliberate.

use std::collections::{BTreeSet, HashSet};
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

/// Writes a minimal project configuration and returns the root.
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

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-capdiscovery-{name}-{}-{}",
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

fn run_cli_hosted(project: &Path, args: &[&str]) -> Output {
    binary()
        .current_dir(project)
        .env("NO_COLOR", "1")
        .env("HODEI_BOARDS_HOSTED_MODE", "1")
        .args(args)
        .output()
        .expect("run hodei-boards hosted")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn cli_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("CLI JSON output")
}

fn listed_ids(document: &Value) -> Vec<String> {
    document["capabilities"]
        .as_array()
        .expect("capabilities array")
        .iter()
        .filter_map(|entry| entry["id"].as_str().map(str::to_string))
        .collect()
}

/// Minimal MCP stdio session, as in the progressive-discovery tests.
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
                "clientInfo": {"name": "hdb89-discovery", "version": "1"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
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

fn structured(message: &Value) -> &Value {
    &message["result"]["structuredContent"]
}

fn error_code(message: &Value) -> Option<String> {
    structured(message)["code"].as_str().map(str::to_string)
}

/// Starts the local API (the WebMCP transport) on an ephemeral port.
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

#[test]
fn cli_discover_and_describe_filter_by_actor_surface_and_version() {
    let root = project(&temporary("cli"));
    let discovered = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(discovered.status.success(), "{}", stdout(&discovered));
    let document = cli_json(&discovered);
    assert_eq!(document["schemaVersion"], json!(1));
    assert_eq!(document["kind"], json!("capability-discovery"));
    // HDB-275: discover must carry the same build revision --version reports.
    let version_text = stdout(&run_cli(&root, &["--version"]));
    let version_revision = version_text
        .split("revision ")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .expect("revision in --version output");
    assert_eq!(document["revision"], json!(version_revision));
    let ids = listed_ids(&document);
    for expected in [
        "context.capsule",
        "context.explain",
        "task.explain",
        "task.view",
        "capabilities.discover",
        "capabilities.describe",
    ] {
        assert!(ids.contains(&expected.to_string()), "{expected} in {ids:?}");
    }
    for entry in document["capabilities"].as_array().expect("array") {
        for field in [
            "permission",
            "effects",
            "offline",
            "idempotent",
            "handles",
            "input",
            "output",
        ] {
            assert!(!entry[field].is_null(), "{field} missing in {entry}");
        }
    }

    // Top-level aliases answer the same document.
    let aliased = run_cli(&root, &["discover", "--surface", "webmcp", "--json"]);
    assert!(aliased.status.success(), "{}", stdout(&aliased));
    assert_eq!(
        listed_ids(&cli_json(&aliased)),
        ["task.board-cards", "task.create", "task.edit", "task.history-tasks", "task.search"]
    );

    // A read-only actor only sees read capabilities.
    let read_only = run_cli(
        &root,
        &["capabilities", "discover", "--permission", "read", "--json"],
    );
    let read_document = cli_json(&read_only);
    assert!(
        !listed_ids(&read_document).contains(&"task.create".to_string()),
        "write capability announced to read-only actor"
    );

    // Available, absent and denied stay distinct, with exit codes.
    let available = run_cli(&root, &["describe", "task.view", "--json"]);
    assert!(available.status.success(), "{}", stdout(&available));
    assert_eq!(cli_json(&available)["status"], json!("available"));

    let unknown = run_cli(&root, &["describe", "task.nope", "--json"]);
    assert_eq!(unknown.status.code(), Some(1));
    let unknown_doc = cli_json(&unknown);
    assert_eq!(unknown_doc["status"], json!("absent"));
    assert_eq!(unknown_doc["reason"], json!("unknown-capability"));
    assert!(unknown_doc["capability"].is_null());

    let not_on_surface = run_cli(
        &root,
        &[
            "capabilities",
            "describe",
            "context.explain",
            "--surface",
            "mcp",
            "--json",
        ],
    );
    assert_eq!(not_on_surface.status.code(), Some(1));
    assert_eq!(cli_json(&not_on_surface)["status"], json!("absent"));
    assert_eq!(cli_json(&not_on_surface)["reason"], json!("not-on-surface"));

    let denied = run_cli(
        &root,
        &["describe", "task.create", "--permission", "read", "--json"],
    );
    assert_eq!(denied.status.code(), Some(1));
    let denied_doc = cli_json(&denied);
    assert_eq!(denied_doc["status"], json!("denied"));
    assert_eq!(denied_doc["reason"], json!("permission-denied"));
    assert_eq!(denied_doc["capability"]["id"], json!("task.create"));

    let wrong_version = run_cli(
        &root,
        &["describe", "task.view", "--version", "99", "--json"],
    );
    assert_eq!(cli_json(&wrong_version)["status"], json!("absent"));
    assert_eq!(
        cli_json(&wrong_version)["reason"],
        json!("unsupported-version")
    );

    // Hosted mode: known capabilities are denied, unknown stay absent.
    let hosted_known = run_cli_hosted(&root, &["describe", "task.view", "--json"]);
    let hosted_doc = cli_json(&hosted_known);
    assert_eq!(hosted_doc["status"], json!("denied"));
    assert_eq!(hosted_doc["reason"], json!("hosted-profile"));
    let hosted_unknown = run_cli_hosted(&root, &["describe", "task.nope", "--json"]);
    assert_eq!(cli_json(&hosted_unknown)["status"], json!("absent"));

    // Help stays current: both verbs document the verdicts.
    let help = run_cli(&root, &["capabilities", "--help"]);
    assert!(help.status.success());
    let text = stdout(&help);
    assert!(
        text.contains("discover") && text.contains("describe"),
        "{text}"
    );
    assert!(text.contains("absent") && text.contains("denied"), "{text}");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn mcp_discover_and_describe_agree_with_cli() {
    let root = project(&temporary("mcp"));
    let mut session = Session::start(&root);
    session.initialize();

    let listed = session.request("tools/list", json!({}));
    let names: HashSet<String> = listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect();
    assert!(names.contains("capabilities_discover"), "{names:?}");
    assert!(names.contains("capabilities_describe"), "{names:?}");

    let discovered = session.call_tool(
        "capabilities_discover",
        json!({"surface": "webmcp", "actor": "alice"}),
    );
    let document = structured(&discovered).clone();
    assert_eq!(
        listed_ids(&document),
        ["task.board-cards", "task.create", "task.edit", "task.history-tasks", "task.search"]
    );
    assert_eq!(document["actor"], json!("alice"));
    // HDB-275: the MCP discovery document carries the build revision too.
    let version_text = stdout(&run_cli(&root, &["--version"]));
    let version_revision = version_text
        .split("revision ")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .expect("revision in --version output");
    assert_eq!(document["revision"], json!(version_revision));

    // Tool errors carry the description document under `details`.
    let absent = session.call_tool(
        "capabilities_describe",
        json!({"id": "task.view", "surface": "webmcp"}),
    );
    assert_eq!(error_code(&absent).as_deref(), Some("CAPABILITY_ABSENT"));
    assert_eq!(structured(&absent)["details"]["status"], json!("absent"));
    assert_eq!(
        structured(&absent)["details"]["reason"],
        json!("not-on-surface")
    );
    assert!(structured(&absent)["details"]["capability"].is_null());

    let unknown = session.call_tool("capabilities_describe", json!({"id": "task.nope"}));
    assert_eq!(error_code(&unknown).as_deref(), Some("CAPABILITY_ABSENT"));
    assert_eq!(
        structured(&unknown)["details"]["reason"],
        json!("unknown-capability")
    );

    let denied = session.call_tool(
        "capabilities_describe",
        json!({"id": "task.create", "permission": "read"}),
    );
    assert_eq!(error_code(&denied).as_deref(), Some("PERMISSION_DENIED"));
    assert_eq!(
        structured(&denied)["details"]["reason"],
        json!("permission-denied")
    );

    let available = session.call_tool("capabilities_describe", json!({"id": "task.view"}));
    assert_eq!(structured(&available)["status"], json!("available"));
    drop(session);
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn http_discover_and_describe_agree_with_cli() {
    let root = project(&temporary("http"));
    let address = start_server(&root).await;

    let (status, body) = http_get(address, "/api/capabilities/discover?surface=webmcp");
    assert_eq!(status, 200, "{body}");
    let document: Value = serde_json::from_str(&body).expect("discovery json");
    assert_eq!(
        listed_ids(&document),
        ["task.board-cards", "task.create", "task.edit", "task.history-tasks", "task.search"]
    );
    // HDB-275: the HTTP discovery document carries the build revision too.
    let version_text = stdout(&run_cli(&root, &["--version"]));
    let version_revision = version_text
        .split("revision ")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .expect("revision in --version output");
    assert_eq!(document["revision"], json!(version_revision));

    let (status, body) = http_get(address, "/api/capabilities/describe?id=task.view");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("json")["status"],
        json!("available")
    );

    let (status, body) = http_get(address, "/api/capabilities/describe?id=task.nope");
    assert_eq!(status, 404, "{body}");
    let document: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(document["status"], json!("absent"));
    assert_eq!(document["reason"], json!("unknown-capability"));

    let (status, body) = http_get(
        address,
        "/api/capabilities/describe?id=task.create&permission=read",
    );
    assert_eq!(status, 403, "{body}");
    let document: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(document["status"], json!("denied"));
    assert_eq!(document["reason"], json!("permission-denied"));

    std::fs::remove_dir_all(&root).ok();
}

/// Golden contract snapshot: `id|permission|effects|offline|idempotent|handles|required`.
/// Any catalog change must update this list deliberately.
const GOLDEN: &[&str] = &[
    "capabilities.describe|read|read-only|true|true|cli,mcp|id",
    "capabilities.discover|read|read-only|true|true|cli,mcp|",
    "change.apply|write|write|true|false|cli,mcp|actor,token",
    "change.draft|write|write|true|false|cli,mcp|actor,taskId,token",
    "change.preview|read|read-only|true|true|cli,mcp|actor,items",
    "change.redo|write|write|true|false|cli,mcp|actor,token",
    "change.view|read|read-only|true|true|cli,mcp|actor,token",
    "change.withdraw|write|write|true|true|cli,mcp|actor,token",
    "context.bootstrap|read|read-only|true|true|cli,mcp|",
    "context.capsule|read|read-only|true|true|cli,mcp|id",
    "context.explain|read|read-only|true|true|cli|",
    "decision.create|write|write|true|false|cli,mcp|title",
    "decision.list|read|read-only|true|true|cli,mcp|",
    "decision.update|write|write|true|false|cli,mcp|id",
    "decision.view|read|read-only|true|true|cli,mcp|id",
    "doc.archive|write|destructive|true|false|cli,mcp|id",
    "doc.create|write|write|true|false|cli,mcp|content,title",
    "doc.delete|write|destructive|true|false|cli,mcp|id",
    "doc.list|read|read-only|true|true|cli,mcp|",
    "doc.restore|write|write|true|false|cli,mcp|id",
    "doc.search|read|read-only|true|true|cli,mcp|query",
    "doc.update|write|write|true|false|cli,mcp|id",
    "doc.view|read|read-only|true|true|cli,mcp|id",
    "dod.get|read|read-only|true|true|mcp|",
    "dod.upsert|write|write|true|true|mcp|items",
    "evidence.accept|write|write|true|false|cli,mcp|acceptBy,id",
    "evidence.add|write|write|true|false|cli,mcp|id,method,producer,result",
    "evidence.list|read|read-only|true|true|cli,mcp|id",
    "instructions.get|read|read-only|true|true|cli,mcp|",
    "milestone.add|write|write|true|false|cli,mcp|name",
    "milestone.archive|write|destructive|true|false|cli,mcp|name",
    "milestone.list|read|read-only|true|true|cli,mcp|",
    "milestone.remove|write|destructive|true|false|cli,mcp|name",
    "milestone.rename|write|write|true|false|cli,mcp|from,to",
    "personal_remote.add|write|write|true|true|cli|name,url",
    "personal_remote.clone|write|write|false|true|cli|remote,space",
    "personal_remote.fetch|write|write|false|true|cli|remote",
    "personal_remote.list|read|read-only|true|true|cli|",
    "personal_remote.pull|write|write|false|true|cli|remote",
    "personal_remote.push|write|write|false|true|cli|remote",
    "personal_remote.status|read|read-only|true|true|cli|remote",
    "personal_remote.sync|write|write|false|true|cli|remote",
    "review.open|write|write|true|false|cli,mcp|actor,id",
    "review.show|read|read-only|true|true|cli,mcp|id",
    "review.verdict|write|write|true|false|cli,mcp|actor,id,reason,verdict",
    "sync.run|write|write|true|false|cli|actor,token",
    "task.answer|write|write|true|false|cli,mcp|body,id,number",
    "task.archive|write|destructive|true|false|cli,mcp|id",
    "task.ask|write|write|true|false|cli,mcp|body,id",
    "task.board-cards|read|read-only|true|true|cli,mcp,webmcp|",
    "task.claim|write|write|true|false|cli,mcp|actor,id",
    "task.create|write|write|true|false|cli,mcp,webmcp|title",
    "task.delete|write|destructive|true|false|cli,mcp|id",
    "task.edit|write|write|true|false|cli,mcp,webmcp|id",
    "task.explain|read|read-only|true|true|cli,mcp|id",
    "task.history-tasks|read|read-only|true|true|cli,mcp,webmcp|",
    "task.list|read|read-only|true|true|cli,mcp|",
    "task.next|write|write|true|false|cli|",
    "task.promote-answer|write|write|true|true|cli,mcp|id,number",
    "task.release|write|write|true|false|cli,mcp|actor,generation,id",
    "task.renew|write|write|true|false|cli,mcp|actor,generation,id",
    "task.restore|write|write|true|false|cli,mcp|id",
    "task.search|read|read-only|true|true|cli,mcp,webmcp|",
    "task.semantic-explain|read|read-only|true|true|cli,mcp|id",
    "task.view|read|read-only|true|true|cli,mcp|id",
    "task.why|read|read-only|true|true|cli|id",
    "watch.feed|read|read-only|true|true|cli|actor",
];

/// Synthesizes one schema-valid value for a field, by its declared
/// type, enum and constraints, with name-based defaults for strings
/// (ids point at TASK-1, actors at "probe", dates at fixed values).
/// The server validator enforces required presence, types, length,
/// numeric bounds, enum membership and array items, but not nested
/// object requirements, so objects synthesize as empty.
fn synthetic_value(name: &str, schema: &Value) -> Value {
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        if let Some(first) = options.first() {
            return first.clone();
        }
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("array") => {
            let items = schema
                .get("items")
                .cloned()
                .unwrap_or_else(|| json!({"type": "string"}));
            if schema.get("maxItems").and_then(Value::as_u64) == Some(0) {
                json!([])
            } else {
                json!([synthetic_value(name, &items)])
            }
        }
        Some("object") => json!({}),
        Some("boolean") => json!(false),
        Some("integer") => {
            let minimum = schema.get("minimum").and_then(Value::as_i64).unwrap_or(1);
            json!(minimum.max(1))
        }
        Some("number") => {
            let minimum = schema.get("minimum").and_then(Value::as_f64).unwrap_or(1.0);
            json!(if minimum > 1.0 { minimum } else { 1.0 })
        }
        _ => {
            let mut text = match schema.get("format").and_then(Value::as_str) {
                Some("date") => "2026-01-01".to_string(),
                Some("date-time") => "2026-01-01T00:00:00Z".to_string(),
                Some("uri") | Some("url") => "https://example.invalid/probe".to_string(),
                _ if name == "id" || name.ends_with("Id") => "TASK-1".to_string(),
                _ if name == "status" => "To Do".to_string(),
                _ if name == "token" => "probe-token".to_string(),
                _ => "probe".to_string(),
            };
            if let Some(minimum) = schema.get("minLength").and_then(Value::as_u64) {
                while (text.chars().count() as u64) < minimum {
                    text.push('x');
                }
            }
            if let Some(maximum) = schema.get("maxLength").and_then(Value::as_u64) {
                text = text.chars().take(maximum as usize).collect();
            }
            json!(text)
        }
    }
}

/// Builds the minimal valid argument object for one live tool
/// schema: every `required` property synthesized, plus `query` when
/// the schema declares it (the search handler needs a selector even
/// though its schema requires nothing). Only declared properties
/// are ever sent, respecting `additionalProperties: false`.
fn synthetic_arguments(schema: &Value) -> Value {
    let properties = schema.get("properties").and_then(Value::as_object);
    let mut arguments = serde_json::Map::new();
    let insert = |arguments: &mut serde_json::Map<String, Value>, name: &str| {
        if let Some(field_schema) = properties.and_then(|properties| properties.get(name)) {
            arguments.insert(name.to_string(), synthetic_value(name, field_schema));
        }
    };
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for field in required {
            if let Some(name) = field.as_str() {
                insert(&mut arguments, name);
            }
        }
    }
    if properties.is_some_and(|properties| properties.contains_key("query")) {
        insert(&mut arguments, "query");
    }
    Value::Object(arguments)
}

#[test]
fn catalog_matches_golden_and_every_declaration_has_a_handler() {
    let root = project(&temporary("detector"));
    let discovered = run_cli(&root, &["capabilities", "discover", "--json"]);
    assert!(discovered.status.success(), "{}", stdout(&discovered));
    let document = cli_json(&discovered);
    let entries = document["capabilities"].as_array().expect("entries");

    // Golden contract: any change to id, permission, effects,
    // offline, idempotency, surfaces or required input fails here.
    let actual: Vec<String> = entries
        .iter()
        .map(|entry| {
            let handles: Vec<&str> = entry["handles"]
                .as_object()
                .expect("handles")
                .keys()
                .map(String::as_str)
                .collect();
            let mut handles = handles;
            handles.sort_unstable();
            format!(
                "{}|{}|{}|{}|{}|{}|{}",
                entry["id"].as_str().unwrap_or_default(),
                entry["permission"].as_str().unwrap_or_default(),
                entry["effects"].as_str().unwrap_or_default(),
                entry["offline"].as_bool().unwrap_or_default(),
                entry["idempotent"].as_bool().unwrap_or_default(),
                handles.join(","),
                entry["input"]["required"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default(),
            )
        })
        .collect();
    let expected: Vec<String> = GOLDEN.iter().map(|line| line.to_string()).collect();
    assert_eq!(
        actual, expected,
        "catalog contract changed; update GOLDEN deliberately"
    );

    // MCP: the announced set equals the catalog set, live schemas
    // match the catalog inputs, and every announced tool is callable
    // (a declared tool without a handler answers Tool not found).
    let mut session = Session::start(&root);
    session.initialize();
    let listed = session.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().expect("tools");
    let announced: HashSet<String> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect();
    let declared_mcp: HashSet<String> = entries
        .iter()
        .filter_map(|entry| entry["handles"]["mcp"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        announced, declared_mcp,
        "MCP announcement drifted from the catalog"
    );
    for tool in tools {
        let name = tool["name"].as_str().expect("tool name");
        let entry = entries
            .iter()
            .find(|entry| entry["handles"]["mcp"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("announced {name} is not catalogued"));
        let live_required: Vec<String> = tool["inputSchema"]["required"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let catalog_required: Vec<String> = entry["input"]["required"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let mut live_sorted = live_required.clone();
        live_sorted.sort();
        assert_eq!(
            catalog_required, live_sorted,
            "required input drifted for {name}"
        );
        let live_properties: BTreeSet<String> = tool["inputSchema"]["properties"]
            .as_object()
            .map(|object| object.keys().cloned().collect())
            .unwrap_or_default();
        let catalog_properties: BTreeSet<String> = entry["input"]["properties"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            catalog_properties, live_properties,
            "input properties drifted for {name}"
        );
    }
    // Handler probe (HDB-89 review B1): every announced tool is
    // called with the minimal arguments its live schema requires,
    // synthesized by type/name, so the call always passes schema
    // validation and reaches dispatch. Calling with `{}` would let
    // pre-dispatch validation mask a missing handler for every tool
    // with required fields. Two assertions guard the probe itself:
    // the answer must not be the protocol "Tool not found" (-32602),
    // and it must not be the pre-dispatch validation failure shape
    // (`Validation failed: ...`), which would mean the probe never
    // reached dispatch. Handler-level errors (not found, handler
    // validation after dispatch) are fine: they prove a handler ran.
    for tool in tools {
        let name = tool["name"].as_str().expect("tool name");
        let arguments = synthetic_arguments(&tool["inputSchema"]);
        let response = session.call_tool(name, arguments);
        let rpc_error = response.get("error").and_then(|error| error.get("code"));
        assert_ne!(
            rpc_error.and_then(Value::as_i64),
            Some(-32602),
            "declared MCP tool {name} has no handler: {response}"
        );
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        let code = response["result"]["structuredContent"]["code"]
            .as_str()
            .unwrap_or_default();
        assert!(
            !(code == "VALIDATION_ERROR" && text.starts_with("Validation failed:")),
            "probe for {name} stopped at pre-dispatch validation: {response}"
        );
    }
    drop(session);

    // CLI: every declared CLI handle answers its own --help.
    let probes: BTreeSet<Vec<String>> = entries
        .iter()
        .filter_map(|entry| {
            entry["cliHelp"].as_array().map(|help| {
                help.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
        })
        .collect();
    assert!(!probes.is_empty());
    for probe in &probes {
        let refs: Vec<&str> = probe.iter().map(String::as_str).collect();
        let mut args = refs;
        args.push("--help");
        let output = run_cli(&root, &args);
        assert!(
            output.status.success(),
            "CLI help probe {probe:?} failed: {} {}",
            stdout(&output),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // WebMCP: the browser bundle registers every declared WebMCP
    // tool next to its modelContext registration.
    let chunk_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/web/chunk-sv6qq5ky.js");
    let chunk = std::fs::read_to_string(&chunk_path).expect("read web bundle");
    let anchor = chunk.find("modelContext").expect("WebMCP registration");
    let mut window_start = anchor.saturating_sub(12_000);
    while window_start < anchor && !chunk.is_char_boundary(window_start) {
        window_start += 1;
    }
    let mut window_end = (anchor + 4_000).min(chunk.len());
    while window_end > anchor && !chunk.is_char_boundary(window_end) {
        window_end -= 1;
    }
    let window = &chunk[window_start..window_end];
    for entry in entries {
        if let Some(tool) = entry["handles"]["webmcp"].as_str() {
            assert!(
                window.contains(&format!("\"{tool}\"")),
                "WebMCP tool {tool} declared but not registered in the bundle"
            );
        }
    }
    std::fs::remove_dir_all(&root).ok();
}
