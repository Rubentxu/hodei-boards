//! SDK journey tests (HDB-90 / DIST-API2).
//!
//! Criterion 1 is the destination gate: a start directory enclosed
//! by two projects resolves to neither — the Rust facade and the
//! `context explain` document agree that the destination is
//! ambiguous, the refusal carries the typed
//! `AMBIGUOUS_DESTINATION` code, and nothing was written.
//! Criterion 2 is cross-surface parity of one stale-preview case:
//! the same preview, the same external edit and the same apply run
//! on the CLI, on MCP and through the Rust SDK facade must produce
//! the same normalized receipt (rejected with `TASK_CHANGED`) and
//! leave the externally written task untouched. Criterion 3 covers
//! explicit version negotiation and the generated-client drift
//! guard: the committed TypeScript must equal the generator output.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};

use hodei_boards::task_changes::{
    negotiate_catalog_version, open_destination, resolve_destination, SdkError,
    CODE_AMBIGUOUS_DESTINATION, CODE_INCOMPATIBLE_VERSION,
};
use serde_json::{json, Value};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE");
    command
}

fn sdk_file(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("sdk")
        .join(relative)
}

/// Writes a minimal project configuration under `root`.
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
        "project_name: \"SDK Journey\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
}

fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-sdkjourney-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    let _ = std::fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create temporary directory");
    base
}

fn run_cli(cwd: &Path, args: &[&str]) -> Output {
    binary()
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn cli_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("CLI JSON output")
}

#[test]
fn generated_typescript_client_matches_the_generator() {
    let generated = hodei_boards::typescript::generate_typescript_client();
    let committed_path = sdk_file("generated/boards.ts");
    if std::env::var_os("HDB90_UPDATE_SDK").is_some() {
        fs::create_dir_all(committed_path.parent().expect("sdk parent"))
            .expect("create sdk/generated");
        fs::write(&committed_path, &generated).expect("write generated client");
    }
    let committed = fs::read_to_string(&committed_path)
        .expect("generated client must be committed under sdk/generated/boards.ts");
    assert_eq!(
        committed, generated,
        "sdk/generated/boards.ts drifted from the catalog; regenerate with HDB90_UPDATE_SDK=1 cargo test -p hodei-boards --test sdk_journey"
    );
    // Every catalogued capability is in the manifest.
    for capability in hodei_boards::capabilities::catalog() {
        assert!(
            generated.contains(&format!("\"{}\"", capability.id)),
            "generated client is missing {}",
            capability.id
        );
    }
    // Every serialized ChangeEdit field is declared in the
    // generated edit input, so the TS shape cannot drift silently.
    let edit_keys = serde_json::to_value(hodei_boards::task_changes::ChangeEdit::default())
        .expect("serialize default edit")
        .as_object()
        .expect("edit object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    for key in edit_keys {
        assert!(
            generated.contains(&format!("{key}?: ")),
            "generated ChangeEditInput is missing field {key}"
        );
    }
    // Type-aware pins beyond the field names: the numeric edit
    // lists must stay numeric in TS (`["1"]` is rejected by the
    // server, `[1]` is accepted).
    for pin in [
        "removeDefinitionOfDone?: Array<number>;",
        "removeAcceptanceCriteria?: Array<number>;",
        "checkAcceptanceCriteria?: Array<number>;",
        "uncheckAcceptanceCriteria?: Array<number>;",
        "checkDefinitionOfDone?: Array<number>;",
        "uncheckDefinitionOfDone?: Array<number>;",
    ] {
        assert!(
            generated.contains(pin),
            "generated client is missing pin {pin}"
        );
    }
    assert!(
        !generated.contains("removeDefinitionOfDone?: Array<string>;"),
        "removeDefinitionOfDone regressed to Array<string>"
    );
}

/// Every writing client method must apply the destination gate
/// before delegating, so an ambiguous start surfaces
/// `AMBIGUOUS_DESTINATION` instead of an untyped CLI failure.
/// Source guard: the executed TS behaviour is probed by compiling
/// the SDK example (see sdk/README.md).
#[test]
fn client_writing_methods_apply_the_destination_gate() {
    let client = fs::read_to_string(sdk_file("client.ts")).expect("committed client.ts");
    for method in ["nextClaim(", "changePreview(", "changeApply(", "syncRun("] {
        let start = client
            .find(method)
            .unwrap_or_else(|| panic!("client.ts is missing {method}"));
        let window: String = client[start..].chars().take(600).collect();
        assert!(
            window.contains("requireUniqueDestination"),
            "{method} does not apply the destination gate before writing"
        );
    }
}

