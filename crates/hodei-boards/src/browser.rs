//! Command that serves the local API and its events for the original client.
//!
//! The command opens the project of the working directory and serves the
//! local HTTP and WebSocket API on the configured host and port. It is a
//! single-user local surface: it carries no tenant identity and no
//! credentials, and it only accepts requests whose authority resolves to this
//! machine.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write as IoWrite};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::config::{BacklogConfig, ConfigNumber};
use hodei_boards_backlog::project::{ConfigLocation, ProjectContext, ProjectError};

use crate::interfaces::local_api::{
    router, spawn_watcher, workspace_router, LocalApiState, WorkspaceApiState, DEFAULT_HOSTNAME,
    DEFAULT_PORT,
};

const BROWSER_HELP: &str = "Usage: hodei-boards browser [options]\n\nServe the local API and its events for the original Backlog.md client.\nThe server is single-user and local: it accepts no credentials and rejects requests\nwhose authority does not resolve to this machine.\n\nOptions:\n  --port <number>   Port to listen on (default: the configured default port, else 6420)
  --file <path>     Workspace manifest to serve (default: from --workspace-file)\n  --host <hostname> Hostname to listen on (default: the configured browser hostname, else 127.0.0.1)\n  -h, --help         Display this help\n\nCommands:\n  export <directory>  Export the browser as a read-only static site\n\nEffects:\n  Serves the project of the working directory. In a directory without a project\n  the server stays up uninitialized and the client offers project creation\n  (POST /api/init). Task, draft, document, decision and milestone writes use\n  the same locks and atomic writes as the CLI.\n";

const OPEN_HELP: &str = "Usage: hodei-boards open [options]\n\nOpen the verified single local instance for this project: the first open serves in the foreground; a second open from any folder reuses the running instance when the scope matches and refuses to open a foreign service when the port is taken.\n\nOptions:\n  --port <number>       Port to listen on (default: the configured default port, else 6420)\n  --host <hostname>     Hostname to listen on (default: the configured browser hostname, else 127.0.0.1)\n  --file <path>         Workspace manifest to serve (default: from --workspace-file)\n  --no-open             Never launch a desktop browser (open only prints the URL; accepted for scripts)\n  --idle-seconds <n>    Shut down after n seconds without requests (default 300; 0 disables)\n  -h, --help            Display this help\n\nEffects:\n  One private per-user instance (owner-only socket under the runtime directory) serves one scope. In project mode the instance exits after the idle window with no requests; with --file (workspace manifest) shutdown is by signal only. Pending work stays in the durable stores. With no project and an empty personal catalog it prints create/open/connect guidance and serves the uninitialized wizard without writing to the launch directory.\n";

/// Default idle window for `open`: five minutes without requests.
const DEFAULT_IDLE_SECONDS: u64 = 300;
/// Backstop for the `open` drain (HDB-414 H1): once shutdown
/// begins, exit is forced after this grace even if a stream never
/// ends, so the process can never linger deaf after announcing
/// shutdown. Open wake streams refresh the activity clock, so the
/// grace normally never engages.
const SHUTDOWN_DRAIN_GRACE: Duration = Duration::from_secs(10);
/// File name of the single-instance probe socket inside the private
/// per-user runtime directory.
const PROBE_SOCKET_NAME: &str = "browser.sock";

/// Waits for SIGINT or SIGTERM so [`axum::serve`] drains in-flight
/// requests before the process exits (ordered shutdown).
pub(crate) async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

/// Resolves the workspace manifest for a serving command: the
/// explicit `--file` value wins, then the environment override, then
/// an enclosing workspace discovered from the launch directory.
fn resolve_workspace_file(explicit: Option<PathBuf>) -> Option<PathBuf> {
    explicit
        .or_else(|| {
            std::env::var("HODEI_BOARDS_WORKSPACE_FILE")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            let cwd = hodei_boards_backlog::project::resolve_runtime_cwd(None).ok()?;
            match hodei_boards_backlog::workspace::find_backlog_context(&cwd, None) {
                Ok(Some(hodei_boards_backlog::workspace::BacklogContext::Workspace(file))) => {
                    Some(file)
                }
                _ => None,
            }
        })
}

