//! Agent doctor (HDB-434): read-only diagnosis of the effective
//! connection of every MCP agent.
//!
//! The command consumes three existing contracts instead of
//! inventing new ones: the personal-client detection and entry
//! shapes of `mcp config` (HDB-290/HDB-433), the typed remote
//! client of the remote CLI (HDB-287/HDB-387), whose errors
//! already separate TLS, network, unauthenticated and forbidden
//! outcomes, and the general environment diagnosis of
//! `doctor --support` (HDB-422) for the environment and replica
//! checks. The stdio probe spawns the configured entry exactly
//! as the client would and speaks only `initialize`,
//! `notifications/initialized` and `tools/list`: it never
//! reserves a task and never writes project data.
//!
//! The report is shareable by construction: every check carries
//! a stable code, a fixed cause and a fixed next step, and no
//! check ever embeds a filesystem path, a task title, a server
//! address or a credential value. Text and JSON render the same
//! check list, so both give the same next step per code.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::config::{detect_profiles, resolve_project, ClientKind, DEFAULT_SERVER_NAME};
use crate::cli::doctor_env::{CheckStatus as EnvStatus, EnvSnapshot};
use crate::interfaces::remote_cli::{self, RemoteError};

/// Overall budget for one stdio probe (spawn plus both replies).
const STDIO_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Severity of one agent-doctor check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Pass,
    Warn,
    Fail,
    Info,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Info => "info",
        }
    }
}

/// One diagnosis line, identical in text and JSON output.
#[derive(Debug, Clone)]
struct AgentCheck {
    scope: &'static str,
    client: Option<String>,
    code: &'static str,
    status: Status,
    cause: String,
    action: String,
    detail: Option<Value>,
}

impl AgentCheck {
    fn new(
        scope: &'static str,
        client: Option<String>,
        code: &'static str,
        status: Status,
        cause: &str,
        action: &str,
    ) -> Self {
        Self {
            scope,
            client,
            code,
            status,
            cause: cause.to_string(),
            action: action.to_string(),
            detail: None,
        }
    }

    fn with_detail(mut self, detail: Value) -> Self {
        self.detail = Some(detail);
        self
    }
}

/// One server entry read back from a client configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    command: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    env: Vec<(String, String)>,
}

/// Why an entry could not be read from its configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryError {
    /// The server key is absent from the dialect wrapper.
    EntryMissing,
    /// The document does not parse as its dialect at all.
    Malformed,
}

/// Parsed `mcp doctor` options.
#[derive(Debug, Default)]
struct Options {
    config: Option<String>,
    client: Option<String>,
    name: String,
    cwd: Option<String>,
    profiles: Option<String>,
    remote_profile: Option<String>,
    json: bool,
}

fn parse_options(args: &[String]) -> Result<Options, ExitCode> {
    let mut options = Options {
        name: DEFAULT_SERVER_NAME.to_string(),
        ..Options::default()
    };
    let mut index = 0usize;
    while index < args.len() {
        let take = |option: &str, index: &mut usize| -> Result<String, ExitCode> {
            *index += 1;
            args.get(*index).cloned().ok_or_else(|| {
                eprintln!("error: {option} requires a value");
                ExitCode::FAILURE
            })
        };
        match args[index].as_str() {
            "-h" | "--help" => {
                print!("{}", crate::cli::MCP_DOCTOR_HELP);
                return Err(ExitCode::SUCCESS);
            }
            "--config" => match take("--config", &mut index) {
                Ok(value) => options.config = Some(value),
                Err(code) => return Err(code),
            },
            "--client" => match take("--client", &mut index) {
                Ok(value) => options.client = Some(value),
                Err(code) => return Err(code),
            },
            "--name" => match take("--name", &mut index) {
                Ok(value) => options.name = value,
                Err(code) => return Err(code),
            },
            "--cwd" => match take("--cwd", &mut index) {
                Ok(value) => options.cwd = Some(value),
                Err(code) => return Err(code),
            },
            "--profiles" => match take("--profiles", &mut index) {
                Ok(value) => options.profiles = Some(value),
                Err(code) => return Err(code),
            },
            "--remote-profile" => match take("--remote-profile", &mut index) {
                Ok(value) => options.remote_profile = Some(value),
                Err(code) => return Err(code),
            },
            "--json" => options.json = true,
            other => {
                eprintln!("error: unknown option '{other}'");
                return Err(ExitCode::FAILURE);
            }
        }
        index += 1;
    }
    Ok(options)
}

