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

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hodei_boards_core::{FetchPage, RemoteEvent, SourceRevision, SyncCursor, SyncCursorKey};
use hodei_boards_store::daemon::{
    daemon_socket_path, ensure_private_runtime_dir, missed_after, plan_recovery,
    resolve_runtime_dir, BurstCoalescer, DaemonMetrics, RecoveryAction, DEFAULT_DEBOUNCE,
    MAX_DETAIL_LEN, MAX_PROJECT_KEY_LEN,
};

pub use hodei_boards_store::daemon::{PageProvider, PageProviderError};
use hodei_boards_store::{SqliteOperationStore, SyncStore};
use serde_json::{json, Value};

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

/// One remote page received over the socket, ready to persist by cursor.
#[derive(Debug)]
struct RecoverJob {
    account: String,
    source_key: String,
    ref_name: String,
    revision: SourceRevision,
    complete: bool,
    events: Vec<RemoteEvent>,
}

fn parse_recover(request: &Value) -> Result<RecoverJob, DaemonError> {
    let account = req_str(request, "account")?.to_string();
    let source = req_str(request, "source")?;
    let hrn = hodei_hrn::Hrn::parse(source).map_err(|_| invalid("source"))?;
    let source_key = hrn.canonical();
    let ref_name = req_str(request, "ref")?.to_string();
    // Validate the cursor triple before queueing any work.
    SyncCursorKey::new(account.clone(), hrn, ref_name.clone()).map_err(|_| invalid("cursorKey"))?;
    let revision = if let Some(hex) = request.get("revision_hex").and_then(Value::as_str) {
        SourceRevision::git_sha(hex.to_string(), "HEAD").map_err(|_| invalid("revision"))?
    } else if let Some(seq) = request.get("revision_seq").and_then(Value::as_u64) {
        SourceRevision::git_sha(format!("{seq:064x}"), "HEAD").map_err(|_| invalid("revision"))?
    } else {
        return Err(invalid("revision"));
    };
    let complete = request
        .get("complete")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let raw_events = request
        .get("events")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("events"))?;
    let mut events = Vec::with_capacity(raw_events.len());
    for raw in raw_events {
        let sequence = raw
            .get("sequence")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("sequence"))?;
        let item = req_str(raw, "item")?.to_string();
        let tombstone = raw
            .get("tombstone")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let event = if tombstone {
            RemoteEvent::tombstone(sequence, item)
        } else {
            let content = req_str(raw, "content")?.to_string();
            RemoteEvent::upsert(sequence, item, content)
        };
        events.push(event.map_err(|_| invalid("event"))?);
    }
    Ok(RecoverJob {
        account,
        source_key,
        ref_name,
        revision,
        complete,
        events,
    })
}

fn cursor_key_for(job: &RecoverJob) -> Result<SyncCursorKey, DaemonError> {
    let hrn = hodei_hrn::Hrn::parse(&job.source_key).map_err(|_| invalid("source"))?;
    SyncCursorKey::new(job.account.clone(), hrn, job.ref_name.clone())
        .map_err(|_| invalid("cursorKey"))
}

