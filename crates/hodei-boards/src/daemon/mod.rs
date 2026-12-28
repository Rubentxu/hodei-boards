//! Optional background sync daemon process (HDB-84 / DIST-DAE1).
//!
//! One optional per-user process serves a private Unix socket in the
//! user runtime directory. It groups bursts of notices per project,
//! observes Markdown directories, receives remote pages, persists
//! them through the ordinary sync staging (so the durable cursor in
//! the store stays the resume authority), recovers missed events
//! by cursor when a client reconnects, and — when a per-source
//! [`PageProvider`] is registered — periodically fetches the pages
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

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hodei_boards_core::{RemoteEvent, SyncCursorKey};
use hodei_boards_store::daemon::{
    daemon_socket_path, ensure_private_runtime_dir, resolve_runtime_dir, DaemonMetrics,
    DEFAULT_DEBOUNCE,
};

pub use hodei_boards_store::daemon::{PageProvider, PageProviderError};
use hodei_boards_store::SqliteOperationStore;
use serde_json::{json, Value};

pub(crate) mod observation;
pub(crate) mod recovery;
pub(crate) mod transport;

use recovery::{RecoveryClock, SystemClock};
use transport::WorkerRequest;

/// Help text of the daemon command.
pub const DAEMON_HELP: &str = "Usage: hodei-boards daemon <start|stop|status|ping|notify|recover|resume|install-service|run> [options]\n\nOptional per-user background sync daemon (HDB-84 / DIST-DAE1): groups bursts of notices, observes Markdown, receives remote pages and recovers missed events by the persisted cursor. The daemon is an accelerator over the durable store, never an authority: every direct CLI command works identically with the daemon stopped.\n\nCommands:\n  start [--ensure options]  Start on demand if not running (never installs a service)\n  stop                      Ask the running daemon to shut down (idempotent)\n  status [--json]           Counters, batch latency, RSS and pending notices\n  ping [--ensure]           Round-trip health check over the private socket\n  notify --project <k> --detail <s>   Queue one notice for grouping\n  recover --account <a> --source <hrn> --ref <r> --revision-seq <n>\n          [--event <seq>:<item>:<content>]... [--tombstone <seq>:<item>]...\n                                    Receive one remote page and persist it by cursor\n  resume --account <a> --source <hrn> --ref <r> [--after <seq>]\n                                    List staged events missed after a cursor\n  install-service [--config-home <d>] [--dry-run]\n                                    Write the systemd user unit (explicit only;\n                                    never enables or starts anything)\n  run                       Foreground server (used by on-demand start)\n\nOptions:\n  --socket <path>           Socket path (default: <runtime-dir>/hodei-boards/daemon.sock)\n  --runtime-dir <path>      User runtime dir (default: XDG_RUNTIME_DIR or per-user temp)\n  --state <path>            Daemon state database (default: XDG state home)\n  --debounce-ms <n>         Burst quiet window in ms (default 50)\n  --recovery-interval-ms <n> Periodic cursor recovery interval (default 5000)
  --recovery-concurrency <n> Max recovery tasks admitted at once (default 8)\n  --watch <dir>             Markdown directory to observe (repeatable)\n  --offline-project <key>   Project key that never fetches (repeatable)\n  --project-delay <key>=<ms> Artificial per-project processing delay (repeatable)\n  --json                    JSON output\n  -h, --help                Display this help\n";

/// Default number of per-key recovery tasks admitted at once
/// (HDB-120): the shared concurrency budget of one recovery cycle.
/// Admission is gradual, so spawned recovery tasks never exceed
/// the budget either; the remaining known keys wait as plain work
/// items, observable through `recovery_pending`.
pub const DEFAULT_RECOVERY_CONCURRENCY: usize = 8;

/// Configuration of one daemon process.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Private socket path.
    pub socket_path: PathBuf,
    /// State database path (sync staging and cursors live there).
    pub state_db_path: PathBuf,
    /// Burst quiet window before a batch flushes.
    pub debounce: Duration,
    /// Interval of the periodic cursor recovery cycle.
    pub recovery_interval: Duration,
    /// Shared budget of per-key recovery tasks admitted at once
    /// in one cycle (HDB-120). Zero is clamped to one at admission.
    pub recovery_concurrency: usize,
    /// Markdown directories observed for changes.
    pub watch_dirs: Vec<PathBuf>,
    /// Source keys (or `account|source|ref` composites) that never fetch.
    pub offline_projects: HashSet<String>,
    /// Per-project processing delay keyed by project or source key.
    pub project_delays: HashMap<String, Duration>,
}