#[test]
fn ambiguous_destination_is_typed_and_writes_nothing() {
    let base = temporary("ambiguous");
    let outer = base.join("outer");
    let inner = outer.join("inner");
    write_project(&outer);
    write_project(&inner);
    let deep = inner.join("sub").join("deep");
    fs::create_dir_all(&deep).expect("create deep directory");
    let outer_config_before = fs::read(outer.join("backlog/config.yml")).expect("outer config");
    let inner_config_before = fs::read(inner.join("backlog/config.yml")).expect("inner config");

    // Library gate: neither candidate is guessed.
    let error = resolve_destination(&deep).expect_err("ambiguous start must refuse");
    assert_eq!(error.code(), CODE_AMBIGUOUS_DESTINATION);
    match &error {
        SdkError::AmbiguousDestination { candidates } => {
            assert_eq!(candidates.len(), 2, "{candidates:?}");
            assert!(candidates[0].ends_with("inner"), "{candidates:?}");
            assert!(candidates[1].ends_with("outer"), "{candidates:?}");
        }
        other => panic!("expected AmbiguousDestination, got {other:?}"),
    }
    let open_error = open_destination(&deep).expect_err("ambiguous open must refuse");
    assert_eq!(open_error.code(), CODE_AMBIGUOUS_DESTINATION);

    // The CLI explanation reports the same fact (parity of the
    // destination document the TypeScript client consumes).
    let explained = run_cli(
        &base,
        &[
            "context",
            "explain",
            "--json",
            "--cwd",
            &deep.to_string_lossy(),
        ],
    );
    assert!(explained.status.success(), "{}", stdout(&explained));
    let document = cli_json(&explained);
    assert_eq!(document["ambiguous"], json!(true), "{document}");
    assert_eq!(
        document["candidates"].as_array().expect("candidates").len(),
        2
    );

    // Nothing was written while refusing.
    assert_eq!(
        fs::read(outer.join("backlog/config.yml")).expect("outer config"),
        outer_config_before
    );
    assert_eq!(
        fs::read(inner.join("backlog/config.yml")).expect("inner config"),
        inner_config_before
    );

    // An exact project root is its own unique destination.
    let resolved = resolve_destination(&inner).expect("exact root resolves");
    assert!(
        resolved.ends_with("inner"),
        "resolved destination: {}",
        resolved.display()
    );
    fs::remove_dir_all(&base).ok();
}

#[test]
fn catalog_version_negotiation_is_explicit() {
    assert_eq!(
        negotiate_catalog_version(hodei_boards::capabilities::CATALOG_SCHEMA_VERSION)
            .expect("current version negotiates"),
        hodei_boards::capabilities::CATALOG_SCHEMA_VERSION
    );
    let error = negotiate_catalog_version(hodei_boards::capabilities::CATALOG_SCHEMA_VERSION + 1)
        .expect_err("future version must refuse explicitly");
    assert_eq!(error.code(), CODE_INCOMPATIBLE_VERSION);
    match &error {
        SdkError::IncompatibleVersion {
            requested,
            supported,
        } => {
            assert_eq!(*requested, *supported + 1);
            assert_eq!(
                *supported,
                hodei_boards::capabilities::CATALOG_SCHEMA_VERSION
            );
        }
        other => panic!("expected IncompatibleVersion, got {other:?}"),
    }

    // CLI parity: the same refusal is visible in the document.
    let base = temporary("version");
    write_project(&base);
    let output = run_cli(
        &base,
        &["capabilities", "discover", "--version", "99", "--json"],
    );
    assert!(output.status.success(), "{}", stdout(&output));
    let document = cli_json(&output);
    assert_eq!(document["versionStatus"], json!("unsupported"));
    assert_eq!(document["count"], json!(0));
    fs::remove_dir_all(&base).ok();
}

