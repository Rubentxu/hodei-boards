//! Contract tests of the local API served for the original client.
//!
//! The tests run the router over an ephemeral port with a local project and
//! check the observable surface: the Host and Origin guard, the maintenance
//! routes of the repair surface, the conflict status
//! of a stale revision, the project-file boundary (including symbolic links
//! and absolute paths), the single-page fallback, the WebSocket events of an
//! external edit, a reconnection and a configuration change, the single-event
//! guarantee of a local write, and the containment of the project create lock.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use hodei_boards::interfaces::local_api::{router, spawn_watcher, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

const FIXTURE: &str = include_str!("../../../compat/fixtures/minimal-project/backlog/config.yml");

fn fixture_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-api-local-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    let backlog = root.join("backlog");
    std::fs::create_dir_all(backlog.join("tasks")).expect("tasks dir");
    std::fs::create_dir_all(backlog.join("drafts")).expect("drafts dir");
    std::fs::create_dir_all(backlog.join("docs")).expect("docs dir");
    std::fs::create_dir_all(backlog.join("decisions")).expect("decisions dir");
    std::fs::create_dir_all(backlog.join("milestones")).expect("milestones dir");
    std::fs::create_dir_all(backlog.join("archive")).expect("archive dir");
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

fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
    host: Option<&str>,
) -> (u16, String, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let host = host.unwrap_or("127.0.0.1");
    let payload = body.unwrap_or_default();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        payload.len()
    );
    request.push_str(payload);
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
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    let content_type = head
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("content-type:"))
        .map(|line| line[13..].trim().to_string())
        .unwrap_or_default();
    (status, content_type, body.to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_requests_from_an_untrusted_authority() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(address, "GET", "/api/tasks", None, Some("evil.example.com"));
    assert_eq!(status, 403, "body: {body}");
    let (status, _, _) = request(address, "GET", "/api/tasks", None, Some("127.0.0.1"));
    assert_eq!(status, 200);
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn serves_the_maintenance_routes_on_an_empty_project() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(address, "GET", "/api/tasks/duplicates", None, None);
    assert_eq!(status, 200, "{body}");
    let plan = serde_json::from_str::<serde_json::Value>(&body).expect("plan json");
    assert_eq!(plan["groups"], serde_json::json!([]), "{body}");
    assert_eq!(plan["repairable"], serde_json::json!(false), "{body}");
    let (status, _, body) = request(address, "POST", "/api/tasks/duplicates", Some("{}"), None);
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("A repair preview fingerprint is required."),
        "{body}"
    );
    let (status, _, body) = request(address, "POST", "/api/tasks/duplicates", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Unexpected end of JSON input"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks/cleanup", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Missing age parameter"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks/cleanup?age=abc", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Invalid age parameter"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks/cleanup?age=0", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"count\":0"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn maintenance_routes_repair_duplicates_and_clean_up_only_the_previewed_tasks() {
    let root = fixture_root();
    let backlog = root.join("backlog");
    std::fs::create_dir_all(backlog.join("archive").join("tasks")).expect("archive dir");
    let task = |id: &str, title: &str, status: &str, updated: &str| {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: {status}\ncreated_date: '{updated}'\nupdated_date: '{updated}'\n---\n\n## Description\n\n{title} refers to TASK-1.\n"
        )
    };
    let alpha = backlog.join("tasks").join("task-1 - Alpha.md");
    let beta = backlog.join("tasks").join("task-01 - Beta.md");
    let beta_text = task("TASK-01", "Beta", "To Do", "2026-01-01T00:00:00Z");
    std::fs::write(
        &alpha,
        task("TASK-1", "Alpha", "To Do", "2026-01-01T00:00:00Z"),
    )
    .expect("alpha");
    std::fs::write(&beta, &beta_text).expect("beta");
    std::fs::write(
        backlog
            .join("archive")
            .join("tasks")
            .join("task-001 - Gamma.md"),
        task("TASK-001", "Gamma", "To Do", "2026-01-01T00:00:00Z"),
    )
    .expect("gamma");
    let done_path = backlog.join("tasks").join("task-2 - Old Done.md");
    let done_text = task("TASK-2", "Old Done", "Done", "2020-01-01T00:00:00Z");
    std::fs::write(&done_path, &done_text).expect("done");
    let state = state_for(&root);
    let address = start_server(state).await;

    let (status, _, body) = request(address, "GET", "/api/tasks/duplicates", None, None);
    assert_eq!(status, 200, "{body}");
    let plan = serde_json::from_str::<serde_json::Value>(&body).expect("plan json");
    assert_eq!(
        plan["groups"].as_array().expect("groups").len(),
        1,
        "{body}"
    );
    assert_eq!(
        plan["groups"][0]["tasks"].as_array().expect("tasks").len(),
        3,
        "{body}"
    );
    assert_eq!(
        plan["changes"].as_array().expect("changes").len(),
        2,
        "{body}"
    );
    assert_eq!(plan["repairable"], serde_json::json!(true), "{body}");
    let fingerprint = plan["fingerprint"]
        .as_str()
        .expect("fingerprint")
        .to_string();
    let changed_source = root.join(plan["changes"][0]["sourcePath"].as_str().expect("source"));
    let changed_text = std::fs::read_to_string(&changed_source).expect("changed source");

    std::fs::write(
        &changed_source,
        format!("{changed_text}\nConcurrent edit\n"),
    )
    .expect("mutate changed source");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/duplicates",
        Some(&format!(r#"{{"fingerprint":"{fingerprint}"}}"#)),
        None,
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("changed after the preview"), "{body}");
    assert!(
        changed_source.exists(),
        "a stale fingerprint renames nothing"
    );
    assert!(beta.exists(), "a stale fingerprint renames nothing");

    std::fs::write(&changed_source, &changed_text).expect("restore changed source");

    // A planned target taken after the preview also stales the fingerprint:
    // the repair must not fall back to renames nobody previewed.
    let squatter = backlog
        .join("archive")
        .join("tasks")
        .join("task-4 - Gamma.md");
    std::fs::write(
        &squatter,
        task("TASK-4", "Gamma", "To Do", "2026-01-01T00:00:00Z"),
    )
    .expect("squatter");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/duplicates",
        Some(&format!(r#"{{"fingerprint":"{fingerprint}"}}"#)),
        None,
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("changed after the preview"), "{body}");
    assert!(beta.exists(), "an occupied target renames nothing");
    assert!(
        backlog
            .join("archive")
            .join("tasks")
            .join("task-001 - Gamma.md")
            .exists(),
        "an occupied target renames nothing"
    );
    assert!(
        !backlog.join("tasks").join("task-3 - Beta.md").exists(),
        "no unpreviewed rename is applied"
    );
    std::fs::remove_file(&squatter).expect("remove squatter");

    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/duplicates",
        Some(&format!(r#"{{"fingerprint":"{fingerprint}"}}"#)),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let result = serde_json::from_str::<serde_json::Value>(&body).expect("repair json");
    assert_eq!(result["repairedFiles"], serde_json::json!(2), "{body}");
    assert_eq!(result["remainingGroups"], serde_json::json!([]), "{body}");

    let (status, _, body) = request(address, "GET", "/api/tasks/cleanup?age=30", None, None);
    assert_eq!(status, 200, "{body}");
    let preview = serde_json::from_str::<serde_json::Value>(&body).expect("preview json");
    assert_eq!(preview["count"], serde_json::json!(1), "{body}");
    assert_eq!(
        preview["tasks"][0]["id"],
        serde_json::json!("TASK-2"),
        "{body}"
    );

    for payload in [r#"{"taskIds":[]}"#, r#"{"taskIds":["TASK-2",1]}"#] {
        let (status, _, body) = request(
            address,
            "POST",
            "/api/tasks/cleanup/execute",
            Some(payload),
            None,
        );
        assert_eq!(status, 400, "{body}");
        assert!(
            body.contains("taskIds must be a non-empty list of task IDs"),
            "{body}"
        );
    }

    std::fs::write(
        &done_path,
        done_text.replacen("status: Done", "status: To Do", 1),
    )
    .expect("reopen done");
    std::fs::write(
        backlog.join("tasks").join("task-4 - Late Done.md"),
        task("TASK-4", "Late Done", "Done", "2020-01-01T00:00:00Z"),
    )
    .expect("late done");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/cleanup/execute",
        Some(r#"{"taskIds":["TASK-2"]}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let skipped = serde_json::from_str::<serde_json::Value>(&body).expect("skipped json");
    assert_eq!(skipped["movedCount"], serde_json::json!(0), "{body}");
    assert_eq!(skipped["totalCount"], serde_json::json!(1), "{body}");
    assert_eq!(
        skipped["message"],
        serde_json::json!(
            "Skipped task TASK-2: its status is now To Do\nSuccessfully archived 0 of 1 tasks."
        ),
        "{body}"
    );
    assert!(done_path.exists(), "a reopened task stays on the board");
    assert!(
        backlog.join("tasks").join("task-4 - Late Done.md").exists(),
        "a task that became eligible after the preview is not archived"
    );

    std::fs::write(&done_path, &done_text).expect("restore done");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/cleanup/execute",
        Some(r#"{"taskIds":["TASK-2"]}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let cleaned = serde_json::from_str::<serde_json::Value>(&body).expect("cleaned json");
    assert_eq!(cleaned["success"], serde_json::json!(true), "{body}");
    assert_eq!(cleaned["movedCount"], serde_json::json!(1), "{body}");
    assert_eq!(cleaned["totalCount"], serde_json::json!(1), "{body}");
    assert!(cleaned.get("failedTasks").is_none(), "{body}");
    assert!(!done_path.exists(), "the archived task left the board");
    assert!(
        backlog
            .join("archive")
            .join("tasks")
            .join("task-2 - Old Done.md")
            .exists(),
        "the archived task landed in the archive folder"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_revision_answers_with_a_conflict() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Created through the local API"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let id = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("id")
                .and_then(|id| id.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default();
    assert!(!id.is_empty(), "{body}");
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(
            r#"{"title":"Stale edit","expectedRevision":"0000000000000000000000000000000000000000000000000000000000000000"}"#,
        ),
        None,
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("error"), "{body}");
    assert!(body.contains("\"code\":\"TASK_CHANGED\""), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_project_file_stays_inside_the_project() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=../outside.txt",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert!(!body.contains("root"), "{body}");
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/config.yml",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("project_name"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_single_page_fallback_serves_html() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, content_type, _) = request(address, "GET", "/tasks", None, None);
    assert_eq!(status, 200);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    std::fs::remove_dir_all(&root).ok();
}

async fn connect(address: SocketAddr) -> WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>> {
    let url = format!("ws://{address}/ws");
    let (socket, _) = connect_async(url).await.expect("websocket");
    socket
}

async fn next_text(socket: &mut WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        let Ok(result) = tokio::time::timeout(Duration::from_secs(5), socket.next()).await else {
            continue;
        };
        let Some(Ok(message)) = result else {
            continue;
        };
        if let Message::Text(text) = message {
            return text.to_string();
        }
    }
    panic!("no message arrived");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_websocket_reports_external_edits_and_survives_a_reconnection() {
    let root = fixture_root();
    let state = state_for(&root);
    spawn_watcher(state.clone());
    let address = start_server(state.clone()).await;

    let mut socket = connect(address).await;
    let first_loading = next_text(&mut socket).await;
    assert!(first_loading.contains("loading"), "{first_loading}");
    let second_loading = next_text(&mut socket).await;
    assert!(second_loading.contains("loading"), "{second_loading}");
    let loaded = next_text(&mut socket).await;
    assert!(loaded.contains("loaded"), "{loaded}");

    let task_file = root
        .join("backlog")
        .join("tasks")
        .join("task-1 - External.md");
    std::fs::write(
        &task_file,
        "---\nid: task-1\nstatus: To Do\ncreated_date: 2026-01-01\n---\n\nExternal edit\n",
    )
    .expect("external task");
    let event = next_text(&mut socket).await;
    assert!(event.contains("tasks-updated"), "{event}");

    socket.close(None).await.ok();
    drop(socket);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state.connection_count(), 0);

    let mut socket = connect(address).await;
    let loaded = next_text(&mut socket).await;
    assert!(loaded.contains("loaded"), "{loaded}");
    assert!(next_text_within(&mut socket, Duration::from_millis(250))
        .await
        .is_none());
    assert_eq!(state.connection_count(), 1);

    std::fs::write(
        &task_file,
        "---\nid: task-1\nstatus: In Progress\ncreated_date: 2026-01-01\n---\n\nSecond external edit\n",
    )
    .expect("external task");
    let event = next_text(&mut socket).await;
    assert!(event.contains("tasks-updated"), "{event}");
    assert_eq!(state.connection_count(), 1);

    let (status, _, body) = request(
        address,
        "PUT",
        "/api/config",
        Some(r#"{"defaultStatus":"In Progress"}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let event = next_text(&mut socket).await;
    assert!(event.contains("config-updated"), "{event}");

    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_project_file_boundary_rejects_escapes_and_reports_missing() {
    let root = fixture_root();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            "/etc/passwd",
            root.join("backlog").join("docs").join("escape-link.md"),
        )
        .expect("symlink");
        std::os::unix::fs::symlink(
            root.join("missing-target.md"),
            root.join("backlog").join("docs").join("broken-link.md"),
        )
        .expect("broken symlink");
    }
    std::fs::write(root.join("outside.txt"), "outside secret").expect("outside");
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/docs/escape-link.md",
        None,
        None,
    );
    assert_eq!(status, 403, "body: {body}");
    assert!(body.contains("outside the project folder"), "{body}");
    assert!(
        !body.contains("root:"),
        "the response leaked file content: {body}"
    );
    let (status, _, _) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/docs/broken-link.md",
        None,
        None,
    );
    assert_eq!(status, 404);
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=/etc/passwd",
        None,
        None,
    );
    assert_eq!(status, 403, "body: {body}");
    assert!(
        !body.contains("root:"),
        "the response leaked file content: {body}"
    );
    let (status, _, _) = request(
        address,
        "GET",
        "/api/project-file?path=../outside.txt",
        None,
        None,
    );
    assert_eq!(status, 404);
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/../backlog/config.yml",
        None,
        None,
    );
    assert_eq!(status, 200, "body: {body}");
    let (status, _, _) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/tasks",
        None,
        None,
    );
    assert_eq!(status, 422);
    // An unknown extensionless page address serves the shell
    // (HDB-65) so the client can show its not-found view.
    let (status, content_type, body) = request(address, "GET", "/nope", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(content_type.starts_with("text/html"), "{content_type}");
    std::fs::remove_dir_all(&root).ok();
}

async fn next_text_within(
    socket: &mut WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    wait: Duration,
) -> Option<String> {
    let deadline = std::time::Instant::now() + wait;
    while std::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let Ok(result) = tokio::time::timeout(remaining, socket.next()).await else {
            return None;
        };
        let Some(Ok(message)) = result else {
            continue;
        };
        if let Message::Text(text) = message {
            return Some(text.to_string());
        }
    }
    None
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_mutation_emits_one_tasks_updated_event() {
    let root = fixture_root();
    let state = state_for(&root);
    spawn_watcher(state.clone());
    let address = start_server(state.clone()).await;
    let mut socket = connect(address).await;
    let first_loading = next_text(&mut socket).await;
    assert!(first_loading.contains("loading"), "{first_loading}");
    let second_loading = next_text(&mut socket).await;
    assert!(second_loading.contains("loading"), "{second_loading}");
    let loaded = next_text(&mut socket).await;
    assert!(loaded.contains("loaded"), "{loaded}");

    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"One event"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let event = next_text(&mut socket).await;
    assert!(event.contains("tasks-updated"), "{event}");
    // A local write wakes the watcher once and the poll that follows finds no
    // further change, so no duplicate event may arrive.
    assert!(
        next_text_within(&mut socket, Duration::from_millis(900))
            .await
            .is_none(),
        "a local write produced a duplicate event"
    );
    std::fs::remove_dir_all(&root).ok();
}

fn create_lock_dir(root: &Path) -> PathBuf {
    let path = root.join("backlog").join(".locks").join("create");
    std::fs::create_dir_all(&path).expect("create lock dir");
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_are_not_blocked_by_a_held_create_lock() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let lock_dir = create_lock_dir(&root);

    let create_address = address;
    let pending = tokio::task::spawn_blocking(move || {
        request(
            create_address,
            "POST",
            "/api/tasks",
            Some(r#"{"title":"Waits on the lock"}"#),
            None,
        )
    });
    tokio::time::sleep(Duration::from_millis(350)).await;
    let started = std::time::Instant::now();
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    let elapsed = started.elapsed();
    assert_eq!(status, 200, "body: {body}");
    assert!(
        elapsed < Duration::from_millis(1000),
        "a held create lock delayed a read for {elapsed:?}"
    );
    assert!(
        !pending.is_finished(),
        "the create request should still wait on the lock"
    );
    std::fs::remove_dir(&lock_dir).expect("release simulated lock");
    let (status, _, body) = pending.await.expect("join create request");
    assert_eq!(status, 201, "body: {body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_create_lock_is_reclaimed_after_the_stale_interval() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let lock_dir = create_lock_dir(&root);
    let file = std::fs::File::open(&lock_dir).expect("open lock dir");
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(25))
        .expect("age lock dir");
    drop(file);
    let started = std::time::Instant::now();
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Reclaims a stale lock"}"#),
        None,
    );
    assert_eq!(status, 201, "body: {body}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "stale create lock recovery took {:?}",
        started.elapsed()
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn init_validates_the_name_and_reports_an_initialized_project() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(address, "POST", "/api/init", Some("{}"), None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Project name is required"), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/init",
        Some(r#"{"projectName":"Again"}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Project is already initialized"), "{body}");
    std::fs::remove_dir_all(&root).ok();

    let fresh = std::env::temp_dir().join(format!(
        "hodei-boards-api-init-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&fresh).expect("fresh root");
    let state = LocalApiState::uninitialized(
        fresh.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let address = start_server(state).await;
    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"initialized\":false"), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/init",
        Some(r#"{"projectName":"Fresh","filesystemOnly":true}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"success\":true"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/config", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"projectName\":\"Fresh\""), "{body}");
    std::fs::remove_dir_all(&fresh).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn assets_are_served_from_the_project_assets_folder() {
    let root = fixture_root();
    let assets = root.join("backlog").join("assets");
    std::fs::create_dir_all(assets.join("sub")).expect("assets dir");
    std::fs::write(assets.join("logo.txt"), "asset-body").expect("logo");
    std::fs::write(assets.join("sub").join("x.svg"), "<svg/>").expect("svg");
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, content_type, body) = request(address, "GET", "/assets/logo.txt", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(content_type, "text/plain");
    assert_eq!(body, "asset-body");
    let (status, content_type, _) = request(address, "GET", "/assets/sub/x.svg", None, None);
    assert_eq!(status, 200);
    assert_eq!(content_type, "image/svg+xml");
    let (status, content_type, body) =
        request(address, "GET", "/assets/sub/../logo.txt", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(content_type, "text/plain");
    assert_eq!(body, "asset-body");
    let (status, _, body) = request(address, "GET", "/assets/missing.txt", None, None);
    assert_eq!(status, 404, "{body}");
    assert_eq!(body, "Not Found");
    let (status, content_type, _) = request(address, "GET", "/assets/..%2Fconfig.yml", None, None);
    assert_eq!(status, 404);
    assert_eq!(content_type, "text/plain;charset=utf-8");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn milestone_mutations_follow_the_oracle_envelopes() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones",
        Some(r#"{"title":"Release","description":"d","dueDate":"2026-06-30"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let milestone = serde_json::from_str::<serde_json::Value>(&body).expect("milestone json");
    let id = milestone["id"].as_str().expect("milestone id").to_string();
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones",
        Some(r#"{"title":"Release"}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("A milestone with this title or ID already exists"),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let archived = serde_json::from_str::<serde_json::Value>(&body).expect("archive json");
    assert_eq!(archived["success"], true);
    assert_eq!(archived["milestone"]["title"], "Release");
    assert_eq!(archived["milestone"]["dueDate"], "2026-06-30");
    assert_eq!(archived["milestone"]["description"], "d");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones/missing/archive",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("Milestone not found"), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones",
        Some(r#"{"title":"Later"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let later = serde_json::from_str::<serde_json::Value>(&body).expect("later json");
    let later_id = later["id"].as_str().expect("later id").to_string();
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/milestones/{later_id}"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"success\":true"), "{body}");
    assert!(body.contains("Cleared milestone"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn document_updates_validate_fields_and_first_query_value() {
    let root = fixture_root();
    std::fs::write(
        root.join("backlog").join("docs").join("Plain Note.md"),
        "note",
    )
    .expect("file doc");
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/docs",
        Some(r#"{"title":"Guide"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let document = serde_json::from_str::<serde_json::Value>(&body).expect("doc json");
    let id = document["id"].as_str().expect("doc id").to_string();
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/docs/{id}"),
        Some(r#"{"bogus":1}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Provide at least one document field to update."),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/docs/{id}"),
        Some(r#"{"content":5}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Document content must be a string."),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "GET",
        "/api/document-files?path=Plain%20Note.md&path=missing.md",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Plain Note.md"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn open_in_editor_validates_the_project_file_boundary() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/project-file/open-in-editor",
        Some(r#"{"path":"."}"#),
        None,
    );
    assert_eq!(status, 403, "{body}");
    assert!(body.contains(". is outside the project folder."), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/project-file/open-in-editor",
        Some(r#"{"path":"missing.txt"}"#),
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert!(
        body.contains("missing.txt is not in this checkout."),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "POST",
        "/api/document-files/open-in-editor?path=..%2Fconfig.yml",
        None,
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Provide an exact Markdown path relative to the Docs folder."),
        "{body}"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn put_task_rejects_empty_title_and_reports_cached_last_modified() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Original"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let task = serde_json::from_str::<serde_json::Value>(&body).expect("task json");
    let id = task["id"].as_str().expect("task id").to_string();
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(r#"{"title":"   "}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Title cannot be empty."), "{body}");
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(r#"{"title":"Renamed"}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let updated = serde_json::from_str::<serde_json::Value>(&body).expect("updated json");
    assert_eq!(updated["title"], "Renamed");
    assert!(
        updated
            .get("lastModified")
            .and_then(serde_json::Value::as_str)
            .is_some(),
        "{body}"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_put_from_cold_omits_cached_last_modified_on_the_next_detail() {
    // Control: a cold detail read reports the cached metadata.
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Cold"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let cold = serde_json::from_str::<serde_json::Value>(&body).expect("task json");
    let cold_id = cold["id"].as_str().expect("task id").to_string();
    let (status, _, body) = request(address, "GET", &format!("/api/tasks/{cold_id}"), None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("lastModified"), "{body}");
    std::fs::remove_dir_all(&root).ok();

    // A failed update loads the store for the mutation, so the next detail
    // read drops the cached metadata for every task, not only the target.
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let mut ids = Vec::new();
    for title in ["First", "Second"] {
        let (status, _, body) = request(
            address,
            "POST",
            "/api/tasks",
            Some(&format!(r#"{{"title":"{title}"}}"#)),
            None,
        );
        assert_eq!(status, 201, "{body}");
        let task = serde_json::from_str::<serde_json::Value>(&body).expect("task json");
        ids.push(task["id"].as_str().expect("task id").to_string());
    }
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{}", ids[0]),
        Some(r#"{"dependencies":[{"id":"missing"}]}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("do not exist"), "{body}");
    for id in &ids {
        let (status, _, body) = request(address, "GET", &format!("/api/tasks/{id}"), None, None);
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("lastModified"), "{body}");
    }
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn metadata_refresh_matrix_across_routes() {
    fn seed(root: &Path) {
        std::fs::write(
            root.join("backlog")
                .join("tasks")
                .join("task-1 - Alpha.md"),
            "---\nid: TASK-1\ntitle: Alpha\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\n---\n\nBody\n",
        )
        .expect("seed task");
    }

    // First list read carries lastModified; the refresh read clears it,
    // and a warm detail read stays without it. Missing detail is 404.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("lastModified"), "first list read: {body}");
        let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("lastModified"), "refresh list read: {body}");
        let (status, _, body) = request(address, "GET", "/api/tasks/TASK-1", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("lastModified"), "warm detail read: {body}");
        let (status, _, _) = request(address, "GET", "/api/tasks/TASK-99", None, None);
        assert_eq!(status, 404);
        std::fs::remove_dir_all(&root).ok();
    }

    // A cold detail read carries lastModified once; the next one does not.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(address, "GET", "/api/tasks/TASK-1", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("lastModified"), "cold detail read: {body}");
        let (status, _, body) = request(address, "GET", "/api/tasks/TASK-1", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("lastModified"), "warm detail read: {body}");
        std::fs::remove_dir_all(&root).ok();
    }

    // A search including tasks marks the services ready, so the next
    // service read refreshes instead of reporting the cached metadata.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(address, "GET", "/api/search?query=Alpha", None, None);
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(
            !body.contains("lastModified"),
            "list read after search: {body}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    // A search without tasks retains the cache, so the mutation read
    // still reports the cached lastModified on the update response.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(
            address,
            "GET",
            "/api/search?query=Alpha&type=document",
            None,
            None,
        );
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = request(
            address,
            "PUT",
            "/api/tasks/TASK-1",
            Some(r#"{"title":"Beta"}"#),
            None,
        );
        assert_eq!(status, 200, "{body}");
        assert!(
            body.contains("lastModified"),
            "update after document search: {body}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    // A warm search including tasks clears the cache, so the mutation
    // read reports no cached lastModified on the update response.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(address, "GET", "/api/search?query=Alpha", None, None);
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = request(address, "GET", "/api/search?query=Alpha", None, None);
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = request(
            address,
            "PUT",
            "/api/tasks/TASK-1",
            Some(r#"{"title":"Gamma"}"#),
            None,
        );
        assert_eq!(status, 200, "{body}");
        assert!(
            !body.contains("lastModified"),
            "update after warm task search: {body}"
        );
        std::fs::remove_dir_all(&root).ok();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn move_orders_the_target_column_by_ordinal() {
    let root = fixture_root();
    let tasks = root.join("backlog").join("tasks");
    for (file, id, title, status, ordinal) in [
        ("task-1 - First.md", "TASK-1", "First", "Done", 5000),
        ("task-2 - Second.md", "TASK-2", "Second", "Done", 1000),
        ("task-3 - Third.md", "TASK-3", "Third", "To Do", 3000),
    ] {
        std::fs::write(
            tasks.join(file),
            format!(
                "---\nid: {id}\ntitle: {title}\nstatus: {status}\ncreated_date: '2026-01-01T00:00:00Z'\nordinal: {ordinal}\n---\n\nBody\n"
            ),
        )
        .expect("task file");
    }
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/move",
        Some(r#"{"taskIds":["task-3"],"targetStatus":"Done"}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let result = serde_json::from_str::<serde_json::Value>(&body).expect("move json");
    let changed = result["changedTasks"].as_array().expect("changed tasks");
    assert_eq!(changed.len(), 1, "{body}");
    assert_eq!(changed[0]["id"], "TASK-3");
    assert_eq!(result["tasks"][0]["ordinal"], 6000, "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn put_and_create_map_core_fields_and_oracle_errors() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(
            r#"{"title":"Fields","acceptanceCriteriaItems":[{"text":" ac one ","checked":true},{"text":"","checked":true}],"definitionOfDoneAdd":[" dod "]}"#,
        ),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let created = serde_json::from_str::<serde_json::Value>(&body).expect("created json");
    let id = created["id"].as_str().expect("id").to_string();
    let criteria = created["acceptanceCriteriaItems"]
        .as_array()
        .expect("criteria");
    assert_eq!(criteria.len(), 1, "{body}");
    assert_eq!(criteria[0]["text"], "ac one");
    assert_eq!(criteria[0]["checked"], true);
    let dod = created["definitionOfDoneItems"].as_array().expect("dod");
    assert!(dod.iter().any(|item| item["text"] == "dod"), "{body}");

    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(
            r#"{"acceptanceCriteriaItems":[{"text":"x","checked":true},{"text":"y","checked":false}],"definitionOfDoneAdd":["extra"]}"#,
        ),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let updated = serde_json::from_str::<serde_json::Value>(&body).expect("updated json");
    let criteria = updated["acceptanceCriteriaItems"]
        .as_array()
        .expect("criteria");
    assert_eq!(criteria.len(), 2, "{body}");
    assert_eq!(criteria[0]["checked"], true);
    assert_eq!(criteria[1]["checked"], false);
    let dod = updated["definitionOfDoneItems"].as_array().expect("dod");
    assert!(dod.iter().any(|item| item["text"] == "extra"), "{body}");

    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(r#"{"definitionOfDoneRemove":[-1]}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Definition of Done item #-1 not found."),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(r#"{"definitionOfDoneRemove":["x"]}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("definitionOfDoneRemove must be an array of finite numbers."),
        "{body}"
    );
    let (status, _, _) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some("[]"),
        None,
    );
    assert_eq!(status, 200);
    let (status, content_type, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some("notjson"),
        None,
    );
    assert_eq!(status, 500, "{body}");
    assert_eq!(content_type, "text/plain;charset=utf-8");
    assert_eq!(body, "Internal Server Error");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn task_list_and_search_preserve_repeated_parameters_and_validation() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    for body in [
        r#"{"title":"Alpha","status":"To Do","priority":"High","labels":["one"]}"#,
        r#"{"title":"Beta","status":"Done","priority":"Low","labels":["two"]}"#,
    ] {
        let (status, _, created) = request(address, "POST", "/api/tasks", Some(body), None);
        assert_eq!(status, 201, "{created}");
    }
    let (status, _, body) = request(
        address,
        "GET",
        "/api/tasks?status=To%20Do&status=Done",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<Vec<serde_json::Value>>(&body).expect("tasks json");
    assert_eq!(tasks.len(), 1, "{body}");
    assert_eq!(tasks[0]["title"], "Alpha");
    assert_eq!(tasks[0]["source"], "local");
    let (status, _, body) = request(address, "GET", "/api/tasks?label=one&label=two", None, None);
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<Vec<serde_json::Value>>(&body).expect("tasks json");
    assert_eq!(tasks.len(), 2, "{body}");
    let (_, _, body) = request(address, "GET", "/api/tasks?crossBranch=false", None, None);
    let tasks = serde_json::from_str::<Vec<serde_json::Value>>(&body).expect("tasks json");
    assert!(
        tasks.iter().all(|task| task.get("source").is_none()),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "GET",
        "/api/tasks?excludeStatus=Done&excludeStatus=To%20Do",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<Vec<serde_json::Value>>(&body).expect("tasks json");
    assert!(tasks.is_empty(), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks?priority=Bogus", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Invalid priority filter. Valid values are: High, Medium, Low"),
        "{body}"
    );
    let (status, _, body) = request(address, "GET", "/api/tasks?excludeStatus=Bogus", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Invalid excludeStatus filter: Bogus"),
        "{body}"
    );

    let (status, _, body) = request(
        address,
        "GET",
        "/api/search?type=task&types=document&query=Alpha",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, _) = request(
        address,
        "GET",
        "/api/search?type=bad&type=task&query=Alpha",
        None,
        None,
    );
    assert_eq!(status, 200);
    let (status, _, body) = request(
        address,
        "GET",
        "/api/search?type=bad&types=nope",
        None,
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("type must be task, document, or decision"),
        "{body}"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn method_and_error_shapes_follow_the_oracle() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, content_type, body) = request(address, "GET", "/api/init", None, None);
    assert_eq!(status, 404, "{body}");
    assert_eq!(content_type, "text/plain;charset=utf-8");
    assert_eq!(body, "Not Found");
    let (status, _, body) = request(address, "POST", "/api/version", None, None);
    assert_eq!(status, 404);
    assert_eq!(body, "Not Found");
    let (status, _, body) = request(address, "HEAD", "/api/tasks", None, None);
    assert_eq!(status, 404);
    assert!(body.is_empty());

    for body in [r#"{"title":5}"#, "null", "notjson"] {
        let (status, _, response) = request(address, "POST", "/api/milestones", Some(body), None);
        assert_eq!(status, 500, "{body}: {response}");
        assert_eq!(
            response, r#"{"error":"Failed to create milestone"}"#,
            "{body}"
        );
    }
    for body in ["[]", "{}", r#"{"title":null}"#] {
        let (status, _, response) = request(address, "POST", "/api/milestones", Some(body), None);
        assert_eq!(status, 400, "{body}: {response}");
        assert!(
            response.contains("Milestone title is required"),
            "{response}"
        );
    }
    std::fs::remove_dir_all(&root).ok();

    let root = fixture_root();
    let state = LocalApiState::uninitialized(
        root.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let address = start_server(state).await;
    let (status, _, body) = request(address, "POST", "/api/init", Some("null"), None);
    assert_eq!(status, 500, "{body}");
    assert!(
        body.contains("null is not an object (evaluating 'X.projectName')"),
        "{body}"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn watcher_ignores_touches_and_idempotent_config_writes() {
    let root = fixture_root();
    let state = state_for(&root);
    spawn_watcher(state.clone());
    let address = start_server(state.clone()).await;
    let mut socket = connect(address).await;
    let _ = next_text(&mut socket).await;
    let _ = next_text(&mut socket).await;
    let loaded = next_text(&mut socket).await;
    assert!(loaded.contains("loaded"), "{loaded}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Watched"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let task_event = next_text(&mut socket).await;
    assert!(task_event.contains("tasks-updated"), "{task_event}");

    let task_file = std::fs::read_dir(root.join("backlog").join("tasks"))
        .expect("tasks dir")
        .flatten()
        .map(|entry| entry.path())
        .next()
        .expect("task file");
    let content = std::fs::read(&task_file).expect("task content");
    std::fs::write(&task_file, &content).expect("touch rewrite");
    let config_path = root.join("backlog").join("config.yml");
    let config_content = std::fs::read(&config_path).expect("config content");
    std::fs::write(&config_path, &config_content).expect("config rewrite");
    assert!(
        next_text_within(&mut socket, Duration::from_millis(700))
            .await
            .is_none(),
        "a touch or identical rewrite emitted a spurious event"
    );

    for _ in 0..2 {
        let (status, _, body) = request(
            address,
            "PUT",
            "/api/config",
            Some(r#"{"defaultStatus":"In Progress"}"#),
            None,
        );
        assert_eq!(status, 200, "{body}");
    }
    let event = next_text(&mut socket).await;
    assert!(event.contains("config-updated"), "{event}");
    assert!(
        next_text_within(&mut socket, Duration::from_millis(700))
            .await
            .is_none(),
        "a repeated idempotent config write emitted a second event"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn task_list_and_search_carry_readiness() {
    let root = fixture_root();
    let tasks_dir = root.join("backlog").join("tasks");
    let write = |file: &str, id: &str, title: &str, status: &str, dependencies: &[&str]| {
        let deps = if dependencies.is_empty() {
            "dependencies: []\n".to_string()
        } else {
            let mut text = "dependencies:\n".to_string();
            for dependency in dependencies {
                text.push_str(&format!("  - {dependency}\n"));
            }
            text
        };
        std::fs::write(
            tasks_dir.join(file),
            format!(
                "---\nid: {id}\ntitle: {title}\nstatus: {status}\n{deps}created_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\n---\n\n## Description\n\n{title} body.\n"
            ),
        )
        .expect("task file");
    };
    write("task-1 - Root.md", "TASK-1", "Root Ready", "To Do", &[]);
    write(
        "task-2 - Blocked.md",
        "TASK-2",
        "Blocked Root",
        "To Do",
        &["TASK-1"],
    );
    write("task-3 - Finished.md", "TASK-3", "Finished", "Done", &[]);
    write(
        "task-4 - After Finished.md",
        "TASK-4",
        "After Finished",
        "To Do",
        &["TASK-3"],
    );
    write(
        "task-5 - Advanced.md",
        "TASK-5",
        "Advanced",
        "In Progress",
        &[],
    );
    let state = state_for(&root);
    let address = start_server(state).await;

    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<serde_json::Value>(&body).expect("list json");
    let by_id = |id: &str| {
        tasks
            .as_array()
            .expect("task array")
            .iter()
            .find(|task| task["id"] == id)
            .unwrap_or_else(|| panic!("{id} in list: {body}"))
            .clone()
    };
    for id in ["TASK-1", "TASK-2", "TASK-3", "TASK-4", "TASK-5"] {
        let task = by_id(id);
        assert!(task["isReady"].is_boolean(), "{id} has no isReady: {body}");
        assert!(
            task["readiness"].is_object(),
            "{id} has no readiness: {body}"
        );
        assert_eq!(
            task["readiness"]["isReady"], task["isReady"],
            "{id}: {body}"
        );
    }
    assert_eq!(by_id("TASK-1")["isReady"], serde_json::json!(true));
    assert_eq!(by_id("TASK-1")["isBlocked"], serde_json::json!(false));
    let blocked = by_id("TASK-2");
    assert_eq!(blocked["isReady"], serde_json::json!(false));
    assert_eq!(blocked["isBlocked"], serde_json::json!(true));
    assert_eq!(
        blocked["readiness"]["blockingDependencies"],
        serde_json::json!(["TASK-1"])
    );
    assert_eq!(by_id("TASK-3")["isReady"], serde_json::json!(false));
    assert_eq!(by_id("TASK-3")["isBlocked"], serde_json::json!(false));
    assert_eq!(by_id("TASK-4")["isReady"], serde_json::json!(true));
    assert_eq!(by_id("TASK-5")["isReady"], serde_json::json!(false));
    assert_eq!(by_id("TASK-5")["isBlocked"], serde_json::json!(false));

    // Search carries readiness only when asked.
    let (status, _, body) = request(
        address,
        "GET",
        "/api/search?query=Root&includeReadiness=true",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let results = serde_json::from_str::<serde_json::Value>(&body).expect("search json");
    let found = results
        .as_array()
        .expect("result array")
        .iter()
        .filter(|entry| entry["type"] == "task")
        .collect::<Vec<_>>();
    assert!(!found.is_empty(), "search found no task: {body}");
    for entry in &found {
        assert!(
            entry["task"]["isReady"].is_boolean(),
            "search task without isReady: {body}"
        );
        assert!(
            entry["task"]["readiness"].is_object(),
            "search task without readiness: {body}"
        );
    }
    let (status, _, body) = request(address, "GET", "/api/search?query=Root", None, None);
    assert_eq!(status, 200, "{body}");
    let results = serde_json::from_str::<serde_json::Value>(&body).expect("search json");
    for entry in results.as_array().expect("result array") {
        if entry["type"] == "task" {
            assert!(
                entry["task"].get("isReady").is_none(),
                "search without the flag gained isReady: {body}"
            );
        }
    }
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn open_project_answers_ok_in_single_and_workspace_modes() {
    use hodei_boards::interfaces::local_api::{workspace_router, WorkspaceApiState};
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::ConfigLocation;
    use hodei_boards_backlog::workspace::WorkspaceProject;
    use std::collections::HashMap;

    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(address, "POST", "/api/open", None, None);
    assert_eq!(status, 200, "{body}");

    // Workspace mode nests the same project router under
    // `/projects/{id}`, so the client's open call lands there too.
    let manifest = root.join("backlog-workspace.yml");
    std::fs::write(&manifest, "projects:\n  alpha: {path: .}\n").expect("manifest");
    let mut alpha_state = state_for(&root);
    alpha_state.mark_workspace_project("alpha".to_string(), manifest.clone());
    let records_context = ProjectContext {
        root: root.clone(),
        backlog_dir_name: "records".to_string(),
        backlog_path: root.join("records"),
        config_path: manifest.clone(),
        config_source: ConfigLocation::Folder,
        config: BacklogConfig::default(),
        config_written: false,
        checkout: None,
    };
    let records_state = LocalApiState::new(
        records_context,
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let mut states: HashMap<String, LocalApiState> = HashMap::new();
    states.insert("alpha".to_string(), alpha_state);
    let ws_state = WorkspaceApiState::new(
        manifest,
        "records".to_string(),
        vec![WorkspaceProject {
            id: "alpha".to_string(),
            path: root.clone(),
            name: None,
            error: None,
        }],
        states,
        records_state,
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let ws_address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, workspace_router(ws_state)).await;
    });
    let (status, _, body) = request(ws_address, "POST", "/projects/alpha/api/open", None, None);
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(ws_address, "GET", "/projects/alpha/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn uninitialized_server_serves_the_shell_and_creates_a_usable_project() {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-api-uninitialized-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&root).expect("fresh root");
    let state = LocalApiState::uninitialized(
        root.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let address = start_server(state).await;

    let (status, content_type, _) = request(address, "GET", "/", None, None);
    assert_eq!(status, 200);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    let (status, _, body) = request(address, "GET", "/api/version", None, None);
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"initialized\":false"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body.trim(), "[]", "{body}");

    let (status, _, body) = request(
        address,
        "POST",
        "/api/init",
        Some(r#"{"projectName":"Fresh","filesystemOnly":true}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"success\":true"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"initialized\":true"), "{body}");

    // The created project is usable without the CLI: a task created
    // through the API lists with its readiness verdict.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"First Task"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<serde_json::Value>(&body).expect("list json");
    let created = tasks
        .as_array()
        .expect("task array")
        .iter()
        .find(|task| task["title"] == "First Task")
        .unwrap_or_else(|| panic!("created task missing: {body}"));
    assert_eq!(created["isReady"], serde_json::json!(true), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_page_routes_serve_the_shell_while_api_and_files_stay_404() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;

    let (status, _, shell) = request(address, "GET", "/", None, None);
    assert_eq!(status, 200);
    for path in [
        "/board",
        "/tasks",
        "/documentation",
        "/my-work",
        "/archived",
    ] {
        let (status, content_type, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 200, "{path}: {body}");
        assert!(
            content_type.starts_with("text/html"),
            "{path}: {content_type}"
        );
        assert_eq!(body, shell, "{path} must serve the shell");
    }
    // Unknown extensionless pages (HDB-65): shell with 200 so the
    // client reaches its not-found view with a way back to Tasks.
    for path in ["/docs", "/needs-feedback", "/inventada/profunda"] {
        let (status, content_type, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 200, "{path}: {body}");
        assert!(
            content_type.starts_with("text/html"),
            "{path}: {content_type}"
        );
        assert_eq!(body, shell, "{path} must serve the shell");
    }
    // Unknown API addresses keep a JSON 404.
    for path in ["/api/nope", "/api/inventada"] {
        let (status, content_type, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 404, "{path}: {body}");
        assert!(
            content_type.starts_with("application/json"),
            "{path}: {content_type}"
        );
        assert_eq!(body, r#"{"error":"Not Found"}"#, "{path}");
    }
    // Unknown files keep the plain-text 404.
    for path in [
        "/chunk-inventado.js",
        "/favicon-inventado.png",
        "/info.json",
    ] {
        let (status, content_type, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 404, "{path}: {body}");
        assert_eq!(content_type, "text/plain;charset=utf-8", "{path}");
        assert_eq!(body, "Not Found", "{path}");
    }
    // Only GET serves the shell for an unknown page.
    let (status, _, body) = request(address, "POST", "/inventada", None, None);
    assert_eq!(status, 404, "{body}");
    assert_eq!(body, "Not Found");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_created_externally_is_adopted_by_status_without_a_restart() {
    use hodei_boards_backlog::project::{initialize_project, InitOptions};

    let root = std::env::temp_dir().join(format!(
        "hodei-boards-api-external-init-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&root).expect("fresh root");
    let state = LocalApiState::uninitialized(
        root.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let address = start_server(state).await;

    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("status json");
    assert_eq!(parsed["initialized"], serde_json::json!(false), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body.trim(), "[]", "{body}");

    // The project appears outside the server (the CLI init path).
    initialize_project(
        &root,
        &InitOptions {
            project_name: "External".to_string(),
            no_git: true,
            ..Default::default()
        },
    )
    .expect("external init");

    // The wizard submit now refuses instead of initializing over it.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/init",
        Some(r#"{"projectName":"Late","filesystemOnly":true}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Project is already initialized"), "{body}");

    // Status adopts the external project: the flag and the board
    // behind it are real, not a flipped boolean.
    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("status json");
    assert_eq!(parsed["initialized"], serde_json::json!(true), "{body}");
    assert_eq!(
        parsed["backlogDirectory"],
        serde_json::json!("backlog"),
        "{body}"
    );
    let (status, _, body) = request(address, "GET", "/api/config", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"projectName\":\"External\""), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Adopted Task"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Adopted Task"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn workspace_unknown_routes_follow_the_same_page_api_and_file_matrix() {
    use hodei_boards::interfaces::local_api::{workspace_router, WorkspaceApiState};
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::ConfigLocation;
    use hodei_boards_backlog::workspace::WorkspaceProject;
    use std::collections::HashMap;

    let root = fixture_root();
    let manifest = root.join("backlog-workspace.yml");
    std::fs::write(&manifest, "projects:\n  alpha: {path: .}\n").expect("manifest");
    let mut alpha_state = state_for(&root);
    alpha_state.mark_workspace_project("alpha".to_string(), manifest.clone());
    let records_context = ProjectContext {
        root: root.clone(),
        backlog_dir_name: "records".to_string(),
        backlog_path: root.join("records"),
        config_path: manifest.clone(),
        config_source: ConfigLocation::Folder,
        config: BacklogConfig::default(),
        config_written: false,
        checkout: None,
    };
    let records_state = LocalApiState::new(
        records_context,
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let mut states: HashMap<String, LocalApiState> = HashMap::new();
    states.insert("alpha".to_string(), alpha_state);
    let ws_state = WorkspaceApiState::new(
        manifest,
        "records".to_string(),
        vec![WorkspaceProject {
            id: "alpha".to_string(),
            path: root.clone(),
            name: None,
            error: None,
        }],
        states,
        records_state,
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, workspace_router(ws_state)).await;
    });

    let (status, _, shell) = request(address, "GET", "/projects/alpha/board", None, None);
    assert_eq!(status, 200);
    // Under a known project the nested router answers like the
    // single-project one (HDB-65).
    let (status, content_type, body) =
        request(address, "GET", "/projects/alpha/inventada", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert_eq!(body, shell);
    let (status, content_type, body) =
        request(address, "GET", "/projects/alpha/api/nope", None, None);
    assert_eq!(status, 404, "{body}");
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    assert_eq!(body, r#"{"error":"Not Found"}"#);
    let (status, _, body) = request(
        address,
        "GET",
        "/projects/alpha/chunk-inventado.js",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert_eq!(body, "Not Found");
    let (status, _, body) = request(
        address,
        "GET",
        "/projects/alpha/assets/missing.txt",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert_eq!(body, "Not Found");
    // Workspace top level: unknown pages serve the shell, an
    // unknown project id keeps its JSON 404, and the workspace's
    // own /api/* keeps asking for a project.
    let (status, _, body) = request(address, "GET", "/inventada", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, shell);
    let (status, content_type, body) =
        request(address, "GET", "/projects/nope/inventada", None, None);
    assert_eq!(status, 404, "{body}");
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    let (status, _, body) = request(address, "GET", "/api/nope", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("A workspace project is required"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn archived_task_document_and_decision_restore_and_delete_round_trip() {
    let root = fixture_root();
    let backlog = root.join("backlog");
    std::fs::create_dir_all(backlog.join("archive").join("tasks")).expect("archive tasks dir");
    std::fs::create_dir_all(backlog.join("archive").join("docs")).expect("archive docs dir");
    std::fs::create_dir_all(backlog.join("archive").join("decisions"))
        .expect("archive decisions dir");
    std::fs::create_dir_all(backlog.join("archive").join("milestones"))
        .expect("archive milestones dir");
    std::fs::create_dir_all(backlog.join("milestones")).expect("milestones dir");
    let state = state_for(&root);
    let address = start_server(state).await;
    let id_of = |body: &str| -> String {
        serde_json::from_str::<serde_json::Value>(body).expect("json body")["id"]
            .as_str()
            .expect("record id")
            .to_string()
    };
    let archived_ids = |path: &str, address: SocketAddr| -> Vec<String> {
        let (status, _, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str::<serde_json::Value>(&body)
            .expect("archived json")
            .as_array()
            .expect("archived array")
            .iter()
            .map(|record| record["id"].as_str().expect("archived id").to_string())
            .collect()
    };

    // Task: archive lists it as archived, restore brings it back,
    // and only an archived task can be deleted.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Trash Task"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let task_id = id_of(&body);
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/tasks/{task_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 400, "restore of an active task: {body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/tasks/{task_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 400, "delete of an active task: {body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/tasks/{task_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        archived_ids("/api/tasks/archived", address),
        vec![task_id.clone()]
    );
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.contains(&task_id),
        "archived task off the board: {body}"
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/tasks/{task_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/tasks/archived", address).is_empty());
    let (status, _, body) = request(address, "GET", &format!("/api/tasks/{task_id}"), None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body.contains(&task_id), true, "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/tasks/{task_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/tasks/{task_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/tasks/archived", address).is_empty());
    let (status, _, body) = request(address, "GET", &format!("/api/tasks/{task_id}"), None, None);
    assert_eq!(status, 404, "deleted task is gone: {body}");

    // Document: same round trip.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/docs",
        Some(r#"{"title":"Trash Guide"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let doc_id = id_of(&body);
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/docs/{doc_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 400, "restore of an active document: {body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/docs/{doc_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 400, "delete of an active document: {body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/docs/{doc_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        archived_ids("/api/docs/archived", address),
        vec![doc_id.clone()]
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/docs/{doc_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/docs/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/docs/{doc_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/docs/{doc_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/docs/archived", address).is_empty());
    let (status, _, body) = request(address, "GET", &format!("/api/docs/{doc_id}"), None, None);
    assert_eq!(status, 404, "deleted document is gone: {body}");

    // Decision: same round trip.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/decisions",
        Some(r#"{"title":"Trash Choice"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let decision_id = id_of(&body);
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/decisions/{decision_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 400, "restore of an active decision: {body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/decisions/{decision_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 400, "delete of an active decision: {body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/decisions/{decision_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        archived_ids("/api/decisions/archived", address),
        vec![decision_id.clone()]
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/decisions/{decision_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/decisions/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/decisions/{decision_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/decisions/{decision_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/decisions/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "GET",
        &format!("/api/decisions/{decision_id}"),
        None,
        None,
    );
    assert_eq!(status, 404, "deleted decision is gone: {body}");

    // Milestone: restore round trip through the existing DELETE.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones",
        Some(r#"{"title":"Trash Milestone"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let milestone_id = id_of(&body);
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{milestone_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 400, "restore of an active milestone: {body}");
    assert!(body.contains("is not archived"), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{milestone_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        archived_ids("/api/milestones/archived", address),
        vec![milestone_id.clone()]
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{milestone_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/milestones/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "GET",
        &format!("/api/milestones/{milestone_id}"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{milestone_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/milestones/{milestone_id}"),
        None,
        None,
    );
    assert_eq!(status, 200, "delete of an archived milestone: {body}");
    assert!(archived_ids("/api/milestones/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "GET",
        &format!("/api/milestones/{milestone_id}"),
        None,
        None,
    );
    assert_eq!(status, 404, "deleted milestone is gone: {body}");

    // Missing records answer not-found on all three new actions.
    let (status, _, body) = request(address, "POST", "/api/tasks/TASK-999/restore", None, None);
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(address, "DELETE", "/api/tasks/TASK-999/delete", None, None);
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(address, "POST", "/api/docs/DOC-999/restore", None, None);
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(address, "DELETE", "/api/docs/DOC-999/delete", None, None);
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/decisions/DEC-999/restore",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        "/api/decisions/DEC-999/delete",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(address, "POST", "/api/milestones/m-999/restore", None, None);
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("Milestone not found"), "{body}");

    std::fs::remove_dir_all(&root).ok();
}
