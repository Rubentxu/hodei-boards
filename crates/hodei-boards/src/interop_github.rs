//! GitHub Issues interop adapter over the change preview/apply
//! lane (HDB-377).
//!
//! `hodei-boards interop github preview|apply` imports issues into
//! tasks and exports tasks back to issues for one repository, with
//! the mapping, three-way planning and link state owned by
//! [`hodei_boards_core::interop_github`]. Preview never writes: no
//! task file, no state file, and only `GET` requests remotely (the
//! `--dry-run` flag on apply is exactly preview). Apply writes one
//! record at a time, saves the link state after each applied
//! record, and advances the import cursor only when the whole
//! batch was clean; a conflict or an API failure leaves that
//! record unapplied, retains its candidate in the state file and
//! surfaces a typed error code.
//!
//! The credential is read from `HODEI_BOARDS_GITHUB_TOKEN`, from
//! the file named by `HODEI_BOARDS_GITHUB_TOKEN_FILE`, or from
//! `GITHUB_TOKEN`, in that order. It is held only in memory, is
//! never written to the project, the state file or any output, and
//! error excerpts redact it. Export apply never starts without
//! one; read-only previews and imports may run anonymously against
//! public repositories.
//!
//! Nothing here contacts a remote until a preview or apply command
//! has been parsed and its project opened: the adapter is inert
//! without activation. The transport is a small blocking HTTP/1.1
//! client (plain HTTP for loopback test servers, HTTPS through
//! the crate TLS policy for `https://` bases, trusting only the
//! PEM bundle from `HODEI_BOARDS_GITHUB_CA` or a system bundle).

use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use hodei_boards_backlog::config::DEFAULT_STATUSES;
use hodei_boards_backlog::mutate::{CreateTaskInput, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::interop_github::{
    issue_state_to_task_status, plan_export, plan_import, InteropState, IssueState, LinkRecord,
    LocalSnapshot, MappedFields, PendingCandidate, PlanAction, RemoteIssue,
};
use serde_json::{json, Value};

/// Typed failures of the interop adapter. Every variant carries a
/// stable machine code; messages never contain the credential.
#[derive(Debug)]
pub enum InteropError {
    /// The request payload or command line is invalid.
    InvalidInput(String),
    /// A write was requested without any credential source set.
    CredentialRequired(String),
    /// The remote answered with a failure status.
    Api {
        /// HTTP status code of the refusal.
        status: u16,
        /// Redacted, single-line description of the refusal.
        message: String,
    },
    /// The remote could not be reached or answered garbage.
    Transport(String),
    /// TLS could not be configured or completed.
    Tls(String),
    /// The local state file could not be read, parsed or written.
    Store(String),
    /// A local task write failed.
    Task(String),
}

impl InteropError {
    /// Stable machine code for surfaces.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "INTEROP_INVALID_INPUT",
            Self::CredentialRequired(_) => "INTEROP_CREDENTIAL_REQUIRED",
            Self::Api { .. } | Self::Transport(_) => "INTEROP_API_ERROR",
            Self::Tls(_) => "INTEROP_TLS_ERROR",
            Self::Store(_) => "INTEROP_STORE_ERROR",
            Self::Task(_) => "INTEROP_TASK_ERROR",
        }
    }
}

impl fmt::Display for InteropError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message)
            | Self::CredentialRequired(message)
            | Self::Transport(message)
            | Self::Tls(message)
            | Self::Store(message)
            | Self::Task(message) => formatter.write_str(message),
            Self::Api { status, message } => {
                write!(formatter, "remote answered status {status}: {message}")
            }
        }
    }
}

fn invalid(message: impl Into<String>) -> InteropError {
    InteropError::InvalidInput(message.into())
}

/// Scrubs a credential and flattens/truncates text for one-line
/// reports, so an error can never echo the token back.
fn redact_excerpt(text: &str, token: Option<&str>) -> String {
    let mut cleaned = text.to_string();
    if let Some(secret) = token {
        if !secret.is_empty() {
            cleaned = cleaned.replace(secret, "[redacted]");
        }
    }
    let single_line: String = cleaned
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let collapsed = single_line.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(200).collect()
}

/// Parsed API base URL: scheme, host, port and optional path prefix.
#[derive(Debug, Clone)]
struct BaseUrl {
    scheme: String,
    host: String,
    port: u16,
    prefix: String,
}

impl BaseUrl {
    fn parse(raw: &str) -> Result<Self, InteropError> {
        let (scheme, rest) = raw
            .trim()
            .split_once("://")
            .ok_or_else(|| invalid(format!("API base URL '{raw}' has no scheme")))?;
        if scheme != "http" && scheme != "https" {
            return Err(invalid(format!(
                "API base URL scheme '{scheme}' is not http or https"
            )));
        }
        if rest.is_empty() || rest.contains(|character: char| character.is_whitespace()) {
            return Err(invalid("API base URL has an empty or invalid authority"));
        }
        let (authority, prefix) = match rest.find('/') {
            Some(index) => (&rest[..index], rest[index..].trim_end_matches('/')),
            None => (rest, ""),
        };
        let default_port: u16 = if scheme == "https" { 443 } else { 80 };
        let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
            let (inside, tail) = stripped
                .split_once(']')
                .ok_or_else(|| invalid("API base URL has an unterminated IPv6 host"))?;
            let port = if let Some(port_text) = tail.strip_prefix(':') {
                port_text
                    .parse::<u16>()
                    .map_err(|_| invalid("API base URL port is not a number"))?
            } else if tail.is_empty() {
                default_port
            } else {
                return Err(invalid("API base URL authority is invalid"));
            };
            (inside.to_string(), port)
        } else if let Some((host, port_text)) = authority.rsplit_once(':') {
            if host.contains(':') {
                (authority.to_string(), default_port)
            } else {
                (
                    host.to_string(),
                    port_text
                        .parse::<u16>()
                        .map_err(|_| invalid("API base URL port is not a number"))?,
                )
            }
        } else {
            (authority.to_string(), default_port)
        };
        if host.is_empty() {
            return Err(invalid("API base URL host is empty"));
        }
        Ok(Self {
            scheme: scheme.to_string(),
            host,
            port,
            prefix: prefix.to_string(),
        })
    }

    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

enum Connection {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Connection {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buffer),
            Self::Tls(stream) => stream.read(buffer),
        }
    }
}

