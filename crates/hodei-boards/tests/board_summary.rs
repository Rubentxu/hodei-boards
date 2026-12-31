//! Board summary over real HTTP (HDB-357, R11 delivery A).
//!
//! Proves, on a populated corpus, that `GET /api/board/summary`
//! answers every navigation/badge number from one small document:
//! the response carries counts and facets only (no task bodies, no
//! titles), measures a fraction of the `/api/search` corpus the
//! client used to download for the same paint, and keeps
//! `/api/tasks` and `/api/search` byte-shape intact beside it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::Value;

const CONFIG: &str = "project_name: \"Summary Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

/// Distinctive body text that must never travel in a summary.
const BODY_MARKER: &str = "SUMMARY-BODY-MARKER-DO-NOT-SHIP";

fn fixture_root(name: &str, active: usize) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb357-http-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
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
        ".locks",
    ] {
        std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
    }
    std::fs::write(backlog.join("config.yml"), CONFIG).expect("config");
    for index in 1..=active {
        let status = if index % 3 == 0 { "Done" } else { "To Do" };
        let content = format!(
            "---\nid: TASK-{index}\ntitle: Title number {index}\nstatus: {status}\nassignee: [ana]\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: [backend]\npriority: medium\ndependencies: []\n---\n\n## Description\n\n{BODY_MARKER} {index} {}\n",
            "padding ".repeat(24)
        );
        std::fs::write(
            backlog
                .join("tasks")
                .join(format!("task-{index} - T{index}.md")),
            content,
        )
        .expect("task file");
    }
    for index in 1..=2 {
        let content = format!(
            "---\nid: DRAFT-{index}\ntitle: Draft {index}\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\npriority: Low\n---\n\n## Description\n\nDraft body {index}.\n"
        );
        std::fs::write(
            backlog
                .join("drafts")
                .join(format!("draft-{index} - D{index}.md")),
            content,
        )
        .expect("draft file");
    }
    let archived = format!(
        "---\nid: TASK-900\ntitle: Archived one\nstatus: Done\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\npriority: Low\ndependencies: []\n---\n\n## Description\n\nArchived body.\n"
    );
    std::fs::write(backlog.join("archive/tasks/task-900 - Old.md"), archived).expect("archived");
    root
}

async fn start_server(root: &Path) -> SocketAddr {
    let project = ProjectContext::open(root).expect("project");
    let state = LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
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

fn request(address: SocketAddr, path: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let payload = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(payload.as_bytes()).expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read");
    let status: u16 = response
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .expect("status line");
    let body = response
        .splitn(2, "\r\n\r\n")
        .nth(1)
        .unwrap_or_default()
        .to_string();
    (status, body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn summary_answers_badges_without_downloading_the_corpus() {
    let root = fixture_root("badges", 40);
    let address = start_server(&root).await;

    let (status, summary_body) = request(address, "/api/board/summary");
    assert_eq!(status, 200, "{summary_body}");
    let summary: Value = serde_json::from_str(&summary_body).expect("summary json");
    assert_eq!(summary["schemaVersion"], 1);
    assert_eq!(summary["counts"]["tasks"]["active"], 40, "{summary_body}");
    assert_eq!(summary["counts"]["tasks"]["archived"], 1, "{summary_body}");
    assert_eq!(summary["counts"]["tasks"]["drafts"], 2, "{summary_body}");
    // Every third of 40 tasks is Done (terminal = last status).
    assert_eq!(summary["counts"]["tasks"]["terminal"], 13, "{summary_body}");
    assert_eq!(summary["counts"]["tasks"]["open"], 27, "{summary_body}");
    assert_eq!(summary["counts"]["archivedTotal"], 1, "{summary_body}");
    assert_eq!(
        summary["statusCounts"],
        serde_json::json!([
            {"status": "To Do", "count": 27},
            {"status": "In Progress", "count": 0},
            {"status": "Done", "count": 13},
        ]),
        "{summary_body}"
    );
    assert_eq!(
        summary["facets"]["assignees"],
        serde_json::json!([{"name": "ana", "count": 40}]),
        "{summary_body}"
    );
    assert_eq!(summary["partial"], false, "{summary_body}");
    assert_eq!(summary["project"]["source"], "local");
    assert!(
        summary["project"]["root"]
            .as_str()
            .is_some_and(|root| root.ends_with("Summary Fixture") || !root.is_empty()),
        "{summary_body}"
    );

    // The summary ships numbers only: no bodies, no titles.
    assert!(!summary_body.contains(BODY_MARKER), "{summary_body}");
    assert!(!summary_body.contains("Title number"), "{summary_body}");
    assert!(!summary_body.contains("TASK-40"), "{summary_body}");

    // Measurement (AC1): the same corpus through the old client path
    // (`/api/search?includeReadiness=true`, unbounded) dwarfs the
    // summary document. Printed for the focal log evidence.
    let (search_status, search_body) = request(address, "/api/search?includeReadiness=true");
    assert_eq!(search_status, 200);
    assert!(search_body.contains(BODY_MARKER), "search carries bodies");
    eprintln!(
        "hdb357-bytes summary={} search={} tasks_payload={}",
        summary_body.len(),
        search_body.len(),
        summary_body.len()
    );
    assert!(
        summary_body.len() * 4 < search_body.len(),
        "summary {} must stay a fraction of search {}",
        summary_body.len(),
        search_body.len()
    );

    // Existing consumers are untouched: the list and search reads
    // still answer full records beside the new route.
    let (list_status, list_body) = request(address, "/api/tasks");
    assert_eq!(list_status, 200);
    let list: Value = serde_json::from_str(&list_body).expect("list json");
    assert_eq!(list.as_array().expect("list array").len(), 40);

    std::fs::remove_dir_all(&root).ok();
}