/// Runs the browser command.
pub fn run(args: &[String]) -> ExitCode {
    // The browser command serves the local single-user API and has
    // no credential channel. In hosted mode it must refuse instead
    // of serving unfiltered records (HDB-27); hosted deployments
    // compose `LocalApiState::with_hosted_gate` programmatically.
    if crate::hosted::hosted_mode_requested() {
        return fail(
            "hosted profile: the browser command is a local-profile surface; compose the gated local API instead",
        );
    }
    let mut port: Option<u16> = None;
    let mut host = String::new();
    let mut workspace_file: Option<PathBuf> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => {
                print!("{BROWSER_HELP}");
                return ExitCode::SUCCESS;
            }
            "--port" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return fail("--port requires a number");
                };
                match value.parse::<u16>() {
                    Ok(number) if number > 0 => port = Some(number),
                    _ => return fail("--port requires a number between 1 and 65535"),
                }
            }
            "--file" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return fail("--file requires a path");
                };
                workspace_file = Some(PathBuf::from(value));
            }
            "--host" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return fail("--host requires a hostname");
                };
                host = value.trim().to_string();
            }
            other => return fail(&format!("unknown option '{other}'")),
        }
        index += 1;
    }

    let workspace_file = resolve_workspace_file(workspace_file);
    if let Some(file) = workspace_file {
        return run_workspace_mode(file, port, host);
    }

    // A directory without a project serves the uninitialized state
    // instead of refusing to start: the pinned client reads
    // `/api/status`, shows its initialization wizard and creates
    // the project through `POST /api/init`, so the first run needs
    // no CLI. Any other open failure (invalid runtime directory,
    // broken configuration) keeps refusing to start.
    let opened = ProjectContext::open_runtime(None);
    let hostname = if host.is_empty() {
        match &opened {
            Ok(project) => project
                .config
                .browser_hostname
                .clone()
                .unwrap_or_else(|| DEFAULT_HOSTNAME.to_string()),
            _ => DEFAULT_HOSTNAME.to_string(),
        }
    } else {
        host
    };
    let address = match resolve_host(&hostname) {
        Ok(address) => address,
        Err(message) => return fail(&message),
    };
    let configured_port = opened.as_ref().ok().and_then(|project| {
        project.config.default_port.and_then(|value| match value {
            ConfigNumber::Int(number) if number > 0 && number < 65536 => Some(number as u16),
            _ => None,
        })
    });
    let state = match opened {
        Ok(project) => LocalApiState::new(project, &hostname, address),
        Err(ProjectError::NotFound) => {
            let root = match hodei_boards_backlog::project::resolve_runtime_cwd(None) {
                Ok(root) => root,
                Err(error) => return fail(&format!("cannot open the project: {error}")),
            };
            LocalApiState::uninitialized(root, &hostname, address)
        }
        Err(error) => return fail(&format!("cannot open the project: {error}")),
    };
    let port = port.or(configured_port).unwrap_or(DEFAULT_PORT);

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return fail(&format!("cannot start the runtime: {error}")),
    };
    let result = runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind((address, port)).await?;
        let local = listener.local_addr()?;
        // HDB-307 AC4: the watcher handle is kept and joined.
        let watcher = spawn_watcher(state.clone());
        let watcher_state = state.clone();
        println!(
            "hodei-boards local API listening on http://{hostname}:{}",
            local.port()
        );
        let served = axum::serve(listener, router(state))
            .with_graceful_shutdown(shutdown_signal())
            .await;
        watcher_state.request_watcher_stop();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = watcher.join();
        })
        .await;
        served
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&format!("the local API stopped: {error}")),
    }
}

/// Parsed options of the `open` command.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenOptions {
    port: Option<u16>,
    host: String,
    workspace_file: Option<PathBuf>,
    no_open: bool,
    idle: Duration,
}

/// Parses `open` arguments. An idle window of zero disables the
/// idle shutdown; the default is [`DEFAULT_IDLE_SECONDS`].
fn parse_open_options(args: &[String]) -> Result<OpenOptions, String> {
    let mut options = OpenOptions {
        port: None,
        host: String::new(),
        workspace_file: None,
        no_open: false,
        idle: Duration::from_secs(DEFAULT_IDLE_SECONDS),
    };
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--port" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--port requires a number".to_string())?;
                options.port = Some(
                    value
                        .parse::<u16>()
                        .ok()
                        .filter(|number| *number > 0)
                        .ok_or_else(|| {
                            "--port requires a number between 1 and 65535".to_string()
                        })?,
                );
            }
            "--file" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--file requires a path".to_string())?;
                options.workspace_file = Some(PathBuf::from(value));
            }
            "--host" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--host requires a hostname".to_string())?;
                options.host = value.trim().to_string();
            }
            "--no-open" => options.no_open = true,
            "--idle-seconds" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--idle-seconds requires a number".to_string())?;
                let seconds = value.parse::<u64>().map_err(|_| {
                    "--idle-seconds requires a non-negative number of seconds".to_string()
                })?;
                options.idle = Duration::from_secs(seconds);
            }
            other => return Err(format!("unknown option '{other}'")),
        }
        index += 1;
    }
    Ok(options)
}

/// Millis since the Unix epoch for the activity clocks.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// Whether the idle window elapsed since the last activity. Pure so
/// tests drive it with a simulated clock instead of real time; a
/// zero window never fires (idle shutdown disabled).
fn idle_shutdown_due(last_activity_ms: u64, current_ms: u64, idle: Duration) -> bool {
    !idle.is_zero()
        && (current_ms as u128).saturating_sub(last_activity_ms as u128) >= idle.as_millis()
}

/// Verified identity of the running single instance, exchanged over
/// the private probe socket as one JSON line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbeInfo {
    pid: u32,
    scope: String,
    url: String,
    host: String,
    port: u16,
}

