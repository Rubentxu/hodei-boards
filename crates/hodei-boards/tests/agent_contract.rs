//! Agent contract tests: uniform retry keys across two
//! independent MCP client sessions.
//!
//! Each session is a real `hodei-boards mcp start` process over
//! stdio against the same project. The first session creates,
//! claims, evidences and closes a task, retrying every mutation
//! with its key; the second session replays the first session's
//! creation key from its own process, proves the ledger persisted
//! on disk (one effect per operation), proves actor scope (the
//! same key string under another actor is a different retry
//! identity) and proves a reused key with different content is a
//! typed conflict that applies nothing.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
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
        "project_name: \"AgentContract\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    directory.to_path_buf()
}

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-agent-contract-{name}-{}-{}",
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

/// Minimal MCP stdio session over a real server process.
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
                "clientInfo": {"name": "agent-contract", "version": "1"}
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

fn text(response: &Value) -> String {
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn is_error(response: &Value) -> bool {
    response["result"]["isError"].as_bool() == Some(true)
}

fn task_files(root: &Path) -> usize {
    std::fs::read_dir(root.join("backlog/tasks"))
        .expect("tasks dir")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|ext| ext == "md")
        })
        .count()
}

/// Calls once, retries the identical call, and requires the exact
/// same result both times (one effect per operation).
fn call_and_retry(session: &mut Session, name: &str, arguments: Value) -> Value {
    let first = session.call_tool(name, arguments.clone());
    assert!(!is_error(&first), "{name} first call failed: {first}");
    let retry = session.call_tool(name, arguments);
    assert!(!is_error(&retry), "{name} retry failed: {retry}");
    assert_eq!(
        retry["result"], first["result"],
        "{name} retry must replay the original result"
    );
    first
}

