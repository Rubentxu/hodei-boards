//! R12-RUN integration: `task run` executes a verification
//! command under explicit local authorization, records a durable run
//! receipt and attaches observed criterion evidence, with declared
//! fail-closed limits, idempotent keys, revision freshness, secret
//! redaction and reads from dossier, local API and MCP.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::sha256_hex;
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-r12run-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Run Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Run Work.md")
}

fn write_task(root: &Path, criteria: &[&str]) -> PathBuf {
    let lines: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let content = format!(
        "---\nid: TASK-1\ntitle: Run Work\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
        lines.join("\n")
    );
    let path = task_path(root);
    fs::write(&path, content).expect("write task");
    path
}

fn run(project: &Path, args: &[&str]) -> Output {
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

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn parse_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(output)))
}

fn evidence_list(root: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["task", "evidence", "list", "TASK-1", "--json"];
    args.extend_from_slice(extra);
    let output = run(root, &args);
    assert_eq!(
        output.status.code(),
        Some(0),
        "args {args:?}: {}",
        stderr(&output)
    );
    parse_json(&output)
}

#[test]
fn authorization_is_required_and_leaves_no_side_effects() {
    let root = unique_project("auth");
    let path = write_task(&root, &["Criterion one holds"]);
    let before = fs::read(&path).expect("read task");
    let output = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "printf ran",
            "--key",
            "no-auth",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("not authorized"),
        "{}",
        stderr(&output)
    );
    let report = evidence_list(&root, &[]);
    assert_eq!(
        report["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(false)
    );
    assert!(report["criteria"][0]
        .get("supports")
        .is_none_or(|supports| supports.as_array().is_none_or(Vec::is_empty)));
    assert_eq!(fs::read(&path).expect("reread task"), before);
    assert!(!root
        .join(".hodei-boards")
        .join("operational-state")
        .exists());
}

#[test]
fn success_records_receipt_and_current_evidence() {
    let root = unique_project("success");
    let path = write_task(&root, &["Criterion one holds", "Criterion two renders"]);
    let before = fs::read(&path).expect("read task");
    let output = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "printf ok",
            "--authorize-local",
            "--key",
            "run-ok",
            "--code-revision",
            "code-a",
            "--timeout-ms",
            "5000",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let outcome = parse_json(&output);
    assert_eq!(outcome["replayed"], json!(false));
    let receipt = &outcome["receipt"];
    assert_eq!(
        receipt["schemaVersion"],
        json!("hodei-boards/run-receipt@1")
    );
    assert_eq!(receipt["command"], json!("printf ok"));
    assert_eq!(receipt["exitCode"], json!(0));
    assert_eq!(receipt["codeRevision"], json!("code-a"));
    assert_eq!(receipt["result"], json!("pass"));
    assert_eq!(receipt["termination"], json!("exited"));
    assert!(receipt["durationMs"].is_u64(), "{}", receipt["durationMs"]);
    assert_eq!(
        receipt["outputDigest"],
        json!(sha256_hex(b"ok")),
        "{}",
        receipt["outputDigest"]
    );
    assert!(receipt["receiptId"]
        .as_str()
        .is_some_and(|id| id.starts_with("run-")));
    let evidence = &outcome["evidence"];
    assert_eq!(evidence["kind"], json!("support"));
    assert_eq!(evidence["knowledgeClass"], json!("observed"));
    assert_eq!(evidence["result"], json!("pass"));
    assert_eq!(evidence["receiptId"], receipt["receiptId"]);
    assert_eq!(evidence["outputDigest"], receipt["outputDigest"]);
    assert_eq!(evidence["durationMs"], receipt["durationMs"]);
    assert_eq!(evidence["codeRevision"], json!("code-a"));

    let report = evidence_list(&root, &[]);
    assert_eq!(report["taskStatus"], json!("To Do"));
    let criterion = &report["criteria"][0];
    assert_eq!(criterion["fulfilledByVerifiedSupport"], json!(true));
    let support = &criterion["supports"][0];
    assert_eq!(support["derivedState"], json!("verified"));
    assert_eq!(support["record"]["receiptId"], receipt["receiptId"]);
    assert_eq!(support["record"]["durationMs"], receipt["durationMs"]);
    assert_eq!(support["record"]["outputDigest"], receipt["outputDigest"]);
    assert_eq!(fs::read(&path).expect("reread task"), before);
}

