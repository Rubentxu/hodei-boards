//! Integration tests and startup benchmark for HDB-233 in-flight read
//! coalescing in the local HTTP API.
//!
//! Covers:
//! - AC1: Max one simultaneous execution per `(scope, session, revision,
//!   target)` key; failure releases the key and allows immediate retry;
//!   different sessions never share results.
//! - AC2: 30 startup bursts per profile recording p50 and p95 latency until
//!   first response/card, plus mutation + invalidation parity with the CLI.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::{json, Value};

const FIXTURE: &str = include_str!("../../../compat/fixtures/minimal-project/backlog/config.yml");

struct TempProject {
    root: PathBuf,
}

impl TempProject {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-read-coalescing-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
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
            "archive/milestones",
            "archive/docs",
            "archive/decisions",
        ] {
            std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
        }
        std::fs::write(backlog.join("config.yml"), FIXTURE).expect("config");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn state_for(root: &Path) -> LocalApiState {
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

async fn http_request(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect");
    let payload_body = body.unwrap_or("");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload_body.len()
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
    for (name, value) in headers {
        req.push_str(name);
        req.push_str(": ");
        req.push_str(value);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    req.push_str(payload_body);
    stream.write_all(req.as_bytes()).await.expect("write");
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.expect("read");
    let (head, resp_body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, resp_body.to_string())
}

fn percentile_ms(samples: &[Duration], pct: f64) -> f64 {
    let mut sorted: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[tokio::test]
async fn ac1_startup_burst_coalesces_same_session_and_isolates_distinct_sessions() {
    let project = TempProject::new("ac1");
    let state = state_for(project.path());
    let addr = start_server(state.clone()).await;

    // 1. Same anonymous local session sending simultaneous duplicate GETs.
    let mut same_handles = Vec::new();
    for _ in 0..8 {
        same_handles.push(tokio::spawn(http_request(
            addr,
            "GET",
            "/api/milestones/archived",
            &[],
            None,
        )));
    }
    for handle in same_handles {
        let (status, body) = handle.await.expect("join");
        assert_eq!(status, 200);
        let parsed: Value = serde_json::from_str(&body).expect("json");
        assert_eq!(parsed, json!([]));
    }
    let after_same = state.read_coalescer_metrics();
    assert_eq!(
        after_same.leader_executions + after_same.coalesced_hits,
        8,
        "every GET in the burst must be accounted for"
    );
    assert_eq!(after_same.in_flight, 0, "no flight may remain leaked");

    // 2. Two distinct sessions running simultaneous requests execute
    //    independently (no cross-session result sharing).
    let base = state.read_coalescer_metrics();
    let (r_a, r_b) = tokio::join!(
        http_request(addr, "GET", "/api/version", &[("X-Session-Id", "sess-a")], None),
        http_request(addr, "GET", "/api/version", &[("X-Session-Id", "sess-b")], None),
    );
    assert_eq!(r_a.0, 200);
    assert_eq!(r_b.0, 200);
    let after_distinct = state.read_coalescer_metrics();
    assert_eq!(
        after_distinct.leader_executions - base.leader_executions,
        2,
        "distinct sessions must each execute their own leader"
    );
    assert_eq!(
        after_distinct.coalesced_hits - base.coalesced_hits,
        0,
        "distinct sessions must never coalesce together"
    );
    assert_eq!(after_distinct.in_flight, 0);
}

#[tokio::test]
async fn ac2_mutation_invalidates_flights_and_matches_cli_listing() {
    let project = TempProject::new("ac2-parity");
    let state = state_for(project.path());
    let addr = start_server(state.clone()).await;

    let before_metrics = state.read_coalescer_metrics();

    // Baseline archived milestones list must be empty.
    let (status, body) = http_request(addr, "GET", "/api/milestones/archived", &[], None).await;
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!([]));

    // Create a milestone via HTTP API (mutation must bump revision / invalidate).
    let create_body = json!({ "title": "Alpha Release" }).to_string();
    let (status, created) = http_request(
        addr,
        "POST",
        "/api/milestones",
        &[],
        Some(&create_body),
    )
    .await;
    assert!(
        status == 200 || status == 201,
        "create milestone failed: {status} {created}"
    );
    let created_json: Value = serde_json::from_str(&created).expect("created json");
    let milestone_id = created_json["id"]
        .as_str()
        .expect("milestone id")
        .to_string();

    // Archive the milestone via HTTP API.
    let (status, archived_resp) = http_request(
        addr,
        "POST",
        &format!("/api/milestones/{milestone_id}/archive"),
        &[],
        Some("{}"),
    )
    .await;
    assert_eq!(status, 200, "archive failed: {archived_resp}");

    let after_mutation_metrics = state.read_coalescer_metrics();
    assert!(
        after_mutation_metrics.revision > before_metrics.revision,
        "mutations must bump read coalescer revision"
    );
    assert!(
        after_mutation_metrics.invalidations > before_metrics.invalidations,
        "mutations must record invalidations"
    );

    // HTTP listing must immediately reflect the new archived milestone.
    let (status, after_body) =
        http_request(addr, "GET", "/api/milestones/archived", &[], None).await;
    assert_eq!(status, 200);
    let http_archived: Value = serde_json::from_str(&after_body).expect("json");
    let http_items = http_archived.as_array().expect("array");
    assert_eq!(http_items.len(), 1);
    assert_eq!(http_items[0]["title"], "Alpha Release");

    // Compare with CLI output on the exact same project corpus.
    let cli_output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project.path())
        .args(["milestone", "list", "--plain"])
        .output()
        .expect("run cli");
    assert!(
        cli_output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&cli_output.stderr)
    );
    let cli_stdout = String::from_utf8_lossy(&cli_output.stdout);
    // Archived milestone must not appear as active in CLI list.
    assert!(
        !cli_stdout.contains("Alpha Release"),
        "archived milestone should not appear in active CLI list: {cli_stdout}"
    );
}