#[test]
fn two_independent_sessions_share_one_effect_per_keyed_operation() {
    let root = project(&temporary("dual"));

    // First client session, actor alice: create, claim,
    // evidence, close - each mutation retried with its key.
    let mut alice = Session::start(&root);
    alice.initialize();
    let create_args = json!({
        "title": "Alpha contract task",
        "description": "created by alice with a retry key",
        "acceptanceCriteria": ["Evidence recorded and verified"],
        "idempotency_key": "create-alpha-1"
    });
    let created = call_and_retry(&mut alice, "task_create", create_args.clone());
    assert!(
        text(&created).contains("TASK-1"),
        "alice create: {}",
        text(&created)
    );
    assert_eq!(task_files(&root), 1, "one retry, one task file");

    let claimed = call_and_retry(
        &mut alice,
        "task_claim",
        json!({"id": "TASK-1", "actor": "alice", "idempotency_key": "claim-alpha-1"}),
    );
    assert!(!text(&claimed).is_empty());

    let evidence = call_and_retry(
        &mut alice,
        "task_evidence_add",
        json!({
            "id": "TASK-1",
            "criterionIndex": 1,
            "producer": "alice",
            "method": "manual-alice-marker",
            "result": "pass",
            "idempotency_key": "evidence-alpha-1"
        }),
    );
    assert!(!is_error(&evidence));
    let evidence_file =
        std::fs::read_to_string(root.join("backlog/.evidence/TASK-1.json"))
            .expect("evidence record");
    assert_eq!(
        evidence_file.matches("manual-alice-marker").count(),
        1,
        "the evidence retry must not record a second support: {evidence_file}"
    );

    let closed = call_and_retry(
        &mut alice,
        "task_edit",
        json!({"id": "TASK-1", "status": "Done", "idempotency_key": "close-alpha-1"}),
    );
    assert!(text(&closed).contains("Done"), "{}", text(&closed));
    drop(alice);

    // Second independent client process, actor bob, same project.
    let mut bob = Session::start(&root);
    bob.initialize();

    // Replaying alice's creation key with the same content from
    // this process returns her result and creates nothing new:
    // the receipt persisted in the project ledger.
    let replayed = bob.call_tool("task_create", create_args);
    assert!(!is_error(&replayed), "bob replay failed: {replayed}");
    assert_eq!(replayed["result"], created["result"]);
    assert_eq!(task_files(&root), 1);

    // The same key string under bob's actor scope is a different
    // retry identity: his claim is not a conflict with alice's.
    let bob_task = bob.call_tool(
        "task_create",
        json!({
            "title": "Beta contract task",
            "acceptanceCriteria": ["Evidence recorded and verified"],
            "idempotency_key": "create-beta-1"
        }),
    );
    assert!(!is_error(&bob_task), "bob create failed: {bob_task}");
    assert!(text(&bob_task).contains("TASK-2"), "{}", text(&bob_task));
    let bob_claimed = bob.call_tool(
        "task_claim",
        json!({"id": "TASK-2", "actor": "bob", "idempotency_key": "claim-alpha-1"}),
    );
    assert!(
        !is_error(&bob_claimed),
        "bob claim under his own scope must succeed: {bob_claimed}"
    );

    // Reusing alice's creation key with different content is a
    // typed conflict that applies nothing and names the safe
    // next action.
    let conflict = bob.call_tool(
        "task_create",
        json!({"title": "A different alpha", "idempotency_key": "create-alpha-1"}),
    );
    assert!(is_error(&conflict), "conflict must fail: {conflict}");
    assert_eq!(
        conflict["result"]["structuredContent"]["code"],
        json!("IDEMPOTENCY_CONFLICT"),
        "{conflict}"
    );
    assert!(
        text(&conflict).contains("Resend the original payload"),
        "conflict must name the safe next action: {}",
        text(&conflict)
    );
    assert_eq!(task_files(&root), 2, "the conflict applied nothing");

    // Bob lists the open task and views alice's closed one (the
    // default list omits terminal work), then closes his own
    // with evidence below.
    let listed = bob.call_tool("task_list", json!({}));
    assert!(!is_error(&listed), "list failed: {listed}");
    let listed_text = text(&listed);
    assert!(listed_text.contains("TASK-2"), "{listed_text}");
    let viewed = bob.call_tool("task_view", json!({"id": "TASK-1"}));
    assert!(!is_error(&viewed), "view failed: {viewed}");
    assert!(text(&viewed).contains("Alpha contract task"), "{}", text(&viewed));
    assert!(text(&viewed).contains("Done"), "{}", text(&viewed));

    let _bob_evidence = call_and_retry(
        &mut bob,
        "task_evidence_add",
        json!({
            "id": "TASK-2",
            "criterionIndex": 1,
            "producer": "bob",
            "method": "manual-bob-marker",
            "result": "pass",
            "idempotency_key": "evidence-beta-1"
        }),
    );
    let _bob_closed = call_and_retry(
        &mut bob,
        "task_edit",
        json!({"id": "TASK-2", "status": "Done", "idempotency_key": "close-beta-1"}),
    );
    drop(bob);

    assert_eq!(task_files(&root), 2);
    let alpha_path = std::fs::read_dir(root.join("backlog/tasks"))
        .expect("tasks dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("task-1"))
        })
        .expect("alpha task file");
    let alpha = std::fs::read_to_string(&alpha_path).expect("alpha task file");
    assert!(alpha.contains("status: Done"), "{alpha}");
    // Results stay attributed: alice's producer is on record.
    let final_evidence =
        std::fs::read_to_string(root.join("backlog/.evidence/TASK-1.json"))
            .expect("evidence record");
    assert!(
        final_evidence.contains("alice"),
        "receipts stay attributed: {final_evidence}"
    );
    std::fs::remove_dir_all(&root).ok();
}

fn run_cli(root: &Path, args: &[&str]) -> std::process::Output {
    binary()
        .current_dir(root)
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .expect("run hodei-boards CLI")
}

fn count_md(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .expect("dir")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|ext| ext == "md")
        })
        .count()
}

