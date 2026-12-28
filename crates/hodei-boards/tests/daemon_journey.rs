//! Daemon journeys (HDB-84 / DIST-DAE1) over real processes and a
//! real private Unix socket: on-demand start with owner-only
//! permissions while the direct CLI keeps working with the daemon
//! stopped, burst grouping, cursor recovery across a restart,
//! offline projects that never fetch, slow-project isolation,
//! latency and memory at rest and under load, Markdown observation,
//! and a user-service install that only an explicit action performs.
//! HDB-103 adds the metric separation check: periodic cycles with
//! no provider read cursors without counting recoveries.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
}

fn source(account: &str, name: &str) -> String {
    hodei_hrn::Hrn::new("hodei", "boards", "global", account, "BacklogSource", name)
        .expect("source hrn")
        .canonical()
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).expect("metadata").mode() & 0o777
}

struct Fixture {
    base: PathBuf,
    runtime: PathBuf,
    state: PathBuf,
    socket: PathBuf,
    config_home: PathBuf,
    pid: std::cell::Cell<Option<u32>>,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |delta| delta.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "hdb84-journey-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("fixture base");
        let runtime = base.join("run");
        let socket = runtime.join("hodei-boards").join("daemon.sock");
        Self {
            state: base.join("state").join("daemon.db"),
            config_home: base.join("config"),
            socket,
            runtime,
            base,
            pid: std::cell::Cell::new(None),
        }
    }

    fn daemon_cli(&self, args: &[&str]) -> std::process::Output {
        let mut full: Vec<String> = vec!["daemon".to_string()];
        full.extend(args.iter().map(|arg| arg.to_string()));
        full.extend([
            "--runtime-dir".to_string(),
            self.runtime.display().to_string(),
            "--state".to_string(),
            self.state.display().to_string(),
        ]);
        binary().args(&full).output().expect("run daemon cli")
    }

    fn start(&self, extra: &[&str]) {
        let mut args = vec!["start"];
        args.extend_from_slice(extra);
        let output = self.daemon_cli(&args);
        assert!(
            output.status.success(),
            "daemon start failed: {} {:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(self.socket.exists(), "socket must exist after start");
        if let Ok(status) = self.status() {
            if let Some(pid) = status.get("pid").and_then(Value::as_u64) {
                self.pid.set(Some(pid as u32));
            }
        }
    }

    fn stop(&self) {
        let _ = self.daemon_cli(&["stop"]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.socket.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        if self.socket.exists() {
            if let Some(pid) = self.pid.get() {
                let _ = Command::new("kill").arg(pid.to_string()).output();
            }
        }
    }

    fn status(&self) -> Result<Value, String> {
        let mut client = SocketClient::connect(&self.socket)?;
        client.call(&json!({ "op": "status" }))
    }

    fn client(&self) -> SocketClient {
        SocketClient::connect(&self.socket).expect("connect daemon socket")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.base);
    }
}

struct SocketClient {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

impl SocketClient {
    fn connect(socket: &Path) -> Result<Self, String> {
        let stream = UnixStream::connect(socket).map_err(|error| error.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .map_err(|error| error.to_string())?;
        let writer = stream.try_clone().map_err(|error| error.to_string())?;
        Ok(Self {
            writer,
            reader: BufReader::new(stream),
        })
    }

    fn write_line(&mut self, value: &Value) {
        let mut line = value.to_string();
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .expect("write request");
        self.writer.flush().expect("flush request");
    }

    fn read_line(&mut self) -> Value {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line).expect("read response");
        assert!(read > 0, "daemon closed the connection without answering");
        serde_json::from_str(line.trim()).expect("response is JSON")
    }

    fn call(&mut self, request: &Value) -> Result<Value, String> {
        self.write_line(request);
        Ok(self.read_line())
    }

    fn call_ok(&mut self, request: &Value) -> Value {
        let response = self.call(request).expect("daemon round trip");
        assert_eq!(
            response.get("ok"),
            Some(&Value::Bool(true)),
            "response: {response}"
        );
        response
    }
}

fn recover_request(
    account: &str,
    source_key: &str,
    revision_seq: u64,
    events: Vec<Value>,
) -> Value {
    json!({
        "op": "recover", "account": account, "source": source_key,
        "ref": "refs/heads/main", "revision_seq": revision_seq,
        "complete": true, "events": events,
    })
}

fn upsert(sequence: u64, item: &str, content: &str) -> Value {
    json!({ "sequence": sequence, "item": item, "content": content })
}

fn tombstone(sequence: u64, item: &str) -> Value {
    json!({ "sequence": sequence, "item": item, "tombstone": true })
}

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
fn markdown_watch_groups_file_changes() {
    let fx = Fixture::new("watch");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    fs::write(watch_dir.join("a.md"), "# Alpha\ninitial\n").expect("write a.md");
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);