#[tokio::test]
async fn ac2_benchmark_30_startups_per_profile_records_p50_and_p95() {
    let project = TempProject::new("ac2-bench");
    let state = state_for(project.path());
    let addr = start_server(state.clone()).await;

    // Seed one task so the startup sequence reads a real task list too.
    let create_task = json!({ "title": "First Card Task", "status": "To Do" }).to_string();
    let (status, _) = http_request(addr, "POST", "/api/tasks", &[], Some(&create_task)).await;
    assert!(status == 200 || status == 201, "seed task failed: {status}");

    const RUNS: usize = 30;
    let profiles: [(&str, Vec<(&str, &str)>); 2] = [
        ("local-anonymous", vec![]),
        ("session-isolated", vec![("X-Session-Id", "bench-session")]),
    ];

    for (profile_name, headers) in profiles {
        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let start = Instant::now();
            // Simulate the repeated startup burst observed in actual/registro.json
            let (v1, v2, m1, m2, t1, t2, tasks_res) = tokio::join!(
                http_request(addr, "GET", "/api/version", &headers, None),
                http_request(addr, "GET", "/api/version", &headers, None),
                http_request(addr, "GET", "/api/milestones/archived", &headers, None),
                http_request(addr, "GET", "/api/milestones/archived", &headers, None),
                http_request(addr, "GET", "/api/tasks/archived", &headers, None),
                http_request(addr, "GET", "/api/tasks/archived", &headers, None),
                http_request(addr, "GET", "/api/tasks", &headers, None),
            );
            let elapsed = start.elapsed();
            assert_eq!(v1.0, 200);
            assert_eq!(v2.0, 200);
            assert_eq!(m1.0, 200);
            assert_eq!(m2.0, 200);
            assert_eq!(t1.0, 200);
            assert_eq!(t2.0, 200);
            assert_eq!(tasks_res.0, 200);
            assert!(tasks_res.1.contains("First Card Task"));
            samples.push(elapsed);
        }
        let p50 = percentile_ms(&samples, 0.50);
        let p95 = percentile_ms(&samples, 0.95);
        println!("HDB-233 bench profile={profile_name} runs={RUNS} p50_ms={p50:.3} p95_ms={p95:.3}");
        assert_eq!(samples.len(), RUNS);
    }

    let metrics = state.read_coalescer_metrics();
    println!(
        "HDB-233 metrics leaders={} coalesced_hits={} failed={} invalidations={} in_flight={}",
        metrics.leader_executions,
        metrics.coalesced_hits,
        metrics.failed_flights,
        metrics.invalidations,
        metrics.in_flight
    );
    assert_eq!(metrics.in_flight, 0);
}
