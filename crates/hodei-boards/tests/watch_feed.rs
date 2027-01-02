//! Wake feed CLI journey (HDB-369 / R12-WAKE).
//!
//! Drives the real binary over a seeded local project: the
//! `watch --actor --json` NDJSON feed emits typed wakes filtered
//! by local actor scope (assigned or reserved tasks), resumes by
//! cursor without duplicates, reports dependency transitions
//! across invocations from the persisted feed state, follows
//! corpus changes live, and never writes tasks or claims.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use futures_util::StreamExt;
use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::Value;
use tokio_tungstenite::connect_async;

const FIXTURE: &str = include_str!("../../../compat/fixtures/minimal-project/backlog/config.yml");

fn fixture_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-watch-feed-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    let backlog = root.join("backlog");
    for dir in [
        "tasks",
        "drafts",
        "docs",
        "decisions",
        "milestones",
        "archive/tasks",
    ] {
        std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
    }
    std::fs::write(backlog.join("config.yml"), FIXTURE).expect("config");
    root
}

fn task_file(id: &str, title: &str, status: &str, assignee: &str, dependencies: &[&str]) -> String {
    let dependencies = if dependencies.is_empty() {
        "dependencies: []".to_string()
    } else {
        let mut text = "dependencies:".to_string();
        for dependency in dependencies {
            text.push_str(&format!("\n  - {dependency}"));
        }
        text
    };
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee:\n  - {assignee}\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: []\npriority: medium\n{dependencies}\n---\n\n## Description\n\n{title} body.\n"
    )
}

const UNANSWERED_QUESTION: &str = "\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which store?\n<!-- SECTION:QUESTIONS:END -->\n";

fn seed(root: &Path) {
    let backlog = root.join("backlog");
    let write = |relative: &str, content: &str| {
        std::fs::write(backlog.join(relative), content).expect("seed record");
    };
    write(
        "tasks/task-1 - Alpha.md",
        &task_file("TASK-1", "Alpha", "To Do", "alice", &[]),
    );
    let mut beta = task_file("TASK-2", "Beta", "To Do", "alice", &["TASK-1"]);
    while beta.ends_with('\n') {
        beta.pop();
    }
    beta.push_str(UNANSWERED_QUESTION);
    write("tasks/task-2 - Beta.md", &beta);
    let mut gamma = task_file("TASK-3", "Gamma", "To Do", "bob", &[]);
    while gamma.ends_with('\n') {
        gamma.pop();
    }
    gamma.push_str(UNANSWERED_QUESTION);
    write("tasks/task-3 - Gamma.md", &gamma);
}

fn run_watch(root: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(root)
        .env("BACKLOG_CWD", root)
        .args(["watch"])
        .args(args)
        .output()
        .expect("watch run");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn ndjson(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("NDJSON line is JSON"))
        .collect()
}

fn claim_records(backlog: &Path) -> Vec<PathBuf> {
    let locks = backlog.join(".locks");
    if !locks.exists() {
        return Vec::new();
    }
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "json") {
                out.push(path);
            }
        }
    }
    let mut records = Vec::new();
    collect(&locks, &mut records);
    records
}