    // Rapid Markdown edits: a content change plus a new file.
    fs::write(
        watch_dir.join("a.md"),
        "# Alpha\nchanged body with more text\n",
    )
    .expect("edit a.md");
    fs::write(watch_dir.join("b.md"), "# Beta\nnew document\n").expect("write b.md");

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut observed: Option<Value> = None;
    while Instant::now() < deadline {
        match fx.status() {
            Ok(status) => {
                let batches = status["metrics"]["batches_total"].as_u64().unwrap_or(0);
                let notifies = status["metrics"]["notifies_total"].as_u64().unwrap_or(0);
                if batches >= 1 && notifies >= 1 {
                    observed = Some(status);
                    break;
                }
            }
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let status = observed.expect("Markdown changes must reach the daemon as grouped batches");
    eprintln!(
        "watch: notifies={} batches={} coalesced={}",
        status["metrics"]["notifies_total"],
        status["metrics"]["batches_total"],
        status["metrics"]["coalesced_events"]
    );
}

fn metric(status: &Value, key: &str) -> u64 {
    status["metrics"][key].as_u64().unwrap_or(0)
}

/// Polls daemon status until `pred` holds (10 s deadline).
fn wait_until(fx: &Fixture, what: &str, mut pred: impl FnMut(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(status) = fx.status() {
            if pred(&status) {
                return status;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}; last status: {:?}",
            fx.status()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// AC1 (HDB-104): one create plus twenty content edits landing in
/// the same watch cycle must not be announced as a partial sample.
/// When the daemon's bounded sample cannot cover the burst, it
/// emits a single whole-project invalidation instead, and the
/// snapshot advances past the compensated change (no repeat).
#[test]
fn watch_overflow_invalidates_project_instead_of_partial_notices() {
    let fx = Fixture::new("watch1");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    for index in 0..20 {
        fs::write(
            watch_dir.join(format!("f{index:02}.md")),
            format!("# F{index}\nversion one\n"),
        )
        .expect("seed file");
    }
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);
    // Let the watcher take its baseline snapshot.
    std::thread::sleep(Duration::from_millis(600));

    // One cycle: create one file and edit the other twenty.
    fs::write(watch_dir.join("new.md"), "# New\nbrand new\n").expect("create new.md");
    for index in 0..20 {
        fs::write(
            watch_dir.join(format!("f{index:02}.md")),
            format!("# F{index}\nversion two with a longer body {index}\n"),
        )
        .expect("edit file");
    }

    let status = wait_until(&fx, "change_overflow invalidation", |status| {
        metric(status, "watch_invalidations_total") >= 1
    });
    eprintln!(
        "watch-overflow: invalidations={} notifies={} batches={}",
        metric(&status, "watch_invalidations_total"),
        metric(&status, "notifies_total"),
        metric(&status, "batches_total")
    );
    let invalidations = metric(&status, "watch_invalidations_total");
    assert!(
        invalidations >= 1,
        "partial sample must invalidate: {status}"
    );

    // The invalidation compensated the burst: with no further
    // edits, later polls announce nothing more (no repeat spam,
    // no silently stranded remainder surfacing piecemeal).
    let notifies = metric(&status, "notifies_total");
    std::thread::sleep(Duration::from_millis(800));
    let settled = fx.status().expect("settled status");
    assert_eq!(
        metric(&settled, "watch_invalidations_total"),
        invalidations,
        "invalidation must not repeat without new changes: {settled}"
    );
    assert_eq!(
        metric(&settled, "notifies_total"),
        notifies,
        "no further notices without new changes: {settled}"
    );
}

/// AC2 (HDB-104) journey leg: a burst of one hundred changed files
/// exceeds the bounded sample, so a single invalidation is emitted
/// and the recovery signal stands on its own — no further edit is
/// needed to trigger it. The lost-send leg (a failed enqueue must
/// freeze the snapshot and retry on the next poll, again without
/// waiting for another edit) is covered deterministically by the
/// daemon unit tests with a dead channel.
#[test]
fn watch_hundred_file_burst_invalidates_without_another_edit() {
    let fx = Fixture::new("watch2");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    fs::write(watch_dir.join("seed.md"), "# Seed\n").expect("seed file");
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);
    std::thread::sleep(Duration::from_millis(600));

    for index in 0..100 {
        fs::write(
            watch_dir.join(format!("bulk{index:03}.md")),
            format!("# Bulk {index}\n"),
        )
        .expect("bulk file");
    }
    // No further filesystem change after the burst: recovery must
    // be triggered by the invalidation signal itself.
    let status = wait_until(&fx, "hundred-file invalidation", |status| {
        metric(status, "watch_invalidations_total") >= 1
    });
    eprintln!(
        "watch-hundred: invalidations={} notifies={}",
        metric(&status, "watch_invalidations_total"),
        metric(&status, "notifies_total")
    );
    assert!(
        metric(&status, "notifies_total") <= 64 + 1,
        "announcements stay bounded even for a hundred-file burst: {status}"
    );
    let invalidations = metric(&status, "watch_invalidations_total");
    std::thread::sleep(Duration::from_millis(800));
    let settled = fx.status().expect("settled status");
    assert_eq!(
        metric(&settled, "watch_invalidations_total"),
        invalidations,
        "one burst, one invalidation: {settled}"
    );
}

/// AC3 (HDB-104): a directory that cannot be read (here: replaced
/// by a regular file, so reading it fails for any user) is not an
/// empty directory. No per-file deletions may be announced for it;
/// a single read-error invalidation is emitted for the episode.
/// Once the directory is readable again and truly empty, the real
/// deletions of its former files are announced.
#[test]
fn watch_unreadable_dir_is_not_empty_no_false_deletions() {
    let fx = Fixture::new("watch3");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    for name in ["a.md", "b.md", "c.md"] {
        fs::write(watch_dir.join(name), format!("# {name}\n")).expect("seed file");
    }
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);
    std::thread::sleep(Duration::from_millis(600));
    let baseline = fx.status().expect("baseline status");
    let base_notifies = metric(&baseline, "notifies_total");
    let base_invalidations = metric(&baseline, "watch_invalidations_total");
    eprintln!(
        "watch-unreadable baseline: notifies={} invalidations={}",
        base_notifies, base_invalidations
    );

    // Make the watched path unreadable as a directory.
    fs::remove_dir_all(&watch_dir).expect("remove watch dir");
    fs::write(&watch_dir, "not a directory\n").expect("replace with file");

    let status = wait_until(&fx, "read-error invalidation", |status| {
        metric(status, "watch_invalidations_total") > base_invalidations
    });
    eprintln!(
        "watch-unreadable: invalidations={} notifies={} (baseline notifies={})",
        metric(&status, "watch_invalidations_total"),
        metric(&status, "notifies_total"),
        base_notifies
    );
    assert_eq!(
        metric(&status, "notifies_total"),
        base_notifies + 1,
        "only the single invalidation notice; zero false deletions: {status}"
    );

    // The episode is announced once, not on every poll.
    std::thread::sleep(Duration::from_millis(800));
    let during = fx.status().expect("status during unreadable episode");
    assert_eq!(
        metric(&during, "watch_invalidations_total"),
        base_invalidations + 1,
        "read-error invalidation emitted once per episode: {during}"
    );
    assert_eq!(
        metric(&during, "notifies_total"),
        base_notifies + 1,
        "still no false deletions while unreadable: {during}"
    );

    // Readable and truly empty again: the three real deletions are
    // now announced as ordinary bounded notices.
    fs::remove_file(&watch_dir).expect("remove placeholder file");
    fs::create_dir_all(&watch_dir).expect("recreate empty dir");
    let restored = wait_until(&fx, "true deletions after restore", |status| {
        metric(status, "notifies_total") >= base_notifies + 1 + 3
    });
    eprintln!(
        "watch-unreadable restored: invalidations={} notifies={}",
        metric(&restored, "watch_invalidations_total"),
        metric(&restored, "notifies_total")
    );
    assert_eq!(
        metric(&restored, "watch_invalidations_total"),
        base_invalidations + 1,
        "restoring an empty dir needs no new invalidation: {restored}"
    );
}

/// HDB-185 characterization journey: pins the current watch
/// semantics end to end through the public daemon (real
/// process, real watched tree, status metrics) before the
/// signature comparison is separated from notice delivery.
/// Leg 1: one creation plus one content edit in the same cycle,
/// within both caps, announce both changes (today's behaviour,
/// no stronger guarantee invented). Leg 2: a dangling symlink
/// does not freeze the tree (an edit elsewhere is announced)
/// and removing it is announced as a deletion, with no
/// invalidation either time. Leg 3: a burst of nine content
/// edits exceeds the content cap of eight, so the cycle emits
/// exactly one whole-project invalidation notice instead of a
/// partial sample. The refactor must repeat this identical
/// result; a mutant that drops the simultaneous creation (or
/// the simultaneous edit) already fails leg 1.
#[test]
fn watch_create_edit_burst_and_dangling_symlink_semantics_journey() {
    let fx = Fixture::new("watch185");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    fs::write(watch_dir.join("a.md"), "# Alpha\ninitial\n").expect("write a.md");
    for index in 0..9 {
        fs::write(
            watch_dir.join(format!("e{index:02}.md")),
            format!("# E{index}\nversion one\n"),
        )
        .expect("seed file");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("nowhere.md", watch_dir.join("dangling.md"))
        .expect("create dangling symlink");
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);
    // Let the watcher take its baseline snapshot.
    std::thread::sleep(Duration::from_millis(600));
    let baseline = fx.status().expect("baseline status");
    let base_notifies = metric(&baseline, "notifies_total");
    let base_invalidations = metric(&baseline, "watch_invalidations_total");
    eprintln!(
        "watch185 baseline: notifies={} invalidations={}",
        base_notifies, base_invalidations
    );

    // Leg 1: creation plus edit in the same cycle, within caps.
    fs::write(watch_dir.join("new.md"), "# New\nbrand new\n").expect("create new.md");
    fs::write(
        watch_dir.join("a.md"),
        "# Alpha\nchanged body with more text\n",
    )
    .expect("edit a.md");
    let after_create_edit = wait_until(&fx, "simultaneous create and edit notices", |status| {
        metric(status, "notifies_total") >= base_notifies + 2
    });
    assert_eq!(
        metric(&after_create_edit, "notifies_total"),
        base_notifies + 2,
        "creation and edit in one cycle announce both changes: {after_create_edit}"
    );
    assert_eq!(
        metric(&after_create_edit, "watch_invalidations_total"),
        base_invalidations,
        "a within-caps mixed cycle needs no invalidation: {after_create_edit}"
    );
    let mut expected_notifies = base_notifies + 2;

    // Leg 2: the dangling symlink is an ordinary entry. An edit
    // elsewhere is still announced (the tree is not frozen) and
    // removing the symlink is announced as a deletion; neither
    // leg invalidates the project.
    #[cfg(unix)]
    {
        fs::write(
            watch_dir.join("a.md"),
            "# Alpha\nsecond change with even more text\n",
        )
        .expect("edit a.md again");
        let after_edit = wait_until(&fx, "edit announced despite dangling symlink", |status| {
            metric(status, "notifies_total") >= expected_notifies + 1
        });
        assert_eq!(
            metric(&after_edit, "notifies_total"),
            expected_notifies + 1,
            "edit announced while the dangling symlink exists: {after_edit}"
        );
        assert_eq!(
            metric(&after_edit, "watch_invalidations_total"),
            base_invalidations,
            "a dangling symlink is not a read failure: {after_edit}"
        );
        expected_notifies += 1;

        fs::remove_file(watch_dir.join("dangling.md")).expect("remove dangling symlink");
        let after_removal = wait_until(&fx, "dangling symlink removal notice", |status| {
            metric(status, "notifies_total") >= expected_notifies + 1
        });
        assert_eq!(
            metric(&after_removal, "notifies_total"),
            expected_notifies + 1,
            "symlink removal announced as a deletion: {after_removal}"
        );
        assert_eq!(
            metric(&after_removal, "watch_invalidations_total"),
            base_invalidations,
            "symlink removal needs no invalidation: {after_removal}"
        );
        expected_notifies += 1;
    }

    // Leg 3: nine simultaneous content edits exceed the content
    // cap of eight, so the whole cycle collapses to exactly one
    // invalidation notice.
    for index in 0..9 {
        fs::write(
            watch_dir.join(format!("e{index:02}.md")),
            format!("# E{index}\nversion two with a longer body\n"),
        )
        .expect("edit burst file");
    }
    let after_burst = wait_until(&fx, "over-cap burst invalidation", |status| {
        metric(status, "watch_invalidations_total") >= base_invalidations + 1
    });
    assert_eq!(
        metric(&after_burst, "watch_invalidations_total"),
        base_invalidations + 1,
        "an over-cap burst invalidates exactly once: {after_burst}"
    );
    assert_eq!(
        metric(&after_burst, "notifies_total"),
        expected_notifies + 1,
        "the burst announces only the single invalidation notice: {after_burst}"
    );
    eprintln!(
        "watch185: notifies={} invalidations={}",
        metric(&after_burst, "notifies_total"),
        metric(&after_burst, "watch_invalidations_total")
    );

    // The invalidation compensated the burst: with no further
    // edits, later polls announce nothing more.
    let notifies = metric(&after_burst, "notifies_total");
    let invalidations = metric(&after_burst, "watch_invalidations_total");
    std::thread::sleep(Duration::from_millis(800));
    let settled = fx.status().expect("settled status");
    assert_eq!(
        metric(&settled, "notifies_total"),
        notifies,
        "no further notices without new changes: {settled}"
    );
    assert_eq!(
        metric(&settled, "watch_invalidations_total"),
        invalidations,
        "invalidation must not repeat without new changes: {settled}"
    );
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
