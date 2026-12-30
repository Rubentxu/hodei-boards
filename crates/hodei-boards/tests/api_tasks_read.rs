//! Durable GET matrix of the task-reading family (HDB-135).
//!
//! The same battery runs against the pre-extraction handlers and the
//! extracted `routes_tasks` handlers: routes, status codes, headers,
//! filters, the (absent) pagination contract of `GET /api/tasks`,
//! visibility through the host guard, absence answers, and content
//! after a service restart, all over a real HTTP socket.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../compat/fixtures/minimal-project/backlog/config.yml");

fn fixture_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-api-tasks-read-{}-{}",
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

/// One real HTTP/1.1 request over a TCP socket. Returns status,
/// content-type and body; `extra_headers` carries e.g. `Origin:`.
fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    host: Option<&str>,
    extra_headers: &[&str],
) -> (u16, String, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let host = host.unwrap_or("127.0.0.1");
    let mut payload = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for header in extra_headers {
        payload.push_str(header);
        payload.push_str("\r\n");
    }
    payload.push_str("\r\n");
    stream.write_all(payload.as_bytes()).expect("write");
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
    let content_type = head
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("content-type:"))
        .map(|line| line[13..].trim().to_string())
        .unwrap_or_default();
    (status, content_type, body.to_string())
}

fn seed(root: &Path) {
    let backlog = root.join("backlog");
    let write = |relative: &str, content: &str| {
        std::fs::write(backlog.join(relative), content).expect("seed record");
    };
    write(
        "tasks/task-1 - Alpha.md",
        "---\nid: TASK-1\ntitle: Alpha\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: [one]\npriority: high\ndependencies: []\n---\n\n## Description\n\nAlpha body.\n",
    );
    write(
        "tasks/task-2 - Beta.md",
        "---\nid: TASK-2\ntitle: Beta\nstatus: Done\nassignee: []\ncreated_date: '2026-01-02T00:00:00Z'\nupdated_date: '2026-01-02T00:00:00Z'\nlabels: [two]\npriority: low\ndependencies: []\n---\n\n## Description\n\nBeta body.\n",
    );
    write(
        "tasks/task-3 - Gamma.md",
        "---\nid: TASK-3\ntitle: Gamma\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-03T00:00:00Z'\nupdated_date: '2026-01-03T00:00:00Z'\nlabels: []\npriority: medium\ndependencies: []\nparent_task_id: TASK-1\n---\n\n## Description\n\nGamma body.\n",
    );
    write(
        "archive/tasks/task-9 - Old.md",
        "---\nid: TASK-9\ntitle: Old\nstatus: Done\nassignee: []\ncreated_date: '2026-01-09T00:00:00Z'\nupdated_date: '2026-01-09T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nOld body.\n",
    );
    write(
        "drafts/draft-7 - Idea.md",
        "---\nid: DRAFT-7\ntitle: Idea\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-10T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nIdea body.\n",
    );
}

fn ids(body: &str) -> Vec<String> {
    serde_json::from_str::<Value>(body)
        .expect("json body")
        .as_array()
        .expect("task array")
        .iter()
        .map(|task| task["id"].as_str().expect("task id").to_string())
        .collect()
}

/// Replaces every `lastModified` value so bodies compare across a
/// restart without depending on the file mtime rendering.
fn normalize(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, entry)| {
                    let normalized = if key == "lastModified" {
                        Value::String("<mtime>".to_string())
                    } else {
                        normalize(entry)
                    };
                    (key, normalized)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        other => other,
    }
}

