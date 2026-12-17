//! Contract tests of the local API served for the original client.
//!
//! The tests run the router over an ephemeral port with a local project and
//! check the observable surface: the Host and Origin guard, the refusal of
//! the maintenance routes owned by the repair surface, the conflict status
//! of a stale revision, the project-file boundary, the single-page fallback
//! and the WebSocket events of an external edit, a reconnection and a
//! configuration change.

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
async fn refuses_the_maintenance_routes_with_an_honest_error() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    for path in ["/api/tasks/cleanup", "/api/tasks/duplicates"] {
        let (status, content_type, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 501, "{path}: {body}");
        assert!(content_type.starts_with("application/json"), "{path}");
        assert!(body.contains("error"), "{path}: {body}");
    }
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
    let loading = next_text(&mut socket).await;
    assert!(loading.contains("loading"), "{loading}");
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
    let loading = next_text(&mut socket).await;
    assert!(loading.contains("loading"), "{loading}");
    let loaded = next_text(&mut socket).await;
    assert!(loaded.contains("loaded"), "{loaded}");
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
