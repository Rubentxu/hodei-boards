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

fn create_lock_dir(root: &Path) -> PathBuf {
    let path = root.join("backlog").join(".locks").join("create");
    std::fs::create_dir_all(&path).expect("create lock dir");
    path
}

#[path = "api_local/client.rs"]
mod client;
#[path = "api_local/lifecycle.rs"]
mod lifecycle;
#[path = "api_local/routing.rs"]
mod routing;