/// The frozen read sequence every fresh state must reproduce, in order.
fn read_sequence(address: SocketAddr) -> Vec<(u16, String, Value)> {
    [
        "/api/tasks",
        "/api/tasks",
        "/api/tasks/TASK-1",
        "/api/tasks/TASK-1",
        "/api/tasks/archived",
        "/api/tasks/TASK-9",
        "/api/drafts",
        "/api/tasks/DRAFT-7",
        "/api/tasks/TASK-99",
    ]
    .iter()
    .map(|path| {
        let (status, content_type, body) = request(address, "GET", path, None, &[]);
        let parsed =
            serde_json::from_str::<Value>(&body).unwrap_or_else(|_| Value::String(body.clone()));
        (status, content_type, normalize(parsed))
    })
    .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn task_read_matrix_preserves_routes_codes_headers_and_filters() {
    let root = fixture_root();
    seed(&root);
    let address = start_server(state_for(&root)).await;

    // Collection: sorted active tasks, JSON content type, local source.
    let (status, content_type, body) = request(address, "GET", "/api/tasks", None, &[]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(content_type, "application/json;charset=utf-8");
    assert_eq!(ids(&body), ["TASK-1", "TASK-2", "TASK-3"], "{body}");
    let tasks = serde_json::from_str::<Value>(&body).expect("tasks json");
    assert!(tasks[0].get("source").is_some(), "{body}");

    // First status parameter wins; filters combine as before.
    let cases: [(&str, u16, &[&str]); 8] = [
        ("/api/tasks?status=Done", 200, &["TASK-2"]),
        (
            "/api/tasks?status=To%20Do&status=Done",
            200,
            &["TASK-1", "TASK-3"],
        ),
        ("/api/tasks?label=one", 200, &["TASK-1"]),
        ("/api/tasks?label=one&label=two", 200, &["TASK-1", "TASK-2"]),
        ("/api/tasks?priority=High", 200, &["TASK-1"]),
        ("/api/tasks?excludeStatus=Done", 200, &["TASK-1", "TASK-3"]),
        ("/api/tasks?assignee=alice", 200, &["TASK-1"]),
        ("/api/tasks?parent=TASK-1", 200, &["TASK-3"]),
    ];
    for (path, expected_status, expected_ids) in cases {
        let (status, content_type, body) = request(address, "GET", path, None, &[]);
        assert_eq!(status, expected_status, "{path}: {body}");
        assert_eq!(content_type, "application/json;charset=utf-8", "{path}");
        if expected_status == 200 {
            assert_eq!(ids(&body).as_slice(), expected_ids, "{path}: {body}");
        }
    }

    // Validation and absence answers.
    let (status, _, body) = request(address, "GET", "/api/tasks?priority=Bogus", None, &[]);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Invalid priority filter"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks?excludeStatus=Bogus", None, &[]);
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Invalid excludeStatus filter: Bogus"),
        "{body}"
    );
    let (status, _, body) = request(address, "GET", "/api/tasks?parent=TASK-99", None, &[]);
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("Parent task TASK-99 not found"), "{body}");

    // This route carries no cursor/limit pagination contract: the
    // parameters are ignored today, and the extraction must keep
    // that observable behavior instead of inventing paging.
    for path in [
        "/api/tasks?limit=1",
        "/api/tasks?limit=abc",
        "/api/tasks?cursor=x",
    ] {
        let (status, _, body) = request(address, "GET", path, None, &[]);
        assert_eq!(status, 200, "{path}: {body}");
        assert_eq!(ids(&body), ["TASK-1", "TASK-2", "TASK-3"], "{path}: {body}");
    }

    // crossBranch=false drops the source marker.
    let (status, _, body) = request(address, "GET", "/api/tasks?crossBranch=false", None, &[]);
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<Value>(&body).expect("tasks json");
    assert!(
        tasks
            .as_array()
            .expect("array")
            .iter()
            .all(|t| t.get("source").is_none()),
        "{body}"
    );

    // Detail by both spellings; archived and draft details resolve too.
    for path in ["/api/tasks/TASK-1", "/api/task/TASK-1"] {
        let (status, _, body) = request(address, "GET", path, None, &[]);
        assert_eq!(status, 200, "{path}: {body}");
        let task = serde_json::from_str::<Value>(&body).expect("task json");
        assert_eq!(task["id"], "TASK-1", "{body}");
        assert_eq!(task["title"], "Alpha", "{body}");
        assert_eq!(task["source"], "local", "{body}");
    }
    let (status, _, body) = request(address, "GET", "/api/tasks/TASK-9", None, &[]);
    assert_eq!(status, 200, "{body}");
    let task = serde_json::from_str::<Value>(&body).expect("task json");
    assert_eq!(task["source"], "archived", "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks/DRAFT-7", None, &[]);
    assert_eq!(status, 200, "{body}");
    let task = serde_json::from_str::<Value>(&body).expect("task json");
    assert_eq!(task["id"], "DRAFT-7", "{body}");
    assert!(task.get("source").is_none(), "{body}");

    // Archived and draft collections.
    let (status, _, body) = request(address, "GET", "/api/tasks/archived", None, &[]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(ids(&body), ["TASK-9"], "{body}");
    let (status, _, body) = request(address, "GET", "/api/drafts", None, &[]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(ids(&body), ["DRAFT-7"], "{body}");

    // Absence: JSON error shape, on detail and on the legacy spelling.
    for path in ["/api/tasks/TASK-99", "/api/task/TASK-99"] {
        let (status, content_type, body) = request(address, "GET", path, None, &[]);
        assert_eq!(status, 404, "{path}: {body}");
        assert_eq!(content_type, "application/json;charset=utf-8", "{path}");
        assert!(body.contains("Task TASK-99 not found"), "{path}: {body}");
    }

    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn task_read_visibility_and_host_guard_hold_from_a_real_client() {
    let root = fixture_root();
    seed(&root);
    let address = start_server(state_for(&root)).await;

    // An untrusted authority sees nothing: the guard answers before
    // any task handler runs, on collection and detail alike.
    for path in [
        "/api/tasks",
        "/api/tasks/TASK-1",
        "/api/tasks/archived",
        "/api/drafts",
    ] {
        let (status, content_type, body) =
            request(address, "GET", path, Some("evil.example.com"), &[]);
        assert_eq!(status, 403, "{path}: {body}");
        assert_eq!(content_type, "text/plain;charset=utf-8", "{path}");
        assert_eq!(body, "Forbidden", "{path}");
    }
    // A cross-origin Origin is refused even with a trusted Host.
    let (status, _, body) = request(
        address,
        "GET",
        "/api/tasks",
        None,
        &["Origin: http://evil.example.com"],
    );
    assert_eq!(status, 403, "{body}");
    // The matching Origin passes.
    let (status, _, body) = request(
        address,
        "GET",
        "/api/tasks",
        None,
        &["Origin: http://127.0.0.1"],
    );
    assert_eq!(status, 200, "{body}");

    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn task_read_content_is_identical_after_a_service_restart() {
    let root = fixture_root();
    seed(&root);

    let first = start_server(state_for(&root)).await;
    let before_restart = read_sequence(first);

    // A brand-new state over the same corpus (a restart) must replay
    // the exact same sequence: routes, codes, headers and content,
    // including the cold/warm metadata refresh pattern of R3-07.
    let second = start_server(state_for(&root)).await;
    let after_restart = read_sequence(second);

    assert_eq!(before_restart, after_restart);
    // The cold first list carries the cached lastModified; the
    // refresh list clears it, and the detail that follows two lists
    // is already warm for the store, so it carries none either.
    assert!(format!("{}", before_restart[0].2).contains("<mtime>"));
    assert!(!format!("{}", before_restart[1].2).contains("<mtime>"));
    assert!(!format!("{}", before_restart[2].2).contains("<mtime>"));
    assert!(!format!("{}", before_restart[3].2).contains("<mtime>"));

    std::fs::remove_dir_all(&root).ok();
}

/// HDB-336 AC1: the list payload carries the claim dimension of
/// every task under the eligibility field names and null
/// semantics, read through the same eligibility source as
/// `GET /api/tasks/{id}/eligibility` — a live reservation reports
/// the same holder, generation and lease there and in the list, a
/// task without a record reports `free` with declared nulls (no
/// invented holder), and an expired reservation keeps its
/// generation with `claimState: expired` in both reads.
#[tokio::test(flavor = "multi_thread")]
async fn task_list_claim_matches_eligibility_for_reserved_free_and_expired() {
    let root = fixture_root();
    seed(&root);

    let project = ProjectContext::open(&root).expect("project");
    let tasks = hodei_boards_backlog::task::load_tasks(&project).expect("tasks");
    let task = |id: &str| {
        tasks
            .iter()
            .find(|candidate| candidate.id == id)
            .expect("seeded task")
            .clone()
    };
    let now = hodei_boards::task_claims::claim_now();
    let live = hodei_boards::task_claims::claim_task(&project, &task("TASK-1"), "Ada", 3_600, now)
        .expect("live claim");
    // Already expired at read time, without sleeping the lease.
    let expired =
        hodei_boards::task_claims::claim_task(&project, &task("TASK-3"), "Ada", 1, now - 60)
            .expect("expired claim");
    drop(project);

    let address = start_server(state_for(&root)).await;
    let (status, _, body) = request(address, "GET", "/api/tasks", None, &[]);
    assert_eq!(status, 200, "{body}");
    let listed: Value = serde_json::from_str(&body).expect("list json");
    let listed = listed.as_array().expect("task array");
    let by_id = |id: &str| {
        listed
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap_or_else(|| panic!("{id} in list: {listed:?}"))
            .clone()
    };
    let claim_fields = |value: &Value| {
        (
            value["claimState"].clone(),
            value["claimHolderSubject"].clone(),
            value["claimGeneration"].clone(),
            value["leaseExpiresAtUnix"].clone(),
        )
    };

    let live_listed = by_id("TASK-1");
    assert_eq!(live_listed["claimState"], "held-by-other", "{live_listed}");
    assert_eq!(live_listed["claimHolderSubject"], "Ada", "{live_listed}");
    assert_eq!(live_listed["claimGeneration"], live.generation, "{live_listed}");
    assert_eq!(
        live_listed["leaseExpiresAtUnix"], live.lease_expires_at_unix,
        "{live_listed}"
    );
    let (status, _, body) = request(address, "GET", "/api/tasks/TASK-1/eligibility", None, &[]);
    assert_eq!(status, 200, "{body}");
    let eligibility: Value = serde_json::from_str(&body).expect("eligibility json");
    assert_eq!(claim_fields(&live_listed), claim_fields(&eligibility));

    let free_listed = by_id("TASK-2");
    assert_eq!(free_listed["claimState"], "free", "{free_listed}");
    for field in ["claimHolderSubject", "claimGeneration", "leaseExpiresAtUnix"] {
        assert_eq!(free_listed[field], Value::Null, "{field}: {free_listed}");
        assert!(free_listed.get(field).is_some(), "{field} declared: {free_listed}");
    }

    let expired_listed = by_id("TASK-3");
    assert_eq!(expired_listed["claimState"], "expired", "{expired_listed}");
    assert_eq!(expired_listed["claimHolderSubject"], "Ada", "{expired_listed}");
    assert_eq!(
        expired_listed["claimGeneration"], expired.generation,
        "{expired_listed}"
    );
    let (status, _, body) = request(address, "GET", "/api/tasks/TASK-3/eligibility", None, &[]);
    assert_eq!(status, 200, "{body}");
    let eligibility: Value = serde_json::from_str(&body).expect("eligibility json");
    assert_eq!(claim_fields(&expired_listed), claim_fields(&eligibility));

    // The web board and list tiles read their tasks from the search
    // payload, so its task values carry the same claim fields.
    let (status, _, body) = request(
        address,
        "GET",
        "/api/search?includeReadiness=true",
        None,
        &[],
    );
    assert_eq!(status, 200, "{body}");
    let results: Value = serde_json::from_str(&body).expect("search json");
    let searched = results
        .as_array()
        .expect("search array")
        .iter()
        .filter(|entry| entry["type"] == "task")
        .map(|entry| entry["task"].clone())
        .find(|task| task["id"] == "TASK-1")
        .expect("TASK-1 in search results");
    assert_eq!(claim_fields(&searched), claim_fields(&live_listed), "{searched}");

    std::fs::remove_dir_all(&root).ok();
}