/// Keeps a client label inside a small safe alphabet so a
/// user-supplied value can never smuggle a path or a title into
/// the shareable report.
fn safe_label(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "agent".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Removes `//` and `/* ... */` comments outside JSON strings so
/// a JSONC client file (the VS Code dialect) parses with the
/// strict reader. String contents are never touched.
fn strip_json_comments(text: &str) -> String {
    let bytes: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    let mut in_string = false;
    while index < bytes.len() {
        let ch = bytes[index];
        if in_string {
            out.push(ch);
            if ch == '\\' {
                if index + 1 < bytes.len() {
                    out.push(bytes[index + 1]);
                    index += 2;
                    continue;
                }
            } else if ch == '"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                out.push(ch);
                index += 1;
            }
            '/' if bytes.get(index + 1) == Some(&'/') => {
                while index < bytes.len() && bytes[index] != '\n' {
                    index += 1;
                }
            }
            '/' if bytes.get(index + 1) == Some(&'*') => {
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == '*' && bytes[index + 1] == '/') {
                    if bytes[index] == '\n' {
                        out.push('\n');
                    }
                    index += 1;
                }
                index = (index + 2).min(bytes.len());
                out.push(' ');
            }
            _ => {
                out.push(ch);
                index += 1;
            }
        }
    }
    out
}

fn entry_from_value(value: &Value) -> Result<Entry, EntryError> {
    let Some(object) = value.as_object() else {
        return Err(EntryError::Malformed);
    };
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .ok_or(EntryError::Malformed)?
        .to_string();
    let args = object
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let cwd = object.get("cwd").and_then(Value::as_str).map(PathBuf::from);
    let env = object
        .get("env")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, value)| {
                    value.as_str().map(|text| (key.clone(), text.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Entry {
        command,
        args,
        cwd,
        env,
    })
}

/// Reads one server entry from a JSON dialect document
/// (`mcpServers` or `servers`), accepting JSONC comments.
fn parse_json_entry(text: &str, kind: ClientKind, name: &str) -> Result<Entry, EntryError> {
    let document: Value = serde_json::from_str(text)
        .or_else(|_| serde_json::from_str(&strip_json_comments(text)))
        .map_err(|_| EntryError::Malformed)?;
    let entry = document
        .get(kind.wrapper_key())
        .and_then(|servers| servers.get(name))
        .ok_or(EntryError::EntryMissing)?;
    entry_from_value(entry)
}

/// Reads one basic TOML string body (the generated shape only
/// needs escaped quotes, backslashes and control escapes).
fn toml_unquote(value: &str) -> Option<String> {
    let body = value.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            other => out.push(other),
        }
    }
    Some(out)
}

