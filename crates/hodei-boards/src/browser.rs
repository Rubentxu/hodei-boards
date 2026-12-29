//! Command that serves the local API and its events for the original client.
//!
//! The command opens the project of the working directory and serves the
//! local HTTP and WebSocket API on the configured host and port. It is a
//! single-user local surface: it carries no tenant identity and no
//! credentials, and it only accepts requests whose authority resolves to this
//! machine.

use std::collections::HashMap;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use hodei_boards_backlog::config::{BacklogConfig, ConfigNumber};
use hodei_boards_backlog::project::{ConfigLocation, ProjectContext, ProjectError};

use crate::interfaces::local_api::{
    router, spawn_watcher, workspace_router, LocalApiState, WorkspaceApiState, DEFAULT_HOSTNAME,
    DEFAULT_PORT,
};

const BROWSER_HELP: &str = "Usage: hodei-boards browser [options]\n\nServe the local API and its events for the original Backlog.md client.\nThe server is single-user and local: it accepts no credentials and rejects requests\nwhose authority does not resolve to this machine.\n\nOptions:\n  --port <number>   Port to listen on (default: the configured default port, else 6420)
  --file <path>     Workspace manifest to serve (default: from --workspace-file)\n  --host <hostname> Hostname to listen on (default: the configured browser hostname, else 127.0.0.1)\n  -h, --help         Display this help\n\nCommands:\n  export <directory>  Export the browser as a read-only static site\n\nEffects:\n  Serves the project of the working directory. In a directory without a project\n  the server stays up uninitialized and the client offers project creation\n  (POST /api/init). Task, draft, document, decision and milestone writes use\n  the same locks and atomic writes as the CLI.\n";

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

    let workspace_file = workspace_file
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
        });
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
    use super::resolve_host;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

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
}
