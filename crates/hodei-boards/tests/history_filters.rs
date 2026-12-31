//! Combined history filters over real HTTP (HDB-361, R11 delivery E).
//!
//! Proves, on a populated corpus, that `GET /api/history/tasks`
//! combines text/ID, assignee, tag, milestone, scope and date
//! filters; that date-only bounds expand into natural days of the
//! requested fixed zone (a stamp near midnight changes day with
//! the offset) as a semi-open interval; that cursors issued under
//! one filter combination never paginate another (400) while an
//! equivalently spelled range shares the fingerprint; and that
//! restoring an archived task from the archive surface removes it
//! from the archived history scope, returns it to the completed
//! scope dated by its completion stamp, decrements the summary
//! archived counter, and never duplicates it in `scope=all`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::Value;

const CONFIG: &str = "project_name: \"History Fixture\"\ndefault_status: \"Todo\"\nstatuses: [\"Todo\", \"Doing\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

const BODY_MARKER: &str = "HISTORY-BODY-MARKER-DO-NOT-SHIP";

struct Spec {
    index: u32,
    title: &'static str,
    assignee: &'static str,
    labels: &'static str,
    milestone: Option<&'static str>,
    extra: &'static str,
}

fn write_task(root: &Path, archived: bool, spec: &Spec) {
    let dir = if archived {
        root.join("backlog/archive/tasks")
    } else {
        root.join("backlog/tasks")
    };
    let milestone = spec
        .milestone
        .map(|value| format!("milestone: {value}\n"))
        .unwrap_or_default();
    let content = format!(
        "---\nid: TASK-{}\ntitle: {}\nstatus: Done\nassignee: [{}]\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: [{}]\ndependencies: []\npriority: medium\n{milestone}{}---\n\n## Description\n\n{BODY_MARKER} {}\n",
        spec.index,
        spec.title,
        spec.assignee,
        spec.labels,
        spec.extra,
        spec.title,
    );
    std::fs::create_dir_all(&dir).expect("task dir");
    std::fs::write(
        dir.join(format!("task-{} - {}.md", spec.index, spec.title)),
        content,
    )
    .expect("task file");
}

fn fixture_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb361-http-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let backlog = root.join("backlog");
    for dir in ["tasks", "drafts", "archive/tasks", ".locks"] {
        std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
    }
    std::fs::write(backlog.join("config.yml"), CONFIG).expect("config");
    // TASK-1: stamped 23:30Z on Jan 31 — Feb 1 in any zone east of UTC.
    write_task(
        &root,
        false,
        &Spec {
            index: 1,
            title: "Alpha fix",
            assignee: "ana",
            labels: "backend",
            milestone: Some("launch"),
            extra: "completed_at: '2026-01-31T23:30:00Z'\ncompleted_at_origin: shared-write\n",
        },
    );
    write_task(
        &root,
        false,
        &Spec {
            index: 2,
            title: "Beta fix",
            assignee: "bob",
            labels: "frontend",
            milestone: Some("Launch"),
            extra: "completed_at: '2026-02-01T00:30:00Z'\ncompleted_at_origin: shared-write\n",
        },
    );
    write_task(
        &root,
        false,
        &Spec {
            index: 3,
            title: "Gamma alpha",
            assignee: "ana",
            labels: "backend",
            milestone: None,
            extra: "completed_at: '2026-01-15T10:00:00Z'\ncompleted_at_origin: shared-write\n",
        },
    );
    // TASK-4: terminal but unstamped — Unknown by contract.
    write_task(
        &root,
        false,
        &Spec {
            index: 4,
            title: "Delta hidden",
            assignee: "ana",
            labels: "backend",
            milestone: Some("launch"),
            extra: "",
        },
    );
    write_task(
        &root,
        true,
        &Spec {
            index: 5,
            title: "Epsilon alpha",
            assignee: "ana",
            labels: "ops",
            milestone: Some("launch"),
            extra: "completed_at: '2026-01-20T09:00:00Z'\ncompleted_at_origin: shared-write\narchived_at: '2026-01-31T23:45:00Z'\narchived_at_origin: shared-write\n",
        },
    );
    // TASK-6: legacy archived with completion stamp only — Unknown.
    write_task(
        &root,
        true,
        &Spec {
            index: 6,
            title: "Zeta legacy",
            assignee: "bob",
            labels: "frontend",
            milestone: None,
            extra: "completed_at: '2026-02-01T00:00:00Z'\ncompleted_at_origin: shared-write\n",
        },
    );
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