impl Write for Connection {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(bytes),
            Self::Tls(stream) => stream.write(bytes),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

/// Blocking GitHub REST client for the API subset the adapter
/// uses. The token, when present, travels only in the
/// `Authorization` header of requests made by this client.
pub struct GitHubClient {
    base: BaseUrl,
    token: Option<String>,
    ca_bundle: Option<PathBuf>,
}

impl GitHubClient {
    /// Builds a client for an API base URL such as
    /// `https://api.github.com` or a loopback test server URL.
    ///
    /// # Errors
    /// Returns `INTEROP_INVALID_INPUT` for a malformed base URL.
    pub fn new(
        base_url: &str,
        token: Option<String>,
        ca_bundle: Option<PathBuf>,
    ) -> Result<Self, InteropError> {
        Ok(Self {
            base: BaseUrl::parse(base_url)?,
            token,
            ca_bundle,
        })
    }

    fn load_roots(&self) -> Result<rustls::RootCertStore, InteropError> {
        let candidates: Vec<PathBuf> = match &self.ca_bundle {
            Some(path) => vec![path.clone()],
            None => SystemCa::candidates(),
        };
        for candidate in &candidates {
            let Ok(pem) = std::fs::read(candidate) else {
                continue;
            };
            let certs: Vec<_> = rustls_pemfile::certs(&mut std::io::Cursor::new(&pem))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| {
                    InteropError::Tls(format!(
                        "CA bundle {} is not PEM: {error}",
                        candidate.display()
                    ))
                })?;
            if certs.is_empty() {
                continue;
            }
            let mut roots = rustls::RootCertStore::empty();
            let (added, _) = roots.add_parsable_certificates(certs);
            if added > 0 {
                return Ok(roots);
            }
        }
        Err(InteropError::Tls(
            "no usable CA bundle found; set HODEI_BOARDS_GITHUB_CA to a PEM bundle file"
                .to_string(),
        ))
    }

    fn connect(&self) -> Result<Connection, InteropError> {
        let addresses: Vec<std::net::SocketAddr> = (self.base.host.as_str(), self.base.port)
            .to_socket_addrs()
            .map_err(|error| {
                InteropError::Transport(format!("cannot resolve {}: {error}", self.base.host))
            })?
            .collect();
        let address = addresses
            .first()
            .copied()
            .ok_or_else(|| InteropError::Transport(format!("cannot resolve {}", self.base.host)))?;
        let stream = TcpStream::connect_timeout(&address, REQUEST_TIMEOUT).map_err(|error| {
            InteropError::Transport(format!("cannot connect to {}: {error}", self.base.host))
        })?;
        stream
            .set_read_timeout(Some(REQUEST_TIMEOUT))
            .map_err(|error| {
                InteropError::Transport(format!("cannot set read timeout: {error}"))
            })?;
        stream
            .set_write_timeout(Some(REQUEST_TIMEOUT))
            .map_err(|error| {
                InteropError::Transport(format!("cannot set write timeout: {error}"))
            })?;
        if self.base.scheme == "http" {
            return Ok(Connection::Plain(stream));
        }
        let roots = self.load_roots()?;
        let config = crate::tls_config::client_config(roots)
            .map_err(|error| InteropError::Tls(format!("TLS configuration failed: {error}")))?;
        let server_name = rustls::pki_types::ServerName::try_from(self.base.host.clone())
            .map_err(|_| InteropError::Tls(format!("invalid server name {}", self.base.host)))?;
        let connection = rustls::ClientConnection::new(std::sync::Arc::new(config), server_name)
            .map_err(|error| InteropError::Tls(format!("TLS setup failed: {error}")))?;
        Ok(Connection::Tls(Box::new(rustls::StreamOwned::new(
            connection, stream,
        ))))
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), InteropError> {
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nhost: {}\r\naccept: application/vnd.github+json\r\nx-github-api-version: 2022-11-28\r\nuser-agent: hodei-boards-interop\r\nconnection: close\r\n",
            self.base.authority()
        );
        if let Some(token) = &self.token {
            raw.push_str(&format!("authorization: Bearer {token}\r\n"));
        }
        let body_bytes = body.map(|value| value.to_string());
        if let Some(bytes) = &body_bytes {
            raw.push_str(&format!(
                "content-type: application/json\r\ncontent-length: {}\r\n",
                bytes.len()
            ));
        }
        raw.push_str("\r\n");
        let mut connection = self.connect()?;
        connection
            .write_all(raw.as_bytes())
            .and_then(|()| match &body_bytes {
                Some(bytes) => connection.write_all(bytes.as_bytes()),
                None => Ok(()),
            })
            .map_err(|error| InteropError::Transport(format!("cannot send request: {error}")))?;
        let mut response = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = connection.read(&mut chunk).map_err(|error| {
                InteropError::Transport(format!("cannot read response: {error}"))
            })?;
            if read == 0 {
                break;
            }
            response.extend_from_slice(&chunk[..read]);
            if response.len() > MAX_RESPONSE_BYTES {
                return Err(InteropError::Transport(format!(
                    "response exceeds the {MAX_RESPONSE_BYTES}-byte limit"
                )));
            }
        }
        parse_response(&response, self.token.as_deref())
    }

    fn checked(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        what: &str,
    ) -> Result<Value, InteropError> {
        let (status, value) = self.request(method, path, body)?;
        if (200..300).contains(&status) {
            return Ok(value);
        }
        let remote_message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let excerpt = redact_excerpt(&remote_message, self.token.as_deref());
        let suffix = if excerpt.is_empty() {
            String::new()
        } else {
            format!(": {excerpt}")
        };
        Err(InteropError::Api {
            status,
            message: format!("{what}{suffix}"),
        })
    }

    /// Lists issues of the repository in `updated_at` ascending
    /// order, optionally since an inclusive cursor timestamp.
    /// Pull requests interleaved by the endpoint are skipped.
    ///
    /// # Errors
    /// Returns a typed API or transport error; nothing is
    /// published or imported partially from a failed page.
    pub fn list_issues(
        &self,
        repo: &str,
        since: Option<&str>,
    ) -> Result<Vec<RemoteIssue>, InteropError> {
        let mut issues = Vec::new();
        let mut page = 1_u32;
        loop {
            let mut path = format!(
                "{}/repos/{repo}/issues?state=all&sort=updated&direction=asc&per_page=100&page={page}",
                self.base.prefix
            );
            if let Some(cursor) = since {
                path.push_str(&format!("&since={}", percent_encode(cursor)));
            }
            let value = self.checked("GET", &path, None, "listing issues")?;
            let entries = value.as_array().ok_or_else(|| {
                InteropError::Transport("issue listing is not a JSON array".to_string())
            })?;
            let raw_count = entries.len();
            for entry in entries {
                if RemoteIssue::is_pull_request(entry) {
                    continue;
                }
                issues.push(RemoteIssue::from_api_value(entry).map_err(|message| {
                    InteropError::Api {
                        status: 200,
                        message: format!("listing issues: {message}"),
                    }
                })?);
            }
            if raw_count < 100 {
                return Ok(issues);
            }
            page += 1;
        }
    }

    /// Fetches one issue; a 404 answer is `Ok(None)` so planning
    /// can treat a remotely deleted linked issue as a conflict.
    ///
    /// # Errors
    /// Returns a typed error for any other failure status.
    pub fn get_issue(&self, repo: &str, number: u64) -> Result<Option<RemoteIssue>, InteropError> {
        let path = format!("{}/repos/{repo}/issues/{number}", self.base.prefix);
        match self.request("GET", &path, None) {
            Ok((200..=299, value)) => {
                let parsed =
                    RemoteIssue::from_api_value(&value).map_err(|message| InteropError::Api {
                        status: 200,
                        message: format!("reading issue {number}: {message}"),
                    })?;
                Ok(Some(parsed))
            }
            Ok((404, _)) => Ok(None),
            Ok((status, value)) => {
                let remote_message = value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                Err(InteropError::Api {
                    status,
                    message: format!(
                        "reading issue {number}: {}",
                        redact_excerpt(&remote_message, self.token.as_deref())
                    ),
                })
            }
            Err(error) => Err(error),
        }
    }

    /// Creates an issue with a mapped payload (title, body,
    /// labels only; the create endpoint has no state field).
    ///
    /// # Errors
    /// Returns a typed API error on remotes that refuse the write.
    pub fn create_issue(&self, repo: &str, payload: &Value) -> Result<RemoteIssue, InteropError> {
        let path = format!("{}/repos/{repo}/issues", self.base.prefix);
        let value = self.checked("POST", &path, Some(payload), "creating an issue")?;
        RemoteIssue::from_api_value(&value).map_err(|message| InteropError::Api {
            status: 201,
            message: format!("creating an issue: {message}"),
        })
    }

    /// Updates one issue with a mapped payload. Unmapped remote
    /// fields are never sent, so they survive the update.
    ///
    /// # Errors
    /// Returns a typed API error on remotes that refuse the write.
    pub fn update_issue(
        &self,
        repo: &str,
        number: u64,
        payload: &Value,
    ) -> Result<RemoteIssue, InteropError> {
        let path = format!("{}/repos/{repo}/issues/{number}", self.base.prefix);
        let value = self.checked(
            "PATCH",
            &path,
            Some(payload),
            &format!("updating issue {number}"),
        )?;
        RemoteIssue::from_api_value(&value).map_err(|message| InteropError::Api {
            status: 200,
            message: format!("updating issue {number}: {message}"),
        })
    }
}