#[test]
fn failure_records_failed_evidence_without_fulfilling() {
    let root = unique_project("failure");
    write_task(&root, &["Criterion one holds"]);
    let output = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "exit 3",
            "--authorize-local",
            "--key",
            "run-fail",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    let outcome = parse_json(&output);
    assert_eq!(outcome["receipt"]["exitCode"], json!(3));
    assert_eq!(outcome["receipt"]["result"], json!("fail"));
    assert_eq!(outcome["receipt"]["termination"], json!("exited"));
    let report = evidence_list(&root, &[]);
    assert_eq!(report["taskStatus"], json!("To Do"));
    assert_eq!(
        report["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(false)
    );
    assert_eq!(
        report["criteria"][0]["supports"][0]["derivedState"],
        json!("failed")
    );
}

#[test]
fn timeout_and_output_limit_fail_closed_with_declared_limits() {
    let root = unique_project("limits");
    write_task(&root, &["Criterion one holds"]);
    let started = Instant::now();
    let timed = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "sleep 10",
            "--authorize-local",
            "--key",
            "run-timeout",
            "--timeout-ms",
            "150",
            "--json",
        ],
    );
    assert!(
        started.elapsed().as_secs() < 5,
        "timeout run took {:?}",
        started.elapsed()
    );
    assert_eq!(timed.status.code(), Some(124), "{}", stderr(&timed));
    let timed_json = parse_json(&timed);
    assert_eq!(timed_json["receipt"]["exitCode"], json!(124));
    assert_eq!(timed_json["receipt"]["result"], json!("fail"));
    assert_eq!(timed_json["receipt"]["termination"], json!("timed-out"));
    assert!(timed_json["receipt"]["durationMs"].is_u64());

    let oversized = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "yes abcdefgh",
            "--authorize-local",
            "--key",
            "run-output",
            "--max-output-bytes",
            "64",
            "--json",
        ],
    );
    assert_eq!(oversized.status.code(), Some(125), "{}", stderr(&oversized));
    let oversized_json = parse_json(&oversized);
    assert_eq!(oversized_json["receipt"]["exitCode"], json!(125));
    assert_eq!(oversized_json["receipt"]["result"], json!("fail"));
    assert_eq!(
        oversized_json["receipt"]["termination"],
        json!("output-limit-exceeded")
    );

    let report = evidence_list(&root, &[]);
    assert_eq!(
        report["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(false)
    );
    let states: Vec<Value> = report["criteria"][0]["supports"]
        .as_array()
        .expect("supports")
        .iter()
        .map(|support| support["derivedState"].clone())
        .collect();
    assert!(
        states.iter().all(|state| state == &json!("failed")),
        "{states:?}"
    );

    let refused = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "true",
            "--authorize-local",
            "--key",
            "run-too-long",
            "--timeout-ms",
            "999999",
        ],
    );
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        stderr(&refused).contains("between 1 and 300000"),
        "{}",
        stderr(&refused)
    );
}

