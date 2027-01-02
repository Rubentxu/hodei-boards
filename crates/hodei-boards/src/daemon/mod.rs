//! Optional background sync daemon process (HDB-84 / DIST-DAE1).
//!
//! One optional per-user process serves a private Unix socket in the
//! user runtime directory. It groups bursts of notices per project,
//! observes Markdown directories, receives remote pages, persists
//! them through the ordinary sync staging (so the durable cursor in
//! the store stays the resume authority), recovers missed events
//! by cursor when a client reconnects, and — when a per-source
//! [`crate::daemon::PageProvider`] is registered — periodically fetches the pages
//! missed after the persisted cursor without any socket push
//! (HDB-103). Reading a cursor alone never counts as a recovery.
//! Watch cycles announce a bounded per-path sample or, when a
//! burst exceeds it or a watched directory cannot be read, a
//! single whole-project invalidation (HDB-104). Tree snapshots
//! run on the blocking pool, never on a Tokio worker, and idle
//! directories back off from the base poll interval up to a cap
//! while unchanged; any announced change (or a frozen snapshot
//! awaiting retry) resets the cadence to the base interval, so
//! periodic reconciliation always remains the detection floor
//! (HDB-105).
//! The daemon is an
//! accelerator only: the direct CLI keeps working identically with
//! the process stopped, no mandatory path goes through the socket,
//! and installing a user service is a separate explicit action
//! (`daemon install-service`) that starting the daemon never performs.
//! Split in HDB-182 by reason to change into private
//! submodules: `config` (process configuration, CLI parsing
//! and the service unit), `lifecycle` (shared state, server
//! start/stop and the socket client), `workers` (per-project
//! worker admission) and `metrics` (RSS and the status
//! payload). This facade keeps every original path and the
//! `run_cli` coordination; `recovery`, `observation` and
//! `transport` keep consuming this surface unchanged.

use std::io::Write;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hodei_boards_core::RemoteEvent;
use serde_json::{json, Value};

// Test-only surface for the daemon submodules' `#[cfg(test)]`
// code, which reaches these names through `super::*` (HDB-356
// moved the imports out of the production build, where they
// are unused, without breaking the test build).
#[cfg(test)]
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::{Arc, Mutex};
#[cfg(test)]
use hodei_boards_store::daemon::DaemonMetrics;
#[cfg(test)]
use hodei_boards_store::SqliteOperationStore;
#[cfg(test)]
use recovery::SystemClock;

mod config;
mod lifecycle;
mod metrics;
mod workers;

pub(crate) mod observation;
pub(crate) mod recovery;
pub(crate) mod transport;
pub(crate) mod wake;

pub use config::{
    default_config_home, default_state_db_path, install_service_unit, render_service_unit,
    DaemonConfig, DAEMON_HELP, DEFAULT_RECOVERY_CONCURRENCY,
};
pub use hodei_boards_store::daemon::{PageProvider, PageProviderError};
pub use lifecycle::{ensure_running, request_sync, run_server, run_server_with_providers};
pub use metrics::rss_kb;

pub(crate) use config::parse_daemon_cli;
pub(crate) use lifecycle::Shared;

/// Failures of the daemon process and its client, returned to the
/// caller (never panics on stop, cancel or a vanished socket).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonError {
    /// Invalid daemon input.
    InvalidInput(&'static str),
    /// The daemon socket answered with this error code and message.
    Remote {
        /// Machine-readable error code from the daemon.
        code: String,
        /// Human-readable message from the daemon.
        message: String,
    },
    /// No daemon answered on the socket.
    NotRunning,
    /// Socket, store or filesystem failure.
    Backend(String),
}

impl std::fmt::Display for DaemonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(field) => write!(f, "invalid {field}"),
            Self::Remote { code, message } => write!(f, "{code}: {message}"),
            Self::NotRunning => write!(f, "daemon is not running"),
            Self::Backend(message) => write!(f, "daemon backend failed: {message}"),
        }
    }
}

impl std::error::Error for DaemonError {}