struct SystemCa;

impl SystemCa {
    fn candidates() -> Vec<PathBuf> {
        [
            "/etc/ssl/certs/ca-certificates.crt",
            "/etc/pki/tls/certs/ca-bundle.crt",
            "/etc/ssl/cert.pem",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn parse_response(raw: &[u8], token: Option<&str>) -> Result<(u16, Value), InteropError> {
    let header_end = find_subsequence(raw, b"\r\n\r\n")
        .ok_or_else(|| InteropError::Transport("response has no header terminator".to_string()))?;
    let header_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let mut lines = header_text.lines();
    let status_line = lines.next().unwrap_or_default();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| InteropError::Transport("response status line is malformed".to_string()))?;
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let rest = &raw[header_end + 4..];
    let body: Vec<u8> = if header("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked(rest)?
    } else if let Some(length_text) = header("content-length") {
        let length: usize = length_text.parse().map_err(|_| {
            InteropError::Transport("response content-length is malformed".to_string())
        })?;
        rest.iter().take(length).copied().collect()
    } else {
        rest.to_vec()
    };
    if body.is_empty() {
        return Ok((status, Value::Null));
    }
    let text = String::from_utf8_lossy(&body).to_string();
    let value: Value = serde_json::from_str(&text).map_err(|error| {
        let excerpt = redact_excerpt(&text, token);
        InteropError::Transport(format!("response body is not JSON ({error}): {excerpt}"))
    })?;
    Ok((status, value))
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_chunked(raw: &[u8]) -> Result<Vec<u8>, InteropError> {
    let mut body = Vec::new();
    let mut rest = raw;
    loop {
        let line_end = find_subsequence(rest, b"\r\n")
            .ok_or_else(|| InteropError::Transport("chunked response is truncated".to_string()))?;
        let size_text = String::from_utf8_lossy(&rest[..line_end]).to_string();
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| {
            InteropError::Transport("chunked response has a malformed chunk size".to_string())
        })?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Ok(body);
        }
        if rest.len() < size + 2 {
            return Err(InteropError::Transport(
                "chunked response chunk is truncated".to_string(),
            ));
        }
        body.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

const TOKEN_ENV: &str = "HODEI_BOARDS_GITHUB_TOKEN";
const TOKEN_FILE_ENV: &str = "HODEI_BOARDS_GITHUB_TOKEN_FILE";
const FALLBACK_TOKEN_ENV: &str = "GITHUB_TOKEN";
const API_BASE_ENV: &str = "HODEI_BOARDS_GITHUB_API_URL";
const REPO_ENV: &str = "HODEI_BOARDS_GITHUB_REPO";
const CA_ENV: &str = "HODEI_BOARDS_GITHUB_CA";
const DEFAULT_API_BASE: &str = "https://api.github.com";

/// Resolves the credential from the environment only: first
/// `HODEI_BOARDS_GITHUB_TOKEN`, then the file named by
/// `HODEI_BOARDS_GITHUB_TOKEN_FILE` (a secret-store managed file),
/// then `GITHUB_TOKEN`. The value is trimmed and must carry no
/// whitespace or control characters, so it can never corrupt a
/// header; the error never echoes it.
///
/// # Errors
/// Returns `INTEROP_INVALID_INPUT` for an unreadable token file
/// or a malformed token value.
pub fn resolve_token() -> Result<Option<String>, InteropError> {
    if let Ok(value) = std::env::var(TOKEN_ENV) {
        if let Some(token) = validated_token(value)? {
            return Ok(Some(token));
        }
    }
    if let Ok(path) = std::env::var(TOKEN_FILE_ENV) {
        if !path.trim().is_empty() {
            let contents = std::fs::read_to_string(&path).map_err(|error| {
                invalid(format!(
                    "cannot read token file from {TOKEN_FILE_ENV}: {error}"
                ))
            })?;
            if let Some(token) = validated_token(contents)? {
                return Ok(Some(token));
            }
        }
    }
    if let Ok(value) = std::env::var(FALLBACK_TOKEN_ENV) {
        if let Some(token) = validated_token(value)? {
            return Ok(Some(token));
        }
    }
    Ok(None)
}

fn validated_token(raw: String) -> Result<Option<String>, InteropError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(invalid(
            "GitHub credential contains whitespace or control characters",
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn state_path(project: &ProjectContext) -> PathBuf {
    project.backlog_path.join(".interop").join("github.json")
}

fn load_state(project: &ProjectContext) -> Result<InteropState, InteropError> {
    let path = state_path(project);
    if !path.exists() {
        return Ok(InteropState::default());
    }
    let contents = std::fs::read_to_string(&path)
        .map_err(|error| InteropError::Store(format!("cannot read {}: {error}", path.display())))?;
    let state: InteropState = serde_json::from_str(&contents).map_err(|error| {
        InteropError::Store(format!(
            "interop state {} is not valid: {error}",
            path.display()
        ))
    })?;
    if state.schema_version != hodei_boards_core::interop_github::INTEROP_STATE_SCHEMA_VERSION {
        return Err(InteropError::Store(format!(
            "interop state {} declares unsupported schema version {}",
            path.display(),
            state.schema_version
        )));
    }
    Ok(state)
}

fn save_state(project: &ProjectContext, state: &InteropState) -> Result<(), InteropError> {
    let path = state_path(project);
    let parent = path.parent().expect("state path has a parent");
    std::fs::create_dir_all(parent).map_err(|error| {
        InteropError::Store(format!("cannot create {}: {error}", parent.display()))
    })?;
    let serialized = serde_json::to_string_pretty(state)
        .map_err(|error| InteropError::Store(format!("cannot encode interop state: {error}")))?;
    let temporary = parent.join("github.json.tmp");
    std::fs::write(&temporary, format!("{serialized}\n")).map_err(|error| {
        InteropError::Store(format!("cannot write {}: {error}", temporary.display()))
    })?;
    std::fs::rename(&temporary, &path).map_err(|error| {
        InteropError::Store(format!("cannot replace {}: {error}", path.display()))
    })?;
    Ok(())
}

fn snapshot_of(task: &Task) -> LocalSnapshot {
    LocalSnapshot {
        task_id: task.id.clone(),
        title: task.title.clone(),
        body: task.description.clone(),
        status: task.status.clone(),
        labels: task.labels.clone(),
        references: task.references.clone(),
    }
}

fn status_list(project: &ProjectContext) -> Vec<String> {
    if project.config.statuses.is_empty() {
        DEFAULT_STATUSES.iter().map(ToString::to_string).collect()
    } else {
        project.config.statuses.clone()
    }
}

fn canonical_issue_url(repo: &str, number: u64) -> String {
    format!("https://github.com/{repo}/issues/{number}")
}

fn issue_web_url(issue: &RemoteIssue, repo: &str) -> String {
    issue
        .html_url
        .clone()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| canonical_issue_url(repo, issue.number))
}

/// Issue number carried by one reference URL for one repository:
/// the numeric segment after `/{repo}/issues/`, which matches both
/// the canonical GitHub URL and a loopback test server URL.
fn issue_number_from_reference(reference: &str, repo: &str) -> Option<u64> {
    let needle = format!("/{repo}/issues/");
    let start = reference.find(&needle)? + needle.len();
    let digits: String = reference[start..]
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    let number: u64 = digits.parse().ok()?;
    (number > 0).then_some(number)
}

fn issue_number_from_references(references: &[String], repo: &str) -> Option<u64> {
    references
        .iter()
        .find_map(|reference| issue_number_from_reference(reference, repo))
}

fn find_task_by_reference<'a>(tasks: &'a [Task], repo: &str, number: u64) -> Option<&'a Task> {
    tasks.iter().find(|task| {
        task.references
            .iter()
            .any(|reference| issue_number_from_reference(reference, repo) == Some(number))
    })
}

fn upsert_link(
    state: &mut InteropState,
    repo: &str,
    issue: &RemoteIssue,
    task_id: &str,
    local_mapped: &MappedFields,
) {
    state.repo = repo.to_string();
    state.links.insert(
        InteropState::link_key(repo, issue.number),
        LinkRecord {
            repo: repo.to_string(),
            issue_number: issue.number,
            task_id: task_id.to_string(),
            base_remote_fingerprint: MappedFields::from_remote(issue).fingerprint(),
            base_local_fingerprint: local_mapped.fingerprint(),
            remote_updated_at: issue.updated_at.clone(),
            unmapped: issue.unmapped.clone(),
        },
    );
}

fn clear_pending_both(state: &mut InteropState, repo: &str, number: u64, task_id: &str) {
    state.clear_pending("import", repo, number, task_id);
    state.clear_pending("export", repo, number, task_id);
}

fn retain_candidate(
    state: &mut InteropState,
    direction: &str,
    repo: &str,
    issue_number: Option<u64>,
    task_id: Option<String>,
    code: &str,
    payload: Value,
) {
    state.retain_pending(PendingCandidate {
        direction: direction.to_string(),
        repo: repo.to_string(),
        issue_number,
        task_id,
        code: code.to_string(),
        payload,
    });
}

fn create_local_task(
    project: &ProjectContext,
    issue: &RemoteIssue,
    repo: &str,
    statuses: &[String],
) -> Result<String, InteropError> {
    let input = CreateTaskInput {
        title: issue.title.clone(),
        description: (!issue.body.is_empty()).then(|| issue.body.clone()),
        status: Some(issue_state_to_task_status(issue.state, statuses)),
        labels: issue.labels.clone(),
        references: vec![issue_web_url(issue, repo)],
        ..CreateTaskInput::default()
    };
    hodei_boards_backlog::mutate::create_task(project, input)
        .map(|mutated| mutated.task.id)
        .map_err(|error| {
            InteropError::Task(format!(
                "creating task for issue #{}: {error}",
                issue.number
            ))
        })
}

fn update_local_task(
    project: &ProjectContext,
    task: &LocalSnapshot,
    issue: &RemoteIssue,
    repo: &str,
    statuses: &[String],
) -> Result<(), InteropError> {
    let web_url = issue_web_url(issue, repo);
    let input = EditTaskInput {
        title: Some(issue.title.clone()),
        description: Some(issue.body.clone()),
        status: Some(issue_state_to_task_status(issue.state, statuses)),
        labels: Some(issue.labels.clone()),
        add_references: if task.references.contains(&web_url) {
            Vec::new()
        } else {
            vec![web_url]
        },
        ..EditTaskInput::default()
    };
    hodei_boards_backlog::mutate::edit_task(project, &task.task_id, input)
        .map(|_| ())
        .map_err(|error| {
            InteropError::Task(format!(
                "updating task {} from issue #{}: {error}",
                task.task_id, issue.number
            ))
        })
}

fn add_task_reference(
    project: &ProjectContext,
    task_id: &str,
    reference: String,
) -> Result<(), InteropError> {
    let input = EditTaskInput {
        add_references: vec![reference],
        ..EditTaskInput::default()
    };
    hodei_boards_backlog::mutate::edit_task(project, task_id, input)
        .map(|_| ())
        .map_err(|error| {
            InteropError::Task(format!("recording issue reference on {task_id}: {error}"))
        })
}

#[derive(Debug, Clone)]
struct ReportItem {
    action: String,
    issue_number: Option<u64>,
    task_id: Option<String>,
    detail: String,
    code: Option<String>,
}

impl From<&hodei_boards_core::interop_github::PlanItem> for ReportItem {
    fn from(item: &hodei_boards_core::interop_github::PlanItem) -> Self {
        Self {
            action: item.action.as_str().to_string(),
            issue_number: item.issue_number,
            task_id: item.task_id.clone(),
            detail: item.detail.clone(),
            code: (item.action == PlanAction::Conflict).then_some("INTEROP_CONFLICT".to_string()),
        }
    }
}

fn print_report(options: &Options, items: &[ReportItem], cursor: Option<&str>, applying: bool) {
    let mode = if applying {
        "apply"
    } else if options.apply {
        "apply --dry-run"
    } else {
        "preview"
    };
    if options.json {
        let rendered: Vec<Value> = items
            .iter()
            .map(|item| {
                json!({
                    "action": item.action,
                    "issueNumber": item.issue_number,
                    "taskId": item.task_id,
                    "detail": item.detail,
                    "code": item.code,
                })
            })
            .collect();
        println!(
            "{}",
            json!({
                "command": mode,
                "direction": options.direction.as_str(),
                "repo": options.repo,
                "dryRun": !applying,
                "cursor": cursor,
                "items": rendered,
            })
        );
        return;
    }
    println!(
        "interop github {} {} (repo {}): {} item(s)",
        options.direction.as_str(),
        mode,
        options.repo,
        items.len()
    );
    for item in items {
        let issue = item
            .issue_number
            .map_or_else(|| "-".to_string(), |number| format!("#{number}"));
        let task = item.task_id.as_deref().unwrap_or("-");
        let code = item.code.as_deref().unwrap_or("-");
        println!(
            "  {} issue={} task={} code={} -- {}",
            item.action, issue, task, code, item.detail
        );
    }
    if let Some(cursor) = cursor {
        println!("  cursor: {cursor}");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Import,
    Export,
}

impl Direction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Export => "export",
        }
    }
}