/// Serializes one probe answer line.
fn probe_response_line(info: &ProbeInfo) -> String {
    serde_json::json!({
        "ok": true,
        "op": "probe",
        "pid": info.pid,
        "scope": info.scope,
        "url": info.url,
        "host": info.host,
        "port": info.port,
    })
    .to_string()
}

/// Parses one probe answer line; anything malformed is not proof of
/// a live instance and reads as absent.
fn parse_probe_response(line: &str) -> Option<ProbeInfo> {
    let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    if value.get("ok").and_then(serde_json::Value::as_bool) != Some(true)
        || value.get("op").and_then(serde_json::Value::as_str) != Some("probe")
    {
        return None;
    }
    Some(ProbeInfo {
        pid: value.get("pid")?.as_u64()? as u32,
        scope: value.get("scope")?.as_str()?.to_string(),
        url: value.get("url")?.as_str()?.to_string(),
        host: value.get("host")?.as_str()?.to_string(),
        port: value.get("port")?.as_u64()? as u16,
    })
}

/// Canonical scope identity: the same directory reached from two
/// launch folders compares equal.
fn canonical_scope(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

/// First-run guidance for an empty personal home: offers create,
/// open and connect without Git, network or writes to the launch
/// directory. The local option is the personal profile, which
/// already works without Git or network.
fn first_run_guidance() -> &'static str {
    "No local project or personal catalog found yet. Choose one:\n\
     create a new personal project (no Git or network needed):\n\
       hodei-boards init --personal <name>\n\
     open an existing project from the personal catalog or this folder:\n\
       hodei-boards open\n\
       hodei-boards task list --personal <selector>\n\
     connect a personal remote copy:\n\
       hodei-boards remote add <name> <url>\n\
       hodei-boards clone <remote>/<space>\n\
     Serving the uninitialized wizard in the foreground; nothing is written to the launch directory."
}

/// Whether the personal catalog holds no project yet: no catalog
/// file, or a catalog file without any project entry.
fn personal_catalog_is_empty(dirs: &hodei_boards_backlog::workspace::BoardsDirs) -> bool {
    let Some(catalog) = dirs.catalog_file() else {
        return true;
    };
    match std::fs::read_to_string(&catalog) {
        Ok(text) => !text.contains("project ="),
        Err(_) => true,
    }
}

/// Probe socket path inside the private per-user runtime directory
/// (owner-only directory, the same home the daemon socket uses).
fn probe_socket_path() -> Result<PathBuf, String> {
    let runtime = hodei_boards_store::daemon::resolve_runtime_dir(None)
        .map_err(|error| format!("cannot resolve the runtime directory: {error}"))?;
    let dir = hodei_boards_store::daemon::ensure_private_runtime_dir(&runtime)
        .map_err(|error| format!("cannot create the private runtime directory: {error}"))?;
    Ok(dir.join(PROBE_SOCKET_NAME))
}

/// Asks the probe socket who is serving. An unanswered or malformed
/// probe is not proof of a live instance and reads as absent, so a
/// stale socket file from a crashed process never blocks a restart.
#[cfg(unix)]
fn probe_instance(socket: &Path) -> Option<ProbeInfo> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;

    // HDB-414 H3: only an owner-only socket can be a verified
    // instance. A socket pre-created with lax permissions is never
    // trusted, whatever it answers: it reads as absent here and
    // the claim path refuses it instead of reusing it.
    let mode = std::fs::metadata(socket).ok()?.permissions().mode() & 0o777;
    if mode != 0o600 {
        return None;
    }
    let mut stream = UnixStream::connect(socket).ok()?;
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout).ok()?;
    stream.set_write_timeout(timeout).ok()?;
    stream.write_all(b"{\"op\":\"probe\"}\n").ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    parse_probe_response(&line)
}

/// The probe socket is a Unix seam; elsewhere no single-instance
/// verification exists and the instance reads as absent.
#[cfg(not(unix))]
fn probe_instance(_socket: &Path) -> Option<ProbeInfo> {
    None
}

/// Owns the probe socket file for one serving process. Dropping the
/// claim unlinks the socket so a later open never trips over it; a
/// hard kill simply leaves a stale file the next open reclaims.
/// The claim remembers the file identity it bound (HDB-414 H4) so
/// its drop can never unlink a successor's socket at the same path.
struct InstanceClaim {
    socket_path: PathBuf,
    #[allow(dead_code)]
    identity: Option<(u64, u64)>,
}