fn backend(message: impl std::fmt::Display) -> DaemonError {
    DaemonError::Backend(message.to_string())
}

fn invalid(field: &'static str) -> DaemonError {
    DaemonError::InvalidInput(field)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |delta| {
            i64::try_from(delta.as_secs()).unwrap_or(i64::MAX)
        })
}

fn err_json(code: &str, message: impl std::fmt::Display) -> Value {
    json!({ "ok": false, "code": code, "message": message.to_string() })
}

fn req_str<'a>(request: &'a Value, field: &'static str) -> Result<&'a str, DaemonError> {
    request
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid(field))
}

fn events_json(events: &[RemoteEvent]) -> Vec<Value> {
    events
        .iter()
        .map(|event| {
            if event.kind().is_tombstone() {
                json!({
                    "sequence": event.sequence(),
                    "item": event.item_id(),
                    "tombstone": true,
                })
            } else {
                json!({
                    "sequence": event.sequence(),
                    "item": event.item_id(),
                    "content": event.kind().content(),
                })
            }
        })
        .collect()
}

fn latency_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn out_line(text: &str) {
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    let _ = writeln!(handle, "{text}");
}

fn fail1(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::from(1)
}

fn print_value_plain(value: &Value) {
    match value.get("op").and_then(Value::as_str) {
        Some("status" | "ping") => {
            let metrics = value.get("metrics");
            let metric = |field: &str| {
                metrics
                    .and_then(|m| m.get(field))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            out_line(&format!(
                "daemon pid={} uptime_secs={} rss_kb={} pending={} known_cursors={}",
                value.get("pid").and_then(Value::as_u64).unwrap_or(0),
                value
                    .get("uptime_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                value
                    .get("rss_kb")
                    .and_then(Value::as_u64)
                    .map_or_else(|| "-".to_string(), |rss| rss.to_string()),
                value
                    .get("pending_notifies")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                value
                    .get("known_cursors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            ));
            out_line(&format!(
                "requests={} notifies={} batches={} coalesced={} fetches={} offline_refusals={} gaps={} recovery_cycles={} cursor_reads={} recoveries={} recovery_failures={} watch_invalidations={} last_batch_latency_ms={} max_batch_latency_ms={} recovery_cycles_interrupted={} recovery_tasks_cancelled={} recovery_worker_failures={} recovery_active_max={} recovery_pending={}",
                metric("requests_total"),
                metric("notifies_total"),
                metric("batches_total"),
                metric("coalesced_events"),
                metric("fetches_total"),
                metric("offline_refusals"),
                metric("gap_refusals"),
                metric("recovery_cycles"),
                metric("cursor_reads_total"),
                metric("recoveries_total"),
                metric("recovery_failures_total"),
                metric("watch_invalidations_total"),
                metric("last_batch_latency_ms"),
                metric("max_batch_latency_ms"),
                metric("recovery_cycles_interrupted_total"),
                metric("recovery_tasks_cancelled_total"),
                metric("recovery_worker_failures_total"),
                metric("recovery_active_max"),
                metric("recovery_pending"),
            ));
        }
        Some("notify") => out_line(&format!(
            "batch_id={} batch_size={} latency_ms={}",
            value.get("batch_id").and_then(Value::as_u64).unwrap_or(0),
            value.get("batch_size").and_then(Value::as_u64).unwrap_or(0),
            value.get("latency_ms").and_then(Value::as_u64).unwrap_or(0),
        )),
        Some("recover") => out_line(&format!(
            "decision={} inserted={} duplicates={} cursor_sequence={} needs_rebuild={} latency_ms={}",
            value.get("decision").and_then(Value::as_str).unwrap_or("?"),
            value.get("inserted").and_then(Value::as_u64).unwrap_or(0),
            value.get("duplicates").and_then(Value::as_u64).unwrap_or(0),
            value
                .get("cursor_sequence")
                .and_then(Value::as_u64)
                .map_or_else(|| "-".to_string(), |seq| seq.to_string()),
            value
                .get("needs_rebuild")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            value.get("latency_ms").and_then(Value::as_u64).unwrap_or(0),
        )),
        Some("resume") => {
            out_line(&format!(
                "cursor_sequence={} needs_rebuild={} missed={}",
                value
                    .get("cursor_sequence")
                    .and_then(Value::as_u64)
                    .map_or_else(|| "-".to_string(), |seq| seq.to_string()),
                value
                    .get("needs_rebuild")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                value
                    .get("missed_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            ));
            if let Some(missed) = value.get("missed").and_then(Value::as_array) {
                for event in missed {
                    out_line(&event.to_string());
                }
            }
        }
        _ => out_line(&value.to_string()),
    }
}

fn print_response(value: &Value, json: bool) {
    if json {
        out_line(&serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()));
    } else {
        print_value_plain(value);
    }
}

/// Runs the `daemon` CLI subcommands. Client subcommands talk to the
/// private socket only; `run` is the foreground server that
/// on-demand start spawns.
pub fn run_cli(args: &[String]) -> ExitCode {
    let cli = match parse_daemon_cli(args) {
        Ok(cli) => cli,
        Err(message) => {
            eprintln!("error: {message}");
            return ExitCode::from(2);
        }
    };
    match cli.subcommand.as_str() {
        "" | "help" => {
            let stdout = std::io::stdout();
            let mut handle = stdout.lock();
            let _ = write!(handle, "{DAEMON_HELP}");
            let _ = handle.flush();
            ExitCode::SUCCESS
        }
        "run" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => return fail1(&error.to_string()),
            };
            match runtime.block_on(run_server(config)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail1(&error.to_string()),
            }
        }
        "start" | "ensure" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            match ensure_running(&config) {
                Ok(()) => match request_sync(&config.socket_path, &json!({ "op": "status" })) {
                    Ok(status) => {
                        print_response(&status, cli.json);
                        ExitCode::SUCCESS
                    }
                    Err(error) => fail1(&error.to_string()),
                },
                Err(error) => fail1(&error.to_string()),
            }
        }
        "ping" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            if cli.ensure {
                if let Err(error) = ensure_running(&config) {
                    return fail1(&error.to_string());
                }
            }
            let started = Instant::now();
            match request_sync(&config.socket_path, &json!({ "op": "ping" })) {
                Ok(mut response) => {
                    let latency = latency_ms(started);
                    if cli.json {
                        if let Some(object) = response.as_object_mut() {
                            object.insert("latency_ms".to_string(), json!(latency));
                        }
                        print_response(&response, true);
                    } else {
                        out_line(&format!(
                            "pong latency_ms={latency} pid={}",
                            response.get("pid").and_then(Value::as_u64).unwrap_or(0)
                        ));
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => fail1(&error.to_string()),
            }
        }
        "status" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            match request_sync(&config.socket_path, &json!({ "op": "status" })) {
                Ok(status) => {
                    print_response(&status, cli.json);
                    ExitCode::SUCCESS
                }
                Err(error) => fail1(&error.to_string()),
            }
        }
        "stop" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            match request_sync(&config.socket_path, &json!({ "op": "shutdown" })) {
                Ok(_) => {
                    for _ in 0..30 {
                        if !config.socket_path.exists() {
                            break;
                        }
                        #[cfg(unix)]
                        if std::os::unix::net::UnixStream::connect(&config.socket_path).is_err() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    out_line("stopped");
                    ExitCode::SUCCESS
                }
                Err(DaemonError::NotRunning) => {
                    out_line("not running");
                    ExitCode::SUCCESS
                }
                Err(error) => fail1(&error.to_string()),
            }
        }
        "notify" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            let Some(project) = cli.project.as_deref().filter(|v| !v.is_empty()) else {
                return fail1("--project <key> is required for daemon notify");
            };
            let request = json!({
                "op": "notify", "project": project,
                "detail": cli.detail.as_deref().unwrap_or(""),
            });
            match request_sync(&config.socket_path, &request) {
                Ok(response) => {
                    print_response(&response, cli.json);
                    ExitCode::SUCCESS
                }
                Err(error) => fail1(&error.to_string()),
            }
        }
        "recover" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            let (Some(account), Some(source), Some(ref_name)) = (
                cli.account.as_deref().filter(|v| !v.is_empty()),
                cli.source.as_deref().filter(|v| !v.is_empty()),
                cli.ref_name.as_deref().filter(|v| !v.is_empty()),
            ) else {
                return fail1("--account, --source and --ref are required for daemon recover");
            };
            let mut request = json!({
                "op": "recover", "account": account, "source": source, "ref": ref_name,
                "complete": !cli.incomplete, "events": cli.events,
            });
            if let Some(hex) = &cli.revision_hex {
                request["revision_hex"] = json!(hex);
            } else if let Some(seq) = cli.revision_seq {
                request["revision_seq"] = json!(seq);
            } else {
                return fail1(
                    "--revision-seq <n> or --revision-hex <hex> is required for daemon recover",
                );
            }
            match request_sync(&config.socket_path, &request) {
                Ok(response) => {
                    print_response(&response, cli.json);
                    ExitCode::SUCCESS
                }
                Err(error) => fail1(&error.to_string()),
            }
        }
        "resume" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            let (Some(account), Some(source), Some(ref_name)) = (
                cli.account.as_deref().filter(|v| !v.is_empty()),
                cli.source.as_deref().filter(|v| !v.is_empty()),
                cli.ref_name.as_deref().filter(|v| !v.is_empty()),
            ) else {
                return fail1("--account, --source and --ref are required for daemon resume");
            };
            let request = json!({
                "op": "resume", "account": account, "source": source, "ref": ref_name,
                "after": cli.after,
            });
            match request_sync(&config.socket_path, &request) {
                Ok(response) => {
                    print_response(&response, cli.json);
                    ExitCode::SUCCESS
                }
                Err(error) => fail1(&error.to_string()),
            }
        }
        "wake" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            let (Some(project), Some(actor)) = (
                cli.project.as_deref().filter(|v| !v.is_empty()),
                cli.actor.as_deref().filter(|v| !v.is_empty()),
            ) else {
                return fail1("--project <root> and --actor <a> are required for daemon wake");
            };
            let request = json!({
                "op": "wake", "project": project, "actor": actor,
                "after": cli.after,
            });
            match request_sync(&config.socket_path, &request) {
                Ok(response) => {
                    print_response(&response, cli.json);
                    ExitCode::SUCCESS
                }
                Err(error) => fail1(&error.to_string()),
            }
        }
        "install-service" => {
            let config = match cli.config() {
                Ok(config) => config,
                Err(error) => return fail1(&error.to_string()),
            };
            let exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(error) => return fail1(&error.to_string()),
            };
            if cli.dry_run {
                let unit = render_service_unit(&exe, &config);
                let stdout = std::io::stdout();
                let mut handle = stdout.lock();
                let _ = write!(handle, "{unit}");
                return ExitCode::SUCCESS;
            }
            let config_home = cli.config_home.clone().unwrap_or_else(default_config_home);
            match install_service_unit(&exe, &config, &config_home) {
                Ok(path) => {
                    out_line(&format!("installed: {}", path.display()));
                    out_line(
                        "not enabled or started; enable explicitly with: systemctl --user enable --now hodei-boards",
                    );
                    ExitCode::SUCCESS
                }
                Err(error) => fail1(&error.to_string()),
            }
        }
        other => {
            eprintln!(
                "error: unknown daemon command '{other}'\nRun 'hodei-boards daemon --help' for usage."
            );
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
fn temp_state(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |delta| delta.as_nanos());
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "hdb121-{tag}-{}-{nanos}-{counter}.db",
        std::process::id()
    ))
}

