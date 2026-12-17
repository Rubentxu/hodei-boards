//! Command that serves the local API and its events for the original client.
//!
//! The command opens the project of the working directory and serves the
//! local HTTP and WebSocket API on the configured host and port. It is a
//! single-user local surface: it carries no tenant identity and no
//! credentials, and it only accepts requests whose authority resolves to this
//! machine.

use std::net::{IpAddr, ToSocketAddrs};
use std::process::ExitCode;

use hodei_boards_backlog::config::ConfigNumber;
use hodei_boards_backlog::project::ProjectContext;

use crate::interfaces::local_api::{
    router, spawn_watcher, LocalApiState, DEFAULT_HOSTNAME, DEFAULT_PORT,
};

const BROWSER_HELP: &str = "Usage: hodei-boards browser [options]\n\nServe the local API and its events for the original Backlog.md client.\nThe server is single-user and local: it accepts no credentials and rejects requests\nwhose authority does not resolve to this machine.\n\nOptions:\n  --port <number>   Port to listen on (default: the configured default port, else 6420)\n  --host <hostname> Hostname to listen on (default: the configured browser hostname, else 127.0.0.1)\n  -h, --help         Display this help\n\nEffects:\n  Serves the project of the working directory. Task, draft, document, decision and\n  milestone writes use the same locks and atomic writes as the CLI.\n";

/// Runs the browser command.
pub fn run(args: &[String]) -> ExitCode {
    let mut port: Option<u16> = None;
    let mut host = String::new();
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

    let project = match ProjectContext::open_runtime(None) {
        Ok(project) => project,
        Err(error) => return fail(&format!("cannot open the project: {error}")),
    };
    let hostname = if host.is_empty() {
        project
            .config
            .browser_hostname
            .clone()
            .unwrap_or_else(|| DEFAULT_HOSTNAME.to_string())
    } else {
        host
    };
    let address = match resolve_host(&hostname) {
        Ok(address) => address,
        Err(message) => return fail(&message),
    };
    let configured_port = project.config.default_port.and_then(|value| match value {
        ConfigNumber::Int(number) if number > 0 && number < 65536 => Some(number as u16),
        _ => None,
    });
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
        let state = LocalApiState::new(project, &hostname, address);
        spawn_watcher(state.clone());
        println!(
            "hodei-boards local API listening on http://{hostname}:{}",
            local.port()
        );
        axum::serve(listener, router(state)).await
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