/// AC1/AC2: one-shot NDJSON is typed and actor-filtered, a
/// repeated fetch from the consumed cursor prints nothing, and
/// replay from cursor 0 re-offers the same sequences (no
/// renumbering after the state persisted). AC4: marking the
/// dependency Done surfaces a dependency-resolved wake for the
/// assignee only. Consuming wakes writes no claims.
#[test]
fn watch_cli_emits_filtered_ndjson_and_resumes_by_cursor() {
    let root = fixture_root();
    seed(&root);
    let (help_ok, help_out, _) = run_watch(&root, &["--help"]);
    assert!(help_ok, "watch --help failed");
    assert!(help_out.contains("--actor"), "{help_out}");
    let (no_actor_ok, _, _) = run_watch(&root, &["--json"]);
    assert!(!no_actor_ok, "watch without --actor must fail");
    let (no_json_ok, _, _) = run_watch(&root, &["--actor", "alice"]);
    assert!(!no_json_ok, "watch without --json must fail");

    let (ok, stdout, stderr) = run_watch(&root, &["--actor", "alice", "--json"]);
    assert!(ok, "first watch failed: {stderr}");
    let events = ndjson(&stdout);
    assert_eq!(events.len(), 1, "{stdout}");
    assert_eq!(events[0]["kind"], "question-pending");
    assert_eq!(events[0]["taskId"], "TASK-2");
    assert_eq!(events[0]["sequence"], 1);
    assert_eq!(events[0]["suggestionDoesNotReserve"], true);
    assert_eq!(events[0]["questionIndex"], 1);
    let task2_before =
        std::fs::read_to_string(root.join("backlog/tasks/task-2 - Beta.md")).expect("task2 file");

    let (ok, stdout, stderr) = run_watch(&root, &["--actor", "alice", "--json", "--cursor", "1"]);
    assert!(ok, "cursor watch failed: {stderr}");
    assert_eq!(
        ndjson(&stdout).len(),
        0,
        "cursor repeat duplicated: {stdout}"
    );

    let (ok, stdout, stderr) = run_watch(&root, &["--actor", "bob", "--json", "--cursor", "0"]);
    assert!(ok, "bob watch failed: {stderr}");
    let bob_events = ndjson(&stdout);
    assert_eq!(bob_events.len(), 1, "{stdout}");
    assert_eq!(bob_events[0]["taskId"], "TASK-3");
    assert_eq!(bob_events[0]["sequence"], 2);

    std::fs::write(
        root.join("backlog/tasks/task-1 - Alpha.md"),
        task_file("TASK-1", "Alpha", "Done", "alice", &[]),
    )
    .expect("mark dependency done");
    let (ok, stdout, stderr) = run_watch(&root, &["--actor", "alice", "--json", "--cursor", "1"]);
    assert!(ok, "transition watch failed: {stderr}");
    let events = ndjson(&stdout);
    assert_eq!(events.len(), 1, "{stdout}");
    assert_eq!(events[0]["kind"], "dependency-resolved");
    assert_eq!(events[0]["taskId"], "TASK-2");
    assert_eq!(events[0]["sequence"], 3);
    assert_eq!(
        events[0]["resolvedDependencies"],
        serde_json::json!(["TASK-1"])
    );

    let (ok, stdout, stderr) = run_watch(&root, &["--actor", "bob", "--json", "--cursor", "0"]);
    assert!(ok, "bob replay failed: {stderr}");
    let bob_events = ndjson(&stdout);
    assert_eq!(
        bob_events.len(),
        1,
        "bob must not see alice transition: {stdout}"
    );
    assert_eq!(bob_events[0]["taskId"], "TASK-3");

    let task2_after = std::fs::read_to_string(root.join("backlog/tasks/task-2 - Beta.md"))
        .expect("task2 file after");
    assert_eq!(task2_before, task2_after, "watch must not rewrite tasks");
    assert!(
        claim_records(&root.join("backlog")).is_empty(),
        "consuming wakes must not reserve tasks"
    );
    let _ = std::fs::remove_dir_all(&root);
}

fn spawn_follow(root: &Path, actor: &str, cursor: u64) -> (Child, mpsc::Receiver<String>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(root)
        .env("BACKLOG_CWD", root)
        .args([
            "watch",
            "--actor",
            actor,
            "--json",
            "--cursor",
            &cursor.to_string(),
            "--follow",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn watch --follow");
    let stdout = child.stdout.take().expect("follow stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    (child, receiver)
}

fn next_ndjson(receiver: &mpsc::Receiver<String>) -> Value {
    let deadline = Duration::from_secs(15);
    loop {
        let line = receiver
            .recv_timeout(deadline)
            .expect("timed out waiting for a wake line");
        if line.trim().is_empty() {
            continue;
        }
        return serde_json::from_str(&line).expect("follow line is JSON");
    }
}

/// AC1 (follow): the stream emits the pending wake at once and
/// a new dependency-resolved wake after the corpus changes,
/// without caller intervention and without a daemon.
#[test]
fn watch_cli_follow_streams_transitions() {
    let root = fixture_root();
    seed(&root);
    let (mut child, receiver) = spawn_follow(&root, "alice", 0);
    let first = next_ndjson(&receiver);
    assert_eq!(first["kind"], "question-pending", "{first}");
    assert_eq!(first["taskId"], "TASK-2", "{first}");

    std::fs::write(
        root.join("backlog/tasks/task-1 - Alpha.md"),
        task_file("TASK-1", "Alpha", "Done", "alice", &[]),
    )
    .expect("mark dependency done");
    let second = next_ndjson(&receiver);
    assert_eq!(second["kind"], "dependency-resolved", "{second}");
    assert_eq!(second["taskId"], "TASK-2", "{second}");

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&root);
}

fn api_state_for(root: &Path) -> LocalApiState {
    let project = ProjectContext::open(root).expect("project");
    LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST))
}