#[derive(Debug, Clone)]
struct Options {
    apply: bool,
    direction: Direction,
    repo: String,
    api_base_url: String,
    ca_bundle: Option<PathBuf>,
    project_dir: Option<PathBuf>,
    task_ids: Vec<String>,
    full: bool,
    dry_run: bool,
    json: bool,
}

const INTEROP_HELP: &str = "Usage: hodei-boards interop github preview|apply [options]\n\
\n\
Synchronize Boards tasks with GitHub Issues for one repository (HDB-377).\n\
Nothing is contacted until preview or apply runs against a project.\n\
\n\
Commands:\n\
  preview              Show the plan; writes nothing locally and only GETs remotely\n\
  apply                Apply the plan record by record; --dry-run makes it a preview\n\
\n\
Options:\n\
  --direction <import|export>  Pull issues into tasks (default) or push tasks to issues\n\
  --repo <owner/name>          Repository (or env HODEI_BOARDS_GITHUB_REPO)\n\
  --api-base-url <url>         API base (env HODEI_BOARDS_GITHUB_API_URL, default https://api.github.com)\n\
  --project <path>             Project directory (default: project at the current directory)\n\
  --task <id>                  Export only this task (repeatable); required to create an issue for an unlinked task\n\
  --full                       Import ignores the saved cursor and reads every issue\n\
  --dry-run                    On apply: behave exactly like preview\n\
  --json                       Machine-readable report\n\
  -h, --help                   Display this help\n\
\n\
Mapping: title, body Markdown, state/status and labels are mapped; every\n\
other field on either side is preserved untouched. Open maps to the first\n\
configured status, closed to the terminal one. Pull requests are skipped.\n\
Conflicts (both sides changed since the last sync) apply nothing for that\nrecord, retain the candidate in .interop/github.json and fail with\nINTEROP_CONFLICT. Export candidates are linked tasks, tasks referencing\nthe repository issues, and --task selections.\n\
\n\
Credential (env only, never written to the project): HODEI_BOARDS_GITHUB_TOKEN,\nor the file named by HODEI_BOARDS_GITHUB_TOKEN_FILE, or GITHUB_TOKEN.\n\
HTTPS trusts HODEI_BOARDS_GITHUB_CA or a system CA bundle.\n";