fn raw_request(address: SocketAddr, method: &str, path: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let payload = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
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

fn get(address: SocketAddr, path: &str) -> (u16, Value, String) {
    let (status, body) = raw_request(address, "GET", path);
    let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    (status, value, body)
}

fn history_ids(address: SocketAddr, query: &str) -> Vec<String> {
    let (status, value, body) = get(address, &format!("/api/history/tasks?{query}"));
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(BODY_MARKER), "card pages never ship bodies");
    value["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["taskRef"]["id"].as_str().expect("id").to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn combined_filters_and_zone_expand_natural_days() {
    let root = fixture_root("combined");
    let address = start_server(&root).await;

    // All filters at once: only TASK-1 satisfies q + assignee +
    // tag + milestone (case and the leading `@` normalized away).
    let ids = history_ids(
        address,
        "scope=all&q=alpha&assignee=@ANA&tag=Backend&milestone=LAUNCH",
    );
    assert_eq!(ids, vec!["TASK-1".to_string()]);

    // The retained milestone scalar rides the card.
    let (status, value, body) =
        get(address, "/api/history/tasks?scope=completed&milestone=launch");
    assert_eq!(status, 200, "{body}");
    let items = value["items"].as_array().expect("items");
    assert_eq!(
        items
            .iter()
            .map(|item| item["taskRef"]["id"].as_str().expect("id"))
            .collect::<Vec<_>>(),
        vec!["TASK-2", "TASK-1", "TASK-4"],
        "milestone match is case-insensitive; Unknown sorts last"
    );
    assert_eq!(items[0]["milestone"], Value::String("Launch".to_string()));

    // Zone change moves the Jan-31-evening UTC stamps into Feb 1:
    // at UTC+2 the Feb-1 day admits TASK-1, TASK-2 and the archived
    // TASK-5 (23:45Z = 01:45 local); at UTC only TASK-2.
    let east = history_ids(
        address,
        "scope=all&from=2026-02-01&until=2026-02-01&tzOffsetMinutes=120",
    );
    assert_eq!(east.len(), 3, "{east:?}");
    assert!(east.contains(&"TASK-1".to_string()), "{east:?}");
    assert!(east.contains(&"TASK-5".to_string()), "{east:?}");
    let west = history_ids(
        address,
        "scope=all&from=2026-02-01&until=2026-02-01&tzOffsetMinutes=0",
    );
    assert_eq!(west, vec!["TASK-2".to_string()]);
    // The omitted offset is the server's UTC.
    let defaulted =
        history_ids(address, "scope=all&from=2026-02-01&until=2026-02-01");
    assert_eq!(defaulted, west);

    // Unknown-only universe: the unstamped completion and the
    // legacy archived task, in identity order.
    let unknown = history_ids(address, "scope=all&unknownDate=1");
    assert_eq!(unknown, vec!["TASK-4".to_string(), "TASK-6".to_string()]);

    // Malformed or contradictory selectors are 400, never silent.
    for path in [
        "/api/history/tasks?tzOffsetMinutes=841",
        "/api/history/tasks?tzOffsetMinutes=-841",
        "/api/history/tasks?tzOffsetMinutes=abc",
        "/api/history/tasks?unknownDate=si",
        "/api/history/tasks?unknownDate=1&from=2026-01-01",
        "/api/history/tasks?unknownDate=1&until=2026-01-31",
    ] {
        let (status, _, body) = get(address, path);
        assert_eq!(status, 400, "{path}: {body}");
    }
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_filter_cursors_are_foreign_and_respelled_ranges_share() {
    let root = fixture_root("cursors");
    let address = start_server(&root).await;

    let (status, value, body) = get(address, "/api/history/tasks?scope=all&q=alpha&limit=1");
    assert_eq!(status, 200, "{body}");
    let cursor = value["nextCursor"].as_str().expect("cursor").to_string();
    for foreign in [
        format!("/api/history/tasks?scope=all&q=beta&limit=1&after={cursor}"),
        format!("/api/history/tasks?scope=all&q=alpha&assignee=ana&limit=1&after={cursor}"),
        format!("/api/history/tasks?scope=all&q=alpha&tag=backend&limit=1&after={cursor}"),
        format!("/api/history/tasks?scope=all&q=alpha&milestone=launch&limit=1&after={cursor}"),
        format!("/api/history/tasks?scope=completed&q=alpha&limit=1&after={cursor}"),
        format!("/api/history/tasks?scope=all&q=alpha&unknownDate=1&limit=1&after={cursor}"),
    ] {
        let (status, _, body) = get(address, &foreign);
        assert_eq!(status, 400, "{foreign}: {body}");
    }
    let (status, _, body) = get(
        address,
        &format!("/api/history/tasks?scope=all&q=alpha&limit=1&after={cursor}"),
    );
    assert_eq!(status, 200, "{body}");

    // Resolved-range fingerprint: date bounds at offset 0 and the
    // equivalent instant spellings share a cursor; the same dates
    // in another zone resolve elsewhere and are foreign.
    let (status, value, body) = get(
        address,
        "/api/history/tasks?scope=all&from=2026-01-01&until=2026-01-31&limit=1",
    );
    assert_eq!(status, 200, "{body}");
    let cursor = value["nextCursor"].as_str().expect("cursor").to_string();
    let (status, _, body) = get(
        address,
        &format!(
            "/api/history/tasks?scope=all&from=2026-01-01T00:00:00Z&until=2026-01-31T23:59:59.999999Z&limit=1&after={cursor}"
        ),
    );
    assert_eq!(status, 200, "respelled range: {body}");
    let (status, _, body) = get(
        address,
        &format!(
            "/api/history/tasks?scope=all&from=2026-01-01&until=2026-01-31&tzOffsetMinutes=120&limit=1&after={cursor}"
        ),
    );
    assert_eq!(status, 400, "zoned dates are another range: {body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restore_updates_history_and_summary_without_duplicates() {
    let root = fixture_root("restore");
    let address = start_server(&root).await;

    let (status, summary, body) = get(address, "/api/board/summary");
    assert_eq!(status, 200, "{body}");
    assert_eq!(summary["counts"]["archivedTotal"], 2, "{summary}");
    let archived = history_ids(address, "scope=archived");
    assert_eq!(archived.iter().filter(|id| *id == "TASK-5").count(), 1);
    let all_before = history_ids(address, "scope=all");
    assert_eq!(all_before.iter().filter(|id| *id == "TASK-5").count(), 1);

    let (status, body) = raw_request(address, "POST", "/api/tasks/TASK-5/restore");
    assert_eq!(status, 200, "{body}");

    // Gone from the archived scope; back in the completed scope
    // dated by its completion stamp; exactly once in `all`.
    assert_eq!(history_ids(address, "scope=archived"), vec!["TASK-6".to_string()]);
    let completed = history_ids(address, "scope=completed");
    assert!(completed.contains(&"TASK-5".to_string()), "{completed:?}");
    let all_after = history_ids(address, "scope=all");
    assert_eq!(all_after.iter().filter(|id| *id == "TASK-5").count(), 1);
    assert_eq!(all_after.len(), all_before.len());

    let (status, summary, body) = get(address, "/api/board/summary");
    assert_eq!(status, 200, "{body}");
    assert_eq!(summary["counts"]["archivedTotal"], 1, "{summary}");
    std::fs::remove_dir_all(&root).ok();
}
