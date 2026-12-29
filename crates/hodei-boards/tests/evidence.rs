//! HDB-31 (AG-03) local-profile integration: criterion evidence
//! bound by observed-text hash, derived states, no status change,
//! portable export/import revalidation, and the same evidence view
//! answered by CLI, MCP stdio and the local API.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::project::ProjectContext;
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
        "hodei-boards-hdb31-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Evidence Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Evidence Work.md")
}

fn write_task(root: &Path, status: &str, criteria: &[&str]) -> PathBuf {
    let lines: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let content = format!(
        "---\nid: TASK-1\ntitle: Evidence Work\nstatus: {status}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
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

fn evidence_list(root: &Path) -> Value {
    let output = run(root, &["task", "evidence", "list", "TASK-1", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    parse_json(&output)
}

fn group_by_hash<'a>(groups: &'a [Value], hash: &str) -> &'a Value {
    groups
        .iter()
        .find(|group| group["criterionHash"] == json!(hash))
        .unwrap_or_else(|| panic!("group {hash} in {groups:?}"))
}

#[test]
fn pass_survives_renumbering_but_not_edit_or_delete() {
    let root = unique_project("renumber");
    write_task(
        &root,
        "To Do",
        &["First criterion holds", "Second criterion renders fast"],
    );
    let added = run(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "runner",
            "--method",
            "cmd:true",
            "--run",
            "true",
            "--json",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let record = parse_json(&added);
    let hash = record["criterionHash"].as_str().expect("hash").to_string();
    assert_eq!(record["knowledgeClass"], json!("observed"));
    assert_eq!(record["result"], json!("pass"));
    assert_eq!(record["exitCode"], json!(0));

    // Renumber by inserting a criterion before it: same text, same
    // identity, still fulfilled, now presented as #3 (AC1).
    write_task(
        &root,
        "To Do",
        &[
            "Inserted first criterion",
            "First criterion holds",
            "Second criterion renders fast",
        ],
    );
    let report = evidence_list(&root);
    let group = group_by_hash(report["criteria"].as_array().expect("criteria"), &hash);
    assert_eq!(group["currentIndex"], json!(3));
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    assert_eq!(group["supports"][0]["derivedState"], json!("verified"));
    assert!(report["historical"]
        .as_array()
        .expect("historical")
        .is_empty());

    // Edit one character: new identity gets nothing; the old PASS
    // stays attached to its hash as stale history (AC2).
    write_task(
        &root,
        "To Do",
        &[
            "Inserted first criterion",
            "First criterion holds",
            "Second criterion renders fasT",
        ],
    );
    let report = evidence_list(&root);
    for criterion in report["criteria"].as_array().expect("criteria") {
        assert_eq!(
            criterion["fulfilledByVerifiedSupport"],
            json!(false),
            "{criterion}"
        );
    }
    let historical = group_by_hash(report["historical"].as_array().expect("historical"), &hash);
    assert_eq!(historical["supports"][0]["derivedState"], json!("stale"));

    // Delete the criterion entirely: history is preserved, never
    // reassigned to whatever now carries number 2 (AC2).
    write_task(&root, "To Do", &["Inserted first criterion"]);
    let report = evidence_list(&root);
    assert_eq!(report["criteria"].as_array().expect("criteria").len(), 1);
    let historical = group_by_hash(report["historical"].as_array().expect("historical"), &hash);
    assert_eq!(historical["supports"][0]["derivedState"], json!("stale"));
    assert_eq!(historical["supports"][0]["record"]["id"], record["id"]);
}

#[test]
fn declared_not_run_blocked_and_missing_artifact_never_fulfill() {
    let root = unique_project("states");
    write_task(&root, "To Do", &["Criterion one", "Criterion two"]);
    fs::write(root.join("out.txt"), "artifact bytes").expect("artifact");

    for (result, expected_state) in [
        ("pass", "declared"),
        ("not-run", "not-run"),
        ("blocked", "blocked"),
        ("fail", "failed"),
    ] {
        let output = run(
            &root,
            &[
                "task",
                "evidence",
                "add",
                "TASK-1",
                "--criterion",
                "1",
                "--producer",
                "alice",
                "--method",
                "manual",
                "--result",
                result,
                "--json",
            ],
        );
        assert!(output.status.success(), "{}", stderr(&output));
        let report = evidence_list(&root);
        let criterion = &report["criteria"][0];
        assert_eq!(criterion["fulfilledByVerifiedSupport"], json!(false));
        let states: Vec<Value> = criterion["supports"]
            .as_array()
            .expect("supports")
            .iter()
            .map(|support| support["derivedState"].clone())
            .collect();
        assert!(states.contains(&json!(expected_state)), "{states:?}");
    }

    // Declared pass pointing at a URL: availability is not presumed
    // from having a URL (AC5); it stays a bare declaration.
    let output = run(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "alice",
            "--method",
            "link",
            "--result",
            "pass",
            "--artifact",
            "https://example.invalid/report.txt",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let report = evidence_list(&root);
    let criterion = &report["criteria"][1];
    assert_eq!(criterion["supports"][0]["derivedState"], json!("declared"));

    // Executed pass with a resolvable artifact is verified; remove
    // the artifact and the same record degrades to not-available.
    let output = run(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "runner",
            "--method",
            "cmd",
            "--run",
            "true",
            "--artifact",
            "out.txt",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let report = evidence_list(&root);
    let criterion = &report["criteria"][1];
    assert_eq!(criterion["fulfilledByVerifiedSupport"], json!(true));
    fs::remove_file(root.join("out.txt")).expect("remove artifact");
    let report = evidence_list(&root);
    let criterion = &report["criteria"][1];
    assert_eq!(criterion["fulfilledByVerifiedSupport"], json!(false));
    let states: Vec<Value> = criterion["supports"]
        .as_array()
        .expect("supports")
        .iter()
        .map(|support| support["derivedState"].clone())
        .collect();
    assert!(states.contains(&json!("not-available")), "{states:?}");
}

#[test]
fn adding_evidence_never_changes_task_status() {
    let root = unique_project("status");
    let path = write_task(&root, "To Do", &["Criterion one"]);
    let before = fs::read_to_string(&path).expect("read before");

    let added = run(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "runner",
            "--method",
            "cmd",
            "--run",
            "true",
            "--json",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let support_id = parse_json(&added)["id"].as_str().expect("id").to_string();
    for args in [
        vec![
            "task",
            "evidence",
            "claim",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "alice",
            "--method",
            "review",
            "--support",
            &support_id,
        ],
        vec![
            "task",
            "evidence",
            "evaluate",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "alice",
            "--method",
            "scope-check",
            "--verdict",
            "relevant",
            "--support",
            &support_id,
        ],
        vec![
            "task",
            "evidence",
            "accept",
            "TASK-1",
            "--criterion",
            "1",
            "--accept-by",
            "alice",
            "--target-status",
            "Done",
            "--support",
            &support_id,
        ],
    ] {
        let output = run(&root, &args);
        assert!(output.status.success(), "{}", stderr(&output));
    }
    // The canonical task file is byte-identical: evidence lives
    // outside it and the To Do status was not closed by a PASS (AC4).
    assert_eq!(fs::read_to_string(&path).expect("read after"), before);

    // Canonical closure through the normal workflow, then more
    // evidence: Done is observed, never reopened by evidence (AC4).
    let edited = run(&root, &["task", "edit", "TASK-1", "--status", "Done"]);
    assert!(edited.status.success(), "{}", stderr(&edited));
    let added = run(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "alice",
            "--method",
            "manual",
            "--result",
            "blocked",
            "--json",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let report = evidence_list(&root);
    assert_eq!(report["taskStatus"], json!("Done"));
}

#[test]
fn export_import_revalidates_and_never_verifies() {
    let origin = unique_project("export-origin");
    write_task(&origin, "To Do", &["Portable criterion"]);
    fs::write(origin.join("report.txt"), "bytes").expect("artifact");
    let added = run(
        &origin,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "runner",
            "--method",
            "cmd",
            "--run",
            "true",
            "--artifact",
            "report.txt",
            "--json",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let export_file = origin.join("export.json");
    let exported = run(
        &origin,
        &[
            "task",
            "evidence",
            "export",
            "TASK-1",
            "--out",
            export_file.to_str().expect("utf8 path"),
        ],
    );
    assert!(exported.status.success(), "{}", stderr(&exported));

    // Destination without the artifact: revalidation leaves the
    // imported record not-available, never verified by its URL/path.
    let destination = unique_project("export-dest");
    write_task(&destination, "To Do", &["Portable criterion"]);
    let imported = run(
        &destination,
        &[
            "task",
            "evidence",
            "import",
            "TASK-1",
            export_file.to_str().expect("utf8 path"),
        ],
    );
    assert!(imported.status.success(), "{}", stderr(&imported));
    let report = evidence_list(&destination);
    let criterion = &report["criteria"][0];
    assert_eq!(criterion["fulfilledByVerifiedSupport"], json!(false));
    assert_eq!(
        criterion["supports"][0]["derivedState"],
        json!("not-available")
    );
    assert!(stdout(&imported).contains("none verified by the import"));

    // With the artifact present in the destination the imported
    // record becomes available, still never verified (AC5).
    fs::write(destination.join("report.txt"), "bytes").expect("artifact");
    let report = evidence_list(&destination);
    let criterion = &report["criteria"][0];
    assert_eq!(criterion["supports"][0]["derivedState"], json!("available"));
    assert_eq!(criterion["fulfilledByVerifiedSupport"], json!(false));
    assert_eq!(
        criterion["supports"][0]["record"]["origin"]["kind"],
        json!("imported")
    );

    // Destination whose criterion text differs: the imported record
    // is historical there, attached to its own hash (AC2/AC5).
    let edited_dest = unique_project("export-edited");
    write_task(&edited_dest, "To Do", &["Portable criterium"]);
    let imported = run(
        &edited_dest,
        &[
            "task",
            "evidence",
            "import",
            "TASK-1",
            export_file.to_str().expect("utf8 path"),
        ],
    );
    assert!(imported.status.success(), "{}", stderr(&imported));
    let report = evidence_list(&edited_dest);
    assert!(report["criteria"][0]["supports"]
        .as_array()
        .is_none_or(|supports| supports.is_empty()));
    assert_eq!(
        report["historical"][0]["supports"][0]["derivedState"],
        json!("stale")
    );
}

#[test]
fn claim_evaluation_and_acceptance_are_distinct_records() {
    let root = unique_project("kinds");
    write_task(&root, "To Do", &["Criterion one"]);
    let added = run(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "alice",
            "--method",
            "manual",
            "--result",
            "pass",
            "--json",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let support_id = parse_json(&added)["id"].as_str().expect("id").to_string();

    // A claim over a merely declared support fulfills nothing (AC6).
    let claimed = run(
        &root,
        &[
            "task",
            "evidence",
            "claim",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "alice",
            "--method",
            "review",
            "--support",
            &support_id,
            "--json",
        ],
    );
    assert!(claimed.status.success(), "{}", stderr(&claimed));
    assert_eq!(parse_json(&claimed)["kind"], json!("claim"));

    // A green-but-irrelevant evaluation is recorded as such; the
    // run alone never accredits scope (AC6).
    let evaluated = run(
        &root,
        &[
            "task",
            "evidence",
            "evaluate",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "bob",
            "--method",
            "scope-check",
            "--verdict",
            "not-relevant",
            "--support",
            &support_id,
            "--json",
        ],
    );
    assert!(evaluated.status.success(), "{}", stderr(&evaluated));
    assert_eq!(parse_json(&evaluated)["verdict"], json!("not-relevant"));

    // Acceptance naming the assignee is never inferred: without
    // --accept-by the command refuses (AC7).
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
    assert!(!refused.status.success());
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
            "carol",
            "--scope",
            "criterion one only",
            "--policy",
            "manual-review-v1",
            "--target-status",
            "Done",
            "--support",
            &support_id,
            "--json",
        ],
    );
    assert!(accepted.status.success(), "{}", stderr(&accepted));
    let acceptance = parse_json(&accepted);
    assert_eq!(acceptance["kind"], json!("acceptance"));
    assert_eq!(acceptance["acceptor"]["subject"], json!("carol"));

    let report = evidence_list(&root);
    let criterion = &report["criteria"][0];
    assert_eq!(criterion["fulfilledByVerifiedSupport"], json!(false));
    assert_eq!(criterion["claims"].as_array().expect("claims").len(), 1);
    assert_eq!(
        criterion["evaluations"]
            .as_array()
            .expect("evaluations")
            .len(),
        1
    );
    let view = &criterion["acceptances"][0];
    assert_eq!(view["confirmation"], json!("recorded-pending"));
    assert_eq!(view["record"]["acceptor"]["subject"], json!("carol"));

    // Canonical closure observed afterwards: the decision presents
    // as observed-external, with no receipt invented (AC7).
    let edited = run(&root, &["task", "edit", "TASK-1", "--status", "Done"]);
    assert!(edited.status.success(), "{}", stderr(&edited));
    let report = evidence_list(&root);
    assert_eq!(
        report["criteria"][0]["acceptances"][0]["confirmation"],
        json!("observed-external")
    );

    // A receipt-backed acceptance presents as confirmed; editing
    // the criterion text afterwards keeps it as visible history.
    let receipted = run(
        &root,
        &[
            "task",
            "evidence",
            "accept",
            "TASK-1",
            "--criterion",
            "1",
            "--accept-by",
            "carol",
            "--target-status",
            "Done",
            "--receipt",
            "rcpt-42",
            "--support",
            &support_id,
            "--json",
        ],
    );
    assert!(receipted.status.success(), "{}", stderr(&receipted));
    let report = evidence_list(&root);
    let confirmations: Vec<Value> = report["criteria"][0]["acceptances"]
        .as_array()
        .expect("acceptances")
        .iter()
        .map(|acceptance| acceptance["confirmation"].clone())
        .collect();
    assert!(
        confirmations.contains(&json!("confirmed-by-receipt")),
        "{confirmations:?}"
    );

    write_task(&root, "Done", &["Criterion onf"]);
    let report = evidence_list(&root);
    assert!(report["criteria"][0]["acceptances"]
        .as_array()
        .is_none_or(|acceptances| acceptances.is_empty()));
    let historical_acceptances = &report["historical"][0]["acceptances"];
    assert_eq!(
        historical_acceptances.as_array().expect("historical").len(),
        2
    );
    for acceptance in historical_acceptances.as_array().expect("historical") {
        assert_eq!(acceptance["confirmation"], json!("historical"));
    }
}

// --- Minimal MCP stdio client (same handshake as claims tests) ---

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
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "hdb31-test", "version": "1"}}),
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
async fn same_evidence_across_cli_mcp_and_api() {
    let root = unique_project("surfaces");
    write_task(&root, "To Do", &["Criterion one", "Criterion two"]);
    let added = run(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "runner",
            "--method",
            "cmd",
            "--run",
            "true",
            "--json",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let support_id = parse_json(&added)["id"].as_str().expect("id").to_string();

    // MCP stdio announces and answers the evidence tools.
    let mut session = Session::start(&root);
    session.initialize();
    let tools = session.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in [
        "task_evidence_list",
        "task_evidence_add",
        "task_evidence_accept",
    ] {
        assert!(
            names.contains(&expected),
            "tools/list must announce {expected}: {names:?}"
        );
    }
    let listed = session.call_tool("task_evidence_list", json!({"id": "TASK-1"}));
    let structured = &listed["result"]["structuredContent"];
    assert_eq!(
        structured["criteria"][1]["fulfilledByVerifiedSupport"],
        json!(true)
    );

    // MCP cannot claim executed evidence: observed is refused.
    let refused = session.call_tool(
        "task_evidence_add",
        json!({"id": "TASK-1", "criterionIndex": 1, "producer": "mallory", "method": "x", "result": "pass", "knowledgeClass": "observed"}),
    );
    assert_eq!(refused["result"]["isError"], json!(true), "{refused}");

    let mcp_added = session.call_tool(
        "task_evidence_add",
        json!({"id": "TASK-1", "criterionIndex": 1, "producer": "mcp-bot", "method": "manual", "result": "blocked"}),
    );
    assert_ne!(mcp_added["result"]["isError"], json!(true), "{mcp_added}");
    let mcp_accepted = session.call_tool(
        "task_evidence_accept",
        json!({"id": "TASK-1", "criterionIndex": 2, "acceptBy": "carol", "supports": [support_id]}),
    );
    assert_ne!(
        mcp_accepted["result"]["isError"],
        json!(true),
        "{mcp_accepted}"
    );
    drop(session);

    // The local API shows the same records and adds its own.
    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_report) =
        api_call(app.clone(), "GET", "/api/tasks/TASK-1/evidence", None).await;
    assert_eq!(status, StatusCode::OK, "{api_report}");
    assert_eq!(
        api_report["criteria"][1]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    assert_eq!(
        api_report["criteria"][0]["supports"][0]["derivedState"],
        json!("blocked")
    );
    assert_eq!(
        api_report["criteria"][1]["acceptances"][0]["confirmation"],
        json!("recorded-pending")
    );
    let (status, posted) = api_call(
        app,
        "POST",
        "/api/tasks/TASK-1/evidence",
        Some(json!({"criterionIndex": 1, "producer": "api-bot", "method": "manual", "result": "not-run"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{posted}");
    assert_eq!(posted["kind"], json!("support"));

    // And the CLI agrees with all of it, status still To Do.
    let report = evidence_list(&root);
    assert_eq!(report["taskStatus"], json!("To Do"));
    assert_eq!(
        report["criteria"][0]["supports"]
            .as_array()
            .expect("supports")
            .len(),
        2
    );
}

#[tokio::test]
async fn s13_criterion_revision_acceptance_and_stale_rejection() {
    let root = unique_project("s13");
    let criterion_one = "Evidence binds exact criterion and revision";
    let criterion_two = "Acceptance never marks Done automatically";
    let path = write_task(&root, "To Do", &[criterion_one, criterion_two]);

    // AC1: agent registers observed passing support via CLI bound to criterion & code revision.
    let added = run(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "agent-s13",
            "--method",
            "cmd:true",
            "--run",
            "true",
            "--code-revision",
            "code-a",
            "--json",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let support = parse_json(&added);
    let support_id = support["id"].as_str().expect("support id").to_string();
    let criterion_hash = support["criterionHash"]
        .as_str()
        .expect("criterion hash")
        .to_string();
    let task_rev_v1 = support["taskRevision"]
        .as_str()
        .expect("task revision")
        .to_string();
    assert_eq!(support["codeRevision"], json!("code-a"));
    assert_eq!(support["knowledgeClass"], json!("observed"));

    // GUI/Local API reviews evidence and records explicit acceptance bound to exact revision & hash.
    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);

    let (status, api_before) =
        api_call(app.clone(), "GET", "/api/tasks/TASK-1/evidence", None).await;
    assert_eq!(status, StatusCode::OK, "{api_before}");
    assert_eq!(api_before["taskStatus"], json!("To Do"));
    assert_eq!(api_before["taskRevision"], json!(task_rev_v1));
    assert_eq!(
        api_before["criteria"][0]["criterionHash"],
        json!(criterion_hash)
    );
    assert_eq!(
        api_before["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(true)
    );

    // Explicit acceptor is required.
    let (status, missing_actor) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/evidence/accept",
        Some(json!({
            "criterionHash": criterion_hash,
            "expectedTaskRevision": task_rev_v1,
            "supports": [support_id],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_actor}");

    let (status, accepted) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/evidence/accept",
        Some(json!({
            "criterionHash": criterion_hash,
            "expectedTaskRevision": task_rev_v1,
            "acceptBy": "reviewer-gui",
            "method": "gui-review",
            "supports": [support_id],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["kind"], json!("acceptance"));
    assert_eq!(accepted["criterionHash"], json!(criterion_hash));
    assert_eq!(accepted["taskRevision"], json!(task_rev_v1));
    assert_eq!(accepted["acceptor"]["subject"], json!("reviewer-gui"));

    // Re-read via another channel (MCP stdio) and verify exact criterion, revision and acceptance.
    let mut session = Session::start(&root);
    let listed = session.call_tool("task_evidence_list", json!({"id": "TASK-1"}));
    assert_ne!(listed["result"]["isError"], json!(true), "{listed}");
    let structured = &listed["result"]["structuredContent"];
    assert_eq!(structured["taskStatus"], json!("To Do"));
    assert_eq!(structured["taskRevision"], json!(task_rev_v1));
    let group = &structured["criteria"][0];
    assert_eq!(group["criterionHash"], json!(criterion_hash));
    assert_eq!(group["supports"][0]["record"]["codeRevision"], json!("code-a"));
    assert_eq!(
        group["acceptances"][0]["record"]["acceptor"]["subject"],
        json!("reviewer-gui")
    );
    assert_eq!(
        group["acceptances"][0]["confirmation"],
        json!("recorded-pending")
    );

    // AC2: after changing task revision (body edit), stale writes are rejected.
    let updated_content = fs::read_to_string(&path)
        .expect("read task")
        .replace("Body.", "Body updated for revision two.");
    fs::write(&path, updated_content).expect("update task");

    let (status, stale_post) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/evidence",
        Some(json!({
            "criterionHash": criterion_hash,
            "expectedTaskRevision": task_rev_v1,
            "producer": "stale-bot",
            "method": "manual",
            "result": "pass",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_post}");

    let (status, stale_accept) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/evidence/accept",
        Some(json!({
            "criterionHash": criterion_hash,
            "expectedTaskRevision": task_rev_v1,
            "acceptBy": "reviewer-gui",
            "supports": [support_id],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_accept}");

    // Read with freshness required over HTTP rejects stale evidence from fulfilling.
    let (status, stale_report) = api_call(
        app.clone(),
        "GET",
        "/api/tasks/TASK-1/evidence?requireFreshness=true&currentCodeRevision=code-b",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stale_report}");
    assert_eq!(
        stale_report["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(false)
    );
    assert_eq!(
        stale_report["criteria"][0]["supports"][0]["derivedState"],
        json!("stale-revision")
    );

    // Read with freshness required over MCP agrees with HTTP.
    let mcp_stale = session.call_tool(
        "task_evidence_list",
        json!({
            "id": "TASK-1",
            "requireFreshness": true,
            "currentCodeRevision": "code-b"
        }),
    );
    assert_ne!(mcp_stale["result"]["isError"], json!(true), "{mcp_stale}");
    let mcp_stale_structured = &mcp_stale["result"]["structuredContent"];
    assert_eq!(
        mcp_stale_structured["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(false)
    );
    assert_eq!(
        mcp_stale_structured["criteria"][0]["supports"][0]["derivedState"],
        json!("stale-revision")
    );
    // Stale expectedTaskRevision write over MCP is rejected too.
    let mcp_stale_write = session.call_tool(
        "task_evidence_add",
        json!({
            "id": "TASK-1",
            "criterionHash": criterion_hash,
            "expectedTaskRevision": task_rev_v1,
            "producer": "mcp-stale",
            "method": "manual",
            "result": "pass"
        }),
    );
    assert_eq!(mcp_stale_write["result"]["isError"], json!(true), "{mcp_stale_write}");
    drop(session);

    // AC2: after changing criterion text, old criterion hash is rejected on accept
    // and old evidence moves to historical (stale) accrediting nothing current.
    write_task(
        &root,
        "To Do",
        &[
            "Evidence binds exact criterion and revision (edited)",
            criterion_two,
        ],
    );
    let (status, stale_hash_accept) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/evidence/accept",
        Some(json!({
            "criterionHash": criterion_hash,
            "acceptBy": "reviewer-gui",
            "supports": [support_id],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{stale_hash_accept}");

    let (status, after_edit) =
        api_call(app, "GET", "/api/tasks/TASK-1/evidence", None).await;
    assert_eq!(status, StatusCode::OK, "{after_edit}");
    assert_eq!(after_edit["taskStatus"], json!("To Do"));
    assert_eq!(
        after_edit["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(false)
    );
    let historical = group_by_hash(
        after_edit["historical"].as_array().expect("historical"),
        &criterion_hash,
    );
    assert_eq!(historical["supports"][0]["derivedState"], json!("stale"));
    assert_eq!(historical["fulfilledByVerifiedSupport"], json!(false));

    let _ = fs::remove_dir_all(&root);
}

/// HDB-270: the declared local acceptor obeys the same 2048-byte
/// subject limit as a reservation holder. Overlong actors are
/// refused naming `acceptor` (never `producer`), are never echoed
/// in the error, and persist nothing, identically on CLI, the
/// local API and MCP. Errors are asserted by field name and byte
/// length only; the overlong actor itself is never printed.
#[tokio::test]
async fn acceptance_actor_length_boundary_across_surfaces() {
    let root = unique_project("actorlen");
    write_task(&root, "To Do", &["Criterion one"]);
    let actor_max: String = "a".repeat(2048);
    let actor_over: String = "a".repeat(2049);
    let actor_over2: String = "a".repeat(2050);
    // 1025 x 'é' (2 bytes each) = 2050 bytes: the limit counts bytes.
    let actor_wide: String = "\u{00e9}".repeat(1025);
    assert_eq!(actor_wide.len(), 2050);

    let acceptance_count = |root: &Path| -> usize {
        let report = evidence_list(root);
        // An empty acceptances list serializes as absent/null.
        report["criteria"][0]["acceptances"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0)
    };
    assert_eq!(acceptance_count(&root), 0);

    // 2048 bytes: CLI acceptance persists with the local identity.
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
            &actor_max,
            "--json",
        ],
    );
    assert!(accepted.status.success(), "{}", stderr(&accepted));
    let record = parse_json(&accepted);
    assert_eq!(record["kind"], json!("acceptance"));
    assert_eq!(record["acceptor"]["subject"], json!(actor_max));
    assert_eq!(record["acceptor"]["kind"], json!("local"));
    assert!(record["acceptor"].get("account").is_none(), "{record}");
    assert_eq!(record["producer"], json!(actor_max));
    assert_eq!(acceptance_count(&root), 1);

    // 2049/2050 bytes (plus the 2050-byte multibyte actor): CLI
    // refuses naming acceptor, never producer, persists nothing.
    for actor in [&actor_over, &actor_over2, &actor_wide] {
        let refused = run(
            &root,
            &[
                "task",
                "evidence",
                "accept",
                "TASK-1",
                "--criterion",
                "1",
                "--accept-by",
                actor,
                "--json",
            ],
        );
        assert!(!refused.status.success());
        let err = stderr(&refused);
        assert!(err.contains("acceptor"), "{err}");
        assert!(!err.contains("producer"), "{err}");
        assert!(!err.contains(actor.as_str()));
        assert!(!stdout(&refused).contains(actor.as_str()));
        assert_eq!(acceptance_count(&root), 1);
    }

    // Local API: same boundary, same serialized identity, same error.
    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_accepted) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/evidence/accept",
        Some(json!({"criterionIndex": 1, "acceptBy": actor_max})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{api_accepted}");
    assert_eq!(api_accepted["acceptor"], record["acceptor"]);
    for actor in [&actor_over, &actor_over2] {
        let (status, body) = api_call(
            app.clone(),
            "POST",
            "/api/tasks/TASK-1/evidence/accept",
            Some(json!({"criterionIndex": 1, "acceptBy": actor})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let text = body.to_string();
        assert!(text.contains("acceptor"), "{text}");
        assert!(!text.contains("producer"), "{text}");
        assert!(!text.contains(actor.as_str()));
    }
    assert_eq!(acceptance_count(&root), 2);

    // MCP: same boundary and field name on success and error.
    let mut session = Session::start(&root);
    session.initialize();
    let refused = session.call_tool(
        "task_evidence_accept",
        json!({"id": "TASK-1", "criterionIndex": 1, "acceptBy": actor_over2}),
    );
    assert_eq!(refused["result"]["isError"], json!(true), "{refused}");
    let text = refused["result"]["content"][0]["text"]
        .as_str()
        .expect("error text")
        .to_string();
    assert!(text.contains("acceptor"), "{text}");
    assert!(!text.contains("producer"), "{text}");
    assert!(!text.contains(actor_over2.as_str()));
    let mcp_accepted = session.call_tool(
        "task_evidence_accept",
        json!({"id": "TASK-1", "criterionIndex": 1, "acceptBy": actor_max}),
    );
    assert_ne!(
        mcp_accepted["result"]["isError"],
        json!(true),
        "{mcp_accepted}"
    );
    assert_eq!(
        mcp_accepted["result"]["structuredContent"]["acceptor"],
        record["acceptor"]
    );
    drop(session);
    assert_eq!(acceptance_count(&root), 3);
    let _ = fs::remove_dir_all(&root);
}