#[cfg(test)]
fn shared_with(store: Arc<SqliteOperationStore>, offline: HashSet<String>) -> Arc<Shared> {
    shared_with_concurrency(store, offline, DEFAULT_RECOVERY_CONCURRENCY)
}

#[cfg(test)]
fn shared_with_concurrency(
    store: Arc<SqliteOperationStore>,
    offline: HashSet<String>,
    recovery_concurrency: usize,
) -> Arc<Shared> {
    let (shutdown, _) = tokio::sync::watch::channel(false);
    Arc::new(Shared {
        config: DaemonConfig {
            socket_path: PathBuf::from("/nonexistent/daemon.sock"),
            state_db_path: PathBuf::from("/nonexistent/state.db"),
            debounce: Duration::from_millis(50),
            recovery_interval: Duration::from_millis(200),
            recovery_concurrency,
            watch_dirs: Vec::new(),
            offline_projects: offline,
            project_delays: HashMap::new(),
        },
        store,
        metrics: Arc::new(Mutex::new(DaemonMetrics::default())),
        workers: Arc::new(Mutex::new(HashMap::new())),
        known_keys: Arc::new(Mutex::new(HashSet::new())),
        providers: Arc::new(Mutex::new(HashMap::new())),
        batch_counter: Arc::new(AtomicU64::new(0)),
        recovery_rotation: Arc::new(AtomicUsize::new(0)),
        pending_notifies: Arc::new(AtomicUsize::new(0)),
        started: Instant::now(),
        clock: Arc::new(SystemClock),
        shutdown,
    })
}