#[test]
fn cli_retry_key_replays_without_duplicating_and_conflicts_closed() {
    let root = project(&temporary("cli"));
    let created = run_cli(
        &root,
        &["task", "create", "Cli contract task", "--idempotency-key", "cli-create-1"],
    );
    assert!(created.status.success(), "create failed: {}", String::from_utf8_lossy(&created.stderr));
    assert_eq!(task_files(&root), 1);

    let replayed = run_cli(
        &root,
        &["task", "create", "Cli contract task", "--idempotency-key", "cli-create-1"],
    );
    assert!(replayed.status.success(), "replay failed");
    assert!(
        String::from_utf8_lossy(&replayed.stdout).contains("Idempotent replay"),
        "retry must replay, not reapply: {}",
        String::from_utf8_lossy(&replayed.stdout)
    );
    assert!(
        String::from_utf8_lossy(&replayed.stdout)
            .contains("Original result: Created task TASK-1"),
        "the replay must hand back the original first line so a caller that lost the first response learns what was created: {}",
        String::from_utf8_lossy(&replayed.stdout)
    );
    assert_eq!(task_files(&root), 1, "one retry, one task");

    let conflict = run_cli(
        &root,
        &["task", "create", "Another title", "--idempotency-key", "cli-create-1"],
    );
    assert!(!conflict.status.success(), "same key, different content must fail");
    let conflict_text = format!(
        "{}{}",
        String::from_utf8_lossy(&conflict.stdout),
        String::from_utf8_lossy(&conflict.stderr)
    );
    assert!(conflict_text.contains("IDEMPOTENCY_CONFLICT"), "{conflict_text}");
    assert!(conflict_text.contains("Resend the original payload"), "{conflict_text}");
    assert_eq!(task_files(&root), 1, "the conflict applied nothing");

    // The same uniform key covers documents and decisions.
    for (verb, dir, key) in [
        ("doc", "docs", "cli-doc-1"),
        ("decision", "decisions", "cli-decision-1"),
    ] {
        let first = run_cli(&root, &[verb, "create", "Cli record", "--idempotency-key", key]);
        assert!(first.status.success(), "{verb} create failed: {}", String::from_utf8_lossy(&first.stderr));
        let second = run_cli(&root, &[verb, "create", "Cli record", "--idempotency-key", key]);
        assert!(second.status.success(), "{verb} replay failed");
        assert_eq!(
            count_md(&root.join("backlog").join(dir)),
            1,
            "{verb} retry must not duplicate"
        );
    }
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test]
async fn http_idempotency_key_replays_and_conflicts_closed() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
    use hodei_boards_backlog::project::ProjectContext;
    use tower::ServiceExt;

    let root = project(&temporary("api"));
    let context = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(context, "127.0.0.1", std::net::IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);

    async fn call(
        app: axum::Router,
        key: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/tasks")
                    .header("host", "127.0.0.1:6420")
                    .header("content-type", "application/json")
                    .header("Idempotency-Key", key)
                    .body(Body::from(body.to_string()))
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    let first = call(
        app.clone(),
        "api-create-1",
        json!({"title": "Api contract task"}),
    )
    .await;
    assert!(first.0.is_success(), "create failed: {first:?}");
    assert_eq!(task_files(&root), 1);

    let replayed = call(
        app.clone(),
        "api-create-1",
        json!({"title": "Api contract task"}),
    )
    .await;
    assert_eq!(replayed, first, "the retry replays the original response");
    assert_eq!(task_files(&root), 1, "one retry, one task");

    let conflict = call(
        app.clone(),
        "api-create-1",
        json!({"title": "A different api task"}),
    )
    .await;
    assert_eq!(conflict.0, StatusCode::CONFLICT, "{conflict:?}");
    assert_eq!(conflict.1["code"], json!("IDEMPOTENCY_CONFLICT"));
    assert_eq!(task_files(&root), 1, "the conflict applied nothing");
    std::fs::remove_dir_all(&root).ok();
}

fn output_text(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Two CLI processes racing with the same scoped key must apply
/// one effect: the loser waits under the ledger lock, then
/// replays the winner's receipt (with its original first line)
/// instead of creating a second task.
#[test]
fn cli_concurrent_same_key_applies_one_effect() {
    let root = project(&temporary("cli-race"));
    let root_ref = &root;
    let outputs: Vec<std::process::Output> = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            run_cli(
                root_ref,
                &[
                    "task",
                    "create",
                    "Race task",
                    "--idempotency-key",
                    "cli-race-1",
                ],
            )
        });
        let second = scope.spawn(|| {
            run_cli(
                root_ref,
                &[
                    "task",
                    "create",
                    "Race task",
                    "--idempotency-key",
                    "cli-race-1",
                ],
            )
        });
        vec![
            first.join().expect("first racer"),
            second.join().expect("second racer"),
        ]
    });
    assert!(
        outputs.iter().all(|output| output.status.success()),
        "both racers must succeed (apply or replay): {:?}",
        outputs.iter().map(output_text).collect::<Vec<_>>()
    );
    assert_eq!(task_files(&root), 1, "one raced key, one task");
    let texts: Vec<String> = outputs.iter().map(output_text).collect();
    assert_eq!(
        texts
            .iter()
            .filter(|text| text.starts_with("Created task TASK-1"))
            .count(),
        1,
        "exactly one racer creates the task (the loser only quotes it in its replay): {texts:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("Idempotent replay")
            && text.contains("Original result: Created task TASK-1")),
        "the losing racer replays the original result: {texts:?}"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// Key-contract corrections on the CLI surface: a key on a verb