async fn start_server(state: LocalApiState) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let app = router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    address
}

fn http_get(address: SocketAddr, path: &str) -> (u16, String) {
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
        .and_then(|token| token.parse::<u16>().ok())
        .unwrap_or(0);
    (status, body.to_string())
}

fn read_until(stream: &mut std::net::TcpStream, needle: &str) -> String {
    stream
        .set_read_timeout(Some(Duration::from_millis(250)))
        .expect("read timeout");
    let start = std::time::Instant::now();
    let mut buffer = String::new();
    let mut chunk = [0u8; 1024];
    while start.elapsed() < Duration::from_secs(10) {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                buffer.push_str(&String::from_utf8_lossy(&chunk[..count]));
                if buffer.contains(needle) {
                    return buffer;
                }
            }
            Err(_) => continue,
        }
    }
    panic!("timed out waiting for {needle:?} in SSE stream; got: {buffer}");
}

/// AC3: the local API serves the same filtered feed by one fetch,
/// SSE and WebSocket; a missing actor is refused and a consumed
/// cursor returns no events.
#[tokio::test(flavor = "multi_thread")]
async fn wake_api_fetch_sse_and_ws_filter_by_actor() {
    let root = fixture_root();
    seed(&root);
    let address = start_server(api_state_for(&root)).await;

    let (status, body) = http_get(address, "/api/wake?actor=alice&cursor=0");
    assert_eq!(status, 200, "{body}");
    let document: Value = serde_json::from_str(&body).expect("wake document");
    assert_eq!(document["coverageComplete"], true, "{body}");
    assert_eq!(document["cursor"], 2, "{body}");
    let events = document["events"].as_array().expect("events array");
    assert_eq!(events.len(), 1, "{body}");
    assert_eq!(events[0]["taskId"], "TASK-2");
    assert_eq!(events[0]["kind"], "question-pending");

    let (status, body) = http_get(address, "/api/wake?actor=bob&cursor=0");
    assert_eq!(status, 200, "{body}");
    let document: Value = serde_json::from_str(&body).expect("bob document");
    let events = document["events"].as_array().expect("bob events");
    assert_eq!(events.len(), 1, "{body}");
    assert_eq!(events[0]["taskId"], "TASK-3");

    let (status, _) = http_get(address, "/api/wake?cursor=0");
    assert_eq!(status, 400, "missing actor must be refused");

    let (status, body) = http_get(address, "/api/wake?actor=alice&cursor=2");
    assert_eq!(status, 200, "{body}");
    let document: Value = serde_json::from_str(&body).expect("caught-up document");
    assert_eq!(
        document["events"].as_array().expect("events").len(),
        0,
        "{body}"
    );

    let mut stream = std::net::TcpStream::connect(address).expect("sse connect");
    stream
        .write_all(
            b"GET /api/wake/events?actor=alice&cursor=0 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAccept: text/event-stream\r\n\r\n",
        )
        .expect("sse write");
    let received = read_until(&mut stream, "question-pending");
    assert!(received.contains("TASK-2"), "{received}");
    assert!(
        !received.contains("TASK-3"),
        "SSE leaked a foreign task: {received}"
    );
    drop(stream);

    let url = format!(
        "ws://127.0.0.1:{}/api/wake/ws?actor=alice&cursor=0",
        address.port()
    );
    let (mut socket, _) = connect_async(url).await.expect("ws connect");
    let message = tokio::time::timeout(Duration::from_secs(10), socket.next())
        .await
        .expect("ws frame in time")
        .expect("ws frame")
        .expect("ws ok");
    let text = message.to_string();
    let frame: Value = serde_json::from_str(&text).expect("ws frame is JSON");
    assert_eq!(frame["kind"], "question-pending", "{text}");
    assert_eq!(frame["taskId"], "TASK-2", "{text}");
    let _ = socket.close(None).await;
    let _ = std::fs::remove_dir_all(&root);
}

