//! Stable cursor pages over real HTTP (HDB-359, R11 delivery C).
//!
//! Proves, on a populated corpus, that `GET /api/board/cards` and
//! `GET /api/history/tasks` walk every row exactly once under tied
//! ordinals and tied stamps, that `totalVisible` does not depend on
//! the page downloaded, that foreign cursors are 400 and vanished
//! anchors are 409, that a moved revision re-anchors by identity,
//! and that `/api/tasks` keeps answering full records beside the
//! new light routes.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::Value;

const CONFIG: &str = "project_name: \"Cards Fixture\"\ndefault_status: \"Todo\"\nstatuses: [\"Todo\", \"Doing\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

const BODY_MARKER: &str = "CARD-BODY-MARKER-DO-NOT-SHIP";

fn write_task(root: &Path, archived: bool, index: u32, title: &str, status: &str, extra: &str) {
    let dir = if archived {
        root.join("backlog/archive/tasks")
    } else {
        root.join("backlog/tasks")
    };
    let content = format!(
        "---\nid: TASK-{index}\ntitle: {title}\nstatus: {status}\nassignee: [ana]\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: [backend]\ndependencies: []\npriority: medium\n{extra}---\n\n## Description\n\n{BODY_MARKER} {title} {}\n\n## Acceptance Criteria\n\n- [x] first\n- [ ] second\n",
        "padding ".repeat(16)
    );
    std::fs::write(dir.join(format!("task-{index} - {title}.md")), content).expect("task file");
}

fn fixture_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb359-http-{name}-{}-{}",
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
    for index in 1..=12u32 {
        write_task(
            &root,
            false,
            index,
            &format!("Todo {index}"),
            "Todo",
            &format!("ordinal: 5\n"),
        );
    }
    write_task(&root, false, 13, "Todo first", "Todo", "ordinal: 1\n");
    write_task(&root, false, 14, "Todo last", "Todo", "");
    for index in 15..=17u32 {
        write_task(
            &root,
            false,
            index,
            &format!("Done {index}"),
            "Done",
            "completed_at: '2026-03-01T10:00:00Z'\ncompleted_at_origin: shared-write\n",
        );
    }
    write_task(
        &root,
        true,
        20,
        "Archived tied",
        "Done",
        "archived_at: '2026-03-01T10:00:00Z'\narchived_at_origin: shared-write\n",
    );
    // Legacy archived: completion stamp only, so Unknown by contract.
    write_task(
        &root,
        true,
        21,
        "Archived legacy",
        "Done",
        "completed_at: '2026-02-01T00:00:00Z'\ncompleted_at_origin: shared-write\n",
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

fn page(
    address: SocketAddr,
    base: &str,
    limit: usize,
    after: Option<&str>,
) -> (u16, Value, String) {
    let mut path = format!("{base}&limit={limit}");
    if let Some(after) = after {
        path.push_str(&format!("&after={after}"));
    }
    let (status, body) = request(address, &path);
    let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    (status, value, body)
}

fn walk(address: SocketAddr, base: &str, limit: usize) -> Vec<Value> {
    let mut pages = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let (status, value, body) = page(address, base, limit, after.as_deref());
        assert_eq!(status, 200, "{body}");
        after = value["nextCursor"].as_str().map(str::to_string);
        pages.push(value);
        if after.is_none() {
            return pages;
        }
        assert!(pages.len() < 20, "pagination must terminate");
    }
}