/// Minimal MCP stdio session, as in the capability parity tests.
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
                "clientInfo": {"name": "hdb90-sdk-journey", "version": "1"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        assert!(
            response["result"]["isError"] != json!(true),
            "tool {name} failed: {response}"
        );
        response["result"]["structuredContent"].clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Normalized receipt facts shared by every surface: the batch
/// counters plus the first item code and state.
fn normalized_receipt(document: &Value) -> Value {
    let receipt = &document["receipt"];
    let first = receipt["items"].as_array().and_then(|items| items.first());
    json!({
        "confirmed": receipt["confirmed"],
        "rejected": receipt["rejected"],
        "failed": receipt["failed"],
        "indeterminate": receipt["indeterminate"],
        "code": first.and_then(|item| item["code"].as_str()),
        "state": first.and_then(|item| item["state"].as_str()),
    })
}

/// Rewrites the task file in place, simulating an external change
/// that moves the revision after the preview was minted.
fn external_edit(root: &Path) {
    let path = root.join("backlog/tasks/task-1 - Alpha.md");
    let content = fs::read_to_string(&path).expect("read task");
    let edited = content.replace("title: Alpha", "title: External");
    assert_ne!(edited, content, "external edit must change the bytes");
    fs::write(&path, edited).expect("write external edit");
}

fn assert_external_stands(root: &Path) {
    let content = fs::read_to_string(root.join("backlog/tasks/task-1 - Alpha.md"))
        .expect("read task after apply");
    assert!(content.contains("title: External"), "{content}");
    assert!(!content.contains("Proposed"), "{content}");
}

/// One stale-preview case on the CLI, MCP and the Rust SDK facade:
/// preview, external edit, apply. All three must reject the item
/// with `TASK_CHANGED` and leave the external file untouched —
/// confirmation is bound to the previewed revision and operation,
/// never applied blindly.
#[test]
fn stale_preview_apply_agrees_on_cli_mcp_and_sdk() {
    let actor = "sdk-probe";
    let items = json!([{ "taskId": "TASK-1", "edit": { "title": "Proposed" } }]);

    // CLI arm.
    let cli_root = temporary("parity-cli");
    write_project(&cli_root);
    write_task(&cli_root, "TASK-1", "Alpha");
    let input_path = cli_root.join("preview-input.json");
    fs::write(&input_path, json!({ "items": items }).to_string()).expect("write input");
    let previewed = run_cli(
        &cli_root,
        &[
            "task",
            "change",
            "preview",
            "--actor",
            actor,
            "--input",
            &input_path.to_string_lossy(),
            "--json",
        ],
    );
    assert!(previewed.status.success(), "{}", stdout(&previewed));
    let cli_token = cli_json(&previewed)["token"]
        .as_str()
        .expect("token")
        .to_string();
    external_edit(&cli_root);
    let applied = run_cli(
        &cli_root,
        &[
            "task", "change", "apply", "--actor", actor, "--token", &cli_token, "--json",
        ],
    );
    assert!(applied.status.success(), "{}", stdout(&applied));
    let cli_normalized = normalized_receipt(&cli_json(&applied));
    assert_external_stands(&cli_root);

    // MCP arm.
    let mcp_root = temporary("parity-mcp");
    write_project(&mcp_root);
    write_task(&mcp_root, "TASK-1", "Alpha");
    let mut session = Session::start(&mcp_root);
    session.initialize();
    let preview_doc = session.call_tool(
        "task_change_preview",
        json!({ "actor": actor, "items": items }),
    );
    let mcp_token = preview_doc["token"]
        .as_str()
        .expect("mcp token")
        .to_string();
    external_edit(&mcp_root);
    let apply_doc = session.call_tool(
        "task_change_apply",
        json!({ "actor": actor, "token": mcp_token }),
    );
    let mcp_normalized = normalized_receipt(&apply_doc);
    drop(session);
    assert_external_stands(&mcp_root);

    // SDK (library facade) arm.
    let sdk_root = temporary("parity-sdk");
    write_project(&sdk_root);
    write_task(&sdk_root, "TASK-1", "Alpha");
    let project =
        hodei_boards_backlog::project::ProjectContext::open(&sdk_root).expect("open project");
    let binding = hodei_boards::task_changes::local_binding(&project, actor);
    let claims = hodei_boards::task_changes::FileClaimSource::for_project(&project);
    let now = hodei_boards::task_claims::claim_now();
    let requests: Vec<hodei_boards::task_changes::PreviewItemRequest> =
        serde_json::from_value(items.clone()).expect("preview items");
    let preview_doc = hodei_boards::task_changes::preview_changes(
        &project, &binding, &requests, &claims, now, None,
    )
    .expect("sdk preview");
    let sdk_token = preview_doc["token"]
        .as_str()
        .expect("sdk token")
        .to_string();
    external_edit(&sdk_root);
    let apply_doc = hodei_boards::task_changes::apply_change(
        &project, &sdk_token, &binding, None, &claims, now, None,
    )
    .expect("sdk apply");
    let sdk_normalized = normalized_receipt(&apply_doc);
    assert_external_stands(&sdk_root);

    let expected = json!({
        "confirmed": 0,
        "rejected": 1,
        "failed": 0,
        "indeterminate": 0,
        "code": "TASK_CHANGED",
        "state": "rejected",
    });
    assert_eq!(cli_normalized, expected, "CLI arm");
    assert_eq!(mcp_normalized, expected, "MCP arm");
    assert_eq!(sdk_normalized, expected, "SDK arm");

    fs::remove_dir_all(&cli_root).ok();
    fs::remove_dir_all(&mcp_root).ok();
    fs::remove_dir_all(&sdk_root).ok();
}