impl DaemonConfig {
    /// Arguments that reproduce this configuration for `daemon run`.
    #[must_use]
    pub fn to_run_args(&self) -> Vec<String> {
        let mut args = vec![
            "daemon".to_string(),
            "run".to_string(),
            "--socket".to_string(),
            self.socket_path.display().to_string(),
            "--state".to_string(),
            self.state_db_path.display().to_string(),
            "--debounce-ms".to_string(),
            self.debounce.as_millis().to_string(),
            "--recovery-interval-ms".to_string(),
            self.recovery_interval.as_millis().to_string(),
            "--recovery-concurrency".to_string(),
            self.effective_recovery_concurrency().to_string(),
        ];
        for dir in &self.watch_dirs {
            args.push("--watch".to_string());
            args.push(dir.display().to_string());
        }
        for project in &self.offline_projects {
            args.push("--offline-project".to_string());
            args.push(project.clone());
        }
        let mut delays: Vec<(&String, &Duration)> = self.project_delays.iter().collect();
        delays.sort_by(|left, right| left.0.cmp(right.0));
        for (project, delay) in delays {
            args.push("--project-delay".to_string());
            args.push(format!("{project}={}", delay.as_millis()));
        }
        args
    }

    /// Recovery tasks admitted at once, never below one (HDB-120).
    fn effective_recovery_concurrency(&self) -> usize {
        self.recovery_concurrency.max(1)
    }

    fn delay_for(&self, project: &str, source_key: &str) -> Duration {
        self.project_delays
            .get(project)
            .or_else(|| self.project_delays.get(source_key))
            .copied()
            .unwrap_or(Duration::ZERO)
    }

    fn is_offline(&self, account: &str, source_key: &str, ref_name: &str) -> bool {
        let composite = format!("{account}|{source_key}|{ref_name}");
        self.offline_projects.contains(source_key) || self.offline_projects.contains(&composite)
    }
}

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

/// Resident set size of this process in KiB, when the OS reports it.
#[must_use]
pub fn rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let value = rest.trim().strip_suffix("kB")?.trim();
            return value.parse::<u64>().ok();
        }
    }
    None
}

/// Default state database path for a resolved runtime directory.
#[must_use]
pub fn default_state_db_path(runtime_dir: &Path) -> PathBuf {
    if let Ok(value) = std::env::var("XDG_STATE_HOME") {
        if !value.trim().is_empty() {
            return PathBuf::from(value).join("hodei-boards").join("daemon.db");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".local/state/hodei-boards/daemon.db");
        }
    }
    runtime_dir.join("hodei-boards").join("state.db")
}

/// Default config home for the user service unit.
#[must_use]
pub fn default_config_home() -> PathBuf {
    if let Ok(value) = std::env::var("XDG_CONFIG_HOME") {
        if !value.trim().is_empty() {
            return PathBuf::from(value);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".config");
        }
    }
    PathBuf::from(".config")
}

/// Renders the systemd user unit for the daemon. Rendering never
/// touches the filesystem or the service manager.
#[must_use]
pub fn render_service_unit(exe: &Path, config: &DaemonConfig) -> String {
    format!(
        "[Unit]\nDescription=Hodei Boards background sync daemon (optional)\nAfter=default.target\n\n[Service]\nType=simple\nExecStart={} daemon run --socket {} --state {}\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
        exe.display(),
        config.socket_path.display(),
        config.state_db_path.display()
    )
}