#[cfg(test)]
fn metrics_of(shared: &Shared) -> DaemonMetrics {
    shared.metrics.lock().expect("metrics").clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HDB-120 config surface: `--recovery-concurrency` parses,
    /// defaults to 8, rejects zero, and round-trips through
    /// `to_run_args`.
    #[test]
    fn recovery_concurrency_cli_defaults_and_round_trips() {
        let defaulted = parse_daemon_cli(&["run".to_string()]).expect("default parse");
        assert_eq!(
            defaulted
                .config()
                .expect("default config")
                .recovery_concurrency,
            DEFAULT_RECOVERY_CONCURRENCY
        );
        let parsed = parse_daemon_cli(&[
            "run".to_string(),
            "--recovery-concurrency".to_string(),
            "3".to_string(),
        ])
        .expect("parse concurrency");
        let config = parsed.config().expect("parsed config");
        assert_eq!(config.recovery_concurrency, 3);
        let args = config.to_run_args();
        let position = args
            .iter()
            .position(|arg| arg == "--recovery-concurrency")
            .expect("run args carry the budget");
        assert_eq!(args[position + 1], "3");
        assert!(parse_daemon_cli(&[
            "run".to_string(),
            "--recovery-concurrency".to_string(),
            "0".to_string(),
        ])
        .is_err());
    }

    /// HDB-120 visibility: the separated recovery counters and
    /// the admission gauges reach the `status` payload clients
    /// read, not only the in-process metrics struct.
    #[test]
    fn status_payload_exposes_separated_recovery_counters() {
        let db = temp_state("status120");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        if let Ok(mut metrics) = shared.metrics.lock() {
            metrics.observe_recovery_active(8);
            metrics.set_recovery_pending(3);
            metrics.record_recovery_tasks_cancelled(2);
            metrics.record_recovery_worker_failures(1);
            metrics.record_recovery_cycle_interrupted();
        }
        let status = shared.status_json("status");
        let exposed = status.get("metrics").expect("metrics payload");
        assert_eq!(
            exposed
                .get("recovery_tasks_cancelled_total")
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            exposed
                .get("recovery_worker_failures_total")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            exposed
                .get("recovery_cycles_interrupted_total")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            exposed.get("recovery_active_max").and_then(Value::as_u64),
            Some(8)
        );
        assert_eq!(
            exposed.get("recovery_pending").and_then(Value::as_u64),
            Some(3)
        );
        assert_eq!(
            exposed.get("recovery_cycles").and_then(Value::as_u64),
            Some(0)
        );
        let _ = std::fs::remove_file(&db);
    }
}