impl Drop for InstanceClaim {
    fn drop(&mut self) {
        if self.socket_path.as_os_str().is_empty() {
            return;
        }
        #[cfg(unix)]
        if let Some((dev, ino)) = self.identity {
            use std::os::unix::fs::MetadataExt;
            let ours = std::fs::metadata(&self.socket_path)
                .map(|metadata| (metadata.dev(), metadata.ino()) == (dev, ino))
                .unwrap_or(false);
            if !ours {
                return;
            }
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Binds the probe socket and serves probe answers from a thread
/// for the life of this process. A valid probe also counts as
/// client activity, so a second open never races the idle shutdown.
/// On non-Unix targets the claim is empty and unverified.
#[cfg(unix)]
fn claim_instance(
    socket: &Path,
    info: ProbeInfo,
    activity: Arc<AtomicU64>,
) -> Result<InstanceClaim, String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};

    // HDB-414 H4 (the daemon lifecycle pattern): probe/connect
    // first and delete only a socket nobody answers on. A live
    // verified instance or a foreign responder keeps its file;
    // the caller re-probes and reports the winner.
    if socket.exists() {
        if probe_instance(socket).is_some() {
            return Err("instance socket already serves a verified instance".to_string());
        }
        if UnixStream::connect(socket).is_ok() {
            return Err(format!(
                "instance socket {} is held by a process that did not answer the verified probe; refusing to claim it",
                socket.display()
            ));
        }
        let _ = std::fs::remove_file(socket);
    }
    let listener = UnixListener::bind(socket)
        .map_err(|error| format!("cannot bind the instance socket: {error}"))?;
    // HDB-414 H3: owner-only is verified after the bind, not
    // assumed from a best-effort chmod.
    let _ = std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600));
    let mode = std::fs::metadata(socket)
        .map(|metadata| metadata.permissions().mode() & 0o777)
        .unwrap_or(0);
    if mode != 0o600 {
        let _ = std::fs::remove_file(socket);
        return Err(format!(
            "cannot secure the instance socket {} to owner-only permissions (mode {mode:04o})",
            socket.display()
        ));
    }
    let identity = std::fs::metadata(socket)
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()));
    std::thread::spawn(move || loop {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let Ok(read_half) = stream.try_clone() else {
            continue;
        };
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() && line.contains("\"probe\"") {
            activity.store(now_ms(), Ordering::SeqCst);
            let mut writer = stream;
            let _ = writer.write_all(probe_response_line(&info).as_bytes());
            let _ = writer.write_all(b"\n");
            let _ = writer.flush();
        }
    });
    Ok(InstanceClaim {
        socket_path: socket.to_path_buf(),
        identity,
    })
}

/// On non-Unix targets there is no probe socket to claim.
#[cfg(not(unix))]
fn claim_instance(
    _socket: &Path,
    _info: ProbeInfo,
    _activity: Arc<AtomicU64>,
) -> Result<InstanceClaim, String> {
    Ok(InstanceClaim {
        socket_path: PathBuf::new(),
        identity: None,
    })
}