enum WorkerRequest {
    Notify {
        detail: String,
        reply: tokio::sync::oneshot::Sender<Value>,
    },
    Recover {
        job: RecoverJob,
        reply: tokio::sync::oneshot::Sender<Value>,
    },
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
        tokio::spawn(run_worker(owned_project, receiver, shared));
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

/// Outcome of applying one fetched page through the recovery plan.
struct AppliedPage {
    decision: &'static str,
    inserted: usize,
    duplicates: usize,
    cursor_sequence: u64,
    needs_rebuild: bool,
    expected_next: Option<u64>,
    earliest_available: Option<u64>,
    prefix_persisted: usize,
}

/// Why applying a fetched page failed. An invalid page and a store
/// failure stay distinguishable for socket clients; both leave the
/// cursor unmoved, so no caller may count a recovery for either.
enum AppliedPageError {
    /// The page does not satisfy the recovery plan contract.
    InvalidPage(String),
    /// The sync store failed; its transaction rolled back.
    Backend(String),
}

/// Plans one fetched `page` against the persisted `cursor` and
/// persists the result through the ordinary sync staging (HDB-73):
/// fresh events and their cursor advance commit together, a gap
/// persists only its contiguous prefix with the rebuild flag, and
/// an up-to-date page records only the observation. Shared by the
/// socket push path and the periodic provider recovery (HDB-103).
async fn apply_fetched_page(
    store: &SqliteOperationStore,
    key: &SyncCursorKey,
    cursor: Option<&SyncCursor>,
    page: &FetchPage,
) -> Result<AppliedPage, AppliedPageError> {
    let plan = plan_recovery(cursor, page)
        .map_err(|error| AppliedPageError::InvalidPage(error.to_string()))?;
    let now = now_unix();
    let revision = page.revision();
    let digest = page.content_digest();
    let complete = page.complete();
    match plan {
        RecoveryAction::Apply {
            events,
            duplicates_skipped,
        } => {
            let outcome = store
                .persist_fetch(key, &events, revision, digest, now, complete, false)
                .await
                .map_err(|error| AppliedPageError::Backend(error.to_string()))?;
            Ok(AppliedPage {
                decision: "apply",
                inserted: outcome.inserted,
                duplicates: duplicates_skipped + outcome.duplicates,
                cursor_sequence: outcome.cursor.sequence(),
                needs_rebuild: outcome.cursor.needs_rebuild(),
                expected_next: None,
                earliest_available: None,
                prefix_persisted: outcome.inserted,
            })
        }
        RecoveryAction::UpToDate {
            cursor_sequence,
            duplicates_skipped,
        } => {
            let persisted = store
                .record_observation(key, revision, digest, now, complete, false)
                .await
                .map_err(|error| AppliedPageError::Backend(error.to_string()))?;
            Ok(AppliedPage {
                decision: "up-to-date",
                inserted: 0,
                duplicates: duplicates_skipped,
                cursor_sequence,
                needs_rebuild: persisted.needs_rebuild(),
                expected_next: None,
                earliest_available: None,
                prefix_persisted: 0,
            })
        }
        RecoveryAction::Gap {
            expected_next,
            earliest_available,
            prefix,
            duplicates_skipped,
        } => {
            let prefix_count = prefix.len();
            let cursor_sequence = if prefix.is_empty() {
                store
                    .record_observation(key, revision, digest, now, complete, true)
                    .await
                    .map_err(|error| AppliedPageError::Backend(error.to_string()))?
                    .sequence()
            } else {
                store
                    .persist_fetch(key, &prefix, revision, digest, now, complete, true)
                    .await
                    .map_err(|error| AppliedPageError::Backend(error.to_string()))?
                    .cursor
                    .sequence()
            };
            Ok(AppliedPage {
                decision: "gap",
                inserted: prefix_count,
                duplicates: duplicates_skipped,
                cursor_sequence,
                needs_rebuild: true,
                expected_next: Some(expected_next),
                earliest_available: Some(earliest_available),
                prefix_persisted: prefix_count,
            })
        }
    }
}

/// Processes one received remote page through the ordinary sync
/// staging: cursor load, pure recovery plan, persist. Offline
/// projects are refused before any fetch counter moves.
async fn process_recover(shared: &Shared, job: &RecoverJob) -> Value {
    let started = Instant::now();
    if shared
        .config
        .is_offline(&job.account, &job.source_key, &job.ref_name)
    {
        if let Ok(mut metrics) = shared.metrics.lock() {
            metrics.record_offline_refusal();
        }
        return err_json(
            "OFFLINE_PROJECT",
            format!("project {} is offline; no fetch opened", job.source_key),
        );
    }
    let delay = shared.config.delay_for(&job.source_key, &job.source_key);
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let key = match cursor_key_for(job) {
        Ok(key) => key,
        Err(error) => return err_json("INVALID_INPUT", error),
    };
    if let Ok(mut keys) = shared.known_keys.lock() {
        keys.insert(key.clone());
    }
    let cursor = match shared.store.load_cursor(&key).await {
        Ok(cursor) => cursor,
        Err(error) => return err_json("BACKEND", error),
    };
    let earliest = job.events.first().map_or(0, RemoteEvent::sequence);
    let page = match FetchPage::new(
        job.revision.clone(),
        None,
        earliest,
        job.events.clone(),
        job.complete,
        now_unix(),
    ) {
        Ok(page) => page,
        Err(error) => return err_json("INVALID_INPUT", error),
    };
    // The fetch is counted only after its page persisted: a failed
    // page (invalid or backend) moves no counter and no cursor.
    match apply_fetched_page(&shared.store, &key, cursor.as_ref(), &page).await {
        Ok(applied) => {
            if let Ok(mut metrics) = shared.metrics.lock() {
                if applied.decision == "gap" {
                    metrics.record_gap();
                }
                metrics.record_fetch();
            }
            let mut response = json!({
                "ok": true, "op": "recover", "decision": applied.decision,
                "inserted": applied.inserted,
                "duplicates": applied.duplicates,
                "cursor_sequence": applied.cursor_sequence,
                "needs_rebuild": applied.needs_rebuild,
                "latency_ms": latency_ms(started),
            });
            if let Some(expected_next) = applied.expected_next {
                response["expected_next"] = json!(expected_next);
            }
            if let Some(earliest_available) = applied.earliest_available {
                response["earliest_available"] = json!(earliest_available);
            }
            if applied.decision == "gap" {
                response["prefix_persisted"] = json!(applied.prefix_persisted);
            }
            response
        }
        Err(AppliedPageError::InvalidPage(message)) => err_json("INVALID_INPUT", message),
        Err(AppliedPageError::Backend(message)) => err_json("BACKEND", message),
    }
}

/// Per-project worker: collects notices into one coalesced batch
/// (quiet-window debounce or batch cap), applies the configured
/// processing delay, records latency, then answers every waiter of
/// the burst with the same batch identity. Recover jobs for this
/// project stay ordered behind the current collection.
async fn run_worker(
    project: String,
    mut receiver: tokio::sync::mpsc::Receiver<WorkerRequest>,
    shared: Arc<Shared>,
) {
    loop {
        let Some(first) = receiver.recv().await else {
            break;
        };
        match first {
            WorkerRequest::Recover { job, reply } => {
                let response = process_recover(&shared, &job).await;
                let _ = reply.send(response);
            }
            WorkerRequest::Notify { detail, reply } => {
                let started = Instant::now();
                let mut coalescer = BurstCoalescer::new(shared.config.debounce);
                let mut waiters = Vec::new();
                let mut closed = false;
                if let Err(error) = coalescer.push(&project, &detail, Instant::now()) {
                    let _ = reply.send(err_json("INVALID_INPUT", error));
                    continue;
                }
                waiters.push(reply);
                let mut deadline = Instant::now() + shared.config.debounce;
                loop {
                    if coalescer.pending_count(&project) >= 1024 {
                        break;
                    }
                    let now = Instant::now();
                    let remaining = if deadline > now {
                        deadline.duration_since(now)
                    } else {
                        Duration::ZERO
                    };
                    match tokio::time::timeout(remaining, receiver.recv()).await {
                        Ok(Some(WorkerRequest::Notify { detail, reply })) => {
                            match coalescer.push(&project, &detail, Instant::now()) {
                                Ok(()) => {
                                    waiters.push(reply);
                                    deadline = Instant::now() + shared.config.debounce;
                                }
                                Err(error) => {
                                    let _ = reply.send(err_json("INVALID_INPUT", error));
                                }
                            }
                        }
                        Ok(Some(WorkerRequest::Recover { job, reply })) => {
                            let response = process_recover(&shared, &job).await;
                            let _ = reply.send(response);
                        }
                        Ok(None) => {
                            closed = true;
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if let Some(batch) = coalescer.drain_all().pop() {
                    // The configured delay happens before any store
                    // access, so this project's slowness holds only
                    // its own queue.
                    let delay = shared.config.delay_for(&project, &project);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let latency = started.elapsed();
                    if let Ok(mut metrics) = shared.metrics.lock() {
                        metrics.record_batch(batch.count(), latency);
                    }
                    shared
                        .pending_notifies
                        .fetch_sub(batch.count(), Ordering::SeqCst);
                    let batch_id = shared.batch_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let response = json!({
                        "ok": true, "op": "notify", "project": project,
                        "batch_id": batch_id, "batch_size": batch.count(),
                        "latency_ms": latency_ms(started),
                    });
                    for waiter in waiters {
                        let _ = waiter.send(response.clone());
                    }
                }
                if closed {
                    break;
                }
            }
        }
    }
}

fn daemon_err_json(error: &DaemonError) -> Value {
    match error {
        DaemonError::InvalidInput(field) => err_json("INVALID_INPUT", format!("invalid {field}")),
        DaemonError::Remote { code, message } => err_json(code, message.clone()),
        DaemonError::NotRunning => err_json("NOT_RUNNING", error.to_string()),
        DaemonError::Backend(message) => err_json("BACKEND", message.clone()),
    }
}

async fn handle_request(shared: &Arc<Shared>, request: &Value) -> (Value, bool) {
    let op = request.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "ping" => (shared.status_json("ping"), false),
        "status" => (shared.status_json("status"), false),
        "shutdown" => {
            let _ = shared.shutdown.send(true);
            (
                json!({ "ok": true, "op": "shutdown", "stopping": true }),
                true,
            )
        }
        "notify" => {
            let project = match req_str(&request, "project") {
                Ok(value) => value.to_string(),
                Err(error) => return (daemon_err_json(&error), false),
            };
            if project.len() > MAX_PROJECT_KEY_LEN || project.chars().any(char::is_control) {
                return (err_json("INVALID_INPUT", "invalid project"), false);
            }
            let detail = request
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if detail.len() > MAX_DETAIL_LEN || detail.chars().any(char::is_control) {
                return (err_json("INVALID_INPUT", "invalid detail"), false);
            }
            if let Ok(mut metrics) = shared.metrics.lock() {
                metrics.record_notify();
            }
            shared.pending_notifies.fetch_add(1, Ordering::SeqCst);
            let sender = shared.worker_for(&project).await;
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            if sender
                .send(WorkerRequest::Notify {
                    detail,
                    reply: reply_tx,
                })
                .await
                .is_err()
            {
                shared.pending_notifies.fetch_sub(1, Ordering::SeqCst);
                return (err_json("BACKEND", "project worker stopped"), false);
            }
            match tokio::time::timeout(Duration::from_secs(15), reply_rx).await {
                Ok(Ok(response)) => (response, false),
                _ => {
                    shared.pending_notifies.fetch_sub(1, Ordering::SeqCst);
                    (err_json("BACKEND", "project worker did not answer"), false)
                }
            }
        }
        "recover" => {
            let job = match parse_recover(&request) {
                Ok(job) => job,
                Err(error) => return (daemon_err_json(&error), false),
            };
            let project = job.source_key.clone();
            let sender = shared.worker_for(&project).await;
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            if sender
                .send(WorkerRequest::Recover {
                    job,
                    reply: reply_tx,
                })
                .await
                .is_err()
            {
                return (err_json("BACKEND", "project worker stopped"), false);
            }
            match tokio::time::timeout(Duration::from_secs(15), reply_rx).await {
                Ok(Ok(response)) => (response, false),
                _ => (err_json("BACKEND", "project worker did not answer"), false),
            }
        }
        "resume" => {
            let account = match req_str(&request, "account") {
                Ok(value) => value.to_string(),
                Err(error) => return (daemon_err_json(&error), false),
            };
            let source = match req_str(&request, "source") {
                Ok(value) => value.to_string(),
                Err(error) => return (daemon_err_json(&error), false),
            };
            let ref_name = match req_str(&request, "ref") {
                Ok(value) => value.to_string(),
                Err(error) => return (daemon_err_json(&error), false),
            };
            let after = request.get("after").and_then(Value::as_u64).unwrap_or(0);
            let hrn = match hodei_hrn::Hrn::parse(&source) {
                Ok(hrn) => hrn,
                Err(_) => return (err_json("INVALID_INPUT", "invalid source"), false),
            };
            let key = match SyncCursorKey::new(account, hrn, ref_name) {
                Ok(key) => key,
                Err(_) => return (err_json("INVALID_INPUT", "invalid cursorKey"), false),
            };
            if let Ok(mut keys) = shared.known_keys.lock() {
                keys.insert(key.clone());
            }
            let cursor = match shared.store.load_cursor(&key).await {
                Ok(cursor) => cursor,
                Err(error) => return (err_json("BACKEND", error), false),
            };
            let staged = match shared.store.staged_events(&key).await {
                Ok(events) => events,
                Err(error) => return (err_json("BACKEND", error), false),
            };
            let missed = missed_after(&staged, after);
            (
                json!({
                    "ok": true, "op": "resume",
                    "cursor_sequence": cursor.as_ref().map(|c| c.sequence()),
                    "needs_rebuild": cursor.as_ref().is_some_and(|c| c.needs_rebuild()),
                    "after": after,
                    "missed_count": missed.len(),
                    "missed": events_json(&missed),
                }),
                false,
            )
        }
        _ => (err_json("UNKNOWN_OP", format!("unknown op {op}")), false),
    }
}

#[cfg(unix)]
async fn handle_connection(stream: tokio::net::UnixStream, shared: Arc<Shared>) {
    use std::collections::BTreeMap;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (reader, mut writer) = stream.into_split();
    let mut lines = tokio::io::BufReader::new(reader).lines();
    // Responses are written through one ordering task. Notify
    // requests are dispatched concurrently so a pipelined burst on
    // this connection reaches the project worker together and is
    // coalesced into one batch; every other op keeps sequential
    // per-connection order. The writer emits strictly by sequence.
    let (resp_tx, mut resp_rx) = tokio::sync::mpsc::channel::<(u64, Value)>(64);
    let writer_task = tokio::spawn(async move {
        let mut next: u64 = 0;
        let mut buffer: BTreeMap<u64, Value> = BTreeMap::new();
        while let Some((seq, value)) = resp_rx.recv().await {
            buffer.insert(seq, value);
            while let Some(ready) = buffer.remove(&next) {
                let mut payload = ready.to_string();
                payload.push('\n');
                if writer.write_all(payload.as_bytes()).await.is_err() {
                    return;
                }
                let _ = writer.flush().await;
                next += 1;
            }
        }
    });
    let mut seq: u64 = 0;
    let mut stop = false;
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        shared.record_request();
        let request: Value = match serde_json::from_str(line.trim()) {
            Ok(value @ Value::Object(_)) => value,
            _ => {
                let _ = resp_tx
                    .send((
                        seq,
                        err_json("INVALID_INPUT", "request must be a JSON object"),
                    ))
                    .await;
                seq += 1;
                continue;
            }
        };
        let current = seq;
        seq += 1;
        let op = request
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if op == "notify" {
            let task_shared = Arc::clone(&shared);
            let task_tx = resp_tx.clone();
            tokio::spawn(async move {
                let (response, _) = handle_request(&task_shared, &request).await;
                let _ = task_tx.send((current, response)).await;
            });
        } else {
            let (response, request_stop) = handle_request(&shared, &request).await;
            if resp_tx.send((current, response)).await.is_err() {
                break;
            }
            if request_stop || op == "shutdown" {
                stop = true;
                break;
            }
        }
    }
    let _ = stop;
    drop(resp_tx);
    let _ = writer_task.await;
}

fn mtime_nanos_of(metadata: &std::fs::Metadata) -> i128 {
    i128::try_from(
        metadata
            .modified()
            .ok()
            .and_then(|moment| moment.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |delta| delta.as_nanos()),
    )
    .unwrap_or(0)
}

/// One entry of a watched tree snapshot: display path, length and
/// modification time in nanoseconds.
type TreeEntry = (String, u64, i128);

/// Metadata of one watched entry. Follows symlinks like before;
/// when following fails because the link dangles (target absent
/// or a loop), the link itself is represented from
/// `symlink_metadata` instead of failing the whole snapshot
/// (HDB-104 review): a missing target is not a folder read
/// failure and must not freeze the tree.
fn entry_metadata(path: &Path) -> Result<std::fs::Metadata, std::io::Error> {
    std::fs::metadata(path).or_else(|_| std::fs::symlink_metadata(path))
}

/// Snapshots the watched tree under `root` (bounded depth, as
/// before). A `read_dir` failure is an error, never a silently
/// smaller snapshot: diffing against a partial walk would
/// announce false deletions for every path the failure merely
/// hid, so callers must fail closed instead (HDB-104). Entries
/// are described by [`entry_metadata`], so a dangling symlink
/// stays an ordinary entry rather than a read failure. The
/// snapshot is sorted by display path (paths are unique: the
/// filesystem walk emits each entry once), which is the index
/// contract [`plan_watch_diff`] merges against (HDB-105).
fn tree_signature(root: &Path) -> Result<Vec<TreeEntry>, std::io::Error> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<TreeEntry>) -> Result<(), std::io::Error> {
        let entries = std::fs::read_dir(dir)?;
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            paths.push(entry?.path());
        }
        for path in paths {
            let metadata = entry_metadata(&path)?;
            out.push((
                path.display().to_string(),
                metadata.len(),
                mtime_nanos_of(&metadata),
            ));
            if metadata.is_dir() && depth < 4 {
                walk(&path, depth + 1, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, 0, &mut out)?;
    out.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(out)
}

/// Runs [`tree_signature`] on Tokio's blocking pool (HDB-105):
/// directory reads, metadata calls and the snapshot sort are
/// blocking filesystem work and must never occupy an async
/// worker. A join failure (pool shutting down) surfaces as a
/// read error so the caller fails closed exactly like an
/// unreadable directory (HDB-104).
async fn tree_signature_blocking(root: &Path) -> Result<Vec<TreeEntry>, std::io::Error> {
    let owned = root.to_path_buf();
    match tokio::task::spawn_blocking(move || tree_signature(&owned)).await {
        Ok(result) => result,
        Err(join_error) => Err(std::io::Error::other(join_error.to_string())),
    }
}

/// Maximum per-path notices one watch cycle may announce
/// (HDB-104). The sample stays bounded on purpose: a burst beyond
/// it invalidates the whole project instead of announcing a
/// partial list that silently drops the remainder.
const MAX_WATCH_NOTICES: usize = 64;
/// Maximum content edits one watch cycle may announce as part of
/// a complete bounded sample (HDB-104). A burst with more content
/// edits — even mixed with creations or deletions in the same
/// cycle — invalidates the whole project.
const MAX_WATCH_CONTENT_SAMPLE: usize = 8;
/// Prefix of the notice detail carrying a whole-project watch
/// invalidation: `watch-invalidate:<reason>:<directory>`. A
/// consumer seeing this detail must rebuild the project from disk
/// instead of applying per-path notices (HDB-104).
const WATCH_INVALIDATE_PREFIX: &str = "watch-invalidate:";

/// Why a watch cycle invalidated the whole project instead of
/// announcing a bounded per-path sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchInvalidationReason {
    /// The change burst exceeded the bounded sample caps, so a
    /// per-path list would have been partial.
    ChangeOverflow,
    /// A watched directory could not be read. An unreadable
    /// directory is not an empty one: no deletions are announced
    /// for paths the failure merely hid.
    ReadError,
}

impl WatchInvalidationReason {
    fn token(self) -> &'static str {
        match self {
            Self::ChangeOverflow => "change_overflow",
            Self::ReadError => "read_error",
        }
    }
}

/// What one watch poll may announce for a directory (HDB-104).
/// Every cycle is either a complete bounded sample or a single
/// whole-project invalidation; a partial sample is never produced.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchPlan {
    /// Nothing changed.
    Unchanged,
    /// Complete bounded sample: every changed path, within caps.
    Notices(Vec<String>),
    /// The burst does not fit the bounded sample: invalidate the
    /// whole project with this reason instead of listing paths.
    Invalidate(WatchInvalidationReason),
}