#[test]
fn same_key_is_idempotent_and_code_change_marks_evidence_stale() {
    let root = unique_project("idempotent");
    write_task(&root, &["Criterion one holds"]);
    let args = [
        "task",
        "run",
        "TASK-1",
        "--criterion",
        "1",
        "--command",
        "true",
        "--authorize-local",
        "--key",
        "run-key",
        "--code-revision",
        "code-a",
        "--json",
    ];
    let first = run(&root, &args);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let first_json = parse_json(&first);
    let second = run(&root, &args);
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    let second_json = parse_json(&second);
    assert_eq!(second_json["replayed"], json!(true));
    assert_eq!(
        first_json["receipt"]["receiptId"],
        second_json["receipt"]["receiptId"]
    );
    assert_eq!(first_json["evidence"]["id"], second_json["evidence"]["id"]);

    let report = evidence_list(&root, &[]);
    assert_eq!(
        report["criteria"][0]["supports"]
            .as_array()
            .expect("supports")
            .len(),
        1
    );

    // Same key with a different command fails closed and adds nothing.
    let conflict = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "exit 1",
            "--authorize-local",
            "--key",
            "run-key",
            "--code-revision",
            "code-a",
            "--json",
        ],
    );
    assert_eq!(conflict.status.code(), Some(1));
    assert!(
        stderr(&conflict).contains("idempotency key already names a different execution"),
        "{}",
        stderr(&conflict)
    );
    let report = evidence_list(&root, &[]);
    assert_eq!(
        report["criteria"][0]["supports"]
            .as_array()
            .expect("supports")
            .len(),
        1
    );

    // Default derivation still verifies; demanding freshness against
    // a moved code revision marks the support stale-revision.
    let default_report = evidence_list(&root, &[]);
    assert_eq!(
        default_report["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    let stale = evidence_list(
        &root,
        &["--require-freshness", "--current-code-revision", "code-b"],
    );
    let criterion = &stale["criteria"][0];
    assert_eq!(criterion["fulfilledByVerifiedSupport"], json!(false));
    assert_eq!(
        criterion["supports"][0]["derivedState"],
        json!("stale-revision")
    );
    assert_eq!(
        criterion["supports"][0]["freshness"],
        json!("stale-code-revision")
    );
}

#[test]
fn secrets_are_redacted_and_acceptance_stays_explicit() {
    let root = unique_project("secrets");
    write_task(&root, &["Criterion one holds"]);
    let output = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "echo --token=supersecret-value",
            "--note",
            "password=hunter2",
            "--authorize-local",
            "--key",
            "run-secret",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(!text.contains("supersecret-value"), "{text}");
    assert!(!text.contains("hunter2"), "{text}");
    let outcome = parse_json(&output);
    assert!(outcome["receipt"]["command"]
        .as_str()
        .is_some_and(|command| command.contains("--token=***")));
    let support_id = outcome["evidence"]["id"].as_str().expect("id").to_string();
    let report = evidence_list(&root, &[]);
    let record = &report["criteria"][0]["supports"][0]["record"];
    assert!(record["command"]
        .as_str()
        .is_some_and(|command| !command.contains("supersecret-value")));
    assert!(
        record
            .get("note")
            .and_then(Value::as_str)
            .is_none_or(|note| !note.contains("hunter2")),
        "{record}"
    );

    let refused = run(
        &root,
        &[
            "task",
            "evidence",
            "accept",
            "TASK-1",
            "--criterion",
            "1",
            "--support",
            &support_id,
        ],
    );
    assert_eq!(refused.status.code(), Some(1));
    assert!(stderr(&refused).contains("--accept-by is required"));
    let accepted = run(
        &root,
        &[
            "task",
            "evidence",
            "accept",
            "TASK-1",
            "--criterion",
            "1",
            "--accept-by",
            "reviewer",
            "--support",
            &support_id,
            "--json",
        ],
    );
    assert_eq!(accepted.status.code(), Some(0), "{}", stderr(&accepted));
    assert_eq!(
        parse_json(&accepted)["acceptor"]["subject"],
        json!("reviewer")
    );
    let report = evidence_list(&root, &[]);
    assert_eq!(report["taskStatus"], json!("To Do"));
    assert_eq!(
        report["criteria"][0]["acceptances"][0]["confirmation"],
        json!("recorded-pending")
    );
}