/// Whether an HTTP `/api/status` answer on this address carries the
/// local API identity. Used only to word the foreign-port refusal;
/// the service is never opened or proxied either way.
fn port_answers_local_api(address: IpAddr, port: u16) -> bool {
    let socket = std::net::SocketAddr::new(address, port);
    let connect_timeout = Duration::from_millis(500);
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(&socket, connect_timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    if stream
        .write_all(b"GET /api/status HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut body = String::new();
    let _ = stream.read_to_string(&mut body);
    body.contains("\"initialized\"")
}

/// Typed refusal for a taken port: names the conflict and never
/// treats the occupant as this instance, whoever it belongs to.
fn foreign_port_message(address: IpAddr, port: u16) -> String {
    if port_answers_local_api(address, port) {
        format!(
            "port {port} on {address} is already in use by a running hodei-boards local API that did not answer the single-instance probe; refusing to open a second or foreign service - stop the other instance or choose another --port"
        )
    } else {
        format!(
            "port {port} on {address} is already in use by another service; refusing to open it - choose another --port"
        )
    }
}

/// Records request activity so the idle shutdown measures real
/// client presence, not process age.
async fn touch_activity(
    axum::extract::State(activity): axum::extract::State<Arc<AtomicU64>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    activity.store(now_ms(), Ordering::SeqCst);
    next.run(request).await
}

/// Polls the activity clock until the idle window elapses.
async fn idle_watch(activity: Arc<AtomicU64>, idle: Duration) {
    let poll = (idle / 10).clamp(Duration::from_millis(50), Duration::from_secs(1));
    loop {
        tokio::time::sleep(poll).await;
        if idle_shutdown_due(activity.load(Ordering::SeqCst), now_ms(), idle) {
            eprintln!(
                "hodei-boards local instance idle for {}s; shutting down",
                idle.as_secs()
            );
            return;
        }
    }
}

/// Prints the verified reuse outcome for a second open.
fn already_running_exit(info: &ProbeInfo) -> ExitCode {
    println!(
        "hodei-boards local instance already running on {} (pid {}, scope {})",
        info.url, info.pid, info.scope
    );
    ExitCode::SUCCESS
}

/// Refusal wording when the live instance serves a different scope:
/// one instance serves one scope, never a silent wrong-scope reuse.
fn other_scope_message(info: &ProbeInfo, scope: &str) -> String {
    format!(
        "another local instance is already running on {} (pid {}, scope {}); this scope is {scope}; refusing to open a second instance",
        info.url, info.pid, info.scope
    )
}

/// Answers the single-instance preflight: `Some(exit)` when this
/// open must not serve (verified reuse or other-scope refusal). An
/// unresolved caller scope (`None`, a folder without a project)
/// reuses the running per-user instance; a different resolved
/// scope refuses, since one instance serves one scope.
fn instance_preflight(socket: &Path, asked_scope: Option<&str>) -> Option<ExitCode> {
    let info = probe_instance(socket)?;
    match asked_scope {
        Some(scope) if scope != info.scope => Some(fail(&other_scope_message(&info, scope))),
        _ => Some(already_running_exit(&info)),
    }
}

/// Claims the single-instance socket for `scope`, naming the probe
/// identity future opens will verify. Losing a bind race re-probes
/// once and reports the winner instead of an opaque error.
fn claim_or_reuse(
    socket: &Path,
    scope: &str,
    asked_scope: Option<&str>,
    hostname: &str,
    port: u16,
    activity: Arc<AtomicU64>,
) -> Result<InstanceClaim, ExitCode> {
    let info = ProbeInfo {
        pid: std::process::id(),
        scope: scope.to_string(),
        url: format!("http://{hostname}:{port}"),
        host: hostname.to_string(),
        port,
    };
    match claim_instance(socket, info, activity) {
        Ok(claim) => Ok(claim),
        Err(message) => match instance_preflight(socket, asked_scope) {
            Some(exit) => Err(exit),
            None => Err(fail(&message)),
        },
    }
}

/// `open` over a workspace manifest: same verified single instance
/// and foreign-port refusal as the project path, then the existing
/// workspace serve. The idle window is not wired here; workspace
/// mode keeps signal-only shutdown (declared limit).
fn run_open_workspace(file: PathBuf, options: &OpenOptions) -> ExitCode {
    let hostname = if options.host.is_empty() {
        DEFAULT_HOSTNAME.to_string()
    } else {
        options.host.clone()
    };
    let address = match resolve_host(&hostname) {
        Ok(address) => address,
        Err(message) => return fail(&message),
    };
    let port = options.port.unwrap_or(DEFAULT_PORT);
    let scope = canonical_scope(&file);
    let socket = match probe_socket_path() {
        Ok(socket) => socket,
        Err(message) => return fail(&message),
    };
    if let Some(exit) = instance_preflight(&socket, Some(&scope)) {
        return exit;
    }
    match std::net::TcpListener::bind((address, port)) {
        Ok(listener) => drop(listener),
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            return fail(&foreign_port_message(address, port));
        }
        Err(error) => return fail(&format!("cannot bind {address}:{port}: {error}")),
    }
    let activity = Arc::new(AtomicU64::new(now_ms()));
    let _claim = match claim_or_reuse(&socket, &scope, Some(&scope), &hostname, port, activity) {
        Ok(claim) => claim,
        Err(exit) => return exit,
    };
    run_workspace_mode(file, Some(port), hostname)
}

/// Runs the `open` command: the verified single-instance entry to
/// the local API. The first open for a scope serves in the
/// foreground; a second open reuses the running instance by probe,
/// a taken port refuses typed instead of opening a foreign service,
/// and an idle window without requests shuts the instance down
/// (durable stores keep pending work). `--no-open` is accepted for
/// scripts; open never launches a desktop browser either way.
pub fn run_open(args: &[String]) -> ExitCode {
    if crate::hosted::hosted_mode_requested() {
        return fail(
            "hosted profile: the browser command is a local-profile surface; compose the gated local API instead",
        );
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{OPEN_HELP}");
        return ExitCode::SUCCESS;
    }
    let options = match parse_open_options(args) {
        Ok(options) => options,
        Err(message) => return fail(&message),
    };
    let _ = options.no_open;
    if let Some(file) = resolve_workspace_file(options.workspace_file.clone()) {
        return run_open_workspace(file, &options);
    }

    let opened = ProjectContext::open_runtime(None);
    let hostname = if options.host.is_empty() {
        match &opened {
            Ok(project) => project
                .config
                .browser_hostname
                .clone()
                .unwrap_or_else(|| DEFAULT_HOSTNAME.to_string()),
            _ => DEFAULT_HOSTNAME.to_string(),
        }
    } else {
        options.host.clone()
    };
    let address = match resolve_host(&hostname) {
        Ok(address) => address,
        Err(message) => return fail(&message),
    };
    let configured_port = opened.as_ref().ok().and_then(|project| {
        project.config.default_port.and_then(|value| match value {
            ConfigNumber::Int(number) if number > 0 && number < 65536 => Some(number as u16),
            _ => None,
        })
    });
    let activity = Arc::new(AtomicU64::new(now_ms()));
    let (state, scope_path, asked_scope, first_run) = match opened {
        Ok(project) => {
            let root = project.root.clone();
            let asked = canonical_scope(&root);
            (
                LocalApiState::new(project, &hostname, address)
                    .with_activity_clock(activity.clone()),
                root,
                Some(asked),
                false,
            )
        }
        Err(ProjectError::NotFound) => {
            let root = match hodei_boards_backlog::project::resolve_runtime_cwd(None) {
                Ok(root) => root,
                Err(error) => return fail(&format!("cannot open the project: {error}")),
            };
            let catalog_empty = hodei_boards_backlog::workspace::app_dirs()
                .map(|dirs| personal_catalog_is_empty(&dirs))
                .unwrap_or(true);
            (
                LocalApiState::uninitialized(root.clone(), &hostname, address)
                    .with_activity_clock(activity.clone()),
                root,
                None,
                catalog_empty,
            )
        }
        Err(error) => return fail(&format!("cannot open the project: {error}")),
    };
    let port = options.port.or(configured_port).unwrap_or(DEFAULT_PORT);
    let scope = canonical_scope(&scope_path);
    let socket = match probe_socket_path() {
        Ok(socket) => socket,
        Err(message) => return fail(&message),
    };
    if let Some(exit) = instance_preflight(&socket, asked_scope.as_deref()) {
        return exit;
    }
    let tcp_listener = match std::net::TcpListener::bind((address, port)) {
        Ok(listener) => listener,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            return fail(&foreign_port_message(address, port));
        }
        Err(error) => return fail(&format!("cannot bind {address}:{port}: {error}")),
    };
    if let Err(error) = tcp_listener.set_nonblocking(true) {
        return fail(&format!("cannot prepare the listener: {error}"));
    }
    let _claim = match claim_or_reuse(
        &socket,
        &scope,
        asked_scope.as_deref(),
        &hostname,
        port,
        activity.clone(),
    ) {
        Ok(claim) => claim,
        Err(exit) => return exit,
    };
    if first_run {
        println!("{}", first_run_guidance());
    }
    let idle = options.idle;
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return fail(&format!("cannot start the runtime: {error}")),
    };
    let result = runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(tcp_listener)?;
        let local = listener.local_addr()?;
        let watcher = spawn_watcher(state.clone());
        let watcher_state = state.clone();
        println!(
            "hodei-boards local API listening on http://{hostname}:{}",
            local.port()
        );
        let app = router(state).layer(axum::middleware::from_fn_with_state(
            activity.clone(),
            touch_activity,
        ));
        // HDB-414 H1: wake streams refresh the activity clock
        // while open, so idle never fires under a connected
        // client. The bounded drain below is the signal-path
        // backstop: after shutdown begins, exit is forced when
        // the grace elapses instead of draining an eternal
        // stream forever (no deaf zombie).
        let shutdown_started = Arc::new(tokio::sync::Notify::new());
        let started = Arc::clone(&shutdown_started);
        let shutdown_fut = async move {
            if idle.is_zero() {
                shutdown_signal().await;
            } else {
                tokio::select! {
                    _ = shutdown_signal() => {},
                    _ = idle_watch(activity, idle) => {},
                }
            }
            started.notify_one();
        };
        let grace_fut = async {
            shutdown_started.notified().await;
            tokio::time::sleep(SHUTDOWN_DRAIN_GRACE).await;
        };
        let served = tokio::select! {
            result = axum::serve(listener, app).with_graceful_shutdown(shutdown_fut) => result,
            _ = grace_fut => {
                eprintln!(
                    "hodei-boards local instance shutdown did not drain within {}s; forcing exit",
                    SHUTDOWN_DRAIN_GRACE.as_secs()
                );
                Ok(())
            }
        };
        watcher_state.request_watcher_stop();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = watcher.join();
        })
        .await;
        served
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&format!("the local API stopped: {error}")),
    }
}

