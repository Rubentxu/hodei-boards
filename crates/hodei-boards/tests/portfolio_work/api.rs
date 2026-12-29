//! API presentation and parity: the local API returns
//! the same authorized portfolio as the CLI (clock
//! fields stripped so the comparison does not depend on
//! the wall clock), editing through the API returns the
//! owner receipt, and a foreign scope shows an empty
//! unknown-coverage view. The shared fixtures live in
//! the parent module.

use super::*;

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

fn http_request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let payload = body.unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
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
    (status, body.to_string())
}

/// Removes wall-clock freshness fields so CLI and API views built
/// a second apart compare on everything else (same engine, same
/// authorized data).
fn strip_clock_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("observedAtUnix");
            map.remove("ageSeconds");
            for child in map.values_mut() {
                strip_clock_fields(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                strip_clock_fields(child);
            }
        }
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_and_cli_return_the_same_authorized_portfolio() {
    let (alpha, _beta) = two_projects("ac5");
    let project = ProjectContext::open(&alpha).expect("project");
    let state = LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
    let address = start_server(state).await;

    let (status, body) = http_request(address, "GET", "/api/work/portfolio", None);
    assert_eq!(status, 200, "{body}");
    let mut api_view: Value = serde_json::from_str(&body).expect("api json");

    let mut cli_view = run_json(&alpha, &["portfolio", "list", "--json"]);
    strip_clock_fields(&mut api_view);
    strip_clock_fields(&mut cli_view);
    assert_eq!(api_view, cli_view, "API and CLI portfolios diverge");

    // Editing through the API routes to the same owner service
    // and returns its receipt; the CLI then sees the same state.
    let target = entry(&api_view, "acme/src-a/Alpha/TASK-1@a1");
    let observed = target["fileRevision"]
        .as_str()
        .expect("file revision")
        .to_string();
    let payload = serde_json::json!({
        "link": "acme/src-a/Alpha/TASK-1@a1",
        "status": "In Progress",
        "expectedRevision": observed,
    })
    .to_string();
    let (status, body) = http_request(address, "POST", "/api/work/portfolio/edit", Some(&payload));
    assert_eq!(status, 200, "{body}");
    let report: Value = serde_json::from_str(&body).expect("report json");
    assert!(report["receiptId"]
        .as_str()
        .expect("receipt")
        .starts_with("rcpt-"));
    assert_ne!(report["fileRevision"], observed);

    let after = run_json(&alpha, &["portfolio", "list", "--json"]);
    let edited = entry(&after, "acme/src-a/Alpha/TASK-1@a1");
    assert_eq!(edited["status"], "In Progress");
    assert_eq!(edited["fileRevision"], report["fileRevision"]);

    // Foreign shell scope: empty unknown-coverage view, never
    // the opened project's tasks; restoring scope restores data.
    let (status, shell_body) = http_request(address, "GET", "/api/work/shell?actor=alice", None);
    assert_eq!(status, 200, "{shell_body}");
    let shell: Value = serde_json::from_str(&shell_body).expect("shell json");
    let switch = serde_json::json!({
        "account": "other-tenant", "projectId": "proj-b",
        "sourceId": "src-b", "actor": "alice",
    })
    .to_string();
    let (status, _) = http_request(address, "POST", "/api/work/scope", Some(&switch));
    assert_eq!(status, 200);
    let (status, body) = http_request(address, "GET", "/api/work/portfolio", None);
    assert_eq!(status, 200, "{body}");
    let foreign: Value = serde_json::from_str(&body).expect("foreign json");
    assert_eq!(foreign["totalItems"], 0, "{foreign}");
    assert_eq!(foreign["coverageStatus"], "unknown");
    assert!(!body.contains("Alpha one"), "{body}");

    let restore = serde_json::json!({
        "account": shell["scope"]["account"],
        "projectId": shell["scope"]["projectId"],
        "sourceId": shell["scope"]["sourceId"],
        "actor": "alice",
    })
    .to_string();
    let (status, _) = http_request(address, "POST", "/api/work/scope", Some(&restore));
    assert_eq!(status, 200);
    let (status, body) = http_request(address, "GET", "/api/work/portfolio", None);
    assert_eq!(status, 200, "{body}");
    let restored: Value = serde_json::from_str(&body).expect("restored json");
    assert_eq!(restored["totalItems"], 6, "{restored}");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&_beta);
}

#[tokio::test(flavor = "multi_thread")]
async fn api_portfolio_multi_source_degrades_partial_and_keeps_homonyms_distinct() {
    let (alpha, beta) = two_projects("hdb238api");
    let missing = alpha
        .parent()
        .expect("parent")
        .join("missing-portfolio-hdb238");
    let project = ProjectContext::open(&alpha).expect("project");
    let state = LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
    let address = start_server(state).await;

    // Multi-source portfolio with both healthy projects keeps homonym TASK-1 distinct.
    let both_path = format!(
        "/api/work/portfolio?source={}&source={}",
        alpha.display(),
        beta.display()
    );
    let (status, body) = http_request(address, "GET", &both_path, None);
    assert_eq!(status, 200, "{body}");
    let both: Value = serde_json::from_str(&body).expect("both json");
    assert_eq!(both["coverageStatus"], "complete", "{both}");
    assert_eq!(both["totalItems"], 9, "{both}");
    assert_eq!(entries_by_task_id(&both, "TASK-1").len(), 2, "{both}");

    // Unavailable sibling source marks partial coverage and preserves healthy local work.
    let partial_path = format!(
        "/api/work/portfolio?source={}&source={}",
        alpha.display(),
        missing.display()
    );
    let (status, body) = http_request(address, "GET", &partial_path, None);
    assert_eq!(status, 200, "{body}");
    let partial: Value = serde_json::from_str(&body).expect("partial json");
    assert_eq!(partial["coverageStatus"], "partial", "{partial}");
    assert_eq!(partial["partial"], true, "{partial}");
    assert_eq!(partial["failedSources"], 1, "{partial}");
    assert_eq!(partial["totalItems"], 6, "{partial}");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}