/// the ledger does not cover refuses before dispatching, the
/// native `task run` key survives the wrapper, and the
/// `--personal=<slug>` spelling bypasses the wrapper exactly
/// like the separate-token form.
#[test]
fn cli_key_contract_corrections() {
    let root = project(&temporary("cli-contract"));
    let created = run_cli(
        &root,
        &[
            "task",
            "create",
            "Contract task",
            "--ac",
            "Criterion one",
            "--idempotency-key",
            "contract-create-1",
        ],
    );
    assert!(
        created.status.success(),
        "create failed: {}",
        output_text(&created)
    );
    assert_eq!(task_files(&root), 1);

    // Uncovered verbs refuse the key before dispatching: nothing
    // executes (the fabric verb would otherwise fail later with
    // its own mapping error, and execution would silently apply).
    for args in [
        vec![
            "task",
            "execution",
            "request",
            "TASK-1",
            "--actor",
            "alice",
            "--idempotency-key",
            "exec-k1",
        ],
        vec![
            "task",
            "fabric",
            "register",
            "TASK-1",
            "--request",
            "req-1",
            "--idempotency-key",
            "fab-k1",
        ],
    ] {
        let refused = run_cli(&root, &args);
        assert!(!refused.status.success(), "must refuse: {args:?}");
        let text = output_text(&refused);
        assert!(
            text.contains("not covered by the idempotency ledger")
                && text.contains("nothing was executed"),
            "the refusal must name the uncovered key and that nothing ran: {text}"
        );
    }
    let ledger =
        std::fs::read_to_string(root.join("backlog/.idempotency/ledger.jsonl")).unwrap_or_default();
    assert!(
        !ledger.contains("exec-k1") && !ledger.contains("fab-k1"),
        "refused verbs record no receipt: {ledger}"
    );

    // `task run` keeps the caller's key natively: the receipt
    // line carries it, and the replay hands that line back.
    let first = run_cli(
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
            "--idempotency-key",
            "run-key-1",
            "--producer",
            "probe",
        ],
    );
    assert!(
        first.status.success(),
        "run failed: {}",
        output_text(&first)
    );
    let first_text = String::from_utf8_lossy(&first.stdout).to_string();
    assert!(
        first_text.contains("key=run-key-1"),
        "the run receipt must carry the caller's key, not a derived one: {first_text}"
    );
    let replayed = run_cli(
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
            "--idempotency-key",
            "run-key-1",
            "--producer",
            "probe",
        ],
    );
    assert!(
        replayed.status.success(),
        "run replay failed: {}",
        output_text(&replayed)
    );
    let replay_text = String::from_utf8_lossy(&replayed.stdout).to_string();
    assert!(
        replay_text.contains("Idempotent replay") && replay_text.contains("key=run-key-1"),
        "the run replay must return the original receipt line: {replay_text}"
    );

    // `--personal=<slug>` bypasses the wrapper: the key reaches
    // the personal handler as an unknown option and nothing is
    // created in this checkout.
    let personal = run_cli(
        &root,
        &[
            "task",
            "create",
            "Personal task",
            "--personal=nosuchslug",
            "--idempotency-key",
            "personal-k1",
        ],
    );
    assert!(
        !personal.status.success(),
        "personal bypass must not succeed here"
    );
    let personal_text = output_text(&personal);
    assert!(
        personal_text.contains("--idempotency-key"),
        "with the inline personal form the key is left for the personal parser, not extracted: {personal_text}"
    );
    assert_eq!(
        task_files(&root),
        1,
        "the personal call created nothing here"
    );
    let ledger =
        std::fs::read_to_string(root.join("backlog/.idempotency/ledger.jsonl")).unwrap_or_default();
    assert!(
        !ledger.contains("personal-k1"),
        "the bypassed call records no checkout receipt: {ledger}"
    );
    std::fs::remove_dir_all(&root).ok();
}
