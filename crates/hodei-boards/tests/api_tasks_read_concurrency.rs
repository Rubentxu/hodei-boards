//! Concurrency and cancellation of the task list read (HDB-350).
//!
//! With a large linked corpus active, twenty small concurrent
//! reads must complete while large list reads run through the
//! bounded pool, and list reads aborted by the client must not
//! wedge the server: the next read is served normally. Latencies
//! are reported on stderr for the record; correctness (status and
//! payload identity) is what is asserted, so the test stays
//! stable on shared runners.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FIXTURE: &str = include_str!("../../../compat/fixtures/minimal-project/backlog/config.yml");
const CORPUS_TASKS: usize = 200;

fn fixture_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-api-tasks-concurrency-{}-{}",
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

fn seed(root: &Path) {
    let tasks = root.join("backlog/tasks");
    for i in 1..=CORPUS_TASKS {
        let deps = if i > 1 {
            format!("[TASK-{}]", i - 1)
        } else {
            "[]".to_string()
        };
        std::fs::write(
            tasks.join(format!("task-{i} - Task {i}.md")),
            format!(
                "---\nid: TASK-{i}\ntitle: Task {i}\nstatus: To Do\nassignee: []\n\
                 created_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\n\
                 labels: []\ndependencies: {deps}\n---\n\n## Description\n\nBody.\n"
            ),
        )
        .expect("seed record");
    }
}

async fn start_server(state: LocalApiState) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router(state)).await;
    });
    address
}

/// One real HTTP/1.1 GET over a TCP socket; returns (status, body, elapsed).
async fn get(address: SocketAddr, path: &str) -> (u16, String, Duration) {
    let started = Instant::now();
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect");
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .expect("write request");
    let mut raw = String::new();
    stream
        .read_to_string(&mut raw)
        .await
        .expect("read response");
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, body.to_string(), started.elapsed())
}

fn state_for(root: &Path) -> LocalApiState {
    let project = ProjectContext::open(root).expect("project");
    LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// Twenty small detail reads complete, with their payloads intact,
/// while twenty large list reads are active at the same time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn small_reads_complete_under_large_list_load() {
    let root = fixture_root();
    seed(&root);
    let address = start_server(state_for(&root)).await;
    // Warm the corpus caches before timing the contended round.
    let (status, _, _) = get(address, "/api/tasks").await;
    assert_eq!(status, 200);

    let mut set = tokio::task::JoinSet::new();
    for _ in 0..20 {
        set.spawn(async move { get(address, "/api/tasks").await });
    }
    let mut detail_handles = Vec::new();
    for i in 0..20 {
        let id = 1 + (i * 37) % CORPUS_TASKS;
        detail_handles.push(tokio::spawn(async move {
            let (status, body, elapsed) = get(address, &format!("/api/tasks/TASK-{id}")).await;
            (id, status, body, elapsed)
        }));
    }

    let mut latencies = Vec::new();
    for handle in detail_handles {
        let (id, status, body, elapsed) = tokio::time::timeout(Duration::from_secs(30), handle)
            .await
            .expect("small read completes under load")
            .expect("small read task");
        assert_eq!(status, 200, "detail TASK-{id} status");
        let value: Value = serde_json::from_str(&body).expect("detail JSON");
        assert_eq!(
            value.get("id").and_then(Value::as_str),
            Some(format!("TASK-{id}").as_str()),
            "detail TASK-{id} payload identity"
        );
        latencies.push(elapsed);
    }
    eprintln!(
        "small-read latencies under 20 large lists (ms): {:?}",
        latencies
            .iter()
            .map(|elapsed| elapsed.as_millis())
            .collect::<Vec<_>>()
    );

    let mut listed = 0;
    while let Some(outcome) = set.join_next().await {
        let (status, body, _) = outcome.expect("large read task");
        assert_eq!(status, 200);
        let value: Value = serde_json::from_str(&body).expect("list JSON");
        assert_eq!(
            value.as_array().expect("list is an array").len(),
            CORPUS_TASKS,
            "large list returns the full corpus, unfiltered"
        );
        listed += 1;
    }
    assert_eq!(listed, 20);
}

/// List reads aborted mid-flight by the client do not wedge the
/// server or leak the read budget: the next reads are served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_list_reads_do_not_wedge_the_server() {
    let root = fixture_root();
    seed(&root);
    let address = start_server(state_for(&root)).await;
    let (status, _, _) = get(address, "/api/tasks").await;
    assert_eq!(status, 200);

    for round in 0..5 {
        let mut aborted = Vec::new();
        for _ in 0..10 {
            let mut stream = tokio::net::TcpStream::connect(address)
                .await
                .expect("connect");
            stream
                .write_all(
                    b"GET /api/tasks HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                )
                .await
                .expect("write request");
            aborted.push(stream);
        }
        // Abort every in-flight list read at once, as a lost client would.
        drop(aborted);

        let (status, body, elapsed) =
            tokio::time::timeout(Duration::from_secs(10), get(address, "/api/tasks/TASK-42"))
                .await
                .unwrap_or_else(|_| panic!("server wedged after cancellation round {round}"));
        assert_eq!(status, 200, "recovery read status, round {round}");
        let value: Value = serde_json::from_str(&body).expect("detail JSON");
        assert_eq!(value.get("id").and_then(Value::as_str), Some("TASK-42"));
        eprintln!(
            "recovery read after cancellation round {round}: {} ms",
            elapsed.as_millis()
        );
    }
}