// --- Minimal MCP stdio client (same handshake as evidence tests) ---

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
            .env_remove("BACKLOG_CWD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().expect("spawn MCP server");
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
        let stdin = self.stdin.as_mut().expect("open session");
        stdin.write_all(line.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self.lines.recv().expect("server message");
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                if let Some(request_id) = message.get("id").cloned() {
                    self.send(
                        &json!({"jsonrpc": "2.0", "id": request_id, "result": {"roots": []}}),
                    );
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
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "r12run-test", "version": "1"}}),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn api_call(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("content-type", "application/json");
    let payload = body
        .map(|value| Body::from(value.to_string()))
        .unwrap_or_else(Body::empty);
    let response = app
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn receipt_is_readable_from_dossier_api_and_mcp() {
    let root = unique_project("surfaces");
    write_task(&root, &["Criterion one holds"]);
    let output = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "printf surfaces",
            "--authorize-local",
            "--key",
            "run-surfaces",
            "--code-revision",
            "code-s",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let receipt = &parse_json(&output)["receipt"];
    let receipt_id = receipt["receiptId"].clone();
    let output_digest = receipt["outputDigest"].clone();

    // Dossier JSON carries the full evidence plane and plain adds receipt lines.
    let dossier = run(&root, &["dossier", "TASK-1", "--json"]);
    assert_eq!(dossier.status.code(), Some(0), "{}", stderr(&dossier));
    let dossier_json = parse_json(&dossier);
    let support = &dossier_json["evidence"]["criteria"][0]["supports"][0]["record"];
    assert_eq!(support["receiptId"], receipt_id);
    assert_eq!(support["outputDigest"], output_digest);
    assert_eq!(support["codeRevision"], json!("code-s"));
    assert_eq!(support["command"], json!("printf surfaces"));
    let dossier_plain = run(&root, &["dossier", "TASK-1", "--plain"]);
    assert_eq!(
        dossier_plain.status.code(),
        Some(0),
        "{}",
        stderr(&dossier_plain)
    );
    let plain = stdout(&dossier_plain);
    assert!(plain.contains("run-receipt"), "{plain}");
    assert!(plain.contains("outputDigest="), "{plain}");

    // Local API exposes both the evidence plane and the receipts endpoint.
    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_evidence) =
        api_call(app.clone(), "GET", "/api/tasks/TASK-1/evidence", None).await;
    assert_eq!(status, StatusCode::OK, "{api_evidence}");
    let api_record = &api_evidence["criteria"][0]["supports"][0]["record"];
    assert_eq!(api_record["receiptId"], receipt_id);
    assert_eq!(api_record["outputDigest"], output_digest);
    assert_eq!(api_record["codeRevision"], json!("code-s"));
    let (status, api_runs) = api_call(app, "GET", "/api/tasks/TASK-1/runs", None).await;
    assert_eq!(status, StatusCode::OK, "{api_runs}");
    assert_eq!(api_runs["receipts"][0]["receiptId"], receipt_id);
    assert_eq!(api_runs["receipts"][0]["outputDigest"], output_digest);
    assert_eq!(api_runs["receipts"][0]["codeRevision"], json!("code-s"));

    // MCP announces and returns the receipt fields through task_evidence_list.
    let mut session = Session::start(&root);
    session.initialize();
    let listed = session.call_tool("task_evidence_list", json!({"id": "TASK-1"}));
    assert_ne!(listed["result"]["isError"], json!(true), "{listed}");
    let structured = &listed["result"]["structuredContent"];
    let mcp_record = &structured["criteria"][0]["supports"][0]["record"];
    assert_eq!(mcp_record["receiptId"], receipt_id);
    assert_eq!(mcp_record["outputDigest"], output_digest);
    assert_eq!(mcp_record["codeRevision"], json!("code-s"));
    assert_eq!(mcp_record["command"], json!("printf surfaces"));
}

