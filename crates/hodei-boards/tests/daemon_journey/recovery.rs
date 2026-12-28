//! Recovery: cursor recovery surviving restart and reconnect,
//! the CLI start/stop cycle preserving the DT-07 recovery
//! metrics, offline projects that never fetch, and slow-project
//! isolation. The shared fixtures live in the parent module.

use super::*;

#[test]
fn cursor_recovery_survives_restart_and_reconnect() {
    let fx = Fixture::new("cursor");
    let src = source("acme", "src-a");
    fx.start(&["--recovery-interval-ms", "200"]);
    let mut client = fx.client();
    let first = client.call_ok(&recover_request(
        "acme",
        &src,
        2,
        vec![upsert(1, "HDB-1", "doc-v1"), tombstone(2, "HDB-2")],
    ));
    assert_eq!(first["decision"], json!("apply"));
    assert_eq!(first["inserted"], json!(2));
    assert_eq!(first["cursor_sequence"], json!(2));
    let replay = client.call_ok(&recover_request(
        "acme",
        &src,
        2,
        vec![upsert(1, "HDB-1", "doc-v1"), tombstone(2, "HDB-2")],
    ));
    assert_eq!(replay["decision"], json!("up-to-date"));
    assert_eq!(replay["duplicates"], json!(2));
    assert_eq!(replay["cursor_sequence"], json!(2));

    // Restart: the persisted cursor, not process memory, resumes.
    fx.stop();
    fx.start(&["--recovery-interval-ms", "200"]);
    let mut client = fx.client();
    let resumed = client.call_ok(&json!({
        "op": "resume", "account": "acme", "source": src,
        "ref": "refs/heads/main", "after": 1,
    }));
    assert_eq!(resumed["cursor_sequence"], json!(2));
    assert_eq!(resumed["missed_count"], json!(1));
    assert_eq!(resumed["missed"][0]["sequence"], json!(2));
    assert_eq!(resumed["missed"][0]["tombstone"], json!(true));

    let forward = client.call_ok(&recover_request(
        "acme",
        &src,
        4,
        vec![upsert(3, "HDB-3", "doc-3"), upsert(4, "HDB-4", "doc-4")],
    ));
    assert_eq!(forward["decision"], json!("apply"));
    assert_eq!(forward["cursor_sequence"], json!(4));

    // A jumped page persists nothing past the gap and flags rebuild.
    let gap = client.call_ok(&recover_request(
        "acme",
        &src,
        6,
        vec![upsert(6, "HDB-6", "doc-6")],
    ));
    assert_eq!(gap["decision"], json!("gap"));
    assert_eq!(gap["expected_next"], json!(5));
    assert_eq!(gap["prefix_persisted"], json!(0));
    assert_eq!(gap["cursor_sequence"], json!(4));
    assert_eq!(gap["needs_rebuild"], json!(true));

    let after_gap = client.call_ok(&json!({
        "op": "resume", "account": "acme", "source": src,
        "ref": "refs/heads/main", "after": 4,
    }));
    assert_eq!(after_gap["missed_count"], json!(0));
    assert_eq!(after_gap["needs_rebuild"], json!(true));
    assert_eq!(after_gap["cursor_sequence"], json!(4));

    // Periodic recovery cycles run against the durable store.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut cycles = 0_u64;
    while Instant::now() < deadline {
        let status = fx.status().expect("status");
        cycles = status["metrics"]["recovery_cycles"].as_u64().unwrap_or(0);
        if cycles >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(cycles >= 1, "periodic cursor recovery must cycle");

    // HDB-103 metric separation over the real socket: this daemon
    // has no page provider registered, so its periodic cycles only
    // read the persisted cursor. Reads and scheduler cycles advance
    // while effective recoveries stay at zero — reading a cursor is
    // never presented as a recovery.
    let status = fx.status().expect("status");
    let metrics = &status["metrics"];
    eprintln!(
        "periodic: cycles={} cursor_reads={} recoveries={} failures={}",
        metrics["recovery_cycles"],
        metrics["cursor_reads_total"],
        metrics["recoveries_total"],
        metrics["recovery_failures_total"]
    );
    assert!(
        metrics["cursor_reads_total"].as_u64().unwrap_or(0) >= 1,
        "periodic cycles must read the durable cursor: {metrics}"
    );
    assert_eq!(
        metrics["recoveries_total"],
        json!(0),
        "no provider pages were fetched, so no recovery may be counted"
    );
    assert_eq!(metrics["recovery_failures_total"], json!(0));
}

/// AC3 (HDB-121): a real CLI start/stop cycle leaves no socket
/// behind and preserves the DT-07 (HDB-120) surface over the
/// wire: the configured concurrency budget caps the observed
/// active recoveries, the pending gauge drains to zero, and the
/// separated counters (cancelled, worker failures, interrupted
/// cycles) stay distinct from completed cycles and cursor reads.
#[test]
fn cli_start_stop_leaves_socket_clean_and_preserves_dt07_metrics() {
    let fx = Fixture::new("dt08clean");
    let src = source("acme", "src-dt08clean");
    fx.start(&[
        "--recovery-interval-ms",
        "200",
        "--recovery-concurrency",
        "2",
    ]);
    assert!(fx.socket.exists(), "socket must exist after start");
    let mut client = fx.client();
    let applied = client.call_ok(&recover_request(
        "acme",
        &src,
        1,
        vec![upsert(1, "HDB-1", "doc")],
    ));
    assert_eq!(applied["decision"], json!("apply"));

    // Wait for at least one periodic recovery cycle over the
    // real socket, then read the DT-07 gauges from status.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut cycles = 0_u64;
    while Instant::now() < deadline {
        let status = fx.status().expect("status");
        cycles = status["metrics"]["recovery_cycles"].as_u64().unwrap_or(0);
        if cycles >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(cycles >= 1, "periodic recovery must cycle");
    let status = fx.status().expect("status");
    let metrics = &status["metrics"];
    assert!(
        metrics["recovery_active_max"].as_u64().unwrap_or(u64::MAX) <= 2,
        "configured budget of 2 must cap active recoveries: {metrics}"
    );
    assert_eq!(
        metrics["recovery_pending"],
        json!(0),
        "the admission gauge must drain after the cycle: {metrics}"
    );
    assert_eq!(metrics["recovery_tasks_cancelled_total"], json!(0));
    assert_eq!(metrics["recovery_worker_failures_total"], json!(0));
    assert_eq!(metrics["recovery_cycles_interrupted_total"], json!(0));
    assert!(
        metrics["cursor_reads_total"].as_u64().unwrap_or(0) >= 1,
        "periodic cycles must read the durable cursor: {metrics}"
    );
    assert_eq!(
        metrics["recoveries_total"],
        json!(0),
        "the CLI daemon registers no page provider, so a cursor read is no recovery: {metrics}"
    );

    fx.stop();
    assert!(
        !fx.socket.exists(),
        "stop must leave the socket path clean for the next start"
    );
}

#[test]
fn offline_project_never_fetches() {
    let fx = Fixture::new("offline");
    let offline_src = source("acme", "src-offline");
    let online_src = source("acme", "src-online");
    fx.start(&["--offline-project", &offline_src]);
    let mut client = fx.client();
    let refused = client
        .call(&recover_request(
            "acme",
            &offline_src,
            1,
            vec![upsert(1, "HDB-1", "doc")],
        ))
        .expect("offline recover round trip");
    assert_eq!(refused["ok"], json!(false));
    assert_eq!(refused["code"], json!("OFFLINE_PROJECT"));
    let status = fx.status().expect("status");
    assert_eq!(
        status["metrics"]["fetches_total"],
        json!(0),
        "offline must not fetch"
    );
    assert_eq!(status["metrics"]["offline_refusals"], json!(1));

    let resumed = client.call_ok(&json!({
        "op": "resume", "account": "acme", "source": offline_src,
        "ref": "refs/heads/main", "after": 0,
    }));
    assert_eq!(resumed["cursor_sequence"], Value::Null);
    assert_eq!(resumed["missed_count"], json!(0));

    let applied = client.call_ok(&recover_request(
        "acme",
        &online_src,
        1,
        vec![upsert(1, "HDB-1", "doc")],
    ));
    assert_eq!(applied["decision"], json!("apply"));
    let status = fx.status().expect("status");
    assert_eq!(status["metrics"]["fetches_total"], json!(1));
}

#[test]
fn slow_project_does_not_block_fast_project() {
    let fx = Fixture::new("slow");
    let slow_src = source("acme", "src-slow");
    let fast_src = source("acme", "src-fast");
    let delay_arg = format!("{slow_src}=600");
    fx.start(&["--project-delay", &delay_arg]);
    let socket = fx.socket.clone();

    let slow_socket = socket.clone();
    let slow_thread = std::thread::spawn(move || {
        let mut client = SocketClient::connect(&slow_socket).expect("slow connect");
        let started = Instant::now();
        let response = client.call_ok(&recover_request(
            "acme",
            &slow_src,
            1,
            vec![upsert(1, "HDB-1", "slow-doc")],
        ));
        (started.elapsed(), response)
    });
    // Give the slow project a head start, then send the fast one.
    std::thread::sleep(Duration::from_millis(50));
    let fast_socket = socket.clone();
    let fast_thread = std::thread::spawn(move || {
        let mut client = SocketClient::connect(&fast_socket).expect("fast connect");
        let started = Instant::now();
        let response = client.call_ok(&recover_request(
            "acme",
            &fast_src,
            1,
            vec![upsert(1, "HDB-1", "fast-doc")],
        ));
        (started.elapsed(), response)
    });
    let (slow_elapsed, slow_response) = slow_thread.join().expect("slow thread");
    let (fast_elapsed, fast_response) = fast_thread.join().expect("fast thread");
    eprintln!(
        "isolation: slow_elapsed_ms={} fast_elapsed_ms={}",
        slow_elapsed.as_millis(),
        fast_elapsed.as_millis()
    );
    assert_eq!(slow_response["decision"], json!("apply"));
    assert_eq!(fast_response["decision"], json!("apply"));
    assert!(
        slow_elapsed >= Duration::from_millis(550),
        "slow project must take its configured delay: {slow_elapsed:?}"
    );
    assert!(
        fast_elapsed < Duration::from_millis(500),
        "fast project must not wait for the slow one: {fast_elapsed:?}"
    );
    assert!(fast_elapsed < slow_elapsed, "fast must finish first");
}