/// Plans one watch cycle from the previous and current snapshots.
/// Creations, deletions and content edits are considered together
/// in every cycle, so a burst that creates one file and edits
/// twenty more is never reduced to just the creation. The
/// per-path sample is complete only while the total number of
/// changed paths stays within `MAX_WATCH_NOTICES` and the number
/// of content edits within `MAX_WATCH_CONTENT_SAMPLE`; beyond
/// either cap the plan is a whole-project invalidation, so no
/// change is ever dropped in silence.
///
/// Both snapshots must satisfy the index contract of
/// [`tree_signature`]: unique paths, sorted by path. The diff is
/// then a single merge pass over the two indexes (HDB-105): each
/// entry is visited once, no per-entry search and no hash index
/// is built per cycle, and notices come out already sorted. An
/// edit at the very end of the order costs the same merge step
/// as any other position.
fn plan_watch_diff(before: &[TreeEntry], current: &[TreeEntry]) -> WatchPlan {
    fn over_cap(notices: usize, modified: usize) -> bool {
        notices > MAX_WATCH_NOTICES || modified > MAX_WATCH_CONTENT_SAMPLE
    }
    let mut notices: Vec<String> = Vec::new();
    let mut modified = 0_usize;
    let (mut before_index, mut current_index) = (0_usize, 0_usize);
    while before_index < before.len() && current_index < current.len() {
        let (before_path, before_len, before_mtime) = &before[before_index];
        let (current_path, current_len, current_mtime) = &current[current_index];
        match before_path.cmp(current_path) {
            std::cmp::Ordering::Less => {
                // Only in the previous snapshot: a deletion.
                notices.push(before_path.clone());
                before_index += 1;
            }
            std::cmp::Ordering::Greater => {
                // Only in the current snapshot: a creation.
                notices.push(current_path.clone());
                current_index += 1;
            }
            std::cmp::Ordering::Equal => {
                if before_len != current_len || before_mtime != current_mtime {
                    modified += 1;
                    notices.push(current_path.clone());
                }
                before_index += 1;
                current_index += 1;
            }
        }
        if over_cap(notices.len(), modified) {
            return WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow);
        }
    }
    while before_index < before.len() {
        notices.push(before[before_index].0.clone());
        before_index += 1;
        if over_cap(notices.len(), modified) {
            return WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow);
        }
    }
    while current_index < current.len() {
        notices.push(current[current_index].0.clone());
        current_index += 1;
        if over_cap(notices.len(), modified) {
            return WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow);
        }
    }
    if notices.is_empty() {
        WatchPlan::Unchanged
    } else {
        WatchPlan::Notices(notices)
    }
}

/// Notice detail for one changed path, within the daemon detail
/// contract (bounded length, no control characters).
fn watch_detail(path: &str) -> String {
    path.chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_DETAIL_LEN)
        .collect()
}

/// Notice detail of a whole-project invalidation for `directory`:
/// `watch-invalidate:<reason>:<directory>`, sanitized and bounded
/// like every other detail. Consumers key the rebuild decision on
/// the `WATCH_INVALIDATE_PREFIX` prefix and the reason token.
fn watch_invalidation_detail(reason: WatchInvalidationReason, directory: &Path) -> String {
    watch_detail(&format!(
        "{}{}:{}",
        WATCH_INVALIDATE_PREFIX,
        reason.token(),
        directory.display()
    ))
}

/// Enqueues watch notice details for one directory's project
/// worker, counting each successfully handed-off notice. Returns
/// false when any send failed (the worker stopped): the caller
/// must then compensate with an invalidation or keep the previous
/// snapshot so the next poll retries — never advance silently
/// past changes nobody received (HDB-104).
async fn enqueue_watch_details(
    shared: &Shared,
    sender: &tokio::sync::mpsc::Sender<WorkerRequest>,
    details: &[String],
) -> bool {
    let mut all_sent = true;
    for detail in details {
        let (reply_tx, _reply_rx) = tokio::sync::oneshot::channel();
        match sender
            .send(WorkerRequest::Notify {
                detail: detail.clone(),
                reply: reply_tx,
            })
            .await
        {
            Ok(()) => {
                if let Ok(mut metrics) = shared.metrics.lock() {
                    metrics.record_notify();
                }
                shared.pending_notifies.fetch_add(1, Ordering::SeqCst);
            }
            Err(_) => all_sent = false,
        }
    }
    all_sent
}

/// Enqueues the single whole-project invalidation notice for one
/// directory, counting it (notice plus invalidation) only when
/// the worker accepted it, so the metric never claims a lost
/// recovery signal.
async fn enqueue_watch_invalidation(
    shared: &Shared,
    sender: &tokio::sync::mpsc::Sender<WorkerRequest>,
    reason: WatchInvalidationReason,
    directory: &Path,
) -> bool {
    let detail = watch_invalidation_detail(reason, directory);
    let (reply_tx, _reply_rx) = tokio::sync::oneshot::channel();
    if sender
        .send(WorkerRequest::Notify {
            detail,
            reply: reply_tx,
        })
        .await
        .is_err()
    {
        return false;
    }
    if let Ok(mut metrics) = shared.metrics.lock() {
        metrics.record_notify();
        metrics.record_watch_invalidation();
    }
    shared.pending_notifies.fetch_add(1, Ordering::SeqCst);
    true
}

/// Base watch poll interval: the cadence right after activity
/// (HDB-105). An unchanged directory doubles its interval per
/// idle cycle up to `WATCH_MAX_INTERVAL`; the first edit after a
/// long idle spell is therefore detected within one max interval
/// plus the walk itself, and sustained editing runs at this base
/// cadence.
const WATCH_BASE_INTERVAL: Duration = Duration::from_millis(250);
/// Cap of the adaptive idle interval (HDB-105): eight times the
/// base interval. Periodic reconciliation never stops — it only
/// slows — so detection survives any lost event by construction:
/// there is no event channel to lose.
const WATCH_MAX_INTERVAL: Duration = Duration::from_millis(2000);

/// Next idle interval after one poll (HDB-105). Any cycle that
/// was not cleanly idle — changes announced, an invalidation
/// sent, a frozen snapshot awaiting retry, or the first poll of
/// a read-error episode — resets to the base interval. Only
/// cleanly unchanged cycles (including silent repeats inside a
/// read-error episode) back off, doubling up to the cap.
fn next_idle_interval(current: Duration, changed: bool) -> Duration {
    if changed {
        WATCH_BASE_INTERVAL
    } else {
        current.saturating_mul(2).min(WATCH_MAX_INTERVAL)
    }
}

/// Per-directory watch state: the last snapshot whose changes
/// were fully announced (or compensated by an invalidation),
/// whether an unreadable-directory episode was already
/// announced, and the adaptive idle cadence (`idle_interval`
/// plus the instant the directory is next due, HDB-105).
struct WatchDirState {
    signature: Vec<TreeEntry>,
    read_failed: bool,
    idle_interval: Duration,
    next_due: Instant,
}

impl WatchDirState {
    fn new(signature: Vec<TreeEntry>) -> Self {
        Self {
            signature,
            read_failed: false,
            idle_interval: WATCH_BASE_INTERVAL,
            next_due: Instant::now(),
        }
    }

    /// Records the outcome of one poll in the adaptive cadence:
    /// cleanly idle cycles back off, everything else resets to
    /// the base interval and reschedules from now (HDB-105).
    fn record_outcome(&mut self, changed: bool) {
        self.idle_interval = next_idle_interval(self.idle_interval, changed);
        self.next_due = Instant::now() + self.idle_interval;
    }
}

/// Runs one watch poll for one directory (HDB-104). The snapshot
/// advances only when the cycle was fully announced: a complete
/// bounded sample, or a single whole-project invalidation
/// compensating an over-cap burst. A failed enqueue freezes the
/// snapshot, so the next poll re-derives and re-announces the
/// same changes without waiting for another edit. An unreadable
/// directory also freezes the snapshot, announces one read-error
/// invalidation per episode, and never announces deletions for
/// paths the failure merely hid. The snapshot itself is taken
/// off the async workers (`tree_signature_blocking`, HDB-105),
/// and every outcome is recorded in the adaptive idle cadence:
/// cleanly unchanged cycles back off, anything else (including
/// a frozen retry) resets to the base interval.
async fn poll_watch_dir(
    shared: &Shared,
    state: &mut WatchDirState,
    directory: &Path,
    sender: &tokio::sync::mpsc::Sender<WorkerRequest>,
) {
    let current = match tree_signature_blocking(directory).await {
        Ok(current) => current,
        Err(_) => {
            // The first poll of a read-error episode announces (or
            // tries to announce) and keeps the base cadence; silent
            // repeats inside the episode back off like idle cycles.
            let changed = !state.read_failed;
            if !state.read_failed
                && enqueue_watch_invalidation(
                    shared,
                    sender,
                    WatchInvalidationReason::ReadError,
                    directory,
                )
                .await
            {
                state.read_failed = true;
            }
            state.record_outcome(changed);
            return;
        }
    };
    state.read_failed = false;
    let mut changed = false;
    match plan_watch_diff(&state.signature, &current) {
        WatchPlan::Unchanged => {}
        WatchPlan::Notices(paths) => {
            changed = true;
            let details: Vec<String> = paths.iter().map(|path| watch_detail(path)).collect();
            if enqueue_watch_details(shared, sender, &details).await {
                state.signature = current;
            } else if enqueue_watch_invalidation(
                shared,
                sender,
                WatchInvalidationReason::ChangeOverflow,
                directory,
            )
            .await
            {
                // A send lost mid-sample is compensated by a full
                // invalidation: the consumer action is the same
                // rebuild either way.
                state.signature = current;
            }
            // Both sends lost: keep the previous snapshot; the
            // next poll retries the same diff on its own.
        }
        WatchPlan::Invalidate(reason) => {
            changed = true;
            if enqueue_watch_invalidation(shared, sender, reason, directory).await {
                state.signature = current;
            }
            // Lost invalidation: freeze and retry next poll.
        }
    }
    state.record_outcome(changed);
}

/// Polls the configured Markdown directories and enqueues one
/// noticed change per changed path into that directory's project
/// worker, where bursts coalesce like client notices. A cycle
/// whose burst exceeds the bounded sample instead enqueues a
/// single whole-project invalidation; see `poll_watch_dir`.
///
/// The loop wakes on the base tick but only polls directories
/// whose adaptive cadence is due (HDB-105): an idle directory
/// is walked at its backed-off interval, never skipped for
/// good. Snapshots themselves run on the blocking pool via
/// `poll_watch_dir`, so no walk occupies a Tokio worker.
async fn run_watch(shared: Arc<Shared>) {
    if shared.config.watch_dirs.is_empty() {
        return;
    }
    let watch_dirs = shared.config.watch_dirs.clone();
    let mut states: HashMap<PathBuf, WatchDirState> = HashMap::new();
    for dir in &watch_dirs {
        let signature = tree_signature_blocking(dir).await.unwrap_or_default();
        states.insert(dir.clone(), WatchDirState::new(signature));
    }
    loop {
        tokio::time::sleep(WATCH_BASE_INTERVAL).await;
        let now = Instant::now();
        for dir in &watch_dirs {
            let Some(state) = states.get_mut(dir) else {
                continue;
            };
            if now < state.next_due {
                continue;
            }
            let project = dir.display().to_string();
            let sender = shared.worker_for(&project).await;
            poll_watch_dir(&shared, state, dir, &sender).await;
        }
    }
}

/// Recovers one known cursor through its registered page provider
/// (HDB-103): offline sources are refused before any provider call,
/// the persisted cursor is loaded (a read, never a recovery by
/// itself), the provider is asked for the changes after it under a
/// fetch timeout, and the returned page is applied through the
/// ordinary sync staging. Only an applied page that inserted at
/// least one new event counts as an effective recovery: an
/// up-to-date confirmation or an empty gap prefix inserts nothing,
/// so idle cycles never grow `recoveries_total`. A provider,
/// timeout or persist failure counts as a failed recovery and
/// leaves the cursor unmoved, so the next cycle retries the same
/// position and staged events are never duplicated. Sources
/// without a provider only record the cursor read.
async fn recover_key(shared: &Arc<Shared>, key: &SyncCursorKey) {
    let source_key = key.source_key();
    if shared
        .config
        .is_offline(key.account(), &source_key, key.ref_name())
    {
        if let Ok(mut metrics) = shared.metrics.lock() {
            metrics.record_offline_refusal();
        }
        return;
    }
    let provider = shared.provider_for(key);
    let cursor = match shared.store.load_cursor(key).await {
        Ok(cursor) => {
            if let Ok(mut metrics) = shared.metrics.lock() {
                metrics.record_cursor_read();
            }
            cursor
        }
        Err(_) => {
            // A failed read is a failed recovery attempt only when a
            // provider recovery was actually going to run; without
            // one, nothing was attempted and nothing is counted.
            if provider.is_some() {
                if let Ok(mut metrics) = shared.metrics.lock() {
                    metrics.record_recovery_failure();
                }
            }
            return;
        }
    };
    let Some(provider) = provider else {
        return;
    };
    let after = cursor.as_ref().map_or(0, SyncCursor::sequence);
    // A hung provider must not stall this and later cycles: the
    // fetch is bounded by the cycle period (at least one second),
    // and a timeout counts as a failed recovery like any error.
    let fetch_timeout = shared.config.recovery_interval.max(Duration::from_secs(1));
    let page = match tokio::time::timeout(fetch_timeout, provider.fetch_after(key, after)).await {
        Ok(Ok(page)) => page,
        Ok(Err(_)) | Err(_) => {
            if let Ok(mut metrics) = shared.metrics.lock() {
                metrics.record_recovery_failure();
            }
            return;
        }
    };
    match apply_fetched_page(&shared.store, key, cursor.as_ref(), &page).await {
        Ok(applied) => {
            if let Ok(mut metrics) = shared.metrics.lock() {
                if applied.decision == "gap" {
                    metrics.record_gap();
                }
                metrics.record_fetch();
                if applied.inserted > 0 {
                    metrics.record_recovery_success();
                }
            }
        }
        Err(_) => {
            if let Ok(mut metrics) = shared.metrics.lock() {
                metrics.record_recovery_failure();
            }
        }
    }
}

