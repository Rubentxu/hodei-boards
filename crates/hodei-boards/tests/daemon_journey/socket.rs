//! Socket cycle: on-demand start on a private owner-only socket
//! while the direct CLI keeps working with the daemon stopped,
//! notice bursts grouped into one batch over the socket, ping
//! latency and memory at rest and under load, the user-service
//! install that only an explicit action performs, and the daemon
//! help surface. The shared fixtures live in the parent module.

use super::*;

#[test]
fn on_demand_start_private_socket_and_direct_cli_survives_stop() {
    let fx = Fixture::new("ondemand");
    assert!(!fx.socket.exists(), "no socket before on-demand start");
    fx.start(&[]);
    #[cfg(unix)]
    {
        assert_eq!(
            mode_of(&fx.runtime.join("hodei-boards")),
            0o700,
            "daemon dir owner-only"
        );
        assert_eq!(mode_of(&fx.socket), 0o600, "socket owner-only");
    }
    let mut client = fx.client();
    let ping = client.call_ok(&json!({ "op": "ping" }));
    assert!(ping
        .get("pid")
        .and_then(Value::as_u64)
        .is_some_and(|pid| pid > 0));

    fx.stop();
    assert!(!fx.socket.exists(), "socket removed after stop");
    let refused = fx.daemon_cli(&["ping"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("not running"));

    // Direct CLI path: identical work with the daemon stopped.
    let project = fx.base.join("project");
    fs::create_dir_all(&project).expect("project dir");
    let init = binary()
        .current_dir(&project)
        .args([
            "init",
            "Probe",
            "--defaults",
            "--agent-instructions",
            "none",
            "--no-git",
        ])
        .output()
        .expect("init probe project");
    assert!(init.status.success(), "init failed: {init:?}");
    let list = binary()
        .current_dir(&project)
        .args(["task", "list"])
        .output()
        .expect("direct task list with daemon stopped");
    assert!(
        list.status.success(),
        "direct CLI must work without the daemon: {}",
        String::from_utf8_lossy(&list.stderr)
    );

    // Starting again is on demand and installs no user service.
    fx.start(&[]);
    let unit = fx.config_home.join("systemd/user/hodei-boards.service");
    assert!(!unit.exists(), "daemon start must never install a service");
    assert!(fx
        .client()
        .call_ok(&json!({ "op": "ping" }))
        .get("pid")
        .is_some());
}

#[test]
fn burst_of_notices_groups_into_one_batch() {
    let fx = Fixture::new("burst");
    fx.start(&["--debounce-ms", "80"]);
    let mut client = fx.client();
    for index in 0..30 {
        client.write_line(&json!({
            "op": "notify", "project": "proj-a", "detail": format!("notice-{index}"),
        }));
    }
    let mut batch_ids = std::collections::HashSet::new();
    for _ in 0..30 {
        let response = client.read_line();
        assert_eq!(
            response.get("ok"),
            Some(&Value::Bool(true)),
            "response: {response}"
        );
        assert_eq!(response.get("batch_size"), Some(&json!(30)));
        batch_ids.insert(response.get("batch_id").cloned().unwrap());
    }
    assert_eq!(
        batch_ids.len(),
        1,
        "one burst must flush as one batch: {batch_ids:?}"
    );
    let status = fx.status().expect("status");
    let metrics = &status["metrics"];
    eprintln!(
        "burst: batches={} coalesced={} last_latency_ms={}",
        metrics["batches_total"], metrics["coalesced_events"], metrics["last_batch_latency_ms"]
    );
    assert_eq!(metrics["batches_total"], json!(1));
    assert_eq!(metrics["notifies_total"], json!(30));
    assert_eq!(metrics["coalesced_events"], json!(29));
    assert!(
        metrics["last_batch_latency_ms"].as_u64().unwrap_or(0) >= 50,
        "batch latency must reflect the debounce window: {metrics}"
    );
}

fn ping_average(fx: &Fixture, rounds: usize) -> (Duration, Duration) {
    let mut client = fx.client();
    let mut total = Duration::ZERO;
    let mut max = Duration::ZERO;
    for _ in 0..rounds {
        let started = Instant::now();
        client.call_ok(&json!({ "op": "ping" }));
        let elapsed = started.elapsed();
        total += elapsed;
        max = max.max(elapsed);
    }
    (total / rounds as u32, max)
}

#[test]
fn latency_and_memory_at_rest_and_under_load() {
    let fx = Fixture::new("metrics");
    fx.start(&["--debounce-ms", "30"]);
    let (idle_avg, idle_max) = ping_average(&fx, 5);
    let idle_status = fx.status().expect("idle status");
    let idle_rss = idle_status["rss_kb"]
        .as_u64()
        .expect("rss at rest reported");
    eprintln!(
        "rest: ping_avg_ms={} ping_max_ms={} rss_kb={}",
        idle_avg.as_millis(),
        idle_max.as_millis(),
        idle_rss
    );
    assert!(
        idle_avg < Duration::from_millis(250),
        "idle ping avg {idle_avg:?}"
    );
    assert!(idle_rss > 0, "rss at rest must be reported");
    assert!(
        idle_rss < 512 * 1024,
        "rss at rest {idle_rss} KiB exceeds bound"
    );

    // Load: a 200-notice burst grouped as one batch, then a
    // 200-event remote page persisted by cursor.
    let mut client = fx.client();
    let started = Instant::now();
    for index in 0..200 {
        client.write_line(&json!({
            "op": "notify", "project": "proj-load", "detail": format!("n{index}"),
        }));
    }
    for _ in 0..200 {
        let response = client.read_line();
        assert_eq!(response.get("batch_size"), Some(&json!(200)));
    }
    let burst_elapsed = started.elapsed();
    eprintln!("load burst: elapsed_ms={}", burst_elapsed.as_millis());
    assert!(burst_elapsed < Duration::from_secs(10));

    let src = source("acme", "src-load");
    let events: Vec<Value> = (1..=200_u64)
        .map(|seq| upsert(seq, &format!("HDB-{seq}"), &format!("doc-{seq}")))
        .collect();
    let started = Instant::now();
    let applied = client.call_ok(&recover_request("acme", &src, 200, events));
    let page_elapsed = started.elapsed();
    eprintln!(
        "load page: elapsed_ms={} inserted={} cursor={}",
        page_elapsed.as_millis(),
        applied["inserted"],
        applied["cursor_sequence"]
    );
    assert_eq!(applied["inserted"], json!(200));
    assert_eq!(applied["cursor_sequence"], json!(200));
    assert!(page_elapsed < Duration::from_secs(10));

    let (load_avg, load_max) = ping_average(&fx, 5);
    let load_status = fx.status().expect("load status");
    let load_rss = load_status["rss_kb"]
        .as_u64()
        .expect("rss under load reported");
    eprintln!(
        "under load: ping_avg_ms={} ping_max_ms={} rss_kb={} batches={} coalesced={} last_batch_latency_ms={}",
        load_avg.as_millis(),
        load_max.as_millis(),
        load_rss,
        load_status["metrics"]["batches_total"],
        load_status["metrics"]["coalesced_events"],
        load_status["metrics"]["last_batch_latency_ms"]
    );
    assert!(
        load_avg < Duration::from_millis(500),
        "load ping avg {load_avg:?}"
    );
    assert!(
        load_rss > 0 && load_rss < 512 * 1024,
        "rss under load {load_rss} KiB"
    );
    assert_eq!(load_status["metrics"]["batches_total"], json!(1));
    assert_eq!(load_status["metrics"]["coalesced_events"], json!(199));
}

#[test]
fn service_install_is_explicit_only() {
    let fx = Fixture::new("service");
    fx.start(&[]);
    let unit = fx.config_home.join("systemd/user/hodei-boards.service");
    assert!(!unit.exists(), "start must not install the service");
    let pid_before = fx.status().expect("status before install")["pid"].clone();

    let dry = fx.daemon_cli(&[
        "install-service",
        "--config-home",
        fx.config_home.display().to_string().as_str(),
        "--dry-run",
    ]);
    assert!(dry.status.success(), "dry-run install failed: {dry:?}");
    let dry_text = String::from_utf8_lossy(&dry.stdout).to_string();
    assert!(
        dry_text.contains("ExecStart="),
        "dry run must print the unit: {dry_text}"
    );
    assert!(
        dry_text.contains("daemon run"),
        "unit must run the daemon: {dry_text}"
    );
    assert!(!unit.exists(), "dry run must not write the unit");

    let installed = fx.daemon_cli(&[
        "install-service",
        "--config-home",
        fx.config_home.display().to_string().as_str(),
    ]);
    assert!(installed.status.success(), "install failed: {installed:?}");
    assert!(unit.exists(), "explicit install must write the unit");
    let text = fs::read_to_string(&unit).expect("read unit");
    assert!(text.contains("[Unit]"), "unit text: {text}");
    assert!(text.contains("[Service]"), "unit text: {text}");
    assert!(
        text.contains(&fx.socket.display().to_string()),
        "unit must point at the socket: {text}"
    );

    // Installing neither restarts nor replaces the running daemon.
    let pid_after = fx.status().expect("status after install")["pid"].clone();
    assert_eq!(pid_before, pid_after, "install must not restart the daemon");
}

#[test]
fn daemon_help_prints_usage() {
    for args in [&["daemon", "--help"][..], &["daemon"][..]] {
        let output = binary().args(args).output().expect("run daemon help");
        assert!(output.status.success(), "daemon help failed: {output:?}");
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        assert!(
            text.contains("Usage: hodei-boards daemon"),
            "help text: {text}"
        );
        assert!(
            text.contains("install-service"),
            "help lists service command: {text}"
        );
    }
    let top = binary().arg("--help").output().expect("run top help");
    assert!(top.status.success());
    assert!(
        String::from_utf8_lossy(&top.stdout).contains("daemon start|stop|status"),
        "top-level help must list the daemon command"
    );
}