#[test]
fn invalid_note_and_artifact_fail_before_executing_and_keep_key_usable() {
    let root = unique_project("prevalidate");
    write_task(&root, &["Criterion one holds"]);
    let bad_note = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "touch note-marker.txt",
            "--note",
            "bad\nnote",
            "--authorize-local",
            "--key",
            "run-prevalidate-note",
            "--json",
        ],
    );
    assert_eq!(bad_note.status.code(), Some(1), "{}", stderr(&bad_note));
    assert!(
        stderr(&bad_note).contains("invalid evidence field note"),
        "{}",
        stderr(&bad_note)
    );
    assert!(
        !root.join("note-marker.txt").exists(),
        "command executed despite an invalid note"
    );
    assert_eq!(
        evidence_list(&root, &[])["criteria"][0]["supports"]
            .as_array()
            .map_or(0, Vec::len),
        0,
        "an invalid note left evidence behind"
    );
    // The same key stays usable: the refused attempt left no receipt.
    let ok = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "touch note-marker.txt",
            "--note",
            "clean note",
            "--authorize-local",
            "--key",
            "run-prevalidate-note",
            "--json",
        ],
    );
    assert_eq!(ok.status.code(), Some(0), "{}", stderr(&ok));
    assert_eq!(parse_json(&ok)["replayed"], json!(false));
    assert!(
        root.join("note-marker.txt").exists(),
        "valid run did not execute"
    );
    assert_eq!(
        evidence_list(&root, &[])["criteria"][0]["supports"]
            .as_array()
            .map_or(0, Vec::len),
        1
    );

    // An invalid artifact behaves the same with its own key.
    let bad_artifact = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "touch artifact-marker.txt",
            "--artifact",
            "bad\nartifact",
            "--authorize-local",
            "--key",
            "run-prevalidate-artifact",
            "--json",
        ],
    );
    assert_eq!(
        bad_artifact.status.code(),
        Some(1),
        "{}",
        stderr(&bad_artifact)
    );
    assert!(
        stderr(&bad_artifact).contains("invalid evidence field artifacts"),
        "{}",
        stderr(&bad_artifact)
    );
    assert!(
        !root.join("artifact-marker.txt").exists(),
        "command executed despite an invalid artifact"
    );
    let ok_artifact = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "touch artifact-marker.txt",
            "--artifact",
            "docs/report.md",
            "--authorize-local",
            "--key",
            "run-prevalidate-artifact",
            "--json",
        ],
    );
    assert_eq!(
        ok_artifact.status.code(),
        Some(0),
        "{}",
        stderr(&ok_artifact)
    );
    assert!(root.join("artifact-marker.txt").exists());
}

#[test]
fn artifacts_are_redacted_and_fail_exit_code_is_nonzero() {
    let root = unique_project("artifacts");
    write_task(&root, &["Criterion one holds"]);
    let output = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "printf artifacts",
            "--artifact",
            "https://alice:hunter2@example.test/report.json",
            "--artifact",
            "credential=topsecret-ticket",
            "--authorize-local",
            "--key",
            "run-artifacts",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(!text.contains("hunter2"), "{text}");
    assert!(!text.contains("topsecret-ticket"), "{text}");
    let outcome = parse_json(&output);
    let artifacts = outcome["receipt"]["artifacts"]
        .as_array()
        .expect("artifacts");
    assert_eq!(artifacts[0], json!("https://***@example.test/report.json"));
    let report = evidence_list(&root, &[]);
    let record = &report["criteria"][0]["supports"][0]["record"];
    let stored = serde_json::to_string(record).expect("record json");
    assert!(!stored.contains("hunter2"), "{stored}");
    assert!(!stored.contains("topsecret-ticket"), "{stored}");

    // A command killed by a signal reports fail with a non-zero exit.
    let killed = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "kill -KILL $$",
            "--authorize-local",
            "--key",
            "run-signal",
            "--json",
        ],
    );
    let killed_code = killed.status.code().expect("exit code");
    assert!(killed_code != 0, "a failed run exited zero");
    let killed_json = parse_json(&killed);
    assert_eq!(killed_json["receipt"]["result"], json!("fail"));
    assert_eq!(
        killed_json["receipt"]["exitCode"],
        json!(i64::from(killed_code))
    );
    assert!(
        killed_json["receipt"]["exitCode"].as_i64().unwrap_or(0) > 128,
        "{}",
        killed_json["receipt"]["exitCode"]
    );
}

#[cfg(target_os = "linux")]
fn pid_running(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.trim_start().chars().next());
    matches!(state, Some(ch) if ch != 'Z' && ch != 'X')
}