/// Opens the project living exactly at `path`, for workspace startup.
///
/// A project that cannot be read keeps the oracle's startup reason
/// instead of opening an ancestor checkout by accident.
fn open_exact_project(path: &Path) -> Result<ProjectContext, String> {
    let missing = || format!("No Backlog project configuration at {}.", path.display());
    match ProjectContext::open(path) {
        Ok(context) => {
            let same = match (
                std::fs::canonicalize(&context.root),
                std::fs::canonicalize(path),
            ) {
                (Ok(left), Ok(right)) => left == right,
                _ => context.root == path,
            };
            if same {
                Ok(context)
            } else {
                Err(missing())
            }
        }
        Err(ProjectError::NotFound) => Err(missing()),
        Err(error) => Err(error.to_string()),
    }
}

/// Serves a multiproyecto workspace: one project state per readable
/// checkout, the workspace records store, and a listing that keeps the
/// reason of every project that could not be opened.
fn run_workspace_mode(file: PathBuf, port: Option<u16>, host: String) -> ExitCode {
    let parsed = match hodei_boards_backlog::workspace::read_workspace_file(&file) {
        Ok(parsed) => parsed,
        Err(message) => return fail(&message),
    };
    let hostname = if host.is_empty() {
        DEFAULT_HOSTNAME.to_string()
    } else {
        host
    };
    let address = match resolve_host(&hostname) {
        Ok(address) => address,
        Err(message) => return fail(&message),
    };
    let port = port.unwrap_or(DEFAULT_PORT);
    let mut entries = parsed.projects;
    let mut states: HashMap<String, LocalApiState> = HashMap::new();
    for entry in &mut entries {
        if entry.error.is_some() {
            continue;
        }
        match open_exact_project(&entry.path) {
            Ok(context) => {
                let mut state = LocalApiState::new(context, &hostname, address);
                state.mark_workspace_project(entry.id.clone(), file.clone());
                states.insert(entry.id.clone(), state);
            }
            Err(message) => entry.error = Some(message),
        }
    }
    let root = file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let records_context = ProjectContext {
        root: root.clone(),
        backlog_dir_name: parsed.records_directory.clone(),
        backlog_path: root.join(&parsed.records_directory),
        config_path: file.clone(),
        config_source: ConfigLocation::Folder,
        config: BacklogConfig::default(),
        config_written: false,
        checkout: None,
    };
    let records_state = LocalApiState::new(records_context, &hostname, address);
    let workspace_state = WorkspaceApiState::new(
        file,
        parsed.records_directory,
        entries,
        states,
        records_state,
        &hostname,
        address,
    );
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return fail(&format!("cannot start the runtime: {error}")),
    };
    let result = runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind((address, port)).await?;
        let local = listener.local_addr()?;
        // HDB-307 AC4: every watcher handle is kept and joined.
        let mut watchers = Vec::new();
        for (_, project_state) in workspace_state.project_states() {
            let stop_state = project_state.clone();
            watchers.push((stop_state, spawn_watcher(project_state)));
        }
        println!(
            "hodei-boards local API listening on http://{hostname}:{}",
            local.port()
        );
        let served = axum::serve(listener, workspace_router(workspace_state))
            .with_graceful_shutdown(shutdown_signal())
            .await;
        for (stop_state, watcher) in watchers {
            stop_state.request_watcher_stop();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = watcher.join();
            })
            .await;
        }
        served
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&format!("the local API stopped: {error}")),
    }
}