/// Writes the systemd user unit under
/// `<config_home>/systemd/user/hodei-boards.service` and returns its
/// path. This is the explicit installation action: it never enables,
/// disables or starts the service, and starting the daemon never
/// calls it.
pub fn install_service_unit(
    exe: &Path,
    config: &DaemonConfig,
    config_home: &Path,
) -> Result<PathBuf, DaemonError> {
    let dir = config_home.join("systemd").join("user");
    std::fs::create_dir_all(&dir).map_err(backend)?;
    let path = dir.join("hodei-boards.service");
    std::fs::write(&path, render_service_unit(exe, config)).map_err(backend)?;
    Ok(path)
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

/// State shared by every connection and per-project worker. Workers
/// are keyed by project so a slow project's queue never holds up
/// another project's; the store lock is only taken for the brief
/// persist after any configured processing delay.
struct Shared {
    config: DaemonConfig,
    store: Arc<SqliteOperationStore>,
    metrics: Arc<Mutex<DaemonMetrics>>,
    workers: Arc<Mutex<HashMap<String, tokio::sync::mpsc::Sender<WorkerRequest>>>>,
    known_keys: Arc<Mutex<HashSet<SyncCursorKey>>>,
    providers: Arc<Mutex<HashMap<SyncCursorKey, Arc<dyn PageProvider>>>>,
    batch_counter: Arc<AtomicU64>,
    /// Round-robin turn counter (HDB-120): each cycle rotates its
    /// sorted key order by one admission window, so keys admitted
    /// late in one cycle go first in a later one and no key keeps
    /// monopolising the early slots.
    recovery_rotation: Arc<AtomicUsize>,
    pending_notifies: Arc<AtomicUsize>,
    started: Instant,
    /// Clock for recovery persists (HDB-121): the wall clock in
    /// production, replaceable in tests so recovery is provable
    /// without reading real time.
    clock: Arc<dyn RecoveryClock>,
    shutdown: tokio::sync::watch::Sender<bool>,
}

impl Shared {
    async fn worker_for(
        self: &Arc<Self>,
        project: &str,
    ) -> tokio::sync::mpsc::Sender<WorkerRequest> {
        {
            let workers = self
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(sender) = workers.get(project) {
                return sender.clone();
            }
        }
        let (sender, receiver) = tokio::sync::mpsc::channel(4096);
        self.workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(project.to_string(), sender.clone());
        let shared = Arc::clone(self);
        let owned_project = project.to_string();
        tokio::spawn(transport::run_worker(owned_project, receiver, shared));
        sender
    }

    fn record_request(&self) {
        if let Ok(mut metrics) = self.metrics.lock() {
            metrics.record_request();
        }
    }

    /// Registers the page provider of one source and marks its
    /// cursor known, so the periodic recovery scans it even before
    /// any socket page arrives for it.
    fn register_provider(&self, key: SyncCursorKey, provider: Arc<dyn PageProvider>) {
        if let Ok(mut providers) = self.providers.lock() {
            providers.insert(key.clone(), provider);
        }
        if let Ok(mut keys) = self.known_keys.lock() {
            keys.insert(key);
        }
    }

    fn provider_for(&self, key: &SyncCursorKey) -> Option<Arc<dyn PageProvider>> {
        self.providers
            .lock()
            .ok()
            .and_then(|providers| providers.get(key).map(Arc::clone))
    }

    fn status_json(&self, op: &str) -> Value {
        let metrics = self
            .metrics
            .lock()
            .map_or_else(|_| DaemonMetrics::default(), |locked| locked.clone());
        let known_cursors = self.known_keys.lock().map_or(0, |keys| keys.len());
        json!({
            "ok": true,
            "op": op,
            "pid": std::process::id(),
            "uptime_secs": self.started.elapsed().as_secs(),
            "socket": self.config.socket_path.display().to_string(),
            "state_db": self.config.state_db_path.display().to_string(),
            "rss_kb": rss_kb(),
            "pending_notifies": self.pending_notifies.load(Ordering::SeqCst),
            "known_cursors": known_cursors,
            "watch_dirs": self.config.watch_dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>(),
            "offline_projects": self.config.offline_projects.iter().collect::<Vec<_>>(),
            "metrics": {
                "requests_total": metrics.requests_total(),
                "notifies_total": metrics.notifies_total(),
                "batches_total": metrics.batches_total(),
                "coalesced_events": metrics.coalesced_events(),
                "fetches_total": metrics.fetches_total(),
                "offline_refusals": metrics.offline_refusals(),
                "gap_refusals": metrics.gap_refusals(),
                "recovery_cycles": metrics.recovery_cycles(),
                "recovery_cycles_interrupted_total": metrics.recovery_cycles_interrupted_total(),
                "recovery_tasks_cancelled_total": metrics.recovery_tasks_cancelled_total(),
                "recovery_worker_failures_total": metrics.recovery_worker_failures_total(),
                "recovery_active_max": metrics.recovery_active_max(),
                "recovery_pending": metrics.recovery_pending(),
                "cursor_reads_total": metrics.cursor_reads_total(),
                "recoveries_total": metrics.recoveries_total(),
                "recovery_failures_total": metrics.recovery_failures_total(),
                "watch_invalidations_total": metrics.watch_invalidations_total(),
                "last_batch_latency_ms": metrics.last_batch_latency_ms(),
                "max_batch_latency_ms": metrics.max_batch_latency_ms(),
            },
        })
    }
}

fn latency_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Runs the foreground daemon server until shutdown, interrupt or
/// termination. Removes the socket file on exit so a later start
/// never trips over a stale path from a crashed process.
pub async fn run_server(config: DaemonConfig) -> Result<(), DaemonError> {
    run_server_with_providers(config, HashMap::new()).await
}

/// Runs the foreground daemon server with per-source page
/// providers registered for periodic recovery (HDB-103). Each
/// provider is keyed by its exact sync cursor; registering one
/// also marks that cursor known, so recovery scans it from the
/// first tick. Without providers the periodic cycle only reads
/// cursors and counts those reads honestly.
pub async fn run_server_with_providers(
    config: DaemonConfig,
    providers: HashMap<SyncCursorKey, Arc<dyn PageProvider>>,
) -> Result<(), DaemonError> {
    #[cfg(unix)]
    {
        run_server_unix(config, providers).await
    }
    #[cfg(not(unix))]
    {
        let _ = (config, providers);
        Err(backend("daemon socket requires unix"))
    }
}

#[cfg(unix)]
async fn run_server_unix(
    config: DaemonConfig,
    providers: HashMap<SyncCursorKey, Arc<dyn PageProvider>>,
) -> Result<(), DaemonError> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = config.socket_path.parent() {
        if parent
            .file_name()
            .is_some_and(|name| name == "hodei-boards")
        {
            if let Some(runtime) = parent.parent() {
                ensure_private_runtime_dir(runtime).map_err(backend)?;
            }
        } else {
            std::fs::create_dir_all(parent).map_err(backend)?;
        }
    }
    if let Some(parent) = config.state_db_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(backend)?;
        }
    }
    if config.socket_path.exists() {
        match tokio::net::UnixStream::connect(&config.socket_path).await {
            Ok(_) => {
                return Err(backend(format!(
                    "daemon already running on {}",
                    config.socket_path.display()
                )));
            }
            Err(_) => {
                let _ = std::fs::remove_file(&config.socket_path);
            }
        }
    }
    let store = Arc::new(SqliteOperationStore::open_local(&config.state_db_path).map_err(backend)?);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let shared = Arc::new(Shared {
        config,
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
        shutdown: shutdown_tx,
    });
    for (key, provider) in providers {
        shared.register_provider(key, provider);
    }
    let listener = tokio::net::UnixListener::bind(&shared.config.socket_path).map_err(backend)?;
    // The socket itself is owner-only, whatever the umask allowed.
    let _ = std::fs::set_permissions(
        &shared.config.socket_path,
        std::fs::Permissions::from_mode(0o600),
    );
    let watch_task = (!shared.config.watch_dirs.is_empty())
        .then(|| tokio::spawn(observation::run_watch(Arc::clone(&shared))));
    let recovery_task = tokio::spawn(recovery::run_recovery(Arc::clone(&shared)));
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(backend)?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(transport::handle_connection(stream, Arc::clone(&shared)));
                    }
                    Err(error) => {
                        let _ = std::fs::remove_file(&shared.config.socket_path);
                        return Err(backend(error));
                    }
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_ok() && *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => break,
            _ = terminate.recv() => break,
        }
    }
    if let Some(task) = watch_task {
        task.abort();
    }
    recovery_task.abort();
    let _ = std::fs::remove_file(&shared.config.socket_path);
    Ok(())
}