fn wait_pid_gone(pid: u32) -> bool {
    let deadline = Instant::now() + std::time::Duration::from_secs(3);
    loop {
        #[cfg(target_os = "linux")]
        {
            if !pid_running(pid) {
                return true;
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let alive = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
            if !alive {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn background_descendants_are_terminated_and_timeout_is_bounded() {
    let root = unique_project("descendants");
    write_task(&root, &["Criterion one holds"]);
    // A command whose direct shell exits while background descendants
    // keep running: one holds the capture pipes, the other is quiet.
    let started = Instant::now();
    let bounded = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "sleep 30 & echo $! > bg_pipe_pid.txt; sleep 31 >/dev/null 2>&1 & echo $! > bg_quiet_pid.txt",
            "--authorize-local",
            "--key",
            "run-descendants",
            "--json",
        ],
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "background descendants held the run for {elapsed:?}"
    );
    assert_eq!(bounded.status.code(), Some(0), "{}", stderr(&bounded));
    let bounded_json = parse_json(&bounded);
    assert_eq!(bounded_json["receipt"]["result"], json!("pass"));
    assert_eq!(bounded_json["receipt"]["termination"], json!("exited"));
    for name in ["bg_pipe_pid.txt", "bg_quiet_pid.txt"] {
        let raw = fs::read_to_string(root.join(name)).expect("pid file written");
        let pid: u32 = raw.trim().parse().expect("pid");
        assert!(
            wait_pid_gone(pid),
            "background descendant {pid} from {name} is still alive after the run returned"
        );
    }

    // A descendant that keeps the direct shell waiting and holds the
    // capture pipes honors the declared timeout instead of hanging.
    let started = Instant::now();
    let timed = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "sleep 30 & wait",
            "--authorize-local",
            "--key",
            "run-descendants-timeout",
            "--timeout-ms",
            "300",
            "--json",
        ],
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "timed out run with a descendant took {elapsed:?}"
    );
    assert_eq!(timed.status.code(), Some(124), "{}", stderr(&timed));
    let timed_json = parse_json(&timed);
    assert_eq!(timed_json["receipt"]["exitCode"], json!(124));
    assert_eq!(timed_json["receipt"]["result"], json!("fail"));
    assert_eq!(timed_json["receipt"]["termination"], json!("timed-out"));
}

#[test]
fn concurrent_same_key_executes_once_and_replays() {
    let root = unique_project("concurrent");
    write_task(&root, &["Criterion one holds"]);
    let args = [
        "task",
        "run",
        "TASK-1",
        "--criterion",
        "1",
        "--command",
        "echo hit >> hits.txt; sleep 1",
        "--authorize-local",
        "--key",
        "run-concurrent",
        "--code-revision",
        "code-c",
        "--timeout-ms",
        "10000",
        "--json",
    ];
    let spawn = || {
        Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
            .current_dir(&root)
            .env_remove("BACKLOG_CWD")
            .env("NO_COLOR", "1")
            .env("TZ", "UTC")
            .env("LC_ALL", "C.UTF-8")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn task run")
    };
    let first = spawn();
    let second = spawn();
    let first = first.wait_with_output().expect("wait first");
    let second = second.wait_with_output().expect("wait second");
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    let first_json = parse_json(&first);
    let second_json = parse_json(&second);
    assert_eq!(
        first_json["receipt"]["receiptId"],
        second_json["receipt"]["receiptId"]
    );
    assert_eq!(first_json["evidence"]["id"], second_json["evidence"]["id"]);
    let replayed = [
        first_json["replayed"].clone(),
        second_json["replayed"].clone(),
    ];
    assert!(
        replayed.contains(&json!(true)) && replayed.contains(&json!(false)),
        "concurrent runs did not resolve to one execution and one replay: {replayed:?}"
    );
    let hits = fs::read_to_string(root.join("hits.txt")).expect("hits file");
    assert_eq!(
        hits.lines().count(),
        1,
        "command executed more than once: {hits}"
    );
    assert_eq!(
        evidence_list(&root, &[])["criteria"][0]["supports"]
            .as_array()
            .map_or(0, Vec::len),
        1,
        "concurrent runs duplicated the evidence support"
    );
}

#[test]
fn boolean_flags_reject_inline_values_and_never_authorize() {
    let root = unique_project("boolflags");
    write_task(&root, &["Criterion one holds"]);
    // `--authorize-local=false` must fail closed and never authorize.
    let denied = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "touch auth-marker.txt",
            "--authorize-local=false",
            "--key",
            "run-bool-auth",
            "--json",
        ],
    );
    assert_eq!(denied.status.code(), Some(1), "{}", stderr(&denied));
    assert!(
        stderr(&denied).contains("does not take a value"),
        "{}",
        stderr(&denied)
    );
    assert!(
        !root.join("auth-marker.txt").exists(),
        "command executed with --authorize-local=false"
    );
    assert_eq!(
        evidence_list(&root, &[])["criteria"][0]["supports"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    // Mixing the plain flag with the valued form still fails closed.
    let mixed = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "touch auth-marker.txt",
            "--authorize-local",
            "--authorize-local=false",
            "--key",
            "run-bool-auth",
            "--json",
        ],
    );
    assert_eq!(mixed.status.code(), Some(1), "{}", stderr(&mixed));
    assert!(!root.join("auth-marker.txt").exists());
    // The other boolean flags apply the same rule.
    for flag in ["--plain=false", "--json=true"] {
        let refused = run(
            &root,
            &[
                "task",
                "run",
                "TASK-1",
                "--criterion",
                "1",
                "--command",
                "touch auth-marker.txt",
                "--authorize-local",
                flag,
                "--key",
                "run-bool-other",
                "--json",
            ],
        );
        assert_eq!(
            refused.status.code(),
            Some(1),
            "{flag}: {}",
            stderr(&refused)
        );
        assert!(
            stderr(&refused).contains("does not take a value"),
            "{flag}: {}",
            stderr(&refused)
        );
    }
    assert!(!root.join("auth-marker.txt").exists());
    // The plain boolean flag still authorizes and executes.
    let ok = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "touch auth-marker.txt",
            "--authorize-local",
            "--key",
            "run-bool-auth",
            "--json",
        ],
    );
    assert_eq!(ok.status.code(), Some(0), "{}", stderr(&ok));
    assert!(root.join("auth-marker.txt").exists());
}