/// Splits one generated TOML inline array of basic strings.
fn toml_string_array(value: &str) -> Vec<String> {
    let inner = value.trim().trim_start_matches('[').trim_end_matches(']');
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for ch in inner.chars() {
        if in_string {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                current.push(ch);
            }
            ',' => {
                if let Some(item) = toml_unquote(current.trim()) {
                    items.push(item);
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if let Some(item) = toml_unquote(current.trim()) {
        items.push(item);
    }
    items
}

/// Reads one server entry from the generated Codex TOML shape:
/// a `[mcp_servers.<name>]` table with `command`, `args`, `cwd`
/// and an inline `env` table. Lines outside the table, and any
/// other table, are ignored; values are only ever used to spawn
/// the probe, never printed.
fn parse_toml_entry(text: &str, name: &str) -> Result<Entry, EntryError> {
    let mut in_section = false;
    let mut seen_section = false;
    let mut entry = Entry {
        command: String::new(),
        args: Vec::new(),
        cwd: None,
        env: Vec::new(),
    };
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') && !line.starts_with("[[") {
            let header = line.trim_start_matches('[').trim_end_matches(']');
            let segments: Vec<&str> = header.split('.').collect();
            in_section = segments.len() == 2
                && segments[0].trim() == "mcp_servers"
                && segments[1].trim().trim_matches('"') == name;
            seen_section = seen_section || in_section;
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "command" => {
                if let Some(text) = toml_unquote(value) {
                    entry.command = text;
                }
            }
            "args" => entry.args = toml_string_array(value),
            "cwd" => entry.cwd = toml_unquote(value).map(PathBuf::from),
            "env" => {
                let inner = value.trim_start_matches('{').trim_end_matches('}');
                for pair in inner.split(',') {
                    if let Some((env_key, env_value)) = pair.split_once('=') {
                        if let (Some(k), Some(v)) =
                            (toml_unquote(env_key.trim()), toml_unquote(env_value.trim()))
                        {
                            entry.env.push((k, v));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if !seen_section {
        return Err(EntryError::EntryMissing);
    }
    if entry.command.is_empty() {
        return Err(EntryError::Malformed);
    }
    Ok(entry)
}

/// Reads the entry for `name` from a client configuration file.
fn read_entry(path: &Path, kind: ClientKind, name: &str) -> Result<Entry, EntryError> {
    let text = std::fs::read_to_string(path).map_err(|_| EntryError::Malformed)?;
    match kind {
        ClientKind::Toml => parse_toml_entry(&text, name),
        _ => parse_json_entry(&text, kind, name),
    }
}

/// Why an entry no longer matches the current generator contract
/// or the project it must pin. Causes are fixed strings: the
/// offending value is never copied into the report.
enum Stale {
    /// The configured binary no longer exists where the entry
    /// points (or is not on the PATH for a bare name).
    BinaryMissing(&'static str),
    /// Any other drift from the generated shape.
    Other(&'static str),
}

const STALE_ACTION: &str =
    "regenera la entrada con 'hodei-boards mcp config' y aplicala al cliente";

#[cfg(unix)]
fn path_not_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.permissions().mode() & 0o111 == 0,
        Err(_) => true,
    }
}

#[cfg(not(unix))]
fn path_not_executable(_path: &Path) -> bool {
    false
}

fn binary_missing(command: &str) -> bool {
    let path = Path::new(command);
    if command.contains('/') || command.contains('\\') {
        !path.is_file() || path_not_executable(path)
    } else {
        match std::env::var_os("PATH") {
            Some(paths) => std::env::split_paths(&paths).all(|dir| !dir.join(command).is_file()),
            None => true,
        }
    }
}

fn same_dir(left: &Path, right: &Path) -> bool {
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical(left) == canonical(right)
}

/// Compares one read entry against the generator contract and,
/// when a project was resolved, against the project the entry
/// must pin. Returns the first drift found.
fn stale_reason(entry: &Entry, project_root: Option<&Path>) -> Option<Stale> {
    if entry.command.trim().is_empty() {
        return Some(Stale::Other(
            "la entrada no declara el binario del servidor",
        ));
    }
    if binary_missing(&entry.command) {
        return Some(Stale::BinaryMissing(
            "el binario configurado ya no existe en esa ruta",
        ));
    }
    if entry.args.first().map(String::as_str) != Some("mcp")
        || entry.args.get(1).map(String::as_str) != Some("start")
    {
        return Some(Stale::Other(
            "los argumentos ya no lanzan el servidor stdio actual",
        ));
    }
    let pinned_cwd = entry
        .args
        .windows(2)
        .find(|pair| pair[0] == "--cwd")
        .map(|pair| PathBuf::from(&pair[1]));
    let pinned_workspace = entry
        .args
        .windows(2)
        .find(|pair| pair[0] == "--workspace-file")
        .map(|pair| PathBuf::from(&pair[1]));
    if let Some(pin) = &pinned_cwd {
        if !pin.is_dir() {
            return Some(Stale::Other("el proyecto fijado ya no existe"));
        }
        if let Some(root) = project_root {
            if !same_dir(pin, root) {
                return Some(Stale::Other(
                    "la entrada fija otro proyecto distinto del diagnosticado",
                ));
            }
        }
    } else if let Some(pin) = &pinned_workspace {
        if !pin.is_file() {
            return Some(Stale::Other("el workspace fijado ya no existe"));
        }
    } else if project_root.is_some() {
        return Some(Stale::Other(
            "la entrada no fija ningún proyecto ni workspace",
        ));
    }
    if let Some(cwd) = &entry.cwd {
        if !cwd.is_dir() {
            return Some(Stale::Other(
                "el directorio de trabajo configurado ya no existe",
            ));
        }
    }
    None
}

/// Whether the entry env carries what looks like a credential
/// (key names only; values are never inspected for the report).
fn entry_carries_credential(entry: &Entry) -> bool {
    entry.env.iter().any(|(key, _)| {
        let key = key.to_ascii_lowercase();
        [
            "token",
            "secret",
            "password",
            "passwd",
            "api_key",
            "apikey",
            "credential",
        ]
        .iter()
        .any(|stem| key.contains(stem))
    })
}

/// Outcome of the read-only stdio probe.
enum ProbeOutcome {
    Ok {
        protocol: String,
        server: String,
        tools: u64,
    },
    /// The configured binary could not be spawned at all.
    ClientMissing,
    /// Spawned, but no usable protocol reply arrived in time.
    Unresponsive,
}

/// Spawns the configured entry exactly as its client would and
/// exchanges only `initialize` and `tools/list`. The child
/// environment is cleared to the PATH plus the entry env, so no
/// credential from this process leaks into the probe beyond
/// what the entry itself declares, and nothing the probe
/// receives is written anywhere.
fn stdio_probe(entry: &Entry) -> ProbeOutcome {
    let mut command = Command::new(&entry.command);
    command
        .args(&entry.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear();
    if let Ok(path) = std::env::var("PATH") {
        command.env("PATH", path);
    }
    for (key, value) in &entry.env {
        command.env(key, value);
    }
    if let Some(cwd) = entry.cwd.as_ref().filter(|dir| dir.is_dir()) {
        command.current_dir(cwd);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ProbeOutcome::ClientMissing;
        }
        Err(_) => return ProbeOutcome::Unresponsive,
    };
    let mut stdin = match child.stdin.take() {
        Some(stdin) => stdin,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return ProbeOutcome::Unresponsive;
        }
    };
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return ProbeOutcome::Unresponsive;
        }
    };
    let (sender, receiver) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(text) => {
                    if sender.send(text).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let write_frame = |stdin: &mut std::process::ChildStdin, frame: &Value| {
        let _ = writeln!(stdin, "{frame}");
        let _ = stdin.flush();
    };
    let deadline = Instant::now() + STDIO_PROBE_TIMEOUT;
    write_frame(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hodei-boards-doctor", "version": "1"}
            }
        }),
    );
    let mut protocol: Option<String> = None;
    let mut server: Option<String> = None;
    let mut tools: Option<u64> = None;
    let mut sent_list = false;
    while protocol.is_none() || tools.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let line = match receiver.recv_timeout(remaining) {
            Ok(line) => line,
            Err(_) => break,
        };
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match frame.get("id").and_then(Value::as_u64) {
            Some(1) => {
                let Some(result) = frame.get("result") else {
                    break;
                };
                protocol = Some(safe_token(
                    result
                        .get("protocolVersion")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                ));
                server = Some(safe_token(
                    result
                        .get("serverInfo")
                        .and_then(|info| info.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                ));
                if !sent_list {
                    sent_list = true;
                    write_frame(
                        &mut stdin,
                        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                    );
                    write_frame(
                        &mut stdin,
                        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
                    );
                }
            }
            Some(2) => {
                let Some(result) = frame.get("result") else {
                    break;
                };
                tools = Some(
                    result
                        .get("tools")
                        .and_then(Value::as_array)
                        .map(|items| items.len() as u64)
                        .unwrap_or_default(),
                );
            }
            _ => {}
        }
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    match (protocol, server, tools) {
        (Some(protocol), Some(server), Some(tools)) => ProbeOutcome::Ok {
            protocol,
            server,
            tools,
        },
        _ => ProbeOutcome::Unresponsive,
    }
}

const CLIENT_ABSENT_ACTION: &str =
    "genera la configuración con 'hodei-boards mcp config' y aplicala al cliente";

/// Diagnoses one configured client file: entry presence and
/// freshness first, then the read-only stdio probe when the
/// entry is usable.
fn diagnose_client(
    label: &str,
    path: &Path,
    kind: ClientKind,
    server_name: &str,
    project_root: Option<&Path>,
) -> Vec<AgentCheck> {
    let client = || Some(label.to_string());
    let entry = match read_entry(path, kind, server_name) {
        Ok(entry) => entry,
        Err(EntryError::EntryMissing) => {
            return vec![AgentCheck::new(
                "client",
                client(),
                "client.entry_missing",
                Status::Fail,
                "la configuración del cliente no contiene la entrada del servidor",
                STALE_ACTION,
            )];
        }
        Err(EntryError::Malformed) => {
            return vec![AgentCheck::new(
                "client",
                client(),
                "client.stale_config",
                Status::Fail,
                "la configuración del cliente no se puede leer en su dialecto",
                STALE_ACTION,
            )];
        }
    };
    let mut checks = Vec::new();
    if entry_carries_credential(&entry) {
        checks.push(AgentCheck::new(
            "client",
            client(),
            "client.credential_present",
            Status::Fail,
            "la entrada guarda una credencial permanente en su entorno",
            "retira la credencial de la configuración del cliente; el transporte stdio no necesita ninguna",
        ));
    }
    let binary_missing = matches!(
        stale_reason(&entry, project_root),
        Some(Stale::BinaryMissing(_))
    );
    match stale_reason(&entry, project_root) {
        None => checks.push(AgentCheck::new(
            "client",
            client(),
            "client.ok",
            Status::Pass,
            "entrada presente y vigente para el proyecto diagnosticado",
            "",
        )),
        Some(Stale::BinaryMissing(cause)) => checks.push(AgentCheck::new(
            "client",
            client(),
            "client.stale_config",
            Status::Fail,
            cause,
            STALE_ACTION,
        )),
        Some(Stale::Other(cause)) => checks.push(AgentCheck::new(
            "client",
            client(),
            "client.stale_config",
            Status::Fail,
            cause,
            STALE_ACTION,
        )),
    }
    if binary_missing {
        return checks;
    }
    match stdio_probe(&entry) {
        ProbeOutcome::Ok {
            protocol,
            server,
            tools,
        } => checks.push(
            AgentCheck::new(
                "transport",
                client(),
                "transport.stdio_ok",
                Status::Pass,
                "initialize y tools/list responden por stdio sin reservas",
                "",
            )
            .with_detail(json!({
                "protocol_version": protocol,
                "server_name": server,
                "tools": tools,
            })),
        ),
        ProbeOutcome::ClientMissing => checks.push(AgentCheck::new(
            "transport",
            client(),
            "transport.client_missing",
            Status::Fail,
            "el binario configurado no se puede lanzar",
            CLIENT_ABSENT_ACTION,
        )),
        ProbeOutcome::Unresponsive => checks.push(AgentCheck::new(
            "transport",
            client(),
            "transport.stdio_unresponsive",
            Status::Fail,
            "el servidor stdio no responde al protocolo en el plazo dado",
            "revisa la configuración del agente y regenera la entrada con 'hodei-boards mcp config'",
        )),
    }
    checks
}

/// Maps one typed remote failure to its agent-doctor check.
/// Causes and actions are fixed strings: the underlying error
/// detail (which may name the server or quote a response
/// excerpt) never reaches the report.
fn http_check_for_error(error: &RemoteError) -> AgentCheck {
    let info =
        |code, cause, action| AgentCheck::new("remote", None, code, Status::Info, cause, action);
    let fail =
        |code, cause, action| AgentCheck::new("remote", None, code, Status::Fail, cause, action);
    match error {
        RemoteError::Tls(_) => fail(
            "http.tls_error",
            "la negociación TLS o la validación del certificado falló",
            "revisa el certificado del servidor y la CA fijada en el perfil; no desactives la verificación",
        ),
        RemoteError::Network(_) => fail(
            "http.service_down",
            "el servicio remoto no responde en la red",
            "comprueba que el servidor de equipo está en marcha y que la dirección del perfil es alcanzable",
        ),
        RemoteError::Unauthenticated(_) => fail(
            "auth.unauthenticated",
            "el servicio rechazó la credencial (401)",
            "renueva la credencial con 'hodei-boards remote login'",
        ),
        RemoteError::Forbidden(_) => fail(
            "auth.forbidden",
            "la identidad es válida pero no tiene permiso sobre este destino (403)",
            "pide acceso al proyecto del perfil o selecciona otro perfil con 'hodei-boards remote use'",
        ),
        RemoteError::NotFound(_) => fail(
            "http.destination_not_found",
            "el servidor no encuentra el destino del perfil (404)",
            "revisa cuenta, proyecto y fuente del perfil con 'hodei-boards remote profiles'",
        ),
        RemoteError::IncompatibleProtocol(_) => fail(
            "http.protocol_incompatible",
            "el servidor habla una versión del protocolo que este cliente no habla",
            "actualiza el cliente y el servidor a una versión común",
        ),
        RemoteError::DestinationMismatch(_) => fail(
            "http.destination_mismatch",
            "el servidor no sirve el destino que el perfil pide",
            "revisa el destino del perfil o vuelve a iniciar sesión contra el servidor correcto",
        ),
        RemoteError::CredentialRequired(_) => fail(
            "auth.credential_missing",
            "no hay una credencial utilizable para el perfil",
            "vuelve a iniciar sesión con 'hodei-boards remote login'",
        ),
        RemoteError::CredentialStoreUnavailable(_) => fail(
            "auth.credential_store_unavailable",
            "el almacén de credenciales no está disponible",
            "comprueba el almacén del sistema o usa un perfil con variable de entorno",
        ),
        RemoteError::NoProfile(_) => info(
            "remote.not_configured",
            "no hay perfil remoto seleccionado",
            "si usas MCP remoto, ejecuta 'hodei-boards remote login'; si solo usas stdio, ignora este aviso",
        ),
        RemoteError::JournalCursorExpired { .. } => fail(
            "http.cursor_expired",
            "el cursor de sincronización quedó fuera de la ventana retenida",
            "reconstruye la copia local desde el servidor antes de seguir",
        ),
        RemoteError::InvalidProfile(_)
        | RemoteError::InvalidInput(_)
        | RemoteError::Conflict(_)
        | RemoteError::ServerError(_) => fail(
            "http.server_error",
            "el servidor respondió un error inesperado a la sonda de solo lectura",
            "revisa el estado del servidor de equipo y repite el diagnóstico",
        ),
    }
}

/// Probes the selected remote profile over HTTP with the typed
/// remote client. This is the same read every remote operation
/// runs first; nothing is reserved and nothing is written.
fn diagnose_remote(options: &Options) -> Vec<AgentCheck> {
    let not_configured = || {
        AgentCheck::new(
            "remote",
            None,
            "remote.not_configured",
            Status::Info,
            "no hay perfil remoto configurado; el transporte HTTP no se prueba",
            "si usas MCP remoto, ejecuta 'hodei-boards remote login'; si solo usas stdio, ignora este aviso",
        )
    };
    let profiles_path = match &options.profiles {
        Some(path) => PathBuf::from(path),
        None => match remote_cli::profiles_file_path() {
            Ok(path) => path,
            Err(_) => return vec![not_configured()],
        },
    };
    if !profiles_path.is_file() {
        return vec![not_configured()];
    }
    let file = match remote_cli::load_profiles(&profiles_path) {
        Ok(file) => file,
        Err(_) => {
            return vec![AgentCheck::new(
                "remote",
                None,
                "remote.profiles_invalid",
                Status::Fail,
                "el fichero de perfiles remotos no se puede leer o contiene credenciales",
                "revisa el fichero de perfiles o regeneralo con 'hodei-boards remote login'",
            )];
        }
    };
    let store = hodei_boards_backlog::SystemCredentialStore;
    let client = match remote_cli::resolve_client(&store, &file, options.remote_profile.as_deref())
    {
        Ok(client) => client,
        Err(error) => return vec![http_check_for_error(&error)],
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            return vec![AgentCheck::new(
                "remote",
                None,
                "http.probe_unavailable",
                Status::Fail,
                "no se pudo preparar la sonda HTTP",
                "repite el diagnóstico; si persiste, revisa el entorno local con 'hodei-boards doctor --support'",
            )];
        }
    };
    match runtime.block_on(client.probe()) {
        Ok(()) => vec![AgentCheck::new(
            "remote",
            None,
            "http.http_ok",
            Status::Pass,
            "conexión HTTP autenticada de solo lectura confirmada, con permiso sobre el destino",
            "",
        )],
        Err(error) => vec![http_check_for_error(&error)],
    }
}

/// Replica and general-environment checks consumed from the
/// `doctor --support` snapshot (HDB-422), taken before any task
/// load so a damaged cache is observed as found. The replica
/// age is reported as a measured fact only: no staleness
/// threshold is invented here.
fn diagnose_replica_and_env(snapshot: &EnvSnapshot, has_project: bool) -> Vec<AgentCheck> {
    let mut checks = Vec::new();
    let age_seconds = snapshot.cache_file.as_ref().and_then(|path| {
        std::fs::metadata(path)
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .map(|elapsed| elapsed.as_secs())
    });
    if !has_project {
        checks.push(AgentCheck::new(
            "replica",
            None,
            "replica.not_configured",
            Status::Info,
            "sin proyecto local resuelto; la antigüedad de la réplica no se mide",
            "ejecuta el diagnóstico desde un proyecto o pasa --cwd",
        ));
    } else {
        let cache_check = snapshot.checks.iter().find(|check| check.id == "cache");
        let (status, code, cause, action): (Status, &'static str, String, String) =
            match cache_check.map(|check| (check.code, check.status)) {
                Some(("cache.corrupt", _)) => (
                    Status::Fail,
                    "replica.corrupt",
                    "la réplica local (cache de tareas) no valida con el decodificador actual"
                        .to_string(),
                    "ejecuta 'hodei-boards doctor --fix --yes' para moverla a la copia reversible"
                        .to_string(),
                ),
                Some(("cache.ok", _)) => (
                    Status::Pass,
                    "replica.ok",
                    "la réplica local valida con el decodificador actual".to_string(),
                    String::new(),
                ),
                Some((code, EnvStatus::Warning)) if code.starts_with("cache.") => (
                    Status::Warn,
                    "replica.unavailable",
                    "la ubicación de la réplica local no está disponible".to_string(),
                    "define HODEI_BOARDS_CACHE_DIR o HOME, o ignora: las lecturas caen a análisis directo"
                        .to_string(),
                ),
                _ => (
                    Status::Info,
                    "replica.absent",
                    "aún no hay fichero de réplica local; lo crea la próxima lectura grande"
                        .to_string(),
                    String::new(),
                ),
            };
        let mut replica = AgentCheck::new("replica", None, code, status, &cause, &action);
        if let Some(age) = age_seconds.filter(|_| snapshot.cache_file.is_some()) {
            replica = replica.with_detail(json!({ "age_seconds": age }));
        }
        checks.push(replica);
    }
    let mut contributed = false;
    for check in &snapshot.checks {
        if check.id == "cache" || check.status == EnvStatus::Ok {
            continue;
        }
        contributed = true;
        let status = if crate::cli::doctor_env::is_blocking(check) {
            Status::Fail
        } else {
            Status::Warn
        };
        checks.push(AgentCheck {
            scope: "env",
            client: None,
            code: check.code,
            status,
            cause: check.cause.clone(),
            action: check.action.clone(),
            detail: None,
        });
    }
    if !contributed {
        checks.push(AgentCheck::new(
            "env",
            None,
            "env.ok",
            Status::Pass,
            "PATH, puerto, permisos y cache sin hallazgos (diagnóstico general)",
            "",
        ));
    }
    checks
}

fn render_text(checks: &[AgentCheck]) {
    let failures = checks
        .iter()
        .filter(|check| check.status == Status::Fail)
        .count();
    println!(
        "agent doctor (mcp doctor): {} comprobaciones, {} fallos",
        checks.len(),
        failures
    );
    for check in checks {
        let scope = match &check.client {
            Some(client) => format!("{}.{}", check.scope, client),
            None => check.scope.to_string(),
        };
        let mut line = format!(
            "[{}] {} {}: {}",
            check.status.as_str(),
            scope,
            check.code,
            check.cause
        );
        if let Some(detail) = &check.detail {
            if let Some(age) = detail.get("age_seconds").and_then(Value::as_u64) {
                line.push_str(&format!(" (edad de la réplica: {age} s)"));
            }
        }
        println!("{line}");
        if !check.action.is_empty() {
            println!("  siguiente paso: {}", check.action);
        }
    }
}

fn render_json(checks: &[AgentCheck]) {
    let count = |status: Status| checks.iter().filter(|check| check.status == status).count();
    let counts = json!({
        "pass": count(Status::Pass),
        "warn": count(Status::Warn),
        "fail": count(Status::Fail),
        "info": count(Status::Info),
    });
    let items: Vec<Value> = checks
        .iter()
        .map(|check| {
            let mut item = json!({
                "scope": check.scope,
                "code": check.code,
                "status": check.status.as_str(),
                "cause": check.cause,
                "action": check.action,
            });
            if let Some(client) = &check.client {
                item["client"] = json!(client);
            }
            if let Some(detail) = &check.detail {
                item["detail"] = detail.clone();
            }
            item
        })
        .collect();
    let document = json!({
        "schema": "hodei-boards-agent-doctor/1",
        "checks": items,
        "summary": counts,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&document).expect("report serializes")
    );
}

/// Runs `hodei-boards mcp doctor [options]` (HDB-434).
///
/// Diagnoses every detected agent (or the single explicit
/// `--config` file), probes stdio and the selected remote
/// profile over HTTP with reads only, and consumes the general
/// doctor snapshot for environment and replica checks. Prints
/// the same checks as text or JSON; exits 1 when any check
/// fails.
pub(crate) fn run(args: &[String]) -> ExitCode {
    let options = match parse_options(args) {
        Ok(options) => options,
        Err(code) => return code,
    };
    // The general snapshot goes first, before any probe can load
    // tasks and rebuild a cache (HDB-422 semantics).
    let project_root = resolve_project(options.cwd.as_deref()).ok();
    let project = project_root
        .as_ref()
        .and_then(|root| hodei_boards_backlog::project::ProjectContext::open(root).ok());
    let snapshot = crate::cli::doctor_env::collect(project.as_ref());

    let mut checks: Vec<AgentCheck> = Vec::new();
    if let Some(config_path) = &options.config {
        let kind = match &options.client {
            Some(value) => match ClientKind::parse(value) {
                Some(kind) => kind,
                None => {
                    eprintln!("error: unknown client dialect '{value}'");
                    return ExitCode::FAILURE;
                }
            },
            None => ClientKind::Generic,
        };
        let label = safe_label(options.client.as_deref().unwrap_or(match kind {
            ClientKind::Generic => "generic",
            ClientKind::VsCode => "vscode",
            ClientKind::Toml => "toml",
        }));
        let path = PathBuf::from(config_path);
        if !path.is_file() {
            checks.push(AgentCheck::new(
                "client",
                Some(label),
                "client.absent",
                Status::Fail,
                "la configuración del cliente indicada no existe",
                CLIENT_ABSENT_ACTION,
            ));
        } else {
            checks.extend(diagnose_client(
                &label,
                &path,
                kind,
                &options.name,
                project_root.as_deref(),
            ));
        }
    } else {
        let mut targets = 0usize;
        for profile in detect_profiles() {
            let label = profile.client.to_string();
            let Some(path) = &profile.path else {
                checks.push(AgentCheck::new(
                    "client",
                    Some(label),
                    "client.explicit_path_only",
                    Status::Info,
                    "este cliente se diagnostica solo con una ruta explícita (--config)",
                    "pasa --config con la ruta de ajustes del cliente si lo usas",
                ));
                continue;
            };
            if !path.is_file() {
                checks.push(AgentCheck::new(
                    "client",
                    Some(label),
                    "client.absent",
                    Status::Info,
                    "este cliente no está configurado en esta máquina",
                    "si usas este agente, genera su configuración con 'hodei-boards mcp config'",
                ));
                continue;
            }
            targets += 1;
            let kind = match profile.dialect {
                "toml-mcp_servers" => ClientKind::Toml,
                "json-servers" => ClientKind::VsCode,
                _ => ClientKind::Generic,
            };
            checks.extend(diagnose_client(
                &label,
                path,
                kind,
                &options.name,
                project_root.as_deref(),
            ));
        }
        if targets == 0 {
            checks.push(AgentCheck::new(
                "client",
                None,
                "client.absent",
                Status::Fail,
                "ningún agente tiene configuración aplicada en esta máquina",
                CLIENT_ABSENT_ACTION,
            ));
        }
    }

    checks.extend(diagnose_remote(&options));
    checks.extend(diagnose_replica_and_env(&snapshot, project.is_some()));

    let failures = checks
        .iter()
        .filter(|check| check.status == Status::Fail)
        .count();
    if options.json {
        render_json(&checks);
    } else {
        render_text(&checks);
    }
    if failures > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonc_comments_strip_outside_strings_only() {
        let text =
            "{\n// nota\n\"mcpServers\": {\"hodei-boards\": {\"command\": \"a//b\"}} /* fin */\n}";
        let entry = parse_json_entry(text, ClientKind::Generic, "hodei-boards")
            .expect("jsonc entry parses");
        assert_eq!(entry.command, "a//b");
    }

    #[test]
    fn toml_entry_reads_generated_shape() {
        let text = "[mcp_servers.hodei-boards]\ncommand = \"/bin/x\"\nargs = [\"mcp\", \"start\", \"--cwd\", \"/tmp/p\"]\ncwd = \"/tmp/p\"\nenv = { \"BACKLOG_CWD\" = \"/tmp/p\" }\n";
        let entry = parse_toml_entry(text, "hodei-boards").expect("toml entry parses");
        assert_eq!(entry.command, "/bin/x");
        assert_eq!(entry.args, ["mcp", "start", "--cwd", "/tmp/p"]);
        assert_eq!(
            entry.env,
            [("BACKLOG_CWD".to_string(), "/tmp/p".to_string())]
        );
    }

    #[test]
    fn remote_error_mapping_keeps_the_five_distinctions_apart() {
        let cases = [
            (RemoteError::Tls("x".to_string()), "http.tls_error"),
            (RemoteError::Network("x".to_string()), "http.service_down"),
            (
                RemoteError::Unauthenticated("x".to_string()),
                "auth.unauthenticated",
            ),
            (RemoteError::Forbidden("x".to_string()), "auth.forbidden"),
            (
                RemoteError::CredentialRequired("x".to_string()),
                "auth.credential_missing",
            ),
        ];
        for (error, code) in cases {
            let check = http_check_for_error(&error);
            assert_eq!(check.code, code);
            assert_eq!(check.status, Status::Fail);
            assert!(!check.cause.contains('x'), "error detail must not leak");
        }
    }

    #[test]
    fn safe_tokens_reject_paths_and_free_text() {
        assert_eq!(safe_token("2025-06-18"), "2025-06-18");
        assert_eq!(safe_token("/tmp/secret path"), "unknown");
        assert_eq!(safe_label("/tmp/secret"), "tmp-secret");
    }
}

/// Keeps a wire token (protocol version, server name) inside a
/// small safe alphabet, falling back to `unknown`.
fn safe_token(value: &str) -> String {
    if !value.is_empty()
        && value.len() <= 48
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
    {
        value.to_string()
    } else {
        "unknown".to_string()
    }
}
