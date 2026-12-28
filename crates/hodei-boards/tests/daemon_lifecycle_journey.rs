//! HDB-182 characterization of the daemon lifecycle over the
//! public API only: start on a temporary private socket, serve
//! ping/status, stop cleanly through the shutdown op, verify no
//! socket file remains residual and that the same socket and
//! state database can restart and serve again. This file pins,
//! before `daemon/mod.rs` is split into the private `config`,
//! `lifecycle`, `workers` and `metrics` submodules behind its
//! facade, the visible startup/shutdown outcomes: the server
//! task ends successfully, the socket path is gone, a ping then
//! reports not running, and a second life on the same socket
//! answers ping/status again and stops just as cleanly. The
//! refactor must keep every assertion here green unchanged.

#![cfg(unix)]

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hodei_boards::daemon::{request_sync, run_server, DaemonConfig, DaemonError};
use serde_json::{json, Value};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_base(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |delta| delta.as_nanos());
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "hdb182-lifecycle-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

fn test_config(socket_path: PathBuf, state_db_path: PathBuf) -> DaemonConfig {
    DaemonConfig {
        socket_path,
        state_db_path,
        debounce: Duration::from_millis(50),
        recovery_interval: Duration::from_millis(50),
        recovery_concurrency: 8,
        watch_dirs: Vec::new(),
        offline_projects: HashSet::new(),
        project_delays: HashMap::new(),
    }
}

async fn wait_for_ping(socket: &PathBuf) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(ping) = request_sync(socket, &json!({ "op": "ping" })) {
            return ping;
        }
        assert!(
            Instant::now() < deadline,
            "daemon must answer ping on {socket:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn assert_status_serves(socket: &PathBuf, state: &PathBuf) {
    let status = request_sync(socket, &json!({ "op": "status" })).expect("status op");
    assert_eq!(status.get("ok"), Some(&Value::Bool(true)), "{status}");
    assert_eq!(status.get("op"), Some(&json!("status")), "{status}");
    assert!(
        status
            .get("pid")
            .and_then(Value::as_u64)
            .is_some_and(|pid| pid > 0),
        "status must report a live pid: {status}"
    );
    assert_eq!(
        status.get("socket").and_then(Value::as_str),
        Some(socket.display().to_string().as_str()),
        "{status}"
    );
    assert_eq!(
        status.get("state_db").and_then(Value::as_str),
        Some(state.display().to_string().as_str()),
        "{status}"
    );
    let metrics = status.get("metrics").expect("metrics payload");
    assert!(metrics.get("requests_total").is_some(), "{metrics}");
    assert!(metrics.get("recovery_cycles").is_some(), "{metrics}");
}

async fn stop_cleanly(socket: &PathBuf, server: tokio::task::JoinHandle<Result<(), DaemonError>>) {
    let stopping =
        request_sync(socket, &json!({ "op": "shutdown" })).expect("shutdown op must answer");
    assert_eq!(stopping.get("ok"), Some(&Value::Bool(true)), "{stopping}");
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .expect("server must stop promptly after shutdown")
        .expect("server task")
        .expect("server stopped cleanly");
    assert!(
        !socket.exists(),
        "no socket file may remain residual after clean stop: {socket:?}"
    );
    match request_sync(socket, &json!({ "op": "ping" })) {
        Err(DaemonError::NotRunning) => {}
        other => panic!("ping after stop must report not running, got {other:?}"),
    }
}

/// One full life (and a second identical one) over the public
/// API: start on a temporary socket, serve ping/status, shut
/// down cleanly with no residual socket, then restart on the
/// same socket and state database and repeat the same stop.
#[tokio::test(flavor = "multi_thread")]
async fn clean_shutdown_removes_socket_and_same_socket_restarts() {
    let base = temp_base("cycle");
    let socket = base.join("run").join("hodei-boards").join("daemon.sock");
    let state = base.join("state").join("daemon.db");
    assert!(!socket.exists(), "no socket before the first start");

    let first = tokio::spawn(run_server(test_config(socket.clone(), state.clone())));
    let ping = wait_for_ping(&socket).await;
    assert!(ping
        .get("pid")
        .and_then(Value::as_u64)
        .is_some_and(|pid| pid > 0));
    assert!(socket.exists(), "socket must exist while serving");
    assert_status_serves(&socket, &state);
    stop_cleanly(&socket, first).await;

    let second = tokio::spawn(run_server(test_config(socket.clone(), state.clone())));
    let ping = wait_for_ping(&socket).await;
    assert!(ping
        .get("pid")
        .and_then(Value::as_u64)
        .is_some_and(|pid| pid > 0));
    assert!(socket.exists(), "socket must exist after the restart");
    assert_status_serves(&socket, &state);
    stop_cleanly(&socket, second).await;

    let _ = std::fs::remove_dir_all(&base);
}