/// Resolves the configured hostname to the address the listener binds.
///
/// Numeric addresses pass through; a hostname goes through the system
/// resolver the way the oracle's runtime does, preferring IPv4 when both
/// families are available.
fn resolve_host(hostname: &str) -> Result<IpAddr, String> {
    if let Ok(address) = hostname.parse::<IpAddr>() {
        return Ok(address);
    }
    let mut addresses = (hostname, 0)
        .to_socket_addrs()
        .map_err(|error| format!("cannot resolve host '{hostname}': {error}"))?;
    let mut fallback = None;
    for address in &mut addresses {
        let ip = address.ip();
        if ip.is_ipv4() {
            return Ok(ip);
        }
        if fallback.is_none() {
            fallback = Some(ip);
        }
    }
    fallback.ok_or_else(|| format!("cannot resolve host '{hostname}': no address"))
}

fn fail(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::{
        first_run_guidance, idle_shutdown_due, parse_open_options, parse_probe_response,
        probe_response_line, resolve_host, ProbeInfo, DEFAULT_IDLE_SECONDS,
    };
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::time::Duration;

    #[test]
    fn numeric_hosts_bind_as_given() {
        assert_eq!(
            resolve_host("127.0.0.1").expect("ipv4"),
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        );
        assert_eq!(
            resolve_host("::1").expect("ipv6"),
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        );
    }

    #[test]
    fn hostnames_resolve_through_the_system_resolver() {
        let address = resolve_host("localhost").expect("localhost resolves");
        assert!(address.is_loopback(), "localhost resolved to {address}");
    }

    #[test]
    fn an_unresolvable_host_is_reported() {
        let error = resolve_host("hodei-boards-host.invalid").expect_err("must fail");
        assert!(error.contains("cannot resolve host"), "{error}");
    }

    #[test]
    fn idle_due_follows_the_simulated_clock() {
        let idle = Duration::from_secs(DEFAULT_IDLE_SECONDS);
        assert_eq!(DEFAULT_IDLE_SECONDS, 300);
        assert!(!idle_shutdown_due(1_000_000, 1_000_000, idle));
        assert!(!idle_shutdown_due(1_000_000, 1_299_999, idle));
        assert!(idle_shutdown_due(1_000_000, 1_300_000, idle));
        assert!(idle_shutdown_due(1_000_000, 9_999_999, idle));
        // A clock reading before the last activity never fires.
        assert!(!idle_shutdown_due(2_000_000, 1_000_000, idle));
        // Zero disables the shutdown entirely.
        assert!(!idle_shutdown_due(0, u64::MAX, Duration::ZERO));
    }

    #[test]
    fn first_run_guidance_offers_create_open_and_connect() {
        let guidance = first_run_guidance();
        for needle in [
            "create",
            "open",
            "connect",
            "init --personal",
            "clone <remote>/<space>",
        ] {
            assert!(guidance.contains(needle), "missing {needle}: {guidance}");
        }
    }

    #[test]
    fn open_options_parse_port_no_open_and_idle() {
        let options = parse_open_options(&[
            "--port".to_string(),
            "6499".to_string(),
            "--no-open".to_string(),
            "--idle-seconds".to_string(),
            "60".to_string(),
        ])
        .expect("valid open options");
        assert_eq!(options.port, Some(6499));
        assert!(options.no_open);
        assert_eq!(options.idle, Duration::from_secs(60));

        let defaults = parse_open_options(&[]).expect("default open options");
        assert_eq!(defaults.idle, Duration::from_secs(300));
        assert!(!defaults.no_open);

        for invalid in [
            vec!["--idle-seconds".to_string(), "abc".to_string()],
            vec!["--idle-seconds".to_string(), "-1".to_string()],
            vec!["--port".to_string(), "0".to_string()],
            vec!["--unknown".to_string()],
        ] {
            assert!(parse_open_options(&invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn probe_response_roundtrips_and_rejects_foreign_lines() {
        let info = ProbeInfo {
            pid: 4242,
            scope: "/tmp/project".to_string(),
            url: "http://127.0.0.1:6420".to_string(),
            host: "127.0.0.1".to_string(),
            port: 6420,
        };
        assert_eq!(
            parse_probe_response(&probe_response_line(&info)),
            Some(info)
        );
        assert_eq!(parse_probe_response("{\"ok\":true,\"op\":\"ping\"}"), None);
        assert_eq!(parse_probe_response("not json"), None);
        assert_eq!(parse_probe_response(""), None);
    }

    #[cfg(unix)]
    fn temp_socket_path(tag: &str) -> std::path::PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("h414-{tag}-{}-{counter}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[cfg(unix)]
    fn fake_probe_info(pid: u32) -> ProbeInfo {
        ProbeInfo {
            pid,
            scope: "/tmp/fake-scope".to_string(),
            url: "http://127.0.0.1:6420".to_string(),
            host: "127.0.0.1".to_string(),
            port: 6420,
        }
    }

    /// Serves `info` as probe answers on a socket chmodded to
    /// `mode`, in a detached thread for the rest of the test run.
    #[cfg(unix)]
    fn fake_probe_server(socket: &std::path::Path, info: ProbeInfo, mode: u32) {
        use std::io::{BufRead, BufReader, Write as _};
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;

        let listener = UnixListener::bind(socket).expect("bind fake probe socket");
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(mode))
            .expect("chmod fake probe socket");
        std::thread::spawn(move || loop {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let Ok(read_half) = stream.try_clone() else {
                continue;
            };
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() && line.contains("\"probe\"") {
                let mut writer = stream;
                let _ = writer.write_all(probe_response_line(&info).as_bytes());
                let _ = writer.write_all(b"\n");
                let _ = writer.flush();
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn probe_rejects_a_lax_mode_socket_whatever_it_answers() {
        use super::probe_instance;

        let socket = temp_socket_path("laxmode");
        let info = fake_probe_info(999_999);
        fake_probe_server(&socket, info.clone(), 0o666);
        assert_eq!(
            probe_instance(&socket),
            None,
            "a 0666 socket is never a verified instance"
        );

        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
            .expect("tighten fake socket");
        assert_eq!(probe_instance(&socket), Some(info));
    }

    #[cfg(unix)]
    #[test]
    fn claim_refuses_a_responding_socket_without_deleting_it() {
        use super::{claim_instance, probe_instance};
        use std::sync::atomic::AtomicU64;

        let socket = temp_socket_path("responding");
        let incumbent = fake_probe_info(4242);
        fake_probe_server(&socket, incumbent.clone(), 0o600);

        let mine = fake_probe_info(1111);
        let outcome = claim_instance(&socket, mine, std::sync::Arc::new(AtomicU64::new(0)));
        assert!(
            outcome.is_err(),
            "a responding socket is never claimed over"
        );
        assert_eq!(
            probe_instance(&socket),
            Some(incumbent),
            "the incumbent socket file survives the refused claim"
        );
    }

    #[cfg(unix)]
    #[test]
    fn claim_reclaims_an_orphan_socket_nobody_answers_on() {
        use super::{claim_instance, probe_instance};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::AtomicU64;

        let socket = temp_socket_path("orphan");
        drop(UnixListener::bind(&socket).expect("bind orphan socket"));
        assert!(
            socket.exists(),
            "orphan file remains after the listener drops"
        );

        let mine = fake_probe_info(1111);
        let _claim = claim_instance(
            &socket,
            mine.clone(),
            std::sync::Arc::new(AtomicU64::new(0)),
        )
        .expect("an orphan socket is reclaimed");
        assert_eq!(probe_instance(&socket), Some(mine));
    }

    #[cfg(unix)]
    #[test]
    fn claim_drop_unlinks_only_the_socket_it_bound() {
        use super::{claim_instance, probe_instance};
        use std::sync::atomic::AtomicU64;

        let socket = temp_socket_path("dropown");
        let first = claim_instance(
            &socket,
            fake_probe_info(1111),
            std::sync::Arc::new(AtomicU64::new(0)),
        )
        .expect("first claim binds");
        // A successor reclaims the path while the first claim lives.
        let _ = std::fs::remove_file(&socket);
        let second_info = fake_probe_info(2222);
        let _second = claim_instance(
            &socket,
            second_info.clone(),
            std::sync::Arc::new(AtomicU64::new(0)),
        )
        .expect("successor claim binds");

        drop(first);
        assert_eq!(
            probe_instance(&socket),
            Some(second_info),
            "dropping the stale claim must not unlink the successor socket"
        );
    }
}