/// Runs one periodic recovery cycle with bounded, gradual
/// admission (HDB-120): known cursors are visited in a sorted
/// order rotated by one admission window per cycle, and a new
/// per-key task is spawned only when a slot of the shared budget
/// (`recovery_concurrency`, default 8) frees. Spawned-but-waiting
/// tasks therefore never exceed the budget — the remaining keys
/// wait as plain work items in `pending`, observable through the
/// `recovery_pending` gauge — and a slow provider occupies at
/// most one slot, so it cannot monopolise the turns of the other
/// keys: every completion immediately admits the next key in
/// round-robin order. Every task outcome is classified instead
/// of discarded: a cancelled task (shutdown aborted it, or its
/// key was never admitted because shutdown stopped admission)
/// counts in `recovery_tasks_cancelled_total`, an internal
/// failure such as a panic counts in
/// `recovery_worker_failures_total`, and a cycle with either is
/// recorded as interrupted rather than completed, so it never
/// reads as clean success. Handled provider or store failures
/// keep their own counter inside `recover_key` and do not
/// interrupt the cycle. Skipped keys keep their persisted
/// cursor unmoved, so a later cycle retries the same position.
async fn run_recovery_cycle(shared: Arc<Shared>) {
    let mut keys: Vec<SyncCursorKey> = shared
        .known_keys
        .lock()
        .map_or_else(|_| Vec::new(), |keys| keys.iter().cloned().collect());
    keys.sort_by_cached_key(|key| {
        (
            key.account().to_string(),
            key.source_key(),
            key.ref_name().to_string(),
        )
    });
    let limit = shared.config.effective_recovery_concurrency();
    if !keys.is_empty() {
        let offset = shared.recovery_rotation.fetch_add(limit, Ordering::SeqCst) % keys.len();
        if offset > 0 {
            keys.rotate_left(offset);
        }
    }
    let mut pending: VecDeque<SyncCursorKey> = keys.into();
    let mut tasks = tokio::task::JoinSet::new();
    let mut shutdown_rx = shared.shutdown.subscribe();
    let mut cancelled: u64 = 0;
    let mut worker_failures: u64 = 0;
    let mut shutting_down = false;
    let publish_pending = |shared: &Shared, count: usize| {
        if let Ok(mut metrics) = shared.metrics.lock() {
            metrics.set_recovery_pending(count);
        }
    };
    publish_pending(&shared, pending.len());
    loop {
        while !shutting_down && tasks.len() < limit {
            if *shutdown_rx.borrow() {
                shutting_down = true;
                break;
            }
            let Some(key) = pending.pop_front() else {
                break;
            };
            publish_pending(&shared, pending.len());
            let task_shared = Arc::clone(&shared);
            tasks.spawn(async move {
                recover_key(&task_shared, &key).await;
            });
            if let Ok(mut metrics) = shared.metrics.lock() {
                metrics.observe_recovery_active(tasks.len());
            }
        }
        if tasks.is_empty() {
            if shutting_down || pending.is_empty() {
                break;
            }
            if *shutdown_rx.borrow() {
                shutting_down = true;
                continue;
            }
            break;
        }
        tokio::select! {
            joined = tasks.join_next() => {
                match joined {
                    Some(Ok(())) => {}
                    Some(Err(error)) if error.is_cancelled() => cancelled += 1,
                    Some(Err(_)) => worker_failures += 1,
                    None => {}
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_ok() && *shutdown_rx.borrow() {
                    shutting_down = true;
                    tasks.abort_all();
                }
            }
        }
    }
    if shutting_down {
        cancelled += u64::try_from(pending.len()).unwrap_or(u64::MAX);
    }
    publish_pending(&shared, 0);
    if let Ok(mut metrics) = shared.metrics.lock() {
        if cancelled > 0 {
            metrics.record_recovery_tasks_cancelled(cancelled);
        }
        if worker_failures > 0 {
            metrics.record_recovery_worker_failures(worker_failures);
        }
        if cancelled > 0 || worker_failures > 0 {
            metrics.record_recovery_cycle_interrupted();
        } else {
            metrics.record_recovery_cycle();
        }
    }
}

/// Periodic recovery loop: each tick runs one recovery cycle over
/// the durable cursors so a restart or a long idle period resumes
/// from the persisted positions instead of process memory.
async fn run_recovery(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(
            shared
                .config
                .recovery_interval
                .max(Duration::from_millis(10)),
        )
        .await;
        run_recovery_cycle(Arc::clone(&shared)).await;
    }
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
        .then(|| tokio::spawn(run_watch(Arc::clone(&shared))));
    let recovery_task = tokio::spawn(run_recovery(Arc::clone(&shared)));
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(backend)?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(handle_connection(stream, Arc::clone(&shared)));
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
                value.get("uptime_secs").and_then(Value::as_u64).unwrap_or(0),
                value
                    .get("rss_kb")
                    .and_then(Value::as_u64)
                    .map_or_else(|| "-".to_string(), |rss| rss.to_string()),
                value.get("pending_notifies").and_then(Value::as_u64).unwrap_or(0),
                value.get("known_cursors").and_then(Value::as_u64).unwrap_or(0),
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
            value.get("needs_rebuild").and_then(Value::as_bool).unwrap_or(false),
            value.get("latency_ms").and_then(Value::as_u64).unwrap_or(0),
        )),
        Some("resume") => {
            out_line(&format!(
                "cursor_sequence={} needs_rebuild={} missed={}",
                value
                    .get("cursor_sequence")
                    .and_then(Value::as_u64)
                    .map_or_else(|| "-".to_string(), |seq| seq.to_string()),
                value.get("needs_rebuild").and_then(Value::as_bool).unwrap_or(false),
                value.get("missed_count").and_then(Value::as_u64).unwrap_or(0),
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
            eprintln!("error: unknown daemon command '{other}'\nRun 'hodei-boards daemon --help' for usage.");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::AtomicBool;

    /// In-memory remote held by a test provider: every event the
    /// "remote" owns, plus failure and delay switches. This is the
    /// real per-source provider wired into recovery, not a socket
    /// injection: recovery must discover the missed page by asking
    /// after the persisted cursor.
    struct FakeRemote {
        events: Vec<RemoteEvent>,
        revision_seq: u64,
        calls: AtomicUsize,
        last_after: Mutex<u64>,
        fail: AtomicBool,
        delay: Duration,
    }

    impl FakeRemote {
        fn new(events: Vec<RemoteEvent>, revision_seq: u64) -> Self {
            Self {
                events,
                revision_seq,
                calls: AtomicUsize::new(0),
                last_after: Mutex::new(0),
                fail: AtomicBool::new(false),
                delay: Duration::ZERO,
            }
        }

        fn with_delay(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl PageProvider for FakeRemote {
        async fn fetch_after(
            &self,
            _key: &SyncCursorKey,
            after_sequence: u64,
        ) -> Result<FetchPage, PageProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut seen) = self.last_after.lock() {
                *seen = after_sequence;
            }
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err(PageProviderError::Unavailable(
                    "remote refused the page".to_string(),
                ));
            }
            let events: Vec<RemoteEvent> = self
                .events
                .iter()
                .filter(|event| event.sequence() > after_sequence)
                .cloned()
                .collect();
            let earliest = events.first().map_or(0, RemoteEvent::sequence);
            let revision = SourceRevision::git_sha(format!("{:064x}", self.revision_seq), "HEAD")
                .map_err(|error| PageProviderError::Unavailable(error.to_string()))?;
            FetchPage::new(revision, None, earliest, events, true, now_unix())
                .map_err(|error| PageProviderError::Unavailable(error.to_string()))
        }
    }

    fn temp_state(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |delta| delta.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "hdb103-{tag}-{}-{nanos}-{counter}.db",
            std::process::id()
        ))
    }

    fn cursor_key(account: &str, name: &str) -> SyncCursorKey {
        let hrn = hodei_hrn::Hrn::new("hodei", "boards", "global", account, "BacklogSource", name)
            .expect("source hrn");
        SyncCursorKey::new(account, hrn, "refs/heads/main").expect("cursor key")
    }

    fn revision(seq: u64) -> SourceRevision {
        SourceRevision::git_sha(format!("{seq:064x}"), "HEAD").expect("revision")
    }

    fn up(seq: u64, item: &str, content: &str) -> RemoteEvent {
        RemoteEvent::upsert(seq, item, content).expect("event")
    }

    fn shared_with(store: Arc<SqliteOperationStore>, offline: HashSet<String>) -> Arc<Shared> {
        shared_with_concurrency(store, offline, DEFAULT_RECOVERY_CONCURRENCY)
    }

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
            shutdown,
        })
    }

    fn metrics_of(shared: &Shared) -> DaemonMetrics {
        shared.metrics.lock().expect("metrics").clone()
    }

    async fn staged_seqs(store: &SqliteOperationStore, key: &SyncCursorKey) -> Vec<u64> {
        store
            .staged_events(key)
            .await
            .expect("staged events")
            .iter()
            .map(RemoteEvent::sequence)
            .collect()
    }

    /// AC1 (HDB-103): a remote notice that never arrived over the
    /// socket is recovered on the next reconnect cycle through the
    /// registered per-source provider — no manual socket injection.
    #[tokio::test]
    async fn omitted_remote_notice_is_recovered_on_reconnect_without_socket_push() {
        let db = temp_state("omitted");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let key = cursor_key("acme", "src-omitted");
        // Earlier sync already staged sequences 1..=2.
        store
            .persist_fetch(
                &key,
                &[up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
                &revision(2),
                None,
                now_unix(),
                true,
                false,
            )
            .await
            .expect("seed fetch");
        // The remote then published 3 (its notice over the socket was
        // omitted) and 4. Recovery must ask after cursor 2.
        let remote = Arc::new(FakeRemote::new(
            vec![
                up(1, "HDB-1", "doc-1"),
                up(2, "HDB-2", "doc-2"),
                up(3, "HDB-3", "doc-3-omitted"),
                RemoteEvent::tombstone(4, "HDB-4").expect("tombstone"),
            ],
            4,
        ));
        let shared = shared_with(store.clone(), HashSet::new());
        shared.register_provider(key.clone(), remote.clone());

        run_recovery_cycle(Arc::clone(&shared)).await;

        assert_eq!(remote.calls(), 1, "provider asked once");
        assert_eq!(*remote.last_after.lock().expect("after"), 2);
        let cursor = store
            .load_cursor(&key)
            .await
            .expect("load cursor")
            .expect("cursor persisted");
        assert_eq!(cursor.sequence(), 4, "cursor advanced past the omission");
        assert_eq!(staged_seqs(&store, &key).await, vec![1, 2, 3, 4]);
        let staged = store.staged_events(&key).await.expect("staged");
        assert_eq!(staged[2].kind().content(), Some("doc-3-omitted"));
        let metrics = metrics_of(&shared);
        assert_eq!(metrics.recoveries_total(), 1);
        assert_eq!(metrics.recovery_failures_total(), 0);
        assert_eq!(metrics.cursor_reads_total(), 1);
        assert_eq!(metrics.fetches_total(), 1);

        // A second cycle finds nothing fresh and duplicates nothing;
        // confirming up-to-date inserts nothing, so the recovery
        // count stays at one while reads and fetches still advance.
        run_recovery_cycle(Arc::clone(&shared)).await;
        assert_eq!(staged_seqs(&store, &key).await, vec![1, 2, 3, 4]);
        let idle_metrics = metrics_of(&shared);
        assert_eq!(idle_metrics.recoveries_total(), 1);
        assert_eq!(idle_metrics.cursor_reads_total(), 2);
        assert_eq!(idle_metrics.fetches_total(), 2);
        let _ = std::fs::remove_file(&db);
    }

    /// HDB-103 metric fix: idle cycles against a healthy, already
    /// staged provider still ask and confirm each cycle, but insert
    /// nothing — so `recoveries_total` must not grow while cycles,
    /// cursor reads and fetches do.
    #[tokio::test]
    async fn idle_cycles_with_healthy_provider_never_grow_recoveries() {
        let db = temp_state("idle");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let key = cursor_key("acme", "src-idle");
        store
            .persist_fetch(
                &key,
                &[up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
                &revision(2),
                None,
                now_unix(),
                true,
                false,
            )
            .await
            .expect("seed fetch");
        let remote = Arc::new(FakeRemote::new(
            vec![up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
            2,
        ));
        let shared = shared_with(store.clone(), HashSet::new());
        shared.register_provider(key.clone(), remote.clone());

        for _ in 0..4 {
            run_recovery_cycle(Arc::clone(&shared)).await;
        }

        assert_eq!(remote.calls(), 4, "the provider is still asked each cycle");
        assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);
        let metrics = metrics_of(&shared);
        assert_eq!(metrics.recovery_cycles(), 4);
        assert_eq!(metrics.cursor_reads_total(), 4);
        assert_eq!(metrics.fetches_total(), 4);
        assert_eq!(
            metrics.recoveries_total(),
            0,
            "confirming up-to-date is not a recovery"
        );
        assert_eq!(metrics.recovery_failures_total(), 0);
        let _ = std::fs::remove_file(&db);
    }

    /// HDB-103 metric fix: a gap whose contiguous prefix is empty
    /// persists nothing new, so it counts as a gap (and a fetch)
    /// but never as a recovery, and the cursor stays put.
    #[tokio::test]
    async fn gap_without_prefix_never_counts_as_recovery() {
        let db = temp_state("gapempty");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let key = cursor_key("acme", "src-gap");
        store
            .persist_fetch(
                &key,
                &[up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
                &revision(2),
                None,
                now_unix(),
                true,
                false,
            )
            .await
            .expect("seed fetch");
        // The retained remote window jumped to 5, past cursor+1=3.
        let remote = Arc::new(FakeRemote::new(vec![up(5, "HDB-5", "doc-5")], 5));
        let shared = shared_with(store.clone(), HashSet::new());
        shared.register_provider(key.clone(), remote.clone());

        run_recovery_cycle(Arc::clone(&shared)).await;

        let cursor = store
            .load_cursor(&key)
            .await
            .expect("load cursor")
            .expect("cursor persisted");
        assert_eq!(cursor.sequence(), 2, "empty gap prefix moves no cursor");
        assert!(cursor.needs_rebuild());
        assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);
        let metrics = metrics_of(&shared);
        assert_eq!(metrics.gap_refusals(), 1);
        assert_eq!(metrics.recoveries_total(), 0);
        assert_eq!(metrics.recovery_failures_total(), 0);
        let _ = std::fs::remove_file(&db);
    }

    /// HDB-103 minor: a provider slower than the fetch bound fails
    /// the attempt without stalling the cycle or moving the cursor,
    /// so later cycles still run.
    #[tokio::test]
    async fn provider_slower_than_fetch_timeout_fails_without_moving_cursor() {
        let db = temp_state("timeout");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let key = cursor_key("acme", "src-timeout");
        let remote = Arc::new(
            FakeRemote::new(vec![up(1, "HDB-1", "doc-1")], 1).with_delay(Duration::from_secs(3)),
        );
        let shared = shared_with(store.clone(), HashSet::new());
        shared.register_provider(key.clone(), remote.clone());

        // The test config interval is 200 ms, so the fetch bound is
        // the one-second floor: far below the provider delay.
        let started = Instant::now();
        run_recovery_cycle(Arc::clone(&shared)).await;
        let elapsed = started.elapsed();

        assert_eq!(remote.calls(), 1);
        assert!(
            elapsed >= Duration::from_millis(800),
            "the cycle waited for the fetch bound: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(2500),
            "the cycle must not wait for the full provider delay: {elapsed:?}"
        );
        assert!(store
            .load_cursor(&key)
            .await
            .expect("load cursor")
            .is_none());
        let metrics = metrics_of(&shared);
        assert_eq!(metrics.recovery_failures_total(), 1);
        assert_eq!(metrics.recoveries_total(), 0);
        assert_eq!(metrics.fetches_total(), 0);
        let _ = std::fs::remove_file(&db);
    }

    /// Reading a cursor without a provider is recorded as a read,
    /// never as a recovery (HDB-103 metric separation).
    #[tokio::test]
    async fn cursor_read_without_provider_never_counts_as_recovery() {
        let db = temp_state("readonly");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let key = cursor_key("acme", "src-readonly");
        let shared = shared_with(store, HashSet::new());
        if let Ok(mut keys) = shared.known_keys.lock() {
            keys.insert(key);
        }
        run_recovery_cycle(Arc::clone(&shared)).await;
        let metrics = metrics_of(&shared);
        assert_eq!(metrics.cursor_reads_total(), 1);
        assert_eq!(metrics.recoveries_total(), 0);
        assert_eq!(metrics.recovery_failures_total(), 0);
        assert_eq!(metrics.recovery_cycles(), 1);
        let _ = std::fs::remove_file(&db);
    }

    /// AC2 (HDB-103): a failed page advances no cursor and counts no
    /// successful recovery; after a restart the retry recovers the
    /// events exactly once, and repeating the cycle duplicates none.
    #[tokio::test]
    async fn failed_page_leaves_cursor_unmoved_and_retry_never_duplicates() {
        let db = temp_state("failed");
        let key = cursor_key("acme", "src-failed");
        let remote = Arc::new(FakeRemote::new(
            vec![up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
            2,
        ));
        remote.fail.store(true, Ordering::SeqCst);

        // First daemon life: the provider page fails.
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store.clone(), HashSet::new());
        shared.register_provider(key.clone(), remote.clone());
        run_recovery_cycle(Arc::clone(&shared)).await;
        assert!(
            store
                .load_cursor(&key)
                .await
                .expect("load cursor")
                .is_none(),
            "failed page must not create or advance a cursor"
        );
        assert!(staged_seqs(&store, &key).await.is_empty());
        let metrics = metrics_of(&shared);
        assert_eq!(metrics.recoveries_total(), 0, "failure is no recovery");
        assert_eq!(metrics.recovery_failures_total(), 1);
        assert_eq!(metrics.fetches_total(), 0);
        drop(shared);
        drop(store);

        // Restart over the same durable store; the remote now answers.
        remote.fail.store(false, Ordering::SeqCst);
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("reopen store"));
        let shared = shared_with(store.clone(), HashSet::new());
        shared.register_provider(key.clone(), remote.clone());
        run_recovery_cycle(Arc::clone(&shared)).await;
        let cursor = store
            .load_cursor(&key)
            .await
            .expect("load cursor")
            .expect("cursor after retry");
        assert_eq!(cursor.sequence(), 2);
        assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);

        // Repeating after the restart still duplicates nothing; the
        // repeat only confirms up-to-date, so no new recovery counts.
        run_recovery_cycle(Arc::clone(&shared)).await;
        assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);
        let metrics = metrics_of(&shared);
        assert_eq!(metrics.recovery_failures_total(), 0);
        assert_eq!(metrics.recoveries_total(), 1);
        let _ = std::fs::remove_file(&db);
    }

    /// AC3 offline (HDB-103): an offline source makes zero provider
    /// calls across cycles and keeps no cursor.
    #[tokio::test]
    async fn offline_source_makes_zero_provider_calls() {
        let db = temp_state("offline");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let key = cursor_key("acme", "src-offline");
        let remote = Arc::new(FakeRemote::new(vec![up(1, "HDB-1", "doc-1")], 1));
        let shared = shared_with(store.clone(), HashSet::from([key.source_key()]));
        shared.register_provider(key.clone(), remote.clone());
        run_recovery_cycle(Arc::clone(&shared)).await;
        run_recovery_cycle(Arc::clone(&shared)).await;
        assert_eq!(remote.calls(), 0, "offline must never call the provider");
        assert!(store
            .load_cursor(&key)
            .await
            .expect("load cursor")
            .is_none());
        let metrics = metrics_of(&shared);
        assert_eq!(metrics.recoveries_total(), 0);
        assert_eq!(metrics.offline_refusals(), 2);
        let _ = std::fs::remove_file(&db);
    }

    /// AC3 isolation (HDB-103): a slow tenant's provider does not
    /// stop the other tenant's recovery in the same cycle.
    #[tokio::test]
    async fn slow_tenant_provider_does_not_block_other_tenant_recovery() {
        let db = temp_state("slow");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let slow_key = cursor_key("acme", "src-slow");
        let fast_key = cursor_key("acme", "src-fast");
        let slow = Arc::new(
            FakeRemote::new(vec![up(1, "SLOW-1", "slow-doc")], 1)
                .with_delay(Duration::from_millis(600)),
        );
        let fast = Arc::new(FakeRemote::new(vec![up(1, "FAST-1", "fast-doc")], 1));
        let shared = shared_with(store.clone(), HashSet::new());
        shared.register_provider(slow_key.clone(), slow);
        shared.register_provider(fast_key.clone(), fast);

        let cycle = tokio::spawn(run_recovery_cycle(Arc::clone(&shared)));
        // While the slow provider still sleeps, the fast tenant must
        // already be recovered.
        let deadline = Instant::now() + Duration::from_millis(400);
        let mut fast_recovered = false;
        while Instant::now() < deadline {
            if staged_seqs(&store, &fast_key).await == vec![1] {
                fast_recovered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            fast_recovered,
            "fast tenant must recover while the slow one is pending"
        );
        assert!(
            staged_seqs(&store, &slow_key).await.is_empty(),
            "slow tenant is still fetching"
        );
        cycle.await.expect("cycle task");
        assert_eq!(staged_seqs(&store, &slow_key).await, vec![1]);
        assert_eq!(metrics_of(&shared).recoveries_total(), 2);
        let _ = std::fs::remove_file(&db);
    }

    /// HDB-120 measuring provider: counts concurrent fetches and
    /// their historical peak, sleeps a fixed delay inside the
    /// fetch, then answers sequence 1 for every key.
    struct CountingRemote {
        active: AtomicUsize,
        max_active: AtomicUsize,
        calls: AtomicUsize,
        delay: Duration,
    }

    impl CountingRemote {
        fn max_active(&self) -> usize {
            self.max_active.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl PageProvider for CountingRemote {
        async fn fetch_after(
            &self,
            _key: &SyncCursorKey,
            after_sequence: u64,
        ) -> Result<FetchPage, PageProviderError> {
            let now_active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(now_active, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            let events = if after_sequence == 0 {
                vec![up(1, "HDB-1", "doc-1")]
            } else {
                Vec::new()
            };
            let earliest = events.first().map_or(0, RemoteEvent::sequence);
            let revision = SourceRevision::git_sha(format!("{:064x}", 1), "HEAD")
                .map_err(|error| PageProviderError::Unavailable(error.to_string()))?;
            FetchPage::new(revision, None, earliest, events, true, now_unix())
                .map_err(|error| PageProviderError::Unavailable(error.to_string()))
        }
    }

    /// AC1 (HDB-120): with 1000 known cursors and a budget of 8,
    /// at most 8 provider fetches (and at most 8 admitted tasks)
    /// are ever active at once, while the not-yet-admitted keys
    /// stay observable through the pending gauge and drain to
    /// zero. Every key is still recovered exactly once.
    #[tokio::test]
    async fn thousand_cursors_never_exceed_eight_active_recoveries() {
        let db = temp_state("thousand122");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let counting = Arc::new(CountingRemote {
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
            delay: Duration::from_millis(20),
        });
        let shared = shared_with_concurrency(store.clone(), HashSet::new(), 8);
        let mut keys = Vec::new();
        for index in 0..1000 {
            let key = cursor_key("acme", &format!("src-bulk-{index:04}"));
            shared.register_provider(key.clone(), Arc::clone(&counting) as Arc<dyn PageProvider>);
            keys.push(key);
        }

        let cycle = tokio::spawn(run_recovery_cycle(Arc::clone(&shared)));
        let mut pending_peak = 0_u64;
        while !cycle.is_finished() {
            pending_peak = pending_peak.max(metrics_of(&shared).recovery_pending());
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        cycle.await.expect("cycle task");

        let provider_max = counting.max_active();
        let metrics = metrics_of(&shared);
        eprintln!(
            "AC1 keys=1000 limit=8 provider_max_active={} scheduler_active_max={} pending_peak_observed={} calls={} recoveries={}",
            provider_max,
            metrics.recovery_active_max(),
            pending_peak,
            counting.calls.load(Ordering::SeqCst),
            metrics.recoveries_total()
        );
        assert!(
            provider_max <= 8,
            "provider fetches bounded: {provider_max}"
        );
        assert_eq!(provider_max, 8, "the budget is actually used");
        assert_eq!(metrics.recovery_active_max(), 8);
        assert!(
            (1..=1000).contains(&pending_peak),
            "pending stayed observable and within the key count: {pending_peak}"
        );
        assert_eq!(metrics.recovery_pending(), 0, "pending drains to zero");
        assert_eq!(counting.calls.load(Ordering::SeqCst), 1000);
        assert_eq!(metrics.recoveries_total(), 1000);
        assert_eq!(metrics.recovery_cycles(), 1);
        assert_eq!(metrics.recovery_cycles_interrupted_total(), 0);
        assert_eq!(metrics.recovery_tasks_cancelled_total(), 0);
        assert_eq!(metrics.recovery_worker_failures_total(), 0);
        assert_eq!(metrics.recovery_failures_total(), 0);
        for key in [&keys[0], &keys[500], &keys[999]] {
            assert_eq!(
                store
                    .load_cursor(key)
                    .await
                    .expect("load cursor")
                    .expect("cursor persisted")
                    .sequence(),
                1
            );
            assert_eq!(staged_seqs(&store, key).await, vec![1]);
        }
        let _ = std::fs::remove_file(&db);
    }

    /// AC2 fairness (HDB-120): one slow source occupies a single
    /// admission slot and cannot monopolise the turns — with a
    /// budget of 2, fast keys keep being admitted and recovered
    /// while the slow fetch is still pending.
    #[tokio::test]
    async fn slow_source_does_not_monopolise_recovery_turns() {
        let db = temp_state("fair120");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        // `src-aaa-slow` sorts first, so it is admitted in the
        // first window and holds one of the two slots.
        let slow_key = cursor_key("acme", "src-aaa-slow");
        let slow = Arc::new(
            FakeRemote::new(vec![up(1, "SLOW-1", "slow-doc")], 1)
                .with_delay(Duration::from_millis(700)),
        );
        let fast_remote = Arc::new(CountingRemote {
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
            delay: Duration::ZERO,
        });
        let shared = shared_with_concurrency(store.clone(), HashSet::new(), 2);
        shared.register_provider(slow_key.clone(), slow);
        let mut fast_keys = Vec::new();
        for index in 0..20 {
            let key = cursor_key("acme", &format!("src-fast-{index:02}"));
            shared.register_provider(
                key.clone(),
                Arc::clone(&fast_remote) as Arc<dyn PageProvider>,
            );
            fast_keys.push(key);
        }

        let cycle = tokio::spawn(run_recovery_cycle(Arc::clone(&shared)));
        let deadline = Instant::now() + Duration::from_millis(400);
        let mut fast_done = 0_usize;
        while Instant::now() < deadline {
            fast_done = 0;
            for key in &fast_keys {
                if store.load_cursor(key).await.expect("load cursor").is_some() {
                    fast_done += 1;
                }
            }
            if fast_done >= 10 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        eprintln!(
            "AC2 fairness fast_done_while_slow_pending={fast_done}/20 slow_staged_empty={}",
            staged_seqs(&store, &slow_key).await.is_empty()
        );
        assert!(
            fast_done >= 10,
            "fast keys must keep recovering while the slow one is pending: {fast_done}"
        );
        assert!(
            staged_seqs(&store, &slow_key).await.is_empty(),
            "slow source is still fetching"
        );
        cycle.await.expect("cycle task");
        assert_eq!(staged_seqs(&store, &slow_key).await, vec![1]);
        let metrics = metrics_of(&shared);
        assert_eq!(metrics.recoveries_total(), 21);
        assert_eq!(metrics.recovery_cycles(), 1);
        assert_eq!(metrics.recovery_active_max(), 2);
        assert_eq!(metrics.recovery_worker_failures_total(), 0);
        assert_eq!(metrics.recovery_tasks_cancelled_total(), 0);
        let _ = std::fs::remove_file(&db);
    }

    /// AC2 cancellation (HDB-120): shutdown aborts the admitted
    /// tasks, stops admission, and counts every skipped key as
    /// cancelled — separately from the completed-cycle counter,
    /// which does not move. No cursor is confirmed.
    #[tokio::test]
    async fn shutdown_cancels_recovery_tasks_without_completing_cycle() {
        let db = temp_state("cancel120");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let blocking = Arc::new(
            FakeRemote::new(vec![up(1, "HDB-1", "doc-1")], 1).with_delay(Duration::from_secs(5)),
        );
        let shared = shared_with_concurrency(store.clone(), HashSet::new(), 2);
        let mut keys = Vec::new();
        for index in 0..10 {
            let key = cursor_key("acme", &format!("src-block-{index:02}"));
            shared.register_provider(key.clone(), blocking.clone());
            keys.push(key);
        }
        let cycle = tokio::spawn(run_recovery_cycle(Arc::clone(&shared)));
        let deadline = Instant::now() + Duration::from_secs(2);
        while blocking.calls() < 2 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(blocking.calls(), 2, "both budget slots are fetching");

        let stopped_at = Instant::now();
        shared.shutdown.send_modify(|value| *value = true);
        tokio::time::timeout(Duration::from_secs(3), cycle)
            .await
            .expect("cycle must stop promptly after shutdown")
            .expect("cycle task");
        let elapsed = stopped_at.elapsed();

        let metrics = metrics_of(&shared);
        eprintln!(
            "AC2 cancellation elapsed_after_shutdown_ms={} cancelled={} interrupted={} completed={} calls={}",
            elapsed.as_millis(),
            metrics.recovery_tasks_cancelled_total(),
            metrics.recovery_cycles_interrupted_total(),
            metrics.recovery_cycles(),
            blocking.calls()
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "shutdown aborted promptly: {elapsed:?}"
        );
        assert_eq!(blocking.calls(), 2, "no key was admitted after shutdown");
        assert_eq!(metrics.recovery_tasks_cancelled_total(), 10);
        assert_eq!(metrics.recovery_worker_failures_total(), 0);
        assert_eq!(metrics.recovery_failures_total(), 0);
        assert_eq!(metrics.recoveries_total(), 0);
        assert_eq!(
            metrics.recovery_cycles(),
            0,
            "cancelled cycle is no completed cycle"
        );
        assert_eq!(metrics.recovery_cycles_interrupted_total(), 1);
        assert_eq!(metrics.recovery_pending(), 0);
        for key in &keys {
            assert!(store.load_cursor(key).await.expect("load cursor").is_none());
        }
        let _ = std::fs::remove_file(&db);
    }

    /// HDB-120 internal-failure provider: panics for the source
    /// whose name contains `panic`, answers sequence 1 otherwise.
    /// A panic inside the fetch propagates out of the per-key
    /// recovery task, simulating a worker internal failure.
    struct PanicRemote;

    #[async_trait]
    impl PageProvider for PanicRemote {
        async fn fetch_after(
            &self,
            key: &SyncCursorKey,
            _after_sequence: u64,
        ) -> Result<FetchPage, PageProviderError> {
            if key.source_key().contains("panic") {
                panic!("simulated internal worker failure");
            }
            let revision = SourceRevision::git_sha(format!("{:064x}", 1), "HEAD")
                .map_err(|error| PageProviderError::Unavailable(error.to_string()))?;
            FetchPage::new(
                revision,
                None,
                1,
                vec![up(1, "HDB-1", "doc-1")],
                true,
                now_unix(),
            )
            .map_err(|error| PageProviderError::Unavailable(error.to_string()))
        }
    }

    /// AC2 internal failure (HDB-120): a panicking worker task
    /// counts as a worker failure, separated from the completed
    /// cycle (which does not move) and from handled recovery
    /// failures (which stay at zero). Healthy keys in the same
    /// cycle still recover; the panicked key confirms no cursor.
    #[tokio::test]
    async fn internal_worker_failure_is_counted_separately_from_completed_cycle() {
        let db = temp_state("panic120");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store.clone(), HashSet::new());
        let panic_key = cursor_key("acme", "src-panic");
        let ok_one = cursor_key("acme", "src-ok-one");
        let ok_two = cursor_key("acme", "src-ok-two");
        for key in [&panic_key, &ok_one, &ok_two] {
            shared.register_provider(key.clone(), Arc::new(PanicRemote) as Arc<dyn PageProvider>);
        }

        run_recovery_cycle(Arc::clone(&shared)).await;

        let metrics = metrics_of(&shared);
        eprintln!(
            "AC2 internal worker_failures={} cancelled={} completed={} interrupted={} handled_failures={} recoveries={}",
            metrics.recovery_worker_failures_total(),
            metrics.recovery_tasks_cancelled_total(),
            metrics.recovery_cycles(),
            metrics.recovery_cycles_interrupted_total(),
            metrics.recovery_failures_total(),
            metrics.recoveries_total()
        );
        assert_eq!(metrics.recovery_worker_failures_total(), 1);
        assert_eq!(metrics.recovery_tasks_cancelled_total(), 0);
        assert_eq!(metrics.recovery_failures_total(), 0);
        assert_eq!(metrics.recovery_cycles(), 0);
        assert_eq!(metrics.recovery_cycles_interrupted_total(), 1);
        assert_eq!(metrics.recoveries_total(), 2);
        assert!(store
            .load_cursor(&panic_key)
            .await
            .expect("load cursor")
            .is_none());
        for key in [&ok_one, &ok_two] {
            assert_eq!(staged_seqs(&store, key).await, vec![1]);
        }
        let _ = std::fs::remove_file(&db);
    }

    /// AC3 (HDB-120, preserving HDB-103): stopping after a failed
    /// page and resuming over the same durable store keeps the
    /// seeded cursor unmoved by the failure — the failed page is
    /// never confirmed — and the retry after the restart recovers
    /// each missed event exactly once. The offline source makes
    /// zero provider calls in both lives.
    #[tokio::test]
    async fn stop_and_resume_keeps_cursor_and_offline_makes_zero_calls() {
        let db = temp_state("resume120");
        let key = cursor_key("acme", "src-resume");
        let offline_key = cursor_key("acme", "src-resume-offline");
        let remote = Arc::new(FakeRemote::new(
            vec![
                up(1, "HDB-1", "doc-1"),
                up(2, "HDB-2", "doc-2"),
                up(3, "HDB-3", "doc-3"),
            ],
            3,
        ));
        let offline_remote = Arc::new(FakeRemote::new(vec![up(1, "OFF-1", "off-doc")], 1));
        let offline = HashSet::from([offline_key.source_key()]);

        // First life: seed cursor 2, then the page after it fails.
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        store
            .persist_fetch(
                &key,
                &[up(1, "HDB-1", "doc-1"), up(2, "HDB-2", "doc-2")],
                &revision(2),
                None,
                now_unix(),
                true,
                false,
            )
            .await
            .expect("seed fetch");
        remote.fail.store(true, Ordering::SeqCst);
        let shared = shared_with(store.clone(), offline.clone());
        shared.register_provider(key.clone(), remote.clone());
        shared.register_provider(offline_key.clone(), offline_remote.clone());
        run_recovery_cycle(Arc::clone(&shared)).await;
        assert_eq!(
            store
                .load_cursor(&key)
                .await
                .expect("load cursor")
                .expect("seeded cursor")
                .sequence(),
            2,
            "the failed page must not confirm or move the cursor"
        );
        assert_eq!(staged_seqs(&store, &key).await, vec![1, 2]);
        let first = metrics_of(&shared);
        assert_eq!(first.recoveries_total(), 0);
        assert_eq!(first.recovery_failures_total(), 1);
        assert_eq!(first.fetches_total(), 0);
        assert_eq!(offline_remote.calls(), 0);
        assert_eq!(first.offline_refusals(), 1);
        drop(shared);
        drop(store);

        // Stop and resume: a fresh daemon over the same store,
        // the remote healthy again. The retry asks after cursor 2
        // and recovers sequence 3 exactly once; offline still
        // makes zero provider calls.
        remote.fail.store(false, Ordering::SeqCst);
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("reopen store"));
        let shared = shared_with(store.clone(), offline);
        shared.register_provider(key.clone(), remote.clone());
        shared.register_provider(offline_key.clone(), offline_remote.clone());
        run_recovery_cycle(Arc::clone(&shared)).await;
        assert_eq!(
            *remote.last_after.lock().expect("after"),
            2,
            "the retry resumes from the conserved cursor"
        );
        assert_eq!(
            store
                .load_cursor(&key)
                .await
                .expect("load cursor")
                .expect("cursor after resume")
                .sequence(),
            3
        );
        assert_eq!(staged_seqs(&store, &key).await, vec![1, 2, 3]);
        assert_eq!(
            offline_remote.calls(),
            0,
            "offline never calls the provider"
        );
        assert!(store
            .load_cursor(&offline_key)
            .await
            .expect("load cursor")
            .is_none());
        let second = metrics_of(&shared);
        assert_eq!(second.recoveries_total(), 1);
        assert_eq!(second.recovery_failures_total(), 0);
        assert_eq!(second.offline_refusals(), 1);
        assert_eq!(second.recovery_cycles(), 1);
        let _ = std::fs::remove_file(&db);
    }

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

    // --- HDB-104 watch invalidation -----------------------------------
    //
    // A watch cycle either announces a complete bounded sample or
    // one whole-project invalidation. The consumer model below is
    // deliberately independent of the daemon walker: it rebuilds
    // the expected view straight from disk and compares it field by
    // field (path -> content) with the view obtained by applying
    // the announced plan to the stale view.

    fn tree_entry(path: &str, len: u64, mtime: i128) -> TreeEntry {
        (path.to_string(), len, mtime)
    }

    fn temp_watch_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |delta| delta.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "hdb104-watch-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("watch dir");
        dir
    }

    fn write_file(path: &Path, content: &str) {
        std::fs::write(path, content).expect("write file");
    }

    /// Drains the notify details a poll enqueued, in order.
    fn drain_notify_details(
        receiver: &mut tokio::sync::mpsc::Receiver<WorkerRequest>,
    ) -> Vec<String> {
        let mut details = Vec::new();
        while let Ok(WorkerRequest::Notify { detail, .. }) = receiver.try_recv() {
            details.push(detail);
        }
        details
    }

    /// Independent reconstruction of the consumer view from disk.
    fn reconstruct_view(root: &Path) -> std::collections::BTreeMap<String, String> {
        fn walk(dir: &Path, out: &mut std::collections::BTreeMap<String, String>) {
            for entry in std::fs::read_dir(dir).expect("read dir") {
                let path = entry.expect("dir entry").path();
                let key = path.display().to_string();
                if path.is_dir() {
                    out.insert(key, "<dir>".to_string());
                    walk(&path, out);
                } else {
                    out.insert(key, std::fs::read_to_string(&path).expect("read file"));
                }
            }
        }
        let mut view = std::collections::BTreeMap::new();
        walk(root, &mut view);
        view
    }

    /// Applies one announced plan to a stale consumer view the way
    /// a consumer must: listed paths are refreshed in place, an
    /// invalidation rebuilds the whole project from disk.
    fn apply_plan_to_view(
        view: &mut std::collections::BTreeMap<String, String>,
        plan: &WatchPlan,
        root: &Path,
    ) {
        match plan {
            WatchPlan::Unchanged => {}
            WatchPlan::Notices(paths) => {
                for path in paths {
                    let on_disk = PathBuf::from(path);
                    if on_disk.is_dir() {
                        view.insert(path.clone(), "<dir>".to_string());
                    } else if on_disk.exists() {
                        view.insert(
                            path.clone(),
                            std::fs::read_to_string(&on_disk).expect("read file"),
                        );
                    } else {
                        view.remove(path);
                    }
                }
            }
            WatchPlan::Invalidate(_) => *view = reconstruct_view(root),
        }
    }

    #[test]
    fn planner_reports_creates_edits_and_deletes_together() {
        // Snapshots follow the sorted-by-path index contract.
        let before = vec![
            tree_entry("/w/edit.md", 2, 2),
            tree_entry("/w/gone.md", 3, 3),
            tree_entry("/w/keep.md", 1, 1),
        ];
        let current = vec![
            tree_entry("/w/edit.md", 9, 9),
            tree_entry("/w/keep.md", 1, 1),
            tree_entry("/w/new.md", 4, 4),
        ];
        assert_eq!(
            plan_watch_diff(&before, &current),
            WatchPlan::Notices(vec![
                "/w/edit.md".to_string(),
                "/w/gone.md".to_string(),
                "/w/new.md".to_string(),
            ]),
            "a mixed burst announces every change kind, not only creates/deletes"
        );
        assert_eq!(plan_watch_diff(&before, &before), WatchPlan::Unchanged);
    }

    #[test]
    fn planner_sample_boundaries_invalidate_beyond_the_caps() {
        let edited = |count: usize| {
            let before: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/e{index}.md"), 10, 1))
                .collect();
            let current: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/e{index}.md"), 11, 2))
                .collect();
            (before, current)
        };
        // Exactly at the content cap: complete sample.
        let (before, current) = edited(MAX_WATCH_CONTENT_SAMPLE);
        assert!(matches!(
            plan_watch_diff(&before, &current),
            WatchPlan::Notices(ref paths) if paths.len() == MAX_WATCH_CONTENT_SAMPLE
        ));
        // One past the content cap: whole-project invalidation.
        let (before, current) = edited(MAX_WATCH_CONTENT_SAMPLE + 1);
        assert_eq!(
            plan_watch_diff(&before, &current),
            WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow)
        );
        // Exactly at the total cap with creates: complete sample.
        let mut created: Vec<TreeEntry> = (0..MAX_WATCH_NOTICES)
            .map(|index| tree_entry(&format!("/w/c{index:02}.md"), 1, 1))
            .collect();
        created.sort_by(|left, right| left.0.cmp(&right.0));
        assert!(matches!(
            plan_watch_diff(&[], &created),
            WatchPlan::Notices(ref paths) if paths.len() == MAX_WATCH_NOTICES
        ));
        // One past the total cap: invalidation, never a 64-of-65 list.
        let mut created_over = created.clone();
        created_over.push(tree_entry("/w/c-overflow.md", 1, 1));
        created_over.sort_by(|left, right| left.0.cmp(&right.0));
        assert_eq!(
            plan_watch_diff(&[], &created_over),
            WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow)
        );
        // Mixed burst within both caps reports every path.
        let (before, mut current) = edited(MAX_WATCH_CONTENT_SAMPLE);
        current.push(tree_entry("/w/new.md", 5, 5));
        assert!(matches!(
            plan_watch_diff(&before, &current),
            WatchPlan::Notices(ref paths) if paths.len() == MAX_WATCH_CONTENT_SAMPLE + 1
        ));
    }

    // --- HDB-105 index comparison and idle cadence -------------------
    //
    // The merge planner is pinned against a linear-search
    // reference oracle that reproduces the pre-index semantics
    // result for result, and the adaptive idle interval is pinned
    // as a state machine over poll outcomes.

    /// Linear-search reference planner: the pre-index semantics
    /// (HDB-105 AC2 oracle). Deliberately quadratic — every lookup
    /// scans the whole snapshot vec — so equality with the merge
    /// planner is evidence the index comparison changed no result.
    fn plan_watch_diff_linear_reference(before: &[TreeEntry], current: &[TreeEntry]) -> WatchPlan {
        let mut notices: Vec<String> = Vec::new();
        let mut modified = 0_usize;
        for (path, len, mtime) in current {
            match before.iter().find(|(other, _, _)| other == path) {
                None => notices.push(path.clone()),
                Some((_, before_len, before_mtime))
                    if before_len != len || before_mtime != mtime =>
                {
                    modified += 1;
                    notices.push(path.clone());
                }
                Some(_) => {}
            }
        }
        for (path, _, _) in before {
            if !current.iter().any(|(other, _, _)| other == path) {
                notices.push(path.clone());
            }
        }
        if notices.is_empty() {
            return WatchPlan::Unchanged;
        }
        if notices.len() > MAX_WATCH_NOTICES || modified > MAX_WATCH_CONTENT_SAMPLE {
            return WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow);
        }
        notices.sort();
        WatchPlan::Notices(notices)
    }

    fn sorted_entries(mut entries: Vec<TreeEntry>) -> Vec<TreeEntry> {
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        entries
    }

    fn assert_plans_match(before: Vec<TreeEntry>, current: Vec<TreeEntry>) {
        let before = sorted_entries(before);
        let current = sorted_entries(current);
        assert_eq!(
            plan_watch_diff(&before, &current),
            plan_watch_diff_linear_reference(&before, &current),
        );
    }

    /// Deterministic pseudo-random source for the planner fuzz
    /// legs (no external crates, same sequence on every run).
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    /// AC2 (HDB-105): the index (merge) planner returns exactly
    /// the linear planner's result in every scenario — including
    /// an edit to the very last entry of a 10,000-entry snapshot,
    /// which the old search found only after scanning the whole
    /// order per entry.
    #[test]
    fn index_planner_matches_linear_reference_across_scenarios() {
        // Unchanged, empty and non-empty.
        assert_plans_match(vec![], vec![]);
        let same: Vec<TreeEntry> = (0..50)
            .map(|index| tree_entry(&format!("/w/f{index:03}.md"), 10, 1))
            .collect();
        assert_plans_match(same.clone(), same.clone());

        // Edit at the end of a 10,000-entry order: one notice.
        let base: Vec<TreeEntry> = (0..10_000)
            .map(|index| tree_entry(&format!("/w/f{index:05}.md"), 10, 1))
            .collect();
        let mut edited_end = base.clone();
        let last = edited_end.len() - 1;
        edited_end[last] = tree_entry(&edited_end[last].0.clone(), 99, 9);
        let last_path = edited_end[last].0.clone();
        assert_eq!(
            plan_watch_diff(&base, &edited_end),
            WatchPlan::Notices(vec![last_path.clone()]),
            "editing the final entry announces exactly that path"
        );
        assert_plans_match(base.clone(), edited_end);

        // Edit at the start of the same order.
        let mut edited_start = base.clone();
        edited_start[0] = tree_entry(&edited_start[0].0.clone(), 99, 9);
        assert_plans_match(base.clone(), edited_start);

        // Creates only, deletes only, and a mixed burst.
        assert_plans_match(vec![], same.clone());
        assert_plans_match(same.clone(), vec![]);
        let mut mixed = same.clone();
        mixed[3] = tree_entry(&mixed[3].0.clone(), 11, 2);
        mixed.retain(|(path, _, _)| path != "/w/f010.md");
        mixed.push(tree_entry("/w/zz-new.md", 5, 5));
        assert_plans_match(same.clone(), mixed);

        // Cap boundaries: both sides of each cap must agree.
        let edited = |count: usize| {
            let before: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/e{index:03}.md"), 10, 1))
                .collect();
            let current: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/e{index:03}.md"), 11, 2))
                .collect();
            (before, current)
        };
        for count in [
            MAX_WATCH_CONTENT_SAMPLE - 1,
            MAX_WATCH_CONTENT_SAMPLE,
            MAX_WATCH_CONTENT_SAMPLE + 1,
        ] {
            let (before, current) = edited(count);
            assert_plans_match(before, current);
        }
        for count in [
            MAX_WATCH_NOTICES - 1,
            MAX_WATCH_NOTICES,
            MAX_WATCH_NOTICES + 1,
        ] {
            let created: Vec<TreeEntry> = (0..count)
                .map(|index| tree_entry(&format!("/w/c{index:03}.md"), 1, 1))
                .collect();
            assert_plans_match(vec![], created);
        }
        // Mixed burst exactly at the total cap, and one past it.
        let (before, mut current) = edited(MAX_WATCH_CONTENT_SAMPLE);
        current.extend(
            (0..MAX_WATCH_NOTICES - MAX_WATCH_CONTENT_SAMPLE)
                .map(|index| tree_entry(&format!("/w/m{index:03}.md"), 1, 1)),
        );
        assert_plans_match(before.clone(), current.clone());
        current.push(tree_entry("/w/m-overflow.md", 1, 1));
        assert_plans_match(before, current);

        // Deterministic pseudo-random mutations across sizes.
        for seed in [1_u64, 7, 42, 2026] {
            for size in [0_usize, 1, 17, 250] {
                let mut rng = Lcg(seed.wrapping_mul(1_000_003).wrapping_add(size as u64));
                let before: Vec<TreeEntry> = (0..size)
                    .map(|index| tree_entry(&format!("/w/u{index:04}.md"), 10, 1))
                    .collect();
                let mut current: Vec<TreeEntry> = Vec::new();
                for entry in &before {
                    match rng.next() % 10 {
                        0 => {}                                         // deleted
                        1 => current.push(tree_entry(&entry.0, 77, 7)), // edited
                        _ => current.push(entry.clone()),
                    }
                }
                for extra in 0..(rng.next() % 20) {
                    current.push(tree_entry(&format!("/w/x{seed}-{extra}.md"), 3, 3));
                }
                assert_plans_match(before, current);
            }
        }
    }

    /// HDB-105: the idle interval doubles per cleanly unchanged
    /// cycle up to the cap and resets to the base on any change.
    #[test]
    fn idle_interval_doubles_to_cap_and_resets_on_change() {
        assert_eq!(
            next_idle_interval(WATCH_BASE_INTERVAL, false),
            Duration::from_millis(500)
        );
        assert_eq!(
            next_idle_interval(Duration::from_millis(1000), false),
            WATCH_MAX_INTERVAL
        );
        assert_eq!(
            next_idle_interval(WATCH_MAX_INTERVAL, false),
            WATCH_MAX_INTERVAL,
            "the cap holds"
        );
        assert_eq!(
            next_idle_interval(WATCH_MAX_INTERVAL, true),
            WATCH_BASE_INTERVAL,
            "any change resets to the base cadence"
        );
        assert_eq!(
            next_idle_interval(WATCH_BASE_INTERVAL, true),
            WATCH_BASE_INTERVAL
        );
    }

    /// AC3 (HDB-105): unchanged polls back off to the cap, and the
    /// first edit after a long idle gap — changes that happened
    /// while no poll ran, the polling analogue of lost events —
    /// is still detected by the next reconciliation poll, which
    /// also resets the cadence. A frozen retry (lost send) keeps
    /// the base cadence so recovery is not delayed by backoff.
    #[tokio::test]
    async fn idle_backoff_caps_then_first_edit_after_gap_is_detected() {
        let dir = temp_watch_dir("idle");
        for name in ["a.md", "b.md", "c.md"] {
            write_file(&dir.join(name), &format!("# {name}\n"));
        }
        let db = temp_state("idle");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(tree_signature(&dir).expect("baseline signature"));
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);

        // Cleanly unchanged polls: 500 -> 1000 -> 2000 -> 2000 (cap).
        for expected_ms in [500_u64, 1000, 2000, 2000] {
            poll_watch_dir(&shared, &mut state, &dir, &sender).await;
            assert_eq!(
                state.idle_interval,
                Duration::from_millis(expected_ms),
                "idle interval after unchanged poll"
            );
            assert!(
                state.next_due > Instant::now(),
                "next poll is scheduled in the future"
            );
            assert!(drain_notify_details(&mut receiver).is_empty());
        }

        // Edits while no poll runs: nothing is announced yet, and
        // nothing needs to be — the next poll reconciles from
        // disk, so there is no event to lose.
        write_file(&dir.join("new.md"), "# New\nbrand new\n");
        write_file(&dir.join("a.md"), "# a.md\nversion two, longer\n");
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 2, "both changes detected: {details:?}");
        assert!(
            details.iter().any(|detail| detail.ends_with("a.md")),
            "{details:?}"
        );
        assert!(
            details.iter().any(|detail| detail.ends_with("new.md")),
            "{details:?}"
        );
        assert_eq!(
            state.idle_interval, WATCH_BASE_INTERVAL,
            "cadence reset on change"
        );

        // Quiet again: backoff resumes from the base.
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        assert_eq!(state.idle_interval, Duration::from_millis(500));

        // Frozen retry leg: a lost send freezes the snapshot and
        // keeps the base cadence (no backoff while recovery is owed).
        let frozen = state.signature.clone();
        write_file(&dir.join("b.md"), "# b.md\nversion two, longer\n");
        let (dead_sender, dead_receiver) = tokio::sync::mpsc::channel(1);
        drop(dead_receiver);
        poll_watch_dir(&shared, &mut state, &dir, &dead_sender).await;
        assert_eq!(state.signature, frozen, "lost send freezes the snapshot");
        assert_eq!(
            state.idle_interval, WATCH_BASE_INTERVAL,
            "frozen retry must not back off"
        );
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(
            details.len(),
            1,
            "retry announces without a new edit: {details:?}"
        );
        assert!(details[0].ends_with("b.md"), "{}", details[0]);

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }

    /// AC1 (HDB-104): creating one file and editing twenty others
    /// in the same cycle yields a view identical, field by field,
    /// to a full reconstruction — via the single invalidation the
    /// cycle emits instead of a partial sample.
    #[tokio::test]
    async fn create_plus_twenty_edits_one_cycle_matches_reconstruction() {
        let dir = temp_watch_dir("ac1");
        for index in 0..20 {
            write_file(
                &dir.join(format!("f{index:02}.md")),
                &format!("# F{index}\nversion one\n"),
            );
        }
        let db = temp_state("ac1");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(tree_signature(&dir).expect("baseline signature"));
        let mut view = reconstruct_view(&dir);

        // One cycle: one creation plus twenty content edits.
        write_file(&dir.join("new.md"), "# New\nbrand new\n");
        for index in 0..20 {
            write_file(
                &dir.join(format!("f{index:02}.md")),
                &format!("# F{index}\nversion two with a longer body {index}\n"),
            );
        }
        let current = tree_signature(&dir).expect("current signature");
        let plan = plan_watch_diff(&state.signature, &current);
        assert_eq!(
            plan,
            WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow)
        );

        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 1, "one invalidation, no partial list");
        assert!(
            details[0].starts_with(WATCH_INVALIDATE_PREFIX),
            "{}",
            details[0]
        );
        assert!(details[0].contains("change_overflow"), "{}", details[0]);
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 1);

        apply_plan_to_view(&mut view, &plan, &dir);
        assert_eq!(
            view,
            reconstruct_view(&dir),
            "consumer view after the cycle must equal a full reconstruction field by field"
        );

        // The invalidation compensated the burst: the snapshot
        // advanced and the next poll stays silent.
        assert_eq!(state.signature, current);
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        assert!(
            drain_notify_details(&mut receiver).is_empty(),
            "no repeat announcement without new changes"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }

    /// AC2 (HDB-104): changing one hundred files and losing the
    /// send leaves the snapshot frozen; the next poll — with no
    /// further edit — re-announces the recovery signal on its own.
    /// The same freeze-and-retry covers a lost bounded sample.
    #[tokio::test]
    async fn lost_send_freezes_snapshot_and_next_poll_recovers_without_new_edits() {
        let dir = temp_watch_dir("ac2");
        write_file(&dir.join("seed.md"), "# Seed\nversion one\n");
        let db = temp_state("ac2");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(tree_signature(&dir).expect("baseline signature"));
        let baseline = state.signature.clone();
        let mut view = reconstruct_view(&dir);

        for index in 0..100 {
            write_file(
                &dir.join(format!("bulk{index:03}.md")),
                &format!("# Bulk {index}\n"),
            );
        }
        let current = tree_signature(&dir).expect("current signature");
        let plan = plan_watch_diff(&state.signature, &current);
        assert_eq!(
            plan,
            WatchPlan::Invalidate(WatchInvalidationReason::ChangeOverflow)
        );

        // The send is lost (worker gone): nothing is announced,
        // nothing is counted, and the snapshot must not advance
        // past changes nobody received.
        let (dead_sender, dead_receiver) = tokio::sync::mpsc::channel(1);
        drop(dead_receiver);
        poll_watch_dir(&shared, &mut state, &dir, &dead_sender).await;
        assert_eq!(state.signature, baseline, "lost send freezes the snapshot");
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 0);

        // No further filesystem edit: the very next poll retries
        // the same diff and emits the recovery signal by itself.
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(
            details.len(),
            1,
            "recovery signal re-emitted without a new edit"
        );
        assert!(
            details[0].starts_with(WATCH_INVALIDATE_PREFIX),
            "{}",
            details[0]
        );
        assert!(details[0].contains("change_overflow"), "{}", details[0]);
        assert_eq!(
            state.signature, current,
            "snapshot advances only after the signal lands"
        );
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 1);

        apply_plan_to_view(&mut view, &plan, &dir);
        assert_eq!(view, reconstruct_view(&dir));

        // Bounded-sample leg: a lost send also freezes, and the
        // retry re-announces the exact path with no new edit.
        let frozen = state.signature.clone();
        write_file(&dir.join("seed.md"), "# Seed\nversion two, longer\n");
        poll_watch_dir(&shared, &mut state, &dir, &dead_sender).await;
        assert_eq!(state.signature, frozen, "lost bounded send freezes too");
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 1);
        assert!(
            details[0].ends_with("seed.md"),
            "bounded retry re-announces the edited path: {}",
            details[0]
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }

    /// AC3 (HDB-104): an unreadable watched directory is not an
    /// empty one. While reading fails, no deletions are announced
    /// for the paths the failure hides — exactly one read-error
    /// invalidation per episode. Once the directory is readable
    /// and truly empty, the real deletions are announced.
    #[tokio::test]
    async fn unreadable_dir_is_not_empty_and_announces_no_false_deletions() {
        let dir = temp_watch_dir("ac3");
        for name in ["a.md", "b.md", "c.md"] {
            write_file(&dir.join(name), &format!("# {name}\n"));
        }
        let db = temp_state("ac3");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(tree_signature(&dir).expect("baseline signature"));
        let baseline = state.signature.clone();
        let mut view = reconstruct_view(&dir);
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);

        // Replace the directory with a regular file: reading it as
        // a directory fails for every user, root included.
        std::fs::remove_dir_all(&dir).expect("remove watch dir");
        write_file(&dir, "not a directory\n");

        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 1, "exactly one announcement for the episode");
        assert!(
            details[0].starts_with(WATCH_INVALIDATE_PREFIX),
            "{}",
            details[0]
        );
        assert!(details[0].contains("read_error"), "{}", details[0]);
        assert!(
            !details.iter().any(|detail| detail.ends_with("b.md")),
            "no false deletion announced: {details:?}"
        );
        assert_eq!(
            state.signature, baseline,
            "snapshot frozen while unreadable"
        );
        assert!(state.read_failed);
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 1);

        // Same episode, next poll: still silent (one per episode).
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        assert!(drain_notify_details(&mut receiver).is_empty());

        // Readable and truly empty again: the three real deletions
        // are now announced as an ordinary bounded sample, which
        // a consumer applies to the exact empty reconstruction.
        std::fs::remove_file(&dir).expect("remove placeholder");
        std::fs::create_dir_all(&dir).expect("recreate empty dir");
        let plan = plan_watch_diff(
            &state.signature,
            &tree_signature(&dir).expect("empty signature"),
        );
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(
            details.len(),
            3,
            "true deletions announced once readable: {details:?}"
        );
        assert!(details.iter().any(|detail| detail.ends_with("a.md")));
        assert!(details.iter().any(|detail| detail.ends_with("b.md")));
        assert!(details.iter().any(|detail| detail.ends_with("c.md")));
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 1);
        apply_plan_to_view(&mut view, &plan, &dir);
        assert_eq!(view, reconstruct_view(&dir));
        assert!(
            view.is_empty(),
            "empty folder is empty, unlike the unreadable one"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }

    /// HDB-104 review blocker: a dangling symlink (target does not
    /// exist) is an entry, not an unreadable folder. Its presence
    /// must not freeze the tree: edits elsewhere are still
    /// announced, and removing the symlink is announced as a
    /// deletion. Only `read_dir` failures reserve the read-error
    /// invalidation.
    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_symlink_does_not_freeze_tree_and_its_removal_is_announced() {
        let dir = temp_watch_dir("dangling");
        write_file(&dir.join("seed.md"), "# Seed\nversion one\n");
        std::os::unix::fs::symlink("nowhere.md", dir.join("dangling.md"))
            .expect("create dangling symlink");
        let db = temp_state("dangling");
        let store = Arc::new(SqliteOperationStore::open_local(&db).expect("open store"));
        let shared = shared_with(store, HashSet::new());
        let mut state = WatchDirState::new(
            tree_signature(&dir).expect("baseline signature with dangling symlink"),
        );
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4096);

        // Editing another file is announced while the dangling
        // symlink exists: the tree is not frozen and no read-error
        // invalidation fires.
        write_file(&dir.join("seed.md"), "# Seed\nversion two, longer\n");
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(
            details.len(),
            1,
            "edit announced despite dangling symlink: {details:?}"
        );
        assert!(details[0].ends_with("seed.md"), "{}", details[0]);
        assert!(!state.read_failed, "dangling symlink is not a read failure");
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 0);

        // Removing the symlink is an ordinary announced deletion.
        std::fs::remove_file(dir.join("dangling.md")).expect("remove dangling symlink");
        poll_watch_dir(&shared, &mut state, &dir, &sender).await;
        let details = drain_notify_details(&mut receiver);
        assert_eq!(details.len(), 1, "symlink removal announced: {details:?}");
        assert!(details[0].ends_with("dangling.md"), "{}", details[0]);
        assert_eq!(metrics_of(&shared).watch_invalidations_total(), 0);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&db);
    }
}