/// One in-process daemon life over a real socket (the
/// recovery-journey harness): spawn the server, wait for the
/// socket, and stop it through the protocol `shutdown` op.
async fn daemon_life(socket: PathBuf, state: PathBuf) -> tokio::task::JoinHandle<()> {
    let config = hodei_boards::daemon::DaemonConfig {
        socket_path: socket.clone(),
        state_db_path: state,
        debounce: Duration::from_millis(50),
        recovery_interval: Duration::from_millis(50),
        recovery_concurrency: 2,
        watch_dirs: Vec::new(),
        offline_projects: std::collections::HashSet::new(),
        project_delays: std::collections::HashMap::new(),
    };
    let server = tokio::spawn(async move {
        let result = hodei_boards::daemon::run_server_with_providers(
            config,
            std::collections::HashMap::new(),
        )
        .await;
        assert!(result.is_ok(), "daemon server stopped cleanly: {result:?}");
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !socket.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(socket.exists(), "daemon socket never appeared");
    server
}

fn daemon_wake(socket: &Path, project: &Path, actor: &str, after: u64) -> Value {
    hodei_boards::daemon::request_sync(
        socket,
        &serde_json::json!({
            "op": "wake", "project": project.display().to_string(),
            "actor": actor, "after": after,
        }),
    )
    .expect("wake op answered")
}

/// AC3 (daemon): the wake operation delivers the filtered feed
/// over the private socket, and after a full daemon stop/start
/// cycle a consumer resuming by cursor recovers exactly the
/// transition it missed — no duplicates, no renumbering. The
/// server runs in-process (recovery-journey pattern); restart
/// fidelity comes from the protocol shutdown and a fresh server
/// over the same socket and state paths.
#[tokio::test(flavor = "multi_thread")]
async fn daemon_wake_op_delivers_and_recovers_after_restart() {
    let root = fixture_root();
    seed(&root);
    // Short /tmp paths: Unix socket paths must stay under
    // SUN_LEN even when TMPDIR itself is a long sandbox path.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|delta| delta.as_secs())
        .unwrap_or_default();
    let daemon_base = PathBuf::from(format!("/tmp/hdb369-wake-{}-{stamp}", std::process::id()));
    let _ = std::fs::remove_dir_all(&daemon_base);
    let socket = daemon_base.join("s.sock");
    let state = daemon_base.join("daemon.db");

    let server = daemon_life(socket.clone(), state.clone()).await;
    let response = daemon_wake(&socket, &root, "alice", 0);
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(response["coverageComplete"], true, "{response}");
    let events = response["events"].as_array().expect("wake events");
    assert_eq!(events.len(), 1, "{response}");
    assert_eq!(events[0]["taskId"], "TASK-2");
    assert_eq!(response["cursor"], 2, "{response}");
    let bob = daemon_wake(&socket, &root, "bob", 0);
    let bob_events = bob["events"].as_array().expect("bob wake events");
    assert_eq!(bob_events.len(), 1, "{bob}");
    assert_eq!(bob_events[0]["taskId"], "TASK-3");

    hodei_boards::daemon::request_sync(&socket, &serde_json::json!({ "op": "shutdown" }))
        .expect("shutdown op");
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server stops after shutdown")
        .expect("server task");

    std::fs::write(
        root.join("backlog/tasks/task-1 - Alpha.md"),
        task_file("TASK-1", "Alpha", "Done", "alice", &[]),
    )
    .expect("mark dependency done while daemon is down");
    let server = daemon_life(socket.clone(), state).await;
    let recovered = daemon_wake(&socket, &root, "alice", 2);
    let events = recovered["events"].as_array().expect("recovered events");
    assert_eq!(events.len(), 1, "{recovered}");
    assert_eq!(events[0]["kind"], "dependency-resolved", "{recovered}");
    assert_eq!(events[0]["sequence"], 3, "{recovered}");
    let caught_up = daemon_wake(&socket, &root, "alice", 3);
    assert_eq!(
        caught_up["events"].as_array().expect("events").len(),
        0,
        "{caught_up}"
    );
    hodei_boards::daemon::request_sync(&socket, &serde_json::json!({ "op": "shutdown" }))
        .expect("shutdown op");
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server stops after shutdown")
        .expect("server task");
    let _ = std::fs::remove_dir_all(&daemon_base);
    let _ = std::fs::remove_dir_all(&root);
}