fn validate_repo(repo: &str) -> Result<(), InteropError> {
    let parts: Vec<&str> = repo.split('/').collect();
    let valid = parts.len() == 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character))
        });
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "repository '{repo}' is not an owner/name pair"
        )))
    }
}

fn option_value(
    args: &[String],
    index: &mut usize,
    inline: Option<&str>,
    option: &str,
) -> Result<String, InteropError> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(invalid(format!("option '{option}' argument missing")));
        }
        return Ok(value.to_string());
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| invalid(format!("option '{option}' argument missing")))
}

fn parse_options(args: &[String]) -> Result<Options, InteropError> {
    let apply = match args.first().map(String::as_str) {
        Some("preview") => false,
        Some("apply") => true,
        _ => {
            return Err(invalid(
                "first argument after 'interop github' must be 'preview' or 'apply'",
            ));
        }
    };
    let mut options = Options {
        apply,
        direction: Direction::Import,
        repo: std::env::var(REPO_ENV).unwrap_or_default(),
        api_base_url: std::env::var(API_BASE_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_API_BASE.to_string()),
        ca_bundle: std::env::var(CA_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from),
        project_dir: None,
        task_ids: Vec::new(),
        full: false,
        dry_run: false,
        json: false,
    };
    let mut index = 1_usize;
    while index < args.len() {
        let arg = args[index].clone();
        let (name, inline) = match arg.split_once('=') {
            Some((head, value)) if head.starts_with("--") => (head.to_string(), Some(value)),
            _ => (arg.clone(), None),
        };
        match name.as_str() {
            "--direction" => {
                let value = option_value(args, &mut index, inline, "--direction")?;
                options.direction = match value.as_str() {
                    "import" => Direction::Import,
                    "export" => Direction::Export,
                    _ => return Err(invalid("option '--direction' must be import or export")),
                };
            }
            "--repo" => options.repo = option_value(args, &mut index, inline, "--repo")?,
            "--api-base-url" => {
                options.api_base_url = option_value(args, &mut index, inline, "--api-base-url")?;
            }
            "--project" => {
                options.project_dir = Some(PathBuf::from(option_value(
                    args,
                    &mut index,
                    inline,
                    "--project",
                )?));
            }
            "--task" => options
                .task_ids
                .push(option_value(args, &mut index, inline, "--task")?),
            "--full" => options.full = true,
            "--dry-run" => options.dry_run = true,
            "--json" => options.json = true,
            other => return Err(invalid(format!("unexpected argument '{other}'"))),
        }
        index += 1;
    }
    validate_repo(&options.repo)?;
    Ok(options)
}