/// Sends one JSON-line request to the daemon over its private socket
/// and returns the parsed response, or a typed error when the daemon
/// refused it or is not running.
pub fn request_sync(socket_path: &Path, request: &Value) -> Result<Value, DaemonError> {
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        let stream = UnixStream::connect(socket_path).map_err(|_| DaemonError::NotRunning)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .map_err(backend)?;
        let mut writer = stream.try_clone().map_err(backend)?;
        let mut payload = request.to_string();
        payload.push('\n');
        writer.write_all(payload.as_bytes()).map_err(backend)?;
        writer.flush().map_err(backend)?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let read = reader.read_line(&mut line).map_err(backend)?;
        if read == 0 {
            return Err(backend("daemon closed the connection without answering"));
        }
        let response: Value =
            serde_json::from_str(line.trim()).map_err(|_| backend("invalid daemon response"))?;
        if response.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(response)
        } else {
            let code = response
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("BACKEND")
                .to_string();
            let message = response
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("daemon refused the request")
                .to_string();
            Err(DaemonError::Remote { code, message })
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (socket_path, request);
        Err(backend("daemon socket requires unix"))
    }
}

/// Starts the daemon on demand when the socket does not answer:
/// spawns this executable as `daemon run` with detached standard
/// streams, then waits briefly for the socket to accept a ping.
/// Starting never installs a user service.
pub fn ensure_running(config: &DaemonConfig) -> Result<(), DaemonError> {
    if request_sync(&config.socket_path, &json!({ "op": "ping" })).is_ok() {
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(backend)?;
    std::process::Command::new(exe)
        .args(config.to_run_args())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(backend)?;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if request_sync(&config.socket_path, &json!({ "op": "ping" })).is_ok() {
            return Ok(());
        }
    }
    Err(DaemonError::NotRunning)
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

#[derive(Debug, Default)]
struct DaemonCli {
    subcommand: String,
    socket: Option<PathBuf>,
    runtime_dir: Option<PathBuf>,
    state: Option<PathBuf>,
    debounce_ms: Option<u64>,
    recovery_ms: Option<u64>,
    recovery_concurrency: Option<usize>,
    watch_dirs: Vec<PathBuf>,
    offline_projects: Vec<String>,
    project_delays: Vec<(String, u64)>,
    json: bool,
    dry_run: bool,
    ensure: bool,
    incomplete: bool,
    config_home: Option<PathBuf>,
    project: Option<String>,
    detail: Option<String>,
    account: Option<String>,
    source: Option<String>,
    ref_name: Option<String>,
    revision_hex: Option<String>,
    revision_seq: Option<u64>,
    events: Vec<Value>,
    after: u64,
}

fn cli_next_value(args: &[String], index: &mut usize, option: &str) -> Result<String, String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("option '{option}' argument missing"))
}