#[test]
fn same_key_conflicts_when_only_the_redacted_secret_differs() {
    let root = unique_project("secretconflict");
    write_task(&root, &["Criterion one holds"]);
    let first = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "echo --token=secret-one",
            "--authorize-local",
            "--key",
            "run-secret-conflict",
            "--code-revision",
            "code-s",
            "--json",
        ],
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let first_json = parse_json(&first);
    assert_eq!(first_json["receipt"]["command"], json!("echo --token=***"));
    assert!(first_json["receipt"]["commandDigest"]
        .as_str()
        .is_some_and(|digest| digest.len() == 64));
    // Same key, same criterion and revision, and a command whose only
    // difference is the secret: the redacted command is identical but
    // the original differs, so it must fail closed instead of replaying.
    let second = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "echo --token=secret-two",
            "--authorize-local",
            "--key",
            "run-secret-conflict",
            "--code-revision",
            "code-s",
            "--json",
        ],
    );
    assert_eq!(second.status.code(), Some(1), "{}", stderr(&second));
    assert!(
        stderr(&second).contains("idempotency key already names a different execution"),
        "{}",
        stderr(&second)
    );
    let text = stdout(&second) + &stderr(&second);
    assert!(!text.contains("secret-two"), "{text}");
    // The exact same original command still replays.
    let replay = run(
        &root,
        &[
            "task",
            "run",
            "TASK-1",
            "--criterion",
            "1",
            "--command",
            "echo --token=secret-one",
            "--authorize-local",
            "--key",
            "run-secret-conflict",
            "--code-revision",
            "code-s",
            "--json",
        ],
    );
    assert_eq!(replay.status.code(), Some(0), "{}", stderr(&replay));
    assert_eq!(parse_json(&replay)["replayed"], json!(true));
    let report = evidence_list(&root, &[]);
    assert_eq!(
        report["criteria"][0]["supports"]
            .as_array()
            .map_or(0, Vec::len),
        1
    );
    let stored = serde_json::to_string(&report).expect("report json");
    assert!(
        !stored.contains("secret-one") && !stored.contains("secret-two"),
        "{stored}"
    );
}