fn item_ids(pages: &[Value]) -> Vec<String> {
    pages
        .iter()
        .flat_map(|p| p["items"].as_array().expect("items"))
        .map(|item| item["taskRef"]["id"].as_str().expect("id").to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn board_and_history_pages_walk_without_skips_or_repeats() {
    let root = fixture_root("walk");
    let address = start_server(&root).await;

    // Board: tied ordinals (twelve at 5), the ordinal-less task
    // last, total constant across pages, bodies never shipped.
    let pages = walk(address, "/api/board/cards?statusId=Todo", 5);
    let mut expected = vec!["TASK-13".to_string()];
    expected.extend((1..=12).map(|i| format!("TASK-{i}")));
    expected.push("TASK-14".to_string());
    assert_eq!(item_ids(&pages), expected);
    for page in &pages {
        assert_eq!(page["totalVisible"], 14, "{page}");
        assert_eq!(page["reanchored"], false, "{page}");
        assert!(page["snapshotRevision"]
            .as_str()
            .is_some_and(|r| r.len() == 64));
        for item in page["items"].as_array().expect("items") {
            assert_eq!(item["taskRef"]["source"], "local");
            assert_eq!(
                item["checklistCounts"],
                serde_json::json!({"done": 1, "total": 2})
            );
            assert!(item["claimSummary"].is_object(), "{item}");
            assert_eq!(item["eventTime"], Value::Null);
            assert!(
                item.get("description").is_none(),
                "light cards carry no bodies"
            );
            assert!(item.get("rawContent").is_none());
        }
    }
    let (status, first_page_body) = request(address, "/api/board/cards?statusId=Todo&limit=5");
    assert_eq!(status, 200);
    assert!(
        !first_page_body.contains(BODY_MARKER),
        "no bodies on the wire"
    );

    // History: tied stamps across groups break by identity, the
    // legacy archived task is Unknown and last with a null event.
    let history = walk(address, "/api/history/tasks?scope=all", 2);
    assert_eq!(
        item_ids(&history),
        ["TASK-15", "TASK-16", "TASK-17", "TASK-20", "TASK-21"]
    );
    for page in &history {
        assert_eq!(page["totalVisible"], 5, "{page}");
    }
    let flat: Vec<&Value> = history
        .iter()
        .flat_map(|p| p["items"].as_array().expect("items"))
        .collect();
    let legacy = flat.last().expect("legacy row");
    assert_eq!(legacy["taskRef"]["id"], "TASK-21");
    assert_eq!(legacy["taskRef"]["source"], "archived");
    assert_eq!(
        legacy["eventTime"],
        Value::Null,
        "no fallback to completed_at"
    );
    assert_eq!(legacy["claimSummary"], Value::Null);
    let archived = flat
        .iter()
        .find(|i| i["taskRef"]["id"] == "TASK-20")
        .expect("archived");
    assert_eq!(archived["eventTime"], "2026-03-01T10:00:00Z");

    // Bounded range: the tied day only, Unknown excluded.
    let (status, ranged, _) = page(
        address,
        "/api/history/tasks?scope=all&from=2026-03-01&until=2026-03-01",
        10,
        None,
    );
    assert_eq!(status, 200);
    assert_eq!(ranged["totalVisible"], 4, "{ranged}");

    // Foreign cursor across routes: 400 with a clear error.
    let (_, first, _) = page(address, "/api/board/cards?statusId=Todo", 5, None);
    let board_cursor = first["nextCursor"].as_str().expect("cursor").to_string();
    let (status, body) = request(
        address,
        &format!("/api/history/tasks?scope=all&limit=5&after={board_cursor}"),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("does not belong"), "{body}");

    // Invalid parameters are 400, never silent defaults.
    for path in [
        "/api/board/cards?statusId=Todo&limit=0",
        "/api/board/cards?statusId=Todo&limit=101",
        "/api/board/cards?statusId=Todo&limit=abc",
        "/api/history/tasks?scope=bogus",
        "/api/history/tasks?from=2026-99-99",
    ] {
        let (status, body) = request(address, path);
        assert_eq!(status, 400, "{path}: {body}");
    }

    // Existing consumers intact: full records beside the light pages.
    let (status, list_body) = request(address, "/api/tasks");
    assert_eq!(status, 200);
    let list: Value = serde_json::from_str(&list_body).expect("list json");
    assert_eq!(list.as_array().expect("list array").len(), 17);
    assert!(
        list_body.contains(BODY_MARKER),
        "full list still carries bodies"
    );

    eprintln!(
        "hdb359-http-bytes board_page5={} tasks_full={}",
        first_page_body.len(),
        list_body.len()
    );
    std::fs::remove_dir_all(&root).ok();
}

fn tree_snapshot(root: &Path) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    fn visit(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).expect("dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                visit(&path, root, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .expect("prefix")
                    .to_string_lossy()
                    .into_owned();
                let content = std::fs::read_to_string(&path).expect("read file");
                out.push((relative, content));
            }
        }
    }
    visit(root, root, &mut entries);
    entries.sort();
    entries
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_column_pages_by_completion_recency_without_mutating_tree() {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb360-http-{}-{}",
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
    // Ordinals deliberately oppose recency: ordinal order would read
    // 31, 34, 33, 32; completion recency must read 32, 33, 31 and
    // the unstamped task last.
    write_task(
        &root,
        false,
        31,
        "Done oldest",
        "Done",
        "ordinal: 1\ncompleted_at: '2026-01-01T10:00:00Z'\ncompleted_at_origin: shared-write\n",
    );
    write_task(
        &root,
        false,
        32,
        "Done newest",
        "Done",
        "ordinal: 9\ncompleted_at: '2026-03-01T10:00:00Z'\ncompleted_at_origin: shared-write\n",
    );
    write_task(
        &root,
        false,
        33,
        "Done middle",
        "Done",
        "ordinal: 5\ncompleted_at: '2026-02-01T10:00:00Z'\ncompleted_at_origin: shared-write\n",
    );
    write_task(&root, false, 34, "Done unstamped", "Done", "ordinal: 2\n");
    let before = tree_snapshot(&root);
    let address = start_server(&root).await;

    let pages = walk(address, "/api/board/cards?statusId=Done", 2);
    assert_eq!(
        item_ids(&pages),
        ["TASK-32", "TASK-33", "TASK-31", "TASK-34"]
    );
    for page in &pages {
        assert_eq!(page["totalVisible"], 4, "{page}");
    }
    let flat: Vec<&Value> = pages
        .iter()
        .flat_map(|p| p["items"].as_array().expect("items"))
        .collect();
    assert_eq!(flat[0]["eventTime"], "2026-03-01T10:00:00Z");
    assert_eq!(flat[3]["eventTime"], Value::Null);

    // Reading pages never moves or rewrites a document: any cap the
    // board applies later is a view limit, not an archive action.
    assert_eq!(tree_snapshot(&root), before);
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_anchor_is_409_and_moved_revision_reanchors() {
    let root = fixture_root("cursors");
    let address = start_server(&root).await;

    let (_, first, _) = page(address, "/api/board/cards?statusId=Todo", 5, None);
    let cursor = first["nextCursor"].as_str().expect("cursor").to_string();
    let anchor_index = first["items"].as_array().expect("items").len() - 1;
    let anchor_id = first["items"][anchor_index]["taskRef"]["id"]
        .as_str()
        .expect("anchor id")
        .to_string();
    assert_eq!(anchor_id, "TASK-4");

    // Anchor deleted between pages: 409 stale cursor.
    std::fs::remove_file(root.join("backlog/tasks/task-4 - Todo 4.md")).expect("delete anchor");
    let (status, body) = request(
        address,
        &format!("/api/board/cards?statusId=Todo&limit=5&after={cursor}"),
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("stale cursor"), "{body}");

    // Fresh walk; edit a later row so the revision moves while the
    // anchor survives: re-anchor by identity, announced.
    let (_, first, _) = page(address, "/api/board/cards?statusId=Todo", 5, None);
    let revision_before = first["snapshotRevision"]
        .as_str()
        .expect("revision")
        .to_string();
    let cursor = first["nextCursor"].as_str().expect("cursor").to_string();
    std::fs::remove_file(root.join("backlog/tasks/task-9 - Todo 9.md")).expect("old task 9");
    write_task(
        &root,
        false,
        9,
        "Todo 9 edited longer",
        "Todo",
        "ordinal: 5\n",
    );
    let (status, second, body) = page(address, "/api/board/cards?statusId=Todo", 5, Some(&cursor));
    assert_eq!(status, 200, "{body}");
    assert_eq!(second["reanchored"], true, "{second}");
    assert_ne!(
        second["snapshotRevision"].as_str(),
        Some(revision_before.as_str())
    );
    let second_ids: Vec<String> = second["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["taskRef"]["id"].as_str().expect("id").to_string())
        .collect();
    // TASK-4 was deleted above, so the fresh first page ends at
    // TASK-5 and the re-anchored second page starts at TASK-6.
    assert_eq!(
        second_ids,
        ["TASK-6", "TASK-7", "TASK-8", "TASK-9", "TASK-10"]
    );

    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_from_manual_variant_does_not_paginate_terminal_and_viceversa() {
    let root = fixture_root("cross-variant");
    let address = start_server(&root).await;

    // Manual-order cursor: an active column (ordinal order).
    let (_, first_todo, _) = page(address, "/api/board/cards?statusId=Todo", 5, None);
    let manual_cursor = first_todo["nextCursor"]
        .as_str()
        .expect("manual cursor")
        .to_string();
    // Terminal-order cursor: the Done column by completion recency.
    let (_, first_done, _) = page(address, "/api/board/cards?statusId=Done", 2, None);
    let terminal_cursor = first_done["nextCursor"]
        .as_str()
        .expect("terminal cursor")
        .to_string();
    // Whole-board cursor (also manual order, no single column).
    let (status, all_body) = request(address, "/api/board/cards?limit=5");
    assert_eq!(status, 200, "{all_body}");
    let all: Value = serde_json::from_str(&all_body).expect("all board json");
    let all_board_cursor = all["nextCursor"].as_str().expect("all cursor").to_string();

    // Each cursor paginates only the variant that issued it. The
    // fingerprint binds route, order and status filter, so a cross
    // presentation is foreign (400), never a silent re-read in the
    // other order.
    for (path, cursor) in [
        (
            "/api/board/cards?statusId=Done&limit=5",
            &manual_cursor,
        ),
        (
            "/api/board/cards?statusId=Todo&limit=5",
            &terminal_cursor,
        ),
        (
            "/api/board/cards?statusId=Done&limit=5",
            &all_board_cursor,
        ),
        (
            "/api/board/cards?limit=5",
            &terminal_cursor,
        ),
    ] {
        let (status, body) = request(address, &format!("{path}&after={cursor}"));
        assert_eq!(status, 400, "{path}: {body}");
        assert!(body.contains("does not belong"), "{body}");
    }

    // Controls: each cursor still paginates its own variant.
    let (status, second_todo, _) = page(
        address,
        "/api/board/cards?statusId=Todo",
        5,
        Some(&manual_cursor),
    );
    assert_eq!(status, 200);
    // First manual page is TASK-13 (ordinal 1) then TASK-1..TASK-4
    // (tied ordinal 5 by identity), so the cursor resumes at TASK-5.
    assert_eq!(second_todo["items"][0]["taskRef"]["id"], "TASK-5");
    let (status, second_done, _) = page(
        address,
        "/api/board/cards?statusId=Done",
        2,
        Some(&terminal_cursor),
    );
    assert_eq!(status, 200);
    let done_ids: Vec<String> = second_done["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["taskRef"]["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(done_ids, ["TASK-17"]);

    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_walk_with_equal_completion_stamps_neither_repeats_nor_skips() {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb360-equal-stamps-{}-{}",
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
    // Two pairs share a completion stamp each; ordinals oppose the
    // identity tiebreak on purpose so only (stamp desc, id asc) can
    // produce the expected walk. The unstamped row closes it.
    write_task(
        &root,
        false,
        41,
        "Done tied newest a",
        "Done",
        "ordinal: 9\ncompleted_at: '2026-03-01T10:00:00Z'\ncompleted_at_origin: shared-write\n",
    );
    write_task(
        &root,
        false,
        42,
        "Done tied newest b",
        "Done",
        "ordinal: 1\ncompleted_at: '2026-03-01T10:00:00Z'\ncompleted_at_origin: shared-write\n",
    );
    write_task(
        &root,
        false,
        43,
        "Done tied older a",
        "Done",
        "ordinal: 8\ncompleted_at: '2026-02-01T10:00:00Z'\ncompleted_at_origin: shared-write\n",
    );
    write_task(
        &root,
        false,
        44,
        "Done tied older b",
        "Done",
        "ordinal: 2\ncompleted_at: '2026-02-01T10:00:00Z'\ncompleted_at_origin: shared-write\n",
    );
    write_task(&root, false, 45, "Done unstamped", "Done", "ordinal: 3\n");
    let address = start_server(&root).await;

    let pages = walk(address, "/api/board/cards?statusId=Done", 2);
    let ids = item_ids(&pages);
    assert_eq!(
        ids,
        ["TASK-41", "TASK-42", "TASK-43", "TASK-44", "TASK-45"]
    );
    let unique: std::collections::HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "no row repeats across pages");
    for page in &pages {
        assert_eq!(page["totalVisible"], 5, "{page}");
    }
    let flat: Vec<&Value> = pages
        .iter()
        .flat_map(|p| p["items"].as_array().expect("items"))
        .collect();
    assert_eq!(flat[0]["eventTime"], "2026-03-01T10:00:00Z");
    assert_eq!(flat[1]["eventTime"], "2026-03-01T10:00:00Z");
    assert_eq!(flat[2]["eventTime"], "2026-02-01T10:00:00Z");
    assert_eq!(flat[3]["eventTime"], "2026-02-01T10:00:00Z");
    assert_eq!(flat[4]["eventTime"], Value::Null);

    std::fs::remove_dir_all(&root).ok();
}

/// HDB-402: each board card separates responsible, executor,
/// status, reservation, last signal and remote freshness in
/// `workDistribution`, over the same paginated walk: a live claim
/// whose observed revision moved reads `stale` with its executor
/// principal and session apart from the task assignee, an expired
/// claim reads `expired` keeping its last holder, and a free task
/// reads executor null with freshness `unknown`. No row repeats
/// across pages and the legacy `claimSummary` stays intact.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_distribution_separates_dimensions_without_repeating_rows() {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb402-http-{}-{}",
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
    for index in [301u32, 302, 303] {
        write_task(&root, false, index, &format!("Dist {index}"), "Todo", "");
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();
    let claim = |scope: &str,
                 holder: &str,
                 kind: &str,
                 account: &str,
                 session: &str,
                 generation: u64,
                 lease: i64| {
        format!(
            "{{\"scope\":\"{scope}\",\"provider\":\"compatible-file\",\
             \"status\":\"active\",\"holder_subject\":\"{holder}\",\
             \"holder_kind\":\"{kind}\",\"holder_account\":{account},\
             \"generation\":{generation},\"lease_expires_at_unix\":{lease},\
             \"observed_revision\":\"stale-sentinel-revision\",\
             \"quarantined\":false,\"unresolved_operations\":0,\
             \"session_id\":{session}}}"
        )
    };
    let locks = backlog.join(".locks");
    let signal_before = now;
    std::fs::write(
        locks.join("claim-task-301.json"),
        claim(
            "TASK-301",
            "agent-7",
            "agent",
            "\"acct-9\"",
            "\"sess-301\"",
            7,
            now + 3600,
        ),
    )
    .expect("live claim");
    std::fs::write(
        locks.join("claim-task-302.json"),
        claim("TASK-302", "Bob", "local", "null", "null", 5, now - 3600),
    )
    .expect("expired claim");
    let signal_after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();

    let address = start_server(&root).await;
    let pages = walk(address, "/api/board/cards?statusId=Todo", 2);
    let ids = item_ids(&pages);
    assert_eq!(ids, ["TASK-301", "TASK-302", "TASK-303"]);
    let unique: std::collections::HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "no row repeats across pages");
    for page in &pages {
        assert_eq!(page["totalVisible"], 3, "{page}");
    }
    let by_id = |id: &str| {
        pages
            .iter()
            .flat_map(|p| p["items"].as_array().expect("items"))
            .find(|item| item["taskRef"]["id"] == id)
            .unwrap_or_else(|| panic!("{id} row"))
            .clone()
    };

    let live = by_id("TASK-301");
    let dist = &live["workDistribution"];
    assert_eq!(dist["responsible"], serde_json::json!(["ana"]), "{dist}");
    assert_eq!(
        dist["executor"],
        serde_json::json!({
            "subject": "agent-7", "kind": "agent",
            "account": "acct-9", "sessionId": "sess-301",
        }),
        "{dist}"
    );
    assert_eq!(dist["status"], "Todo", "{dist}");
    assert_eq!(
        dist["reservation"],
        serde_json::json!({
            "state": "held-by-other", "generation": 7,
            "leaseExpiresAtUnix": now + 3600,
            "quarantined": false, "unresolvedOperations": 0,
        }),
        "{dist}"
    );
    assert_eq!(dist["remoteFreshness"], "stale", "{dist}");
    let signal = dist["lastSignalAtUnix"].as_i64().expect("last signal");
    assert!(
        (signal_before..=signal_after).contains(&signal),
        "signal {signal} outside [{signal_before}, {signal_after}]"
    );
    assert_eq!(live["claimSummary"]["claimState"], "held-by-other");

    let expired = by_id("TASK-302");
    let dist = &expired["workDistribution"];
    assert_eq!(dist["executor"]["subject"], "Bob", "{dist}");
    assert_eq!(dist["executor"]["sessionId"], Value::Null, "{dist}");
    assert_eq!(dist["reservation"]["state"], "expired", "{dist}");
    assert_eq!(dist["remoteFreshness"], "expired", "{dist}");

    let free = by_id("TASK-303");
    let dist = &free["workDistribution"];
    assert_eq!(dist["responsible"], serde_json::json!(["ana"]), "{dist}");
    assert_eq!(dist["executor"], Value::Null, "{dist}");
    assert_eq!(dist["reservation"]["state"], "free", "{dist}");
    assert_eq!(dist["reservation"]["quarantined"], false, "{dist}");
    assert_eq!(dist["remoteFreshness"], "unknown", "{dist}");
    assert_eq!(dist["lastSignalAtUnix"], Value::Null, "{dist}");

    std::fs::remove_dir_all(&root).ok();
}

/// HDB-402 goldfish: a released tombstone retains quarantine,
/// holder and observed revision, so `released+quarantined`
/// reads claim state `quarantined` (the 336 precedence, kept)
/// while `remoteFreshness` mirrors eligibility: `unknown`
/// without a revision pair or with the current revision
/// unavailable, `stale` when the observed revision moved. An
/// active quarantined claim without a pair stays `fresh`,
/// which is why the mirror needs the record status, not the
/// claim state alone. The retained holder stays visible as
/// `executor`, qualified by the reservation state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_distribution_released_quarantined_mirrors_eligibility() {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb402-released-http-{}-{}",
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
    for index in [401u32, 402, 403, 404] {
        write_task(&root, false, index, &format!("Dist {index}"), "Todo", "");
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();
    let record = |scope: &str,
                  status: &str,
                  holder: &str,
                  quarantined: bool,
                  unresolved: u64,
                  observed: Option<&str>| {
        let observed = observed.map_or_else(|| "null".to_string(), |v| format!("\"{v}\""));
        format!(
            "{{\"scope\":\"{scope}\",\"provider\":\"compatible-file\",\
             \"status\":\"{status}\",\"holder_subject\":\"{holder}\",\
             \"holder_kind\":\"local\",\"holder_account\":null,\
             \"generation\":9,\"lease_expires_at_unix\":{},\
             \"observed_revision\":{observed},\"quarantined\":{quarantined},\
             \"unresolved_operations\":{unresolved},\"session_id\":null}}",
            now + 3600
        )
    };
    let locks = backlog.join(".locks");
    // Released tombstone retaining quarantine, no revision pair.
    std::fs::write(
        locks.join("claim-task-401.json"),
        record("TASK-401", "released", "Carol", true, 2, None),
    )
    .expect("released quarantined tombstone");
    // Same tombstone, observed revision moved against current.
    std::fs::write(
        locks.join("claim-task-402.json"),
        record(
            "TASK-402",
            "released",
            "Carol",
            true,
            2,
            Some("moved-revision"),
        ),
    )
    .expect("released quarantined tombstone with pair");
    // Released without quarantine and without observed revision.
    std::fs::write(
        locks.join("claim-task-403.json"),
        record("TASK-403", "released", "Dave", false, 0, None),
    )
    .expect("released tombstone");
    // Active quarantined claim without a revision pair.
    std::fs::write(
        locks.join("claim-task-404.json"),
        record("TASK-404", "active", "Erin", true, 1, None),
    )
    .expect("active quarantined claim");

    let address = start_server(&root).await;
    let pages = walk(address, "/api/board/cards?statusId=Todo", 10);
    assert_eq!(
        item_ids(&pages),
        ["TASK-401", "TASK-402", "TASK-403", "TASK-404"]
    );
    let by_id = |id: &str| {
        pages
            .iter()
            .flat_map(|p| p["items"].as_array().expect("items"))
            .find(|item| item["taskRef"]["id"] == id)
            .unwrap_or_else(|| panic!("{id} row"))
            .clone()
    };

    let tombstone = by_id("TASK-401");
    let dist = &tombstone["workDistribution"];
    assert_eq!(
        tombstone["claimSummary"]["claimState"], "quarantined",
        "{dist}"
    );
    assert_eq!(dist["reservation"]["state"], "quarantined", "{dist}");
    assert_eq!(dist["reservation"]["quarantined"], true, "{dist}");
    assert_eq!(dist["reservation"]["unresolvedOperations"], 2, "{dist}");
    assert_eq!(dist["remoteFreshness"], "unknown", "{dist}");
    assert_eq!(dist["executor"]["subject"], "Carol", "{dist}");
    assert!(dist["lastSignalAtUnix"].is_number(), "{dist}");

    let tombstone_pair = by_id("TASK-402");
    let dist = &tombstone_pair["workDistribution"];
    assert_eq!(dist["reservation"]["state"], "quarantined", "{dist}");
    assert_eq!(dist["remoteFreshness"], "stale", "{dist}");

    let released = by_id("TASK-403");
    let dist = &released["workDistribution"];
    assert_eq!(dist["reservation"]["state"], "released", "{dist}");
    assert_eq!(dist["remoteFreshness"], "unknown", "{dist}");
    assert_eq!(dist["executor"]["subject"], "Dave", "{dist}");

    let active_quarantined = by_id("TASK-404");
    let dist = &active_quarantined["workDistribution"];
    assert_eq!(dist["reservation"]["state"], "quarantined", "{dist}");
    assert_eq!(dist["remoteFreshness"], "fresh", "{dist}");

    std::fs::remove_dir_all(&root).ok();
}