fn parse_daemon_cli(args: &[String]) -> Result<DaemonCli, String> {
    let mut cli = DaemonCli::default();
    let Some(first) = args.first() else {
        return Ok(cli);
    };
    cli.subcommand = if matches!(first.as_str(), "-h" | "--help") {
        "help".to_string()
    } else {
        first.clone()
    };
    let mut index = 1;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" => cli.subcommand = "help".to_string(),
            "--json" => cli.json = true,
            "--dry-run" => cli.dry_run = true,
            "--ensure" => cli.ensure = true,
            "--incomplete" => cli.incomplete = true,
            "--socket" => cli.socket = Some(PathBuf::from(cli_next_value(args, &mut index, arg)?)),
            "--runtime-dir" => {
                cli.runtime_dir = Some(PathBuf::from(cli_next_value(args, &mut index, arg)?));
            }
            "--state" => cli.state = Some(PathBuf::from(cli_next_value(args, &mut index, arg)?)),
            "--config-home" => {
                cli.config_home = Some(PathBuf::from(cli_next_value(args, &mut index, arg)?));
            }
            "--debounce-ms" => {
                let value = cli_next_value(args, &mut index, arg)?;
                cli.debounce_ms = Some(
                    value
                        .parse()
                        .map_err(|_| "invalid --debounce-ms".to_string())?,
                );
            }
            "--recovery-interval-ms" => {
                let value = cli_next_value(args, &mut index, arg)?;
                cli.recovery_ms = Some(
                    value
                        .parse()
                        .map_err(|_| "invalid --recovery-interval-ms".to_string())?,
                );
            }
            "--recovery-concurrency" => {
                let value = cli_next_value(args, &mut index, arg)?;
                let parsed: usize = value
                    .parse()
                    .map_err(|_| "invalid --recovery-concurrency".to_string())?;
                if parsed == 0 {
                    return Err("invalid --recovery-concurrency".to_string());
                }
                cli.recovery_concurrency = Some(parsed);
            }
            "--watch" => cli
                .watch_dirs
                .push(PathBuf::from(cli_next_value(args, &mut index, arg)?)),
            "--offline-project" => cli
                .offline_projects
                .push(cli_next_value(args, &mut index, arg)?),
            "--project-delay" => {
                let value = cli_next_value(args, &mut index, arg)?;
                let (key, ms) = value
                    .split_once('=')
                    .ok_or_else(|| "invalid --project-delay, expected <key>=<ms>".to_string())?;
                let parsed: u64 = ms
                    .parse()
                    .map_err(|_| "invalid --project-delay ms".to_string())?;
                cli.project_delays.push((key.to_string(), parsed));
            }
            "--project" => cli.project = Some(cli_next_value(args, &mut index, arg)?),
            "--detail" => cli.detail = Some(cli_next_value(args, &mut index, arg)?),
            "--account" => cli.account = Some(cli_next_value(args, &mut index, arg)?),
            "--source" => cli.source = Some(cli_next_value(args, &mut index, arg)?),
            "--ref" => cli.ref_name = Some(cli_next_value(args, &mut index, arg)?),
            "--revision-hex" => cli.revision_hex = Some(cli_next_value(args, &mut index, arg)?),
            "--revision-seq" => {
                let value = cli_next_value(args, &mut index, arg)?;
                cli.revision_seq = Some(
                    value
                        .parse()
                        .map_err(|_| "invalid --revision-seq".to_string())?,
                );
            }
            "--after" => {
                let value = cli_next_value(args, &mut index, arg)?;
                cli.after = value.parse().map_err(|_| "invalid --after".to_string())?;
            }
            "--event" => {
                let value = cli_next_value(args, &mut index, arg)?;
                let mut parts = value.splitn(3, ':');
                let sequence: u64 =
                    parts
                        .next()
                        .and_then(|part| part.parse().ok())
                        .ok_or_else(|| {
                            "invalid --event, expected <seq>:<item>:<content>".to_string()
                        })?;
                let item = parts
                    .next()
                    .filter(|part| !part.is_empty())
                    .ok_or_else(|| "invalid --event item".to_string())?;
                let content = parts
                    .next()
                    .filter(|part| !part.is_empty())
                    .ok_or_else(|| "invalid --event content".to_string())?;
                cli.events
                    .push(json!({ "sequence": sequence, "item": item, "content": content }));
            }
            "--tombstone" => {
                let value = cli_next_value(args, &mut index, arg)?;
                let mut parts = value.splitn(2, ':');
                let sequence: u64 = parts
                    .next()
                    .and_then(|part| part.parse().ok())
                    .ok_or_else(|| "invalid --tombstone, expected <seq>:<item>".to_string())?;
                let item = parts
                    .next()
                    .filter(|part| !part.is_empty())
                    .ok_or_else(|| "invalid --tombstone item".to_string())?;
                cli.events
                    .push(json!({ "sequence": sequence, "item": item, "tombstone": true }));
            }
            other => return Err(format!("unexpected argument '{other}' for daemon")),
        }
        index += 1;
    }
    Ok(cli)
}

impl DaemonCli {
    fn config(&self) -> Result<DaemonConfig, DaemonError> {
        let runtime = resolve_runtime_dir(self.runtime_dir.as_deref()).map_err(backend)?;
        Ok(DaemonConfig {
            socket_path: self
                .socket
                .clone()
                .unwrap_or_else(|| daemon_socket_path(&runtime)),
            state_db_path: self
                .state
                .clone()
                .unwrap_or_else(|| default_state_db_path(&runtime)),
            debounce: self
                .debounce_ms
                .map_or(DEFAULT_DEBOUNCE, Duration::from_millis),
            recovery_interval: self
                .recovery_ms
                .map_or(Duration::from_secs(5), Duration::from_millis),
            recovery_concurrency: self
                .recovery_concurrency
                .unwrap_or(DEFAULT_RECOVERY_CONCURRENCY),
            watch_dirs: self.watch_dirs.clone(),
            offline_projects: self.offline_projects.iter().cloned().collect(),
            project_delays: self
                .project_delays
                .iter()
                .map(|(key, ms)| (key.clone(), Duration::from_millis(*ms)))
                .collect(),
        })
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
