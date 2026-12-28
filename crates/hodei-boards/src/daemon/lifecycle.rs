//! Daemon lifecycle (HDB-182): the shared state every
//! connection, worker, recovery cycle and watcher sees
//! ([`Shared`], the provider registry included), the foreground
//! server start/stop that binds the private socket, spawns the
//! watch and recovery tasks and removes the socket file on exit,
//! and the client side ([`request_sync`], [`ensure_running`]).
//! Extracted verbatim from `daemon/mod.rs`; per-project worker
//! admission lives in [`super::workers`] and the status/metrics
//! presentation in [`super::metrics`], both as `Shared` impl
//! blocks over this state, and the facade re-exports the surface
//! at the original `daemon::` paths.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hodei_boards_core::SyncCursorKey;
use hodei_boards_store::daemon::{ensure_private_runtime_dir, DaemonMetrics, PageProvider};
use hodei_boards_store::SqliteOperationStore;
use serde_json::{json, Value};

use super::config::DaemonConfig;
use super::recovery::{RecoveryClock, SystemClock};
use super::transport::WorkerRequest;
use super::{backend, DaemonError};

/// State shared by every connection and per-project worker. Workers
/// are keyed by project so a slow project's queue never holds up
/// another project's; the store lock is only taken for the brief
/// persist after any configured processing delay.
pub(crate) struct Shared {
    pub(crate) config: DaemonConfig,
    pub(crate) store: Arc<SqliteOperationStore>,
    pub(crate) metrics: Arc<Mutex<DaemonMetrics>>,
    pub(crate) workers: Arc<Mutex<HashMap<String, tokio::sync::mpsc::Sender<WorkerRequest>>>>,
    pub(crate) known_keys: Arc<Mutex<HashSet<SyncCursorKey>>>,
    pub(crate) providers: Arc<Mutex<HashMap<SyncCursorKey, Arc<dyn PageProvider>>>>,
    pub(crate) batch_counter: Arc<AtomicU64>,
    /// Round-robin turn counter (HDB-120): each cycle rotates its
    /// sorted key order by one admission window, so keys admitted
    /// late in one cycle go first in a later one and no key keeps
    /// monopolising the early slots.
    pub(crate) recovery_rotation: Arc<AtomicUsize>,
    pub(crate) pending_notifies: Arc<AtomicUsize>,
    pub(crate) started: Instant,
    /// Clock for recovery persists (HDB-121): the wall clock in
    /// production, replaceable in tests so recovery is provable
    /// without reading real time.
    pub(crate) clock: Arc<dyn RecoveryClock>,
    pub(crate) shutdown: tokio::sync::watch::Sender<bool>,
}

impl Shared {
    /// Registers the page provider of one source and marks its
    /// cursor known, so the periodic recovery scans it even before
    /// any socket page arrives for it.
    pub(crate) fn register_provider(&self, key: SyncCursorKey, provider: Arc<dyn PageProvider>) {
        if let Ok(mut providers) = self.providers.lock() {
            providers.insert(key.clone(), provider);
        }
        if let Ok(mut keys) = self.known_keys.lock() {
            keys.insert(key);
        }
    }

    pub(crate) fn provider_for(&self, key: &SyncCursorKey) -> Option<Arc<dyn PageProvider>> {
        self.providers
            .lock()
            .ok()
            .and_then(|providers| providers.get(key).map(Arc::clone))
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
        .then(|| tokio::spawn(super::observation::run_watch(Arc::clone(&shared))));
    let recovery_task = tokio::spawn(super::recovery::run_recovery(Arc::clone(&shared)));
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(backend)?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(super::transport::handle_connection(stream, Arc::clone(&shared)));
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