/// Runs the `interop` command. Returns the process exit code:
/// 0 when the batch was clean (preview always computes a plan
/// successfully), 1 on conflicts, API failures or other typed
/// errors, 2 on usage errors.
pub fn run_cli(args: &[String]) -> ExitCode {
    match run(args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error[{}]: {error}", error.code());
            if matches!(error, InteropError::InvalidInput(_)) {
                eprint!("\n{INTEROP_HELP}");
                ExitCode::from(2)
            } else {
                ExitCode::from(1)
            }
        }
    }
}

fn run(args: &[String]) -> Result<ExitCode, InteropError> {
    if args.first().map(String::as_str) != Some("github") {
        return Err(invalid("first argument must be 'github'"));
    }
    if args.len() == 1 || args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{INTEROP_HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    let options = parse_options(&args[1..])?;
    let project = match &options.project_dir {
        Some(dir) => ProjectContext::open(dir).map_err(|error| {
            invalid(format!("cannot open project at {}: {error}", dir.display()))
        })?,
        None => ProjectContext::open_runtime(None)
            .map_err(|error| invalid(format!("cannot open project here: {error}")))?,
    };
    let mut state = load_state(&project)?;
    if state.tracks_other_repo(&options.repo) {
        return Err(invalid(format!(
            "interop state in this project already tracks {}; refusing to mix repositories",
            state.repo
        )));
    }
    let token = resolve_token()?;
    let applying = options.apply && !options.dry_run;
    if applying && options.direction == Direction::Export && token.is_none() {
        return Err(InteropError::CredentialRequired(format!(
            "export apply writes to GitHub and requires a credential from {TOKEN_ENV}, \
             the file named by {TOKEN_FILE_ENV}, or {FALLBACK_TOKEN_ENV}; \
             no remote call was made"
        )));
    }
    let client = GitHubClient::new(&options.api_base_url, token, options.ca_bundle.clone())?;
    let statuses = status_list(&project);
    match options.direction {
        Direction::Import => {
            run_import(&project, &options, &client, &mut state, &statuses, applying)
        }
        Direction::Export => {
            run_export(&project, &options, &client, &mut state, &statuses, applying)
        }
    }
}

macro_rules! fail_item {
    ($state:expr, $project:expr, $options:expr, $items:expr, $error:expr, $direction:expr, $number:expr, $task_id:expr, $payload:expr) => {{
        let error = $error;
        retain_candidate(
            $state,
            $direction,
            &$options.repo,
            $number,
            $task_id.clone(),
            error.code(),
            $payload,
        );
        let _ = save_state($project, $state);
        $items.push(ReportItem {
            action: "failed".to_string(),
            issue_number: $number,
            task_id: $task_id,
            detail: error.to_string(),
            code: Some(error.code().to_string()),
        });
        print_report($options, &$items, None, true);
        return Err(error);
    }};
}

fn run_import(
    project: &ProjectContext,
    options: &Options,
    client: &GitHubClient,
    state: &mut InteropState,
    statuses: &[String],
    applying: bool,
) -> Result<ExitCode, InteropError> {
    let since = if options.full {
        None
    } else {
        state.cursor.as_deref()
    };
    let issues = client.list_issues(&options.repo, since)?;
    let active_tasks = hodei_boards_backlog::task::load_tasks(project)
        .map_err(|error| InteropError::Task(format!("loading tasks: {error}")))?;
    let new_cursor = issues
        .iter()
        .map(|issue| issue.updated_at.clone())
        .filter(|stamp| !stamp.is_empty())
        .max();
    let mut items: Vec<ReportItem> = Vec::new();
    let mut clean = true;
    for issue in &issues {
        let link = state.link_for_issue(&options.repo, issue.number).cloned();
        let matched: Option<&Task> = match &link {
            Some(record) => active_tasks.iter().find(|task| task.id == record.task_id),
            None => find_task_by_reference(&active_tasks, &options.repo, issue.number),
        };
        let snapshot = matched.map(snapshot_of);
        let planned = plan_import(issue, link.as_ref(), snapshot.as_ref(), statuses);
        if !applying {
            clean &= planned.action != PlanAction::Conflict;
            items.push(ReportItem::from(&planned));
            continue;
        }
        let remote_mapped = MappedFields::from_remote(issue);
        match planned.action {
            PlanAction::CreateLocal => {
                match create_local_task(project, issue, &options.repo, statuses) {
                    Ok(task_id) => {
                        let written = MappedFields::from_local(
                            &issue.title,
                            &issue.body,
                            &issue_state_to_task_status(issue.state, statuses),
                            &issue.labels,
                            statuses,
                        );
                        upsert_link(state, &options.repo, issue, &task_id, &written);
                        clear_pending_both(state, &options.repo, issue.number, &task_id);
                        save_state(project, state)?;
                        items.push(ReportItem {
                            action: PlanAction::CreateLocal.as_str().to_string(),
                            issue_number: Some(issue.number),
                            task_id: Some(task_id),
                            detail: planned.detail.clone(),
                            code: None,
                        });
                    }
                    Err(error) => {
                        fail_item!(
                            state,
                            project,
                            options,
                            items,
                            error,
                            "import",
                            Some(issue.number),
                            None,
                            remote_mapped.to_api_payload()
                        );
                    }
                }
            }
            PlanAction::UpdateLocal => {
                let Some(task_snapshot) = &snapshot else {
                    clean = false;
                    items.push(ReportItem::from(&planned));
                    continue;
                };
                match update_local_task(project, task_snapshot, issue, &options.repo, statuses) {
                    Ok(()) => {
                        let written = MappedFields::from_local(
                            &issue.title,
                            &issue.body,
                            &issue_state_to_task_status(issue.state, statuses),
                            &issue.labels,
                            statuses,
                        );
                        upsert_link(
                            state,
                            &options.repo,
                            issue,
                            &task_snapshot.task_id,
                            &written,
                        );
                        clear_pending_both(
                            state,
                            &options.repo,
                            issue.number,
                            &task_snapshot.task_id,
                        );
                        save_state(project, state)?;
                        items.push(ReportItem::from(&planned));
                    }
                    Err(error) => {
                        fail_item!(
                            state,
                            project,
                            options,
                            items,
                            error,
                            "import",
                            Some(issue.number),
                            Some(task_snapshot.task_id.clone()),
                            remote_mapped.to_api_payload()
                        );
                    }
                }
            }
            PlanAction::Converged => {
                if let Some(task_snapshot) = &snapshot {
                    upsert_link(
                        state,
                        &options.repo,
                        issue,
                        &task_snapshot.task_id,
                        &task_snapshot.mapped(statuses),
                    );
                    clear_pending_both(state, &options.repo, issue.number, &task_snapshot.task_id);
                    save_state(project, state)?;
                }
                items.push(ReportItem::from(&planned));
            }
            PlanAction::Skip => {
                if let Some(record) = state
                    .links
                    .get_mut(&InteropState::link_key(&options.repo, issue.number))
                {
                    record.unmapped = issue.unmapped.clone();
                    record.remote_updated_at.clone_from(&issue.updated_at);
                    save_state(project, state)?;
                }
                items.push(ReportItem::from(&planned));
            }
            PlanAction::Conflict => {
                clean = false;
                retain_candidate(
                    state,
                    "import",
                    &options.repo,
                    Some(issue.number),
                    planned.task_id.clone(),
                    "INTEROP_CONFLICT",
                    planned
                        .candidate
                        .clone()
                        .unwrap_or_else(|| remote_mapped.to_api_payload()),
                );
                save_state(project, state)?;
                items.push(ReportItem::from(&planned));
            }
            PlanAction::CreateRemote | PlanAction::UpdateRemote => {
                items.push(ReportItem::from(&planned));
            }
        }
    }
    if applying && clean {
        if let Some(cursor) = &new_cursor {
            state.cursor = Some(cursor.clone());
        }
        if state.repo.is_empty() {
            state.repo.clone_from(&options.repo);
        }
        save_state(project, state)?;
    }
    print_report(options, &items, new_cursor.as_deref(), applying);
    let had_problem = items
        .iter()
        .any(|item| matches!(item.code.as_deref(), Some("INTEROP_CONFLICT")));
    Ok(if applying && had_problem {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

fn same_title_body_labels(issue: &RemoteIssue, local: &MappedFields) -> bool {
    let remote = MappedFields::from_remote(issue);
    remote.title == local.title && remote.body == local.body && remote.labels == local.labels
}

/// Full mapped equality, state included. Secondary adoption by
/// content requires it: without a sync base, a candidate whose
/// state differs cannot tell which side moved, so adopting it
/// would record a divergent link.
fn same_mapped_fields(issue: &RemoteIssue, local: &MappedFields) -> bool {
    MappedFields::from_remote(issue) == *local
}

fn ensure_issue_reference(
    project: &ProjectContext,
    snapshot: &LocalSnapshot,
    issue: &RemoteIssue,
    repo: &str,
) -> Result<(), InteropError> {
    let web_url = issue_web_url(issue, repo);
    if snapshot.references.contains(&web_url) {
        return Ok(());
    }
    add_task_reference(project, &snapshot.task_id, web_url)
}

fn run_export(
    project: &ProjectContext,
    options: &Options,
    client: &GitHubClient,
    state: &mut InteropState,
    statuses: &[String],
    applying: bool,
) -> Result<ExitCode, InteropError> {
    let active_tasks = hodei_boards_backlog::task::load_tasks(project)
        .map_err(|error| InteropError::Task(format!("loading tasks: {error}")))?;
    for wanted in &options.task_ids {
        if !active_tasks.iter().any(|task| &task.id == wanted) {
            return Err(invalid(format!(
                "task '{wanted}' not found in this project"
            )));
        }
    }
    let candidates: Vec<LocalSnapshot> = active_tasks
        .iter()
        .map(snapshot_of)
        .filter(|snapshot| {
            state.link_for_task(&snapshot.task_id).is_some()
                || issue_number_from_references(&snapshot.references, &options.repo).is_some()
                || options.task_ids.contains(&snapshot.task_id)
        })
        .collect();
    let mut items: Vec<ReportItem> = Vec::new();
    let mut clean = true;
    for snapshot in &candidates {
        let local_mapped = snapshot.mapped(statuses);
        let link = state.link_for_task(&snapshot.task_id).cloned();
        let number = link
            .as_ref()
            .map(|record| record.issue_number)
            .or_else(|| issue_number_from_references(&snapshot.references, &options.repo));
        let issue = match number {
            Some(number) => match client.get_issue(&options.repo, number) {
                Ok(found) => found,
                Err(error) => {
                    if applying {
                        fail_item!(
                            state,
                            project,
                            options,
                            items,
                            error,
                            "export",
                            Some(number),
                            Some(snapshot.task_id.clone()),
                            local_mapped.to_api_payload()
                        );
                    }
                    return Err(error);
                }
            },
            None => None,
        };
        let planned = plan_export(snapshot, issue.as_ref(), link.as_ref(), statuses);
        if !applying {
            clean &= planned.action != PlanAction::Conflict;
            items.push(ReportItem::from(&planned));
            continue;
        }
        match planned.action {
            PlanAction::CreateRemote => {
                let all_issues = match client.list_issues(&options.repo, None) {
                    Ok(found) => found,
                    Err(error) => {
                        fail_item!(
                            state,
                            project,
                            options,
                            items,
                            error,
                            "export",
                            None,
                            Some(snapshot.task_id.clone()),
                            local_mapped.to_api_payload()
                        );
                    }
                };
                let adoptable: Vec<&RemoteIssue> = all_issues
                    .iter()
                    .filter(|candidate| {
                        !state.is_issue_linked(&options.repo, candidate.number)
                            && same_mapped_fields(candidate, &local_mapped)
                    })
                    .collect();
                if adoptable.len() == 1 {
                    let existing = adoptable[0];
                    upsert_link(
                        state,
                        &options.repo,
                        existing,
                        &snapshot.task_id,
                        &local_mapped,
                    );
                    save_state(project, state)?;
                    if let Err(error) =
                        ensure_issue_reference(project, snapshot, existing, &options.repo)
                    {
                        fail_item!(
                            state,
                            project,
                            options,
                            items,
                            error,
                            "export",
                            Some(existing.number),
                            Some(snapshot.task_id.clone()),
                            local_mapped.to_api_payload()
                        );
                    }
                    clear_pending_both(state, &options.repo, existing.number, &snapshot.task_id);
                    save_state(project, state)?;
                    items.push(ReportItem {
                        action: PlanAction::Converged.as_str().to_string(),
                        issue_number: Some(existing.number),
                        task_id: Some(snapshot.task_id.clone()),
                        detail: format!(
                            "adopted existing remote issue #{} with identical title, body, labels and state",
                            existing.number
                        ),
                        code: None,
                    });
                    continue;
                }
                if adoptable.is_empty() {
                    // Without a sync base nobody can tell which side
                    // moved, so an unlinked issue that matches on
                    // title, body and labels but not on state is a
                    // conflict, never an adoption and never a new
                    // remote issue: nothing is applied for this task.
                    let state_mismatches: Vec<&RemoteIssue> = all_issues
                        .iter()
                        .filter(|candidate| {
                            !state.is_issue_linked(&options.repo, candidate.number)
                                && same_title_body_labels(candidate, &local_mapped)
                                && candidate.state != local_mapped.state
                        })
                        .collect();
                    if let Some(existing) = state_mismatches.first() {
                        clean = false;
                        retain_candidate(
                            state,
                            "export",
                            &options.repo,
                            Some(existing.number),
                            Some(snapshot.task_id.clone()),
                            "INTEROP_CONFLICT",
                            local_mapped.to_api_payload(),
                        );
                        save_state(project, state)?;
                        items.push(ReportItem {
                            action: PlanAction::Conflict.as_str().to_string(),
                            issue_number: Some(existing.number),
                            task_id: Some(snapshot.task_id.clone()),
                            detail: format!(
                                "unlinked remote issue #{} matches title, body and labels but its state '{}' differs from the task state '{}'; not adopted without a sync base",
                                existing.number,
                                existing.state.as_str(),
                                local_mapped.state.as_str()
                            ),
                            code: Some("INTEROP_CONFLICT".to_string()),
                        });
                        continue;
                    }
                }
                let mut payload = local_mapped.to_api_payload();
                payload
                    .as_object_mut()
                    .expect("payload is an object")
                    .remove("state");
                let mut created = match client.create_issue(&options.repo, &payload) {
                    Ok(created) => created,
                    Err(error) => {
                        fail_item!(
                            state,
                            project,
                            options,
                            items,
                            error,
                            "export",
                            None,
                            Some(snapshot.task_id.clone()),
                            payload.clone()
                        );
                    }
                };
                if local_mapped.state == IssueState::Closed && created.state == IssueState::Open {
                    let close_payload = json!({"state": "closed"});
                    match client.update_issue(&options.repo, created.number, &close_payload) {
                        Ok(updated) => created = updated,
                        Err(error) => {
                            fail_item!(
                                state,
                                project,
                                options,
                                items,
                                error,
                                "export",
                                Some(created.number),
                                Some(snapshot.task_id.clone()),
                                local_mapped.to_api_payload()
                            );
                        }
                    }
                }
                upsert_link(
                    state,
                    &options.repo,
                    &created,
                    &snapshot.task_id,
                    &local_mapped,
                );
                save_state(project, state)?;
                if let Err(error) =
                    ensure_issue_reference(project, snapshot, &created, &options.repo)
                {
                    fail_item!(
                        state,
                        project,
                        options,
                        items,
                        error,
                        "export",
                        Some(created.number),
                        Some(snapshot.task_id.clone()),
                        local_mapped.to_api_payload()
                    );
                }
                clear_pending_both(state, &options.repo, created.number, &snapshot.task_id);
                save_state(project, state)?;
                items.push(ReportItem {
                    action: PlanAction::CreateRemote.as_str().to_string(),
                    issue_number: Some(created.number),
                    task_id: Some(snapshot.task_id.clone()),
                    detail: planned.detail.clone(),
                    code: None,
                });
            }
            PlanAction::UpdateRemote => {
                let Some(existing) = &issue else {
                    clean = false;
                    items.push(ReportItem::from(&planned));
                    continue;
                };
                let payload = local_mapped.to_api_payload();
                match client.update_issue(&options.repo, existing.number, &payload) {
                    Ok(updated) => {
                        upsert_link(
                            state,
                            &options.repo,
                            &updated,
                            &snapshot.task_id,
                            &local_mapped,
                        );
                        clear_pending_both(state, &options.repo, updated.number, &snapshot.task_id);
                        save_state(project, state)?;
                        items.push(ReportItem::from(&planned));
                    }
                    Err(error) => {
                        fail_item!(
                            state,
                            project,
                            options,
                            items,
                            error,
                            "export",
                            Some(existing.number),
                            Some(snapshot.task_id.clone()),
                            payload
                        );
                    }
                }
            }
            PlanAction::Converged => {
                if let Some(existing) = &issue {
                    upsert_link(
                        state,
                        &options.repo,
                        existing,
                        &snapshot.task_id,
                        &local_mapped,
                    );
                    clear_pending_both(state, &options.repo, existing.number, &snapshot.task_id);
                    save_state(project, state)?;
                    if let Err(error) =
                        ensure_issue_reference(project, snapshot, existing, &options.repo)
                    {
                        fail_item!(
                            state,
                            project,
                            options,
                            items,
                            error,
                            "export",
                            Some(existing.number),
                            Some(snapshot.task_id.clone()),
                            local_mapped.to_api_payload()
                        );
                    }
                }
                items.push(ReportItem::from(&planned));
            }
            PlanAction::Skip => {
                if let (Some(existing), Some(record)) = (&issue, link.as_ref()) {
                    if let Some(stored) = state
                        .links
                        .get_mut(&InteropState::link_key(&options.repo, record.issue_number))
                    {
                        stored.unmapped.clone_from(&existing.unmapped);
                        stored.remote_updated_at.clone_from(&existing.updated_at);
                        save_state(project, state)?;
                    }
                    if let Err(error) =
                        ensure_issue_reference(project, snapshot, existing, &options.repo)
                    {
                        fail_item!(
                            state,
                            project,
                            options,
                            items,
                            error,
                            "export",
                            Some(existing.number),
                            Some(snapshot.task_id.clone()),
                            local_mapped.to_api_payload()
                        );
                    }
                }
                items.push(ReportItem::from(&planned));
            }
            PlanAction::Conflict => {
                clean = false;
                retain_candidate(
                    state,
                    "export",
                    &options.repo,
                    planned.issue_number,
                    planned.task_id.clone(),
                    "INTEROP_CONFLICT",
                    planned
                        .candidate
                        .clone()
                        .unwrap_or_else(|| local_mapped.to_api_payload()),
                );
                save_state(project, state)?;
                items.push(ReportItem::from(&planned));
            }
            PlanAction::CreateLocal | PlanAction::UpdateLocal => {
                items.push(ReportItem::from(&planned));
            }
        }
    }
    print_report(options, &items, None, applying);
    let had_problem = items
        .iter()
        .any(|item| matches!(item.code.as_deref(), Some("INTEROP_CONFLICT")));
    Ok(if applying && (had_problem || !clean) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}
