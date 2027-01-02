//! Remote-CLI hosted entry point and authenticated remote client.
//!
//! The server-side entry (`run`) authenticates through the published
//! `PrincipalAuthenticator` port; a legacy client-supplied
//! `--account` flag is ignored because the tenant always comes from
//! the verified context.
//!
//! The client side (HDB-287) completes the authenticated transport
//! over the *existing* contract — the hosted router and the gated
//! browser API that `serve-team` already serves on one TLS
//! listener — instead of inventing a second protocol. A user
//! profile names a server, account, source and project; the
//! selected profile is shown on every command. Raw tokens are
//! never written to the profiles file or logged: the file carries
//! only the SHA-256 digest of the credential (the same digest-only
//! shape the server identity file uses), while the token itself
//! lives in the operating system's secret store
//! (`SystemCredentialStore`, service `hodei-boards`) or is read at
//! runtime from the environment variable the profile names.
//!
//! Fail closed (AC2): every remote operation first probes the
//! selected project on the selected server. No network, a refused
//! or expired credential, an incompatible protocol version, or a
//! missing credential is a typed [`RemoteError`] and exit 1 — the
//! client never opens, let alone writes, a local project as a
//! fallback.
//!
//! Registration and authority (HDB-387): profiles keep the remote
//! alias, the server, the account, the source and the project as
//! separate pieces of identity. Login first fetches the versioned
//! discovery document *without* presenting the credential — the
//! anonymous document enumerates no private space — then probes,
//! then, when the server offers discovery, confirms through an
//! authenticated discovery fetch that it serves exactly the
//! requested destination. A server without discovery (the
//! pre-discovery contract) keeps the explicit login probe.
//! Repointing an existing profile name at a different destination
//! requires explicit approval (`--allow-origin-change`); the
//! superseded profile and its credential are retained so
//! `restore-previous` can recover them. Only the selected profile
//! ever acts, so two configured remotes never enable double
//! writing through one source.

use std::fmt;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use hodei_authz::{Credentials, PrincipalAuthenticator};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::{CredentialError, CredentialStore, CREDENTIAL_SERVICE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{authenticate, InterfaceError, ScopeRequest, ScopeResolution};
use crate::registry::RegistryService;

/// One invocation received by the remote CLI surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteInvocation {
    /// Requested scope resolution.
    pub request: ScopeRequest,
    /// Client-supplied `--account` flag. Never used as identity.
    pub account_flag: Option<String>,
}

/// Authenticates the caller and executes one remote CLI invocation.
pub async fn run(
    authenticator: &dyn PrincipalAuthenticator,
    credentials: &Credentials,
    registry: &RegistryService,
    invocation: RemoteInvocation,
) -> Result<ScopeResolution, InterfaceError> {
    let _ignored_account_flag = &invocation.account_flag;
    let context = authenticate(authenticator, credentials).await?;
    invocation
        .request
        .execute(registry, &context)
        .map_err(InterfaceError::Scope)
}

/// Protocol version this client speaks. The server names its version
/// in the `x-hodei-boards-protocol` response header (HDB-287); a
/// server that sends none is the pre-header contract, read as
/// version 1, which is what the N/N-1 check exercises.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[1];

/// Hard cap on one server response (headers plus body). The hosted
/// and gated-browser contracts carry task JSON well below this; a
/// larger response is a hostile or broken server and fails typed
/// (`REMOTE_SERVER_ERROR`) instead of growing memory without bound
/// while the read timeout runs.
pub const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

/// Header carrying the protocol version in both directions.
pub const PROTOCOL_HEADER: &str = crate::team_server::PROTOCOL_HEADER;

/// Path of the versioned discovery document on the team server
/// (HDB-387). It answers without credentials and enumerates no
/// private space; authenticated, it names only the spaces the
/// caller is authorized for.
pub const DISCOVERY_PATH: &str = "/.well-known/hodei-boards";

/// Schema version of the discovery document this client reads.
pub const DISCOVERY_SCHEMA_VERSION: u32 = 1;

/// `kind` value of a hodei-boards discovery document.
pub const DISCOVERY_KIND: &str = "hodei-boards-discovery";

/// Environment variable holding a runtime-only token override for
/// store-backed profiles (never persisted, never logged).
pub const TOKEN_ENV_OVERRIDE: &str = "HODEI_BOARDS_REMOTE_TOKEN";

/// Environment variable naming the profiles file directly (tests
/// and scripted flows); otherwise the XDG config app directory.
pub const PROFILES_FILE_ENV: &str = "HODEI_BOARDS_REMOTE_PROFILES";

/// Typed remote failure. The `REMOTE_*` code is stable surface for
/// scripts; details never carry a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteError {
    /// No profile selected (or named) for this operation.
    NoProfile(String),
    /// The profile file is missing, malformed or unsafe to use.
    InvalidProfile(String),
    /// A CLI argument is malformed.
    InvalidInput(String),
    /// No credential is available from the named source.
    CredentialRequired(String),
    /// The system secret store refused or is unreachable.
    CredentialStoreUnavailable(String),
    /// The server could not be reached (no network, timeout).
    Network(String),
    /// TLS negotiation or certificate validation failed.
    Tls(String),
    /// The server refused the credential (401).
    Unauthenticated(String),
    /// The credential is valid but not allowed here (403).
    Forbidden(String),
    /// The named project/source/record does not exist (404).
    NotFound(String),
    /// The server reported a conflict (409).
    Conflict(String),
    /// The server reported the sync cursor expired (409
    /// `journal-cursor-expired`): the sequence fell out of the
    /// retained window. Typed apart from `Conflict` so callers can
    /// rebuild from a full snapshot instead of retrying blindly.
    JournalCursorExpired {
        /// First sequence the server still holds.
        earliest_available: u64,
    },
    /// Any other non-success server answer.
    ServerError(String),
    /// The server protocol version is not one this client speaks.
    IncompatibleProtocol(String),
    /// The server's discovery names a destination other than the
    /// one the profile requested (or none it may show): the
    /// requested remote is incompatible with this destination.
    DestinationMismatch(String),
}

impl RemoteError {
    /// Stable machine-readable code for this failure.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoProfile(_) => "REMOTE_NO_PROFILE",
            Self::InvalidProfile(_) => "REMOTE_INVALID_PROFILE",
            Self::InvalidInput(_) => "REMOTE_INVALID_INPUT",
            Self::CredentialRequired(_) => "REMOTE_CREDENTIAL_REQUIRED",
            Self::CredentialStoreUnavailable(_) => "REMOTE_CREDENTIAL_STORE_UNAVAILABLE",
            Self::Network(_) => "REMOTE_NETWORK",
            Self::Tls(_) => "REMOTE_TLS",
            Self::Unauthenticated(_) => "REMOTE_UNAUTHENTICATED",
            Self::Forbidden(_) => "REMOTE_FORBIDDEN",
            Self::NotFound(_) => "REMOTE_NOT_FOUND",
            Self::Conflict(_) => "REMOTE_CONFLICT",
            Self::JournalCursorExpired { .. } => "REMOTE_JOURNAL_CURSOR_EXPIRED",
            Self::ServerError(_) => "REMOTE_SERVER_ERROR",
            Self::IncompatibleProtocol(_) => "REMOTE_PROTOCOL_INCOMPATIBLE",
            Self::DestinationMismatch(_) => "REMOTE_DESTINATION_MISMATCH",
        }
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::JournalCursorExpired { earliest_available } = self {
            return write!(
                formatter,
                "{}: journal cursor expired (earliest available {earliest_available})",
                self.code()
            );
        }
        let detail = match self {
            Self::NoProfile(detail)
            | Self::InvalidProfile(detail)
            | Self::InvalidInput(detail)
            | Self::CredentialRequired(detail)
            | Self::CredentialStoreUnavailable(detail)
            | Self::Network(detail)
            | Self::Tls(detail)
            | Self::Unauthenticated(detail)
            | Self::Forbidden(detail)
            | Self::NotFound(detail)
            | Self::Conflict(detail)
            | Self::ServerError(detail)
            | Self::IncompatibleProtocol(detail)
            | Self::DestinationMismatch(detail) => detail,
            // Handled by the early return above; kept exhaustive.
            Self::JournalCursorExpired { .. } => "journal cursor expired",
        };
        write!(formatter, "{}: {detail}", self.code())
    }
}

impl std::error::Error for RemoteError {}

fn from_credential_error(error: CredentialError) -> RemoteError {
    match error {
        CredentialError::Unavailable(detail) | CredentialError::Invalid(detail) => {
            RemoteError::CredentialStoreUnavailable(detail)
        }
        CredentialError::NotFound { service, account } => RemoteError::CredentialRequired(format!(
            "no credential in the system secret store for service {service} account {account}"
        )),
    }
}

/// Where a profile's token comes from at runtime. Neither form is
/// ever written with the token itself: `store` names the system
/// secret store entry, `env` names the variable to read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum CredentialRef {
    /// Token lives in the system secret store.
    Store,
    /// Token is read from this environment variable at runtime.
    Env {
        /// Variable name (value is the secret; never persisted).
        var: String,
    },
}

impl CredentialRef {
    /// Short visible label for listings (carries no secret).
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Store => "store".to_string(),
            Self::Env { var } => format!("env:{var}"),
        }
    }

    /// Secret-store account name for a store-backed profile.
    fn store_account(profile_name: &str) -> String {
        format!("remote/{profile_name}")
    }
}

/// One user remote profile: server + account + source + project.
/// Only the token *digest* is held here (SHA-256 hex, the same
/// shape as the server identity file); the raw token is not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProfile {
    /// Local profile name (unique in the profiles file).
    pub name: String,
    /// Normalized server base URL (`https://host[:port]`).
    pub server: String,
    /// Owning account segment.
    pub account: String,
    /// Backlog source identifier segment.
    pub source: String,
    /// Project path segment on the server.
    pub project_id: String,
    /// Optional PEM CA bundle pinning the server certificate
    /// (loopback/self-signed servers); absent means system roots
    /// only — this build ships no bundled roots, so such a server
    /// fails closed with `REMOTE_TLS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<String>,
    /// Lowercase hex SHA-256 of the token presented at login. A
    /// fingerprint for visibility, never usable as a credential.
    pub token_digest: String,
    /// Runtime token source (see [`CredentialRef`]).
    pub credential: CredentialRef,
}

impl RemoteProfile {
    /// One-line visible selection summary (no secret material).
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "profile={} server={} account={} source={} project={} credential={} tokenDigest={}",
            self.name,
            self.server,
            self.account,
            self.source,
            self.project_id,
            self.credential.label(),
            self.token_digest
        )
    }

    fn validate(&self) -> Result<(), RemoteError> {
        validate_segment(&self.name, "profile name")?;
        parse_server(&self.server)?;
        validate_segment(&self.account, "account")?;
        validate_segment(&self.source, "source")?;
        validate_segment(&self.project_id, "project")?;
        if self.token_digest.len() != 64
            || !self
                .token_digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(RemoteError::InvalidProfile(format!(
                "profile {} token digest must be 64 lowercase hex characters",
                self.name
            )));
        }
        if let CredentialRef::Env { var } = &self.credential {
            if var.is_empty() || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(RemoteError::InvalidProfile(format!(
                    "profile {} names an invalid token environment variable",
                    self.name
                )));
            }
        }
        Ok(())
    }
}

/// On-disk profiles document: selection plus non-secret profiles.
///
/// `previous` keeps the last superseded profile (HDB-387) so an
/// approved repointing or token rotation under an existing name
/// never destroys the only copy of the profile it replaced:
/// `restore-previous` swaps it back. Files written before this
/// field existed load with `previous: None`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileFile {
    /// Currently selected profile name, when any.
    #[serde(default)]
    pub current: Option<String>,
    /// Configured profiles in insertion order.
    #[serde(default)]
    pub profiles: Vec<RemoteProfile>,
    /// The profile superseded by the last replacement under its
    /// name, when any replacement has happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<RemoteProfile>,
}

impl ProfileFile {
    /// Finds a profile by name.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&RemoteProfile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    /// The currently selected profile.
    #[must_use]
    pub fn selected(&self) -> Option<&RemoteProfile> {
        self.current.as_deref().and_then(|name| self.find(name))
    }

    fn validate(&self) -> Result<(), RemoteError> {
        let mut names = std::collections::BTreeSet::new();
        for profile in &self.profiles {
            profile.validate()?;
            if !names.insert(profile.name.clone()) {
                return Err(RemoteError::InvalidProfile(format!(
                    "duplicate profile name {}",
                    profile.name
                )));
            }
        }
        if let Some(current) = &self.current {
            if self.find(current).is_none() {
                return Err(RemoteError::InvalidProfile(format!(
                    "selected profile {current} is not configured"
                )));
            }
        }
        if let Some(previous) = &self.previous {
            previous.validate()?;
        }
        Ok(())
    }
}

/// Default profiles file location: the XDG config app directory
/// (`<config>/hodei/boards/remote-profiles.json`), unless
/// [`PROFILES_FILE_ENV`] names a file directly.
#[must_use]
pub fn profiles_file_path() -> Result<PathBuf, RemoteError> {
    if let Ok(path) = std::env::var(PROFILES_FILE_ENV) {
        if !path.trim().is_empty() {
            return Ok(PathBuf::from(path));
        }
    }
    let dirs = hodei_boards_backlog::app_dirs().map_err(|e| {
        RemoteError::InvalidProfile(format!("cannot resolve config directory: {e}"))
    })?;
    dirs.config_app_dir()
        .map(|dir| dir.join("remote-profiles.json"))
        .ok_or_else(|| RemoteError::InvalidProfile("no config directory is resolvable".to_string()))
}

/// Loads the profiles file. A missing file is an empty selection;
/// a malformed or credential-bearing file fails closed.
pub fn load_profiles(path: &Path) -> Result<ProfileFile, RemoteError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProfileFile::default());
        }
        Err(error) => {
            return Err(RemoteError::InvalidProfile(format!(
                "cannot read profiles file {}: {error}",
                path.display()
            )));
        }
    };
    reject_credential_keys(&text)?;
    let file: ProfileFile = serde_json::from_str(&text).map_err(|error| {
        RemoteError::InvalidProfile(format!(
            "profiles file {} is malformed: {error}",
            path.display()
        ))
    })?;
    file.validate()?;
    Ok(file)
}

fn reject_credential_keys(text: &str) -> Result<(), RemoteError> {
    const FORBIDDEN: &[&str] = &[
        "token",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "secret",
        "authorization",
        "bearer",
        "access_token",
    ];
    fn walk(value: &Value, forbidden: &[&str]) -> Result<(), RemoteError> {
        if let Value::Object(map) = value {
            for key in map.keys() {
                if forbidden.contains(&key.to_ascii_lowercase().as_str()) {
                    return Err(RemoteError::InvalidProfile(format!(
                        "credential key {key:?} must not be stored in the profiles file; \
                         credentials come from the system secret store or the environment"
                    )));
                }
                walk(&map[key], forbidden)?;
            }
        }
        if let Value::Array(items) = value {
            for item in items {
                walk(item, forbidden)?;
            }
        }
        Ok(())
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|_| RemoteError::InvalidProfile("profiles file is not valid JSON".to_string()))?;
    walk(&value, FORBIDDEN)
}

/// Saves the profiles file under owner-only permissions, via a
/// same-directory temporary file renamed into place.
pub fn save_profiles(path: &Path, file: &ProfileFile) -> Result<(), RemoteError> {
    file.validate()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            RemoteError::InvalidProfile(format!(
                "cannot create profiles directory {}: {e}",
                parent.display()
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let text = serde_json::to_string_pretty(file)
        .map_err(|e| RemoteError::InvalidProfile(format!("cannot serialize profiles: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    let write = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut handle = options.open(&tmp)?;
        handle.write_all(text.as_bytes())?;
        handle.write_all(b"\n")?;
        std::fs::rename(&tmp, path)
    })();
    write.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        RemoteError::InvalidProfile(format!(
            "cannot write profiles file {}: {e}",
            path.display()
        ))
    })
}

fn validate_segment(value: &str, what: &str) -> Result<(), RemoteError> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.len() > 128
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(RemoteError::InvalidProfile(format!(
            "{what} {value:?} must be a single safe segment"
        )));
    }
    Ok(())
}

/// A sync ref travels in a query value, so it must not carry
/// whitespace, controls or query separators that would rewrite
/// the request line. Slashes (for example `refs/heads/main`) are
/// part of the ref grammar and pass through unchanged.
fn validate_sync_ref(value: &str) -> Result<(), RemoteError> {
    if value.is_empty()
        || value.len() > 256
        || value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '&' | '#' | '%'))
    {
        return Err(RemoteError::InvalidInput(format!(
            "sync ref {value:?} is not a safe query value"
        )));
    }
    Ok(())
}

/// Parsed server base URL. Only `scheme://host[:port]` with no
/// userinfo, path, query or fragment is accepted; plain HTTP is
/// loopback-only because bearer tokens must not cross cleartext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerUrl {
    /// `https` or (loopback only) `http`.
    pub scheme: String,
    /// Host literal or DNS name as written.
    pub host: String,
    /// Effective port (explicit or the scheme default).
    pub port: u16,
    /// Authority for the `Host` header (`host:port` when explicit).
    pub authority: String,
}

impl ServerUrl {
    /// Normalized base URL without a trailing slash.
    #[must_use]
    pub fn base(&self) -> String {
        format!("{}://{}", self.scheme, self.authority)
    }
}

/// Parses and validates a server base URL.
pub fn parse_server(raw: &str) -> Result<ServerUrl, RemoteError> {
    let invalid =
        |why: &str| RemoteError::InvalidProfile(format!("server {raw:?} is invalid: {why}"));
    let (scheme, rest) = raw
        .split_once("://")
        .ok_or_else(|| invalid("expected scheme://host[:port]"))?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(invalid("scheme must be https (http is loopback-only)"));
    }
    if rest.is_empty()
        || rest.contains(['/', '?', '#', '@', '\\'])
        || rest.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid(
            "expected a bare authority without userinfo, path, query or fragment",
        ));
    }
    let (host, port) = parse_authority(rest).ok_or_else(|| invalid("malformed authority"))?;
    let loopback = is_loopback_host(&host);
    let default_port = if scheme == "https" { 443 } else { 80 };
    let port = port.unwrap_or(default_port);
    if port == 0 {
        return Err(invalid("port must not be zero"));
    }
    if scheme == "http" && !loopback {
        return Err(invalid("plain http is only allowed for loopback servers"));
    }
    let authority = if port == default_port && !rest.contains(':') {
        host.clone()
    } else if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    Ok(ServerUrl {
        scheme,
        host,
        port,
        authority,
    })
}

fn parse_authority(authority: &str) -> Option<(String, Option<u16>)> {
    if let Some(stripped) = authority.strip_prefix('[') {
        // IPv6 literal: [::1] or [::1]:port
        let (host, rest) = stripped.split_once(']')?;
        let port = if rest.is_empty() {
            None
        } else {
            Some(rest.strip_prefix(':')?.parse::<u16>().ok()?)
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        return Some((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            let port = port.parse::<u16>().ok()?;
            Some((validate_host(host)?, Some(port)))
        }
        _ => Some((validate_host(authority)?, None)),
    }
}

fn validate_host(host: &str) -> Option<String> {
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Some(host.to_string());
    }
    if host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
        && !host.starts_with(['-', '.'])
        && !host.ends_with(['-', '.'])
        && !host.contains("..")
    {
        return Some(host.to_ascii_lowercase());
    }
    None
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Negotiates the server protocol version against
/// [`SUPPORTED_PROTOCOL_VERSIONS`]. `None` is a pre-HDB-287 server
/// sending no header: the legacy contract, read as version 1.
pub fn negotiate_protocol(reported: Option<u32>) -> Result<u32, RemoteError> {
    match reported {
        None => Ok(SUPPORTED_PROTOCOL_VERSIONS[0]),
        Some(version) if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) => Ok(version),
        Some(version) => Err(RemoteError::IncompatibleProtocol(format!(
            "server speaks remote protocol {version}; this client speaks {}",
            SUPPORTED_PROTOCOL_VERSIONS
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ))),
    }
}

/// One space named by an authenticated discovery document: the
/// served account/project/source triple the caller may act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSpace {
    /// Owning account segment.
    pub account: String,
    /// Project path segment.
    pub project: String,
    /// Backlog source identifier segment.
    pub source: String,
}

/// Parsed versioned discovery document (HDB-387). The raw JSON
/// value is kept so callers can display the advertised API, sync
/// and MCP sections without this client modelling every field.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveryDocument {
    /// Discovery schema version of the document.
    pub schema_version: u32,
    /// Remote protocol version the server speaks.
    pub protocol_version: u32,
    /// Whether the fetch presented a credential the server
    /// accepted as an identity (not merely a token-shaped string).
    pub authenticated: bool,
    /// Spaces the server enumerated for this fetch. Always empty
    /// unless `authenticated` holds.
    pub spaces: Vec<DiscoveredSpace>,
    /// The document exactly as received.
    pub document: Value,
}

impl DiscoveryDocument {
    /// Whether this document names the exact destination triple.
    #[must_use]
    pub fn serves(&self, account: &str, project: &str, source: &str) -> bool {
        self.spaces.iter().any(|space| {
            space.account == account && space.project == project && space.source == source
        })
    }
}

/// What a discovery fetch found: a document, or a legacy server
/// that offers none (the pre-discovery contract, where the
/// explicit login probe remains the only negotiation).
#[derive(Debug, Clone, PartialEq)]
pub enum ServerDiscovery {
    /// The server answered a discovery document.
    Document(DiscoveryDocument),
    /// The server has no discovery document at this path.
    Legacy,
}

impl ServerDiscovery {
    /// The document, when the server offers one.
    #[must_use]
    pub fn document(&self) -> Option<&DiscoveryDocument> {
        match self {
            ServerDiscovery::Document(document) => Some(document),
            ServerDiscovery::Legacy => None,
        }
    }

    /// Whether the server offers no discovery document.
    #[must_use]
    pub fn is_legacy(&self) -> bool {
        self.document().is_none()
    }
}

/// Parses one discovery document body. Malformed documents,
/// unsupported schema/protocol versions and — critically — an
/// unauthenticated document that enumerates spaces are typed
/// errors: the client never trusts a space list presented
/// without an accepted identity.
fn parse_discovery_document(body: &[u8]) -> Result<DiscoveryDocument, RemoteError> {
    let malformed =
        |why: &str| RemoteError::ServerError(format!("malformed discovery document: {why}"));
    let value: Value = serde_json::from_slice(body).map_err(|_| malformed("not JSON"))?;
    let object = value
        .as_object()
        .ok_or_else(|| malformed("document is not an object"))?;
    if object.get("kind").and_then(Value::as_str) != Some(DISCOVERY_KIND) {
        return Err(malformed("unexpected kind"));
    }
    let schema_version = match object.get("schemaVersion").and_then(Value::as_u64) {
        Some(version) if version == u64::from(DISCOVERY_SCHEMA_VERSION) => DISCOVERY_SCHEMA_VERSION,
        Some(version) => {
            return Err(RemoteError::IncompatibleProtocol(format!(
                "server discovery schema {version}; this client speaks {DISCOVERY_SCHEMA_VERSION}"
            )));
        }
        None => return Err(malformed("missing schemaVersion")),
    };
    let reported_protocol = object
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| malformed("missing protocolVersion"))?;
    let protocol_version = u32::try_from(reported_protocol).map_err(|_| {
        RemoteError::IncompatibleProtocol(format!(
            "server speaks remote protocol {reported_protocol}; this client speaks {}",
            SUPPORTED_PROTOCOL_VERSIONS
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ))
    })?;
    negotiate_protocol(Some(protocol_version))?;
    let authenticated = object
        .get("authenticated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut spaces = Vec::new();
    if let Some(raw_spaces) = object.get("spaces") {
        let entries = raw_spaces
            .as_array()
            .ok_or_else(|| malformed("spaces is not an array"))?;
        for entry in entries {
            let segment = |key: &str| -> Result<String, RemoteError> {
                let text = entry
                    .get(key)
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed("space entry misses a segment"))?;
                validate_segment(text, key)
                    .map_err(|_| malformed("space entry segment is unsafe"))?;
                Ok(text.to_string())
            };
            spaces.push(DiscoveredSpace {
                account: segment("account")?,
                project: segment("project")?,
                source: segment("source")?,
            });
        }
    }
    if !authenticated && !spaces.is_empty() {
        return Err(RemoteError::ServerError(
            "unauthenticated discovery must not enumerate spaces".to_string(),
        ));
    }
    Ok(DiscoveryDocument {
        schema_version,
        protocol_version,
        authenticated,
        spaces,
        document: value,
    })
}

/// Fetches the discovery document of `server` (HDB-387), with or
/// without a credential.
///
/// Without `token`, no `Authorization` header is sent at all: the
/// anonymous document advertises protocol/API/sync/MCP versions
/// and enumerates no private space. With `token`, the credential
/// is presented exactly once, to this discovery path. A server
/// answering 404/401/403/405 is reported as
/// [`ServerDiscovery::Legacy`] so callers keep the explicit
/// login probe against pre-discovery servers; transport and TLS
/// failures propagate typed and never fall back silently.
pub async fn fetch_discovery(
    server: &str,
    ca_cert: Option<&str>,
    token: Option<&str>,
) -> Result<ServerDiscovery, RemoteError> {
    if let Some(token) = token {
        validate_token(token)?;
    }
    let url = parse_server(server)?;
    let client =
        RemoteClient::for_discovery(url, ca_cert.map(str::to_string), token.map(str::to_string));
    let response = client.request("GET", DISCOVERY_PATH, None).await?;
    match response.status {
        200 => {
            client.check_protocol(&response)?;
            Ok(ServerDiscovery::Document(parse_discovery_document(
                &response.body,
            )?))
        }
        404 | 401 | 403 | 405 => Ok(ServerDiscovery::Legacy),
        status => Err(RemoteError::ServerError(format!(
            "discovery failed with status {status}: {}",
            response.excerpt_redacting(client.token_str())
        ))),
    }
}

fn decode_chunked(body: &[u8]) -> Result<Vec<u8>, RemoteError> {
    let malformed =
        || RemoteError::ServerError("malformed chunked response from server".to_string());
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let Some(line_end) = rest.windows(2).position(|w| w == b"\r\n") else {
            return Err(malformed());
        };
        let size_text = String::from_utf8_lossy(&rest[..line_end]);
        let size = usize::from_str_radix(size_text.trim().split(';').next().unwrap_or(""), 16)
            .map_err(|_| malformed())?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        // Checked arithmetic: a hostile size such as
        // 0xffffffffffffffff must be a typed error, never an
        // overflow panic.
        let Some(chunk_end) = size.checked_add(2) else {
            return Err(malformed());
        };
        if rest.len() < chunk_end {
            return Err(RemoteError::ServerError(
                "truncated chunked response from server".to_string(),
            ));
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size..];
        if !rest.starts_with(b"\r\n") {
            return Err(malformed());
        }
        rest = &rest[2..];
    }
}

/// Replaces every occurrence of the resolved credential in
/// server-controlled text. A hostile server can echo the bearer
/// token back in an error body or a malformed header; errors are
/// printed to stderr and captured in logs, so the credential must
/// never reach them. Redaction runs on the full text before any
/// excerpt truncation, so no fragment of the token survives.
fn redact_token(text: &str, token: &str) -> String {
    if token.is_empty() {
        text.to_string()
    } else {
        text.replace(token, "[redacted]")
    }
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// One-line excerpt with the resolved credential redacted
    /// before truncation (see [`redact_token`]).
    fn excerpt_redacting(&self, token: &str) -> String {
        let text = String::from_utf8_lossy(&self.body);
        let redacted = redact_token(&text, token);
        let single_line = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
        single_line.chars().take(160).collect()
    }
}

enum Connection {
    Plain(tokio::net::TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>),
}

impl Connection {
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), RemoteError> {
        let result = match self {
            Self::Plain(stream) => stream.write_all(bytes).await,
            Self::Tls(stream) => stream.write_all(bytes).await,
        };
        result.map_err(|e| RemoteError::Network(format!("cannot send request: {e}")))
    }

    /// Reads the response to EOF under [`MAX_RESPONSE_BYTES`].
    async fn read_capped(&mut self) -> Result<Vec<u8>, RemoteError> {
        self.read_capped_limit(MAX_RESPONSE_BYTES).await
    }

    /// Capped read loop: at most `limit` bytes plus one chunk are
    /// ever held, whatever a hostile or broken server streams.
    async fn read_capped_limit(&mut self, limit: u64) -> Result<Vec<u8>, RemoteError> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = match self {
                Self::Plain(stream) => stream.read(&mut chunk).await,
                Self::Tls(stream) => stream.read(&mut chunk).await,
            };
            let count =
                read.map_err(|e| RemoteError::Network(format!("cannot read response: {e}")))?;
            if count == 0 {
                return Ok(buf);
            }
            buf.extend_from_slice(&chunk[..count]);
            if buf.len() as u64 > limit {
                return Err(RemoteError::ServerError(format!(
                    "response exceeds the {limit}-byte limit \
                     (possible hostile or broken server)"
                )));
            }
        }
    }
}

/// Reads the retained-window start from a sync-page 409 body
/// (`{"error":"journal-cursor-expired","earliestAvailable":N}`).
/// Any other shape is an ordinary conflict, never an expiry.
fn parse_journal_cursor_expired(body: &[u8]) -> Option<u64> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    if value.get("error").and_then(serde_json::Value::as_str) != Some("journal-cursor-expired") {
        return None;
    }
    value
        .get("earliestAvailable")
        .and_then(serde_json::Value::as_u64)
}

/// Authenticated client for one profile over the existing hosted
/// and gated-browser contract. The token is held only in memory
/// for the duration of one operation.
pub struct RemoteClient {
    profile: RemoteProfile,
    server: ServerUrl,
    /// Bearer token for authenticated operations; `None` only for
    /// the anonymous discovery fetch, which must never present a
    /// credential.
    token: Option<String>,
}

/// A token travels in the `Authorization` header, so whitespace
/// or control characters (notably CR/LF) would corrupt the request
/// or inject headers. Such a credential is refused before any
/// network use; the error never carries the token itself.
fn validate_token(token: &str) -> Result<(), RemoteError> {
    if token.trim().is_empty() {
        return Err(RemoteError::CredentialRequired(
            "token is empty".to_string(),
        ));
    }
    if token.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(RemoteError::InvalidInput(
            "token contains whitespace or control characters".to_string(),
        ));
    }
    Ok(())
}

impl RemoteClient {
    /// Builds a client for an explicit token (login probe path).
    pub fn with_token(profile: RemoteProfile, token: String) -> Result<Self, RemoteError> {
        validate_token(&token)?;
        let server = parse_server(&profile.server)?;
        Ok(Self {
            profile,
            server,
            token: Some(token),
        })
    }

    /// Builds the credential-less client used for the anonymous
    /// discovery fetch. The placeholder profile is never exposed:
    /// discovery returns only the parsed document, and no
    /// operation other than that GET runs through this client.
    fn for_discovery(server: ServerUrl, ca_cert: Option<String>, token: Option<String>) -> Self {
        let profile = RemoteProfile {
            name: "<discovery>".to_string(),
            server: server.base(),
            account: "-".to_string(),
            source: "-".to_string(),
            project_id: "-".to_string(),
            ca_cert,
            token_digest: "0".repeat(64),
            credential: CredentialRef::Store,
        };
        Self {
            profile,
            server,
            token,
        }
    }

    /// The presented token, or empty for an anonymous client (so
    /// redaction stays a no-op instead of a special case).
    fn token_str(&self) -> &str {
        self.token.as_deref().unwrap_or("")
    }

    /// The profile this client acts for (visible selection).
    #[must_use]
    pub fn profile(&self) -> &RemoteProfile {
        &self.profile
    }

    async fn connect(&self) -> Result<Connection, RemoteError> {
        let host = self.server.host.clone();
        let port = self.server.port;
        let stream = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect((host.as_str(), port)),
        )
        .await
        .map_err(|_| {
            RemoteError::Network(format!("timed out connecting to {}", self.server.base()))
        })?
        .map_err(|e| {
            RemoteError::Network(format!("cannot connect to {}: {e}", self.server.base()))
        })?;
        if self.server.scheme == "http" {
            return Ok(Connection::Plain(stream));
        }
        // TLS over the central provider (crate::tls_config,
        // HDB-356): no process-global provider is installed.
        // Roots come only from the profile's CA bundle; without
        // one the store is empty and validation fails closed as
        // REMOTE_TLS.
        let mut roots = rustls::RootCertStore::empty();
        if let Some(ca_cert) = &self.profile.ca_cert {
            let pem = std::fs::read(ca_cert)
                .map_err(|e| RemoteError::Tls(format!("cannot read CA bundle {ca_cert}: {e}")))?;
            let certs: Vec<_> = rustls_pemfile::certs(&mut std::io::Cursor::new(&pem))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| RemoteError::Tls(format!("CA bundle {ca_cert} is not PEM: {e}")))?;
            if certs.is_empty() {
                return Err(RemoteError::Tls(format!(
                    "CA bundle {ca_cert} holds no certificates"
                )));
            }
            let (added, _) = roots.add_parsable_certificates(certs);
            if added == 0 {
                return Err(RemoteError::Tls(format!(
                    "CA bundle {ca_cert} holds no usable certificates"
                )));
            }
        }
        let config = crate::tls_config::client_config(roots)
            .map_err(|e| RemoteError::Tls(format!("TLS configuration failed: {e}")))?;
        let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
        let server_name = rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|_| RemoteError::Tls(format!("invalid server name {host}")))?;
        let tls = tokio::time::timeout(
            Duration::from_secs(5),
            connector.connect(server_name, stream),
        )
        .await
        .map_err(|_| {
            RemoteError::Tls(format!(
                "TLS handshake timed out for {}",
                self.server.base()
            ))
        })?
        .map_err(|e| {
            RemoteError::Tls(format!(
                "TLS handshake failed for {}: {e}",
                self.server.base()
            ))
        })?;
        Ok(Connection::Tls(Box::new(tls)))
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, RemoteError> {
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nhost: {}\r\n",
            self.server.authority
        );
        if let Some(token) = &self.token {
            raw.push_str(&format!("authorization: Bearer {token}\r\n"));
        }
        raw.push_str(&format!(
            "{PROTOCOL_HEADER}: {}\r\nconnection: close\r\n",
            SUPPORTED_PROTOCOL_VERSIONS[0]
        ));
        if let Some(bytes) = body {
            raw.push_str(&format!(
                "content-type: application/json\r\ncontent-length: {}\r\n",
                bytes.len()
            ));
        }
        raw.push_str("\r\n");
        let mut conn = self.connect().await?;
        conn.write_all(raw.as_bytes()).await?;
        if let Some(bytes) = body {
            conn.write_all(bytes).await?;
        }
        let raw_response = tokio::time::timeout(Duration::from_secs(15), conn.read_capped())
            .await
            .map_err(|_| RemoteError::Network("timed out reading response".to_string()))??;
        parse_response(&raw_response)
    }

    fn check_protocol(&self, response: &HttpResponse) -> Result<(), RemoteError> {
        match response.header(PROTOCOL_HEADER) {
            // Pre-HDB-287 server: no header, legacy contract.
            None => negotiate_protocol(None).map(|_| ()),
            Some(raw) => {
                let reported: u32 = raw.trim().parse().map_err(|_| {
                    let safe = redact_token(raw, self.token_str());
                    RemoteError::IncompatibleProtocol(format!(
                        "server sent a malformed {PROTOCOL_HEADER} header {safe:?}"
                    ))
                })?;
                negotiate_protocol(Some(reported)).map(|_| ())
            }
        }
    }

    fn ensure_success(&self, response: &HttpResponse, what: &str) -> Result<(), RemoteError> {
        self.check_protocol(response)?;
        let excerpt = response.excerpt_redacting(self.token_str());
        let suffix = if excerpt.is_empty() {
            String::new()
        } else {
            format!(": {excerpt}")
        };
        match response.status {
            200..=299 => Ok(()),
            401 => Err(RemoteError::Unauthenticated(format!(
                "{what} refused: credential missing, invalid or expired{suffix}"
            ))),
            403 => Err(RemoteError::Forbidden(format!(
                "{what} refused: credential not authorized here{suffix}"
            ))),
            404 => Err(RemoteError::NotFound(format!(
                "{what} not found on {}{suffix}",
                self.server.base()
            ))),
            409 => Err(RemoteError::Conflict(format!("{what} conflict{suffix}"))),
            status => Err(RemoteError::ServerError(format!(
                "{what} failed with status {status}{suffix}"
            ))),
        }
    }

    /// Probes the selected project: authentication, authorization,
    /// protocol negotiation and reachability in one read. Every
    /// operation runs this first, so a write never starts against
    /// an unreachable, incompatible or unauthenticated server.
    pub async fn probe(&self) -> Result<(), RemoteError> {
        let path = format!(
            "/projects/{}/{}",
            self.profile.account, self.profile.project_id
        );
        let response = self.request("GET", &path, None).await?;
        self.ensure_success(&response, "project probe")
    }

    /// Creates a task through the gated browser API and returns
    /// the created record JSON (id and revision included).
    pub async fn create_task(
        &self,
        title: &str,
        description: Option<&str>,
    ) -> Result<Value, RemoteError> {
        self.probe().await?;
        let mut payload = json!({ "title": title });
        if let Some(description) = description {
            payload["description"] = json!(description);
        }
        let response = self
            .request("POST", "/api/tasks", Some(payload.to_string().as_bytes()))
            .await?;
        self.ensure_success(&response, "task create")?;
        serde_json::from_slice(&response.body).map_err(|e| {
            RemoteError::ServerError(format!("task create returned invalid JSON: {e}"))
        })
    }

    /// Re-reads one task through the gated browser API; the JSON
    /// carries the current `revision` of the stored record.
    pub async fn view_task(&self, id: &str) -> Result<Value, RemoteError> {
        validate_segment(id, "task id").map_err(|_| {
            RemoteError::InvalidInput(format!("task id {id:?} must be a single safe segment"))
        })?;
        self.probe().await?;
        let response = self
            .request("GET", &format!("/api/tasks/{id}"), None)
            .await?;
        self.ensure_success(&response, "task view")?;
        serde_json::from_slice(&response.body)
            .map_err(|e| RemoteError::ServerError(format!("task view returned invalid JSON: {e}")))
    }

    /// Downloads one native-sync page after `after_sequence` from
    /// the sync HTTP profile of the selected source and returns the
    /// raw JSON page. Unlike the task operations this runs no
    /// `probe` first: the sync routes authorize their own scope
    /// per request, and a probe would couple the profile to the
    /// hosted project route the sync router does not serve.
    pub async fn fetch_sync_page(
        &self,
        ref_name: &str,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Value, RemoteError> {
        validate_sync_ref(ref_name)?;
        let path = format!(
            "/sources/{}/{}/sync-page?ref={ref_name}&after={after_sequence}&limit={limit}",
            self.profile.account, self.profile.source
        );
        let response = self.request("GET", &path, None).await?;
        // A 409 journal-cursor-expired is not a generic conflict:
        // the caller must rebuild from a full snapshot, so surface
        // the retained-window start typed instead of flattened.
        if response.status == 409 {
            if let Some(earliest_available) = parse_journal_cursor_expired(&response.body) {
                return Err(RemoteError::JournalCursorExpired { earliest_available });
            }
        }
        self.ensure_success(&response, "sync page fetch")?;
        serde_json::from_slice(&response.body)
            .map_err(|e| RemoteError::ServerError(format!("sync page returned invalid JSON: {e}")))
    }

    /// Publishes one idempotent sync batch to the selected source
    /// and returns the raw JSON receipt. The payload shape is the
    /// sync profile's (`refName`, `idempotencyKey`, `writerId`,
    /// `confirmedCommit`, `events`); retrying the identical
    /// payload after a lost response is the recovery path and
    /// returns the original receipt.
    pub async fn publish_sync_batch(&self, payload: &Value) -> Result<Value, RemoteError> {
        let path = format!(
            "/sources/{}/{}/sync-push",
            self.profile.account, self.profile.source
        );
        let response = self
            .request("POST", &path, Some(payload.to_string().as_bytes()))
            .await?;
        self.ensure_success(&response, "sync batch publish")?;
        serde_json::from_slice(&response.body).map_err(|e| {
            RemoteError::ServerError(format!("sync publish returned invalid JSON: {e}"))
        })
    }

    /// Lists the visible tasks of the selected source through the
    /// hosted router.
    pub async fn list_tasks(&self) -> Result<Value, RemoteError> {
        self.probe().await?;
        let path = format!(
            "/sources/{}/{}/tasks",
            self.profile.account, self.profile.source
        );
        let response = self.request("GET", &path, None).await?;
        self.ensure_success(&response, "task list")?;
        serde_json::from_slice(&response.body)
            .map_err(|e| RemoteError::ServerError(format!("task list returned invalid JSON: {e}")))
    }
}

fn parse_response(raw: &[u8]) -> Result<HttpResponse, RemoteError> {
    // Split headers/body on the raw bytes. Lossy-text offsets do
    // not map back to raw offsets (invalid UTF-8 expands to
    // multi-byte replacement characters), so indexing the raw
    // buffer with a text offset could panic or slice wrongly.
    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(RemoteError::ServerError(
            "malformed HTTP response from server".to_string(),
        ));
    };
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or_default();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| RemoteError::ServerError("malformed HTTP status line".to_string()))?;
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let mut body = raw[header_end + 4..].to_vec();
    let chunked = headers.iter().any(|(name, value)| {
        name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
    });
    if chunked {
        body = decode_chunked(&body)?;
    }
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

/// Resolves the runtime token for a profile. Precedence: the
/// variable an `env` profile names; for a `store` profile the
/// [`TOKEN_ENV_OVERRIDE`] runtime override, then the system secret
/// store. Nothing is ever read from the profiles file.
pub fn resolve_token(
    store: &dyn CredentialStore,
    profile: &RemoteProfile,
) -> Result<String, RemoteError> {
    match &profile.credential {
        CredentialRef::Env { var } => std::env::var(var)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                RemoteError::CredentialRequired(format!(
                    "profile {} reads its token from environment variable {var}, which is unset or empty",
                    profile.name
                ))
            }),
        CredentialRef::Store => {
            if let Ok(value) = std::env::var(TOKEN_ENV_OVERRIDE) {
                if !value.trim().is_empty() {
                    return Ok(value);
                }
            }
            let account = CredentialRef::store_account(&profile.name);
            match store.get(CREDENTIAL_SERVICE, &account) {
                Ok(Some(token)) if !token.trim().is_empty() => Ok(token),
                Ok(_) => Err(RemoteError::CredentialRequired(format!(
                    "no credential in the system secret store for profile {} (service {CREDENTIAL_SERVICE} account {account}); log in again",
                    profile.name
                ))),
                Err(error) => Err(from_credential_error(error)),
            }
        }
    }
}

/// Picks the profile to act for: the explicitly named one, else
/// the current selection. Absence is typed, never a local default.
pub fn select_profile<'a>(
    file: &'a ProfileFile,
    named: Option<&str>,
) -> Result<&'a RemoteProfile, RemoteError> {
    match named {
        Some(name) => file.find(name).ok_or_else(|| {
            RemoteError::NoProfile(format!("profile {name} is not configured"))
        }),
        None => file.selected().ok_or_else(|| {
            RemoteError::NoProfile(
                "no remote profile selected; run 'hodei-boards remote login ...' or 'hodei-boards remote use <profile>'"
                    .to_string(),
            )
        }),
    }
}

/// Builds a client for the selected profile with its resolved
/// token. Fails closed before any network or local write when no
/// profile or credential is available.
pub fn resolve_client(
    store: &dyn CredentialStore,
    file: &ProfileFile,
    named: Option<&str>,
) -> Result<RemoteClient, RemoteError> {
    let profile = select_profile(file, named)?.clone();
    let token = resolve_token(store, &profile)?;
    RemoteClient::with_token(profile, token)
}

/// Secret-store backup account holding the credential of the
/// superseded profile under the same name (HDB-387), so
/// `restore-previous` can recover it after the main slot moved.
fn previous_store_account(profile_name: &str) -> String {
    format!("remote/{profile_name}#previous")
}

/// Whether two profiles name the same destination (server,
/// account, source, project). The profile name and token digest
/// deliberately do not participate: rotating a token under the
/// same destination is not an origin change.
fn same_destination(a: &RemoteProfile, b: &RemoteProfile) -> bool {
    a.server == b.server
        && a.account == b.account
        && a.source == b.source
        && a.project_id == b.project_id
}

/// Snapshot of the (main, backup) secret-store slots of a profile
/// name, taken before a replacement so a failed save can put both
/// slots back exactly as they were.
fn credential_snapshot(
    store: &dyn CredentialStore,
    profile_name: &str,
) -> Result<(Option<String>, Option<String>), RemoteError> {
    let main = store
        .get(
            CREDENTIAL_SERVICE,
            &CredentialRef::store_account(profile_name),
        )
        .map_err(from_credential_error)?;
    let backup = store
        .get(CREDENTIAL_SERVICE, &previous_store_account(profile_name))
        .map_err(from_credential_error)?;
    Ok((main, backup))
}

fn write_credential_slot(
    store: &dyn CredentialStore,
    account: &str,
    value: &Option<String>,
) -> Result<(), RemoteError> {
    match value {
        Some(token) => store
            .store(CREDENTIAL_SERVICE, account, "hodei-boards remote", token)
            .map_err(from_credential_error),
        None => store
            .forget(CREDENTIAL_SERVICE, account)
            .map_err(from_credential_error),
    }
}

/// Writes both slots, restoring `snapshot` (best effort) when
/// either write fails, so a failed replacement never leaves a
/// half-swapped credential behind.
fn apply_credential_slots(
    store: &dyn CredentialStore,
    profile_name: &str,
    main: &Option<String>,
    backup: &Option<String>,
    snapshot: Option<&(Option<String>, Option<String>)>,
) -> Result<(), RemoteError> {
    let attempt = (|| {
        write_credential_slot(store, &CredentialRef::store_account(profile_name), main)?;
        write_credential_slot(store, &previous_store_account(profile_name), backup)
    })();
    if attempt.is_err() {
        if let Some((main_before, backup_before)) = snapshot {
            let _ = write_credential_slot(
                store,
                &CredentialRef::store_account(profile_name),
                main_before,
            );
            let _ =
                write_credential_slot(store, &previous_store_account(profile_name), backup_before);
        }
    }
    attempt
}

/// Login request material (token supplied by the caller, held in
/// memory only until the secret-store write or the probe ends).
pub struct LoginRequest {
    /// Profile name to create or replace.
    pub name: String,
    /// Server base URL as supplied by the user.
    pub server: String,
    /// Owning account segment.
    pub account: String,
    /// Backlog source identifier segment.
    pub source: String,
    /// Project path segment on the server.
    pub project_id: String,
    /// Optional PEM CA bundle path.
    pub ca_cert: Option<String>,
    /// Runtime token source to persist (never the token itself).
    pub credential: CredentialRef,
    /// Raw token presented for the probe (and the secret-store
    /// write when the credential kind is `store`).
    pub token: String,
    /// Explicit approval to repoint this profile name at a
    /// different destination than the one it already names
    /// (HDB-387). Without it, an origin change is rejected before
    /// any credential is presented to the new server.
    pub allow_origin_change: bool,
}

/// Logs in: probes the server with the presented token first, and
/// only then persists anything. On any failure (unreachable,
/// unauthenticated, incompatible, secret store unavailable) the
/// profiles file is left untouched and no local project is opened.
pub async fn login(
    store: &dyn CredentialStore,
    path: &Path,
    request: LoginRequest,
) -> Result<RemoteProfile, RemoteError> {
    if request.token.trim().is_empty() {
        return Err(RemoteError::CredentialRequired(
            "login token is empty".to_string(),
        ));
    }
    let server = parse_server(&request.server)?;
    let profile = RemoteProfile {
        name: request.name.clone(),
        server: server.base(),
        account: request.account.clone(),
        source: request.source.clone(),
        project_id: request.project_id.clone(),
        ca_cert: request.ca_cert.clone(),
        token_digest: sha256_hex(request.token.as_bytes()),
        credential: request.credential.clone(),
    };
    profile.validate()?;
    // Load the existing profiles before probing or storing, so a
    // malformed profiles file fails without orphaning a stored
    // credential that no profile references.
    let mut file = load_profiles(path)?;
    let replaced = file.find(&profile.name).cloned();
    // Origin-change guard (HDB-387): repointing an existing name
    // at a different destination needs explicit approval. The
    // rejection happens before any credential is presented to the
    // new server, and the valid profile it would have replaced
    // stays exactly as it was.
    if let Some(existing) = &replaced {
        if !same_destination(existing, &profile) && !request.allow_origin_change {
            return Err(RemoteError::InvalidProfile(format!(
                "profile {} already points at {} (account {} source {} project {}); \
                 repointing it to {} requires explicit approval (--allow-origin-change)",
                existing.name,
                existing.server,
                existing.account,
                existing.source,
                existing.project_id,
                profile.server,
            )));
        }
    }
    // Discovery first, without the credential: an incompatible
    // protocol or schema is refused before the token is sent
    // anywhere. A legacy server without discovery falls through
    // to the explicit probe below.
    let discovery = fetch_discovery(&profile.server, profile.ca_cert.as_deref(), None).await?;
    let client = RemoteClient::with_token(profile.clone(), request.token.clone())?;
    client.probe().await?;
    if discovery.document().is_some() {
        // The server offers discovery, so its authenticated
        // answer must name this exact destination as a space the
        // caller is authorized for; anything else means the
        // requested destination is incompatible with the valid
        // profile it would replace, and nothing is persisted.
        match fetch_discovery(
            &profile.server,
            profile.ca_cert.as_deref(),
            Some(&request.token),
        )
        .await?
        {
            ServerDiscovery::Document(document) => {
                if !document.authenticated {
                    return Err(RemoteError::Unauthenticated(
                        "server discovery did not authenticate the presented credential"
                            .to_string(),
                    ));
                }
                if !document.serves(&profile.account, &profile.project_id, &profile.source) {
                    return Err(RemoteError::DestinationMismatch(format!(
                        "server does not serve account {} project {} source {}; \
                         refusing to replace the stored profile with an incompatible destination",
                        profile.account, profile.project_id, profile.source,
                    )));
                }
            }
            ServerDiscovery::Legacy => {
                return Err(RemoteError::ServerError(
                    "server discovery disappeared between requests".to_string(),
                ));
            }
        }
    }

    // Persist credentials with the superseded profile recoverable:
    // when the replaced profile was store-backed, its token moves
    // to the backup slot before the main slot is overwritten or
    // cleared, and both slots roll back if the file save fails.
    let replaced_previous = replaced.filter(|old| old != &profile);
    let new_is_store = matches!(profile.credential, CredentialRef::Store);
    let mut snapshot: Option<(Option<String>, Option<String>)> = None;
    let mut stored = false;
    if let Some(old) = &replaced_previous {
        if matches!(old.credential, CredentialRef::Store) {
            let snap = credential_snapshot(store, &profile.name)?;
            let main_after = if new_is_store {
                Some(request.token.clone())
            } else {
                None
            };
            apply_credential_slots(
                store,
                &profile.name,
                &main_after,
                &snap.0.clone(),
                Some(&snap),
            )?;
            snapshot = Some(snap);
            stored = new_is_store;
        }
    }
    if snapshot.is_none() && new_is_store {
        let account = CredentialRef::store_account(&profile.name);
        let label = format!("hodei-boards remote {}", profile.name);
        store
            .store(CREDENTIAL_SERVICE, &account, &label, &request.token)
            .map_err(from_credential_error)?;
        stored = true;
    }
    if replaced_previous.is_some() {
        file.previous = replaced_previous.clone();
    }
    file.profiles.retain(|p| p.name != profile.name);
    file.profiles.push(profile.clone());
    file.current = Some(profile.name.clone());
    if let Err(error) = save_profiles(path, &file) {
        if let Some((main_before, backup_before)) = &snapshot {
            let _ = apply_credential_slots(store, &profile.name, main_before, backup_before, None);
        } else if stored {
            let account = CredentialRef::store_account(&profile.name);
            let _ = store.forget(CREDENTIAL_SERVICE, &account);
        }
        return Err(error);
    }
    Ok(profile)
}

/// Recovers the profile superseded by the last replacement under
/// its name (HDB-387): the previous profile becomes current
/// again, its credential is swapped back from the backup slot
/// when it was store-backed, and the displaced profile becomes
/// the new `previous`, so restoring is itself reversible.
///
/// Fails closed before touching anything when there is nothing
/// to restore or when a store-backed predecessor has no
/// credential left to restore (the caller then logs in again).
/// Only the selected profile ever acts, before and after the
/// swap: recovering one remote never enables the other.
pub fn restore_previous_profile(
    store: &dyn CredentialStore,
    path: &Path,
) -> Result<RemoteProfile, RemoteError> {
    let mut file = load_profiles(path)?;
    let previous = file.previous.clone().ok_or_else(|| {
        RemoteError::InvalidProfile("no previous remote profile to restore".to_string())
    })?;
    let displaced = file.find(&previous.name).cloned();
    let previous_is_store = matches!(previous.credential, CredentialRef::Store);
    let displaced_is_store = matches!(
        displaced.as_ref().map(|profile| &profile.credential),
        Some(CredentialRef::Store)
    );
    let snapshot = if previous_is_store || displaced_is_store {
        Some(credential_snapshot(store, &previous.name)?)
    } else {
        None
    };
    if previous_is_store {
        let (main_before, backup_before) = snapshot.clone().unwrap_or_default();
        let restored_token = backup_before.or_else(|| {
            if displaced_is_store {
                main_before.clone()
            } else {
                None
            }
        });
        let Some(restored_token) = restored_token else {
            return Err(RemoteError::CredentialRequired(format!(
                "previous profile {} was store-backed but no credential remains to restore it; log in again",
                previous.name
            )));
        };
        // The displaced profile's token (when store-backed) takes
        // the backup slot; the restored token takes the main slot.
        let backup_after = if displaced_is_store {
            main_before
        } else {
            None
        };
        apply_credential_slots(
            store,
            &previous.name,
            &Some(restored_token),
            &backup_after,
            snapshot.as_ref(),
        )?;
    } else if displaced_is_store {
        if let Some((main_before, _)) = &snapshot {
            apply_credential_slots(store, &previous.name, &None, main_before, snapshot.as_ref())?;
        }
    }
    match file.profiles.iter_mut().find(|p| p.name == previous.name) {
        Some(slot) => *slot = previous.clone(),
        None => file.profiles.push(previous.clone()),
    }
    file.current = Some(previous.name.clone());
    file.previous = displaced;
    if let Err(error) = save_profiles(path, &file) {
        if let Some((main_before, backup_before)) = &snapshot {
            let _ = apply_credential_slots(store, &previous.name, main_before, backup_before, None);
        }
        return Err(error);
    }
    Ok(previous)
}

/// Closes the session for the named (or selected) profile: forgets
/// the stored credential when the profile is store-backed and
/// clears the selection when it pointed at this profile. A secret
/// store refusal is still fail-closed — the selection is cleared
/// and persisted before the typed error is returned.
pub fn logout(
    store: &dyn CredentialStore,
    path: &Path,
    named: Option<&str>,
) -> Result<RemoteProfile, RemoteError> {
    let mut file = load_profiles(path)?;
    let profile = select_profile(&file, named)?.clone();
    let mut store_error: Option<RemoteError> = None;
    if matches!(profile.credential, CredentialRef::Store) {
        let account = CredentialRef::store_account(&profile.name);
        if let Err(error) = store.forget(CREDENTIAL_SERVICE, &account) {
            store_error = Some(from_credential_error(error));
        }
    }
    if file.current.as_deref() == Some(profile.name.as_str()) {
        file.current = None;
        save_profiles(path, &file)?;
    }
    match store_error {
        Some(error) => Err(error),
        None => Ok(profile),
    }
}

/// Switches the visible selection to a configured profile.
pub fn use_profile(path: &Path, name: &str) -> Result<RemoteProfile, RemoteError> {
    let mut file = load_profiles(path)?;
    let profile = file
        .find(name)
        .cloned()
        .ok_or_else(|| RemoteError::NoProfile(format!("profile {name} is not configured")))?;
    file.current = Some(name.to_string());
    save_profiles(path, &file)?;
    Ok(profile)
}

/// Help text for the `remote` command group.
pub const REMOTE_HELP: &str = "Usage: hodei-boards remote <command> [options]\n\n\
Authenticated remote CLI over the existing team-server contract (HDB-287):\n\
user profiles select a server, account, source and project; the selection\n\
is printed by every command. Tokens are never stored in the profiles file:\n\
a profile is backed either by the system secret store or by an environment\n\
variable it names. Without a network connection, with an expired credential,\n\
or with no profile selected, commands fail with a typed REMOTE_* error and\n\
never write to a local project.\n\n\
Commands:\n  \
login --profile <name> --server <url> --account <a> --source <s> --project <p>\n  \
      [--ca-cert <pem>] [--allow-origin-change] (--token-env <VAR> [--store-token] | --token-stdin)\n  \
      Discover first (without presenting the token), then probe; persist\n  \
      only on success. --token-env without --store-token keeps the token\n  \
      in that variable only. --token-stdin stores the token read from\n  \
      stdin in the system secret store. Repointing an existing profile\n  \
      name at a different server/account/source/project requires\n  \
      --allow-origin-change; the superseded profile stays recoverable.\n  \
use <profile>          Select the current profile\n  \
current                Show the current selection\n  \
profiles               List configured profiles (digests only, no tokens)\n  \
discover --server <url> [--ca-cert <pem>] [--json]\n  \
discover --profile <n> [--json]\n  \
      Show the versioned discovery document. Without a profile it is\n  \
      fetched anonymously and enumerates no private space; with one,\n  \
      only the spaces that identity is authorized for appear. A legacy\n  \
      server without discovery is reported as such.\n  \
restore-previous       Recover the profile superseded by the last replacement\n  \
logout [--profile <n>] Forget the stored credential and clear the selection\n  \
task create --title <t> [--description <d>] [--profile <n>] [--json]\n  \
task view <id> [--profile <n>] [--json]   Re-read a task, revision included\n  \
task list [--profile <n>] [--json]        List visible tasks of the source\n  \
Personal remotes and copies without Git (separate registry; run\n  \
'hodei-boards remote add --help' for the full personal help):\n  \
add <name> <url>      Register a named personal remote (no secrets stored)\n  \
list                  List personal remotes\n  \
clone <remote>/<space> Create or resume a local copy; preview catalogue associations\n  \
status|fetch|pull|push|sync <remote>  Offline status, paged fetch, merge pull,\n  \
                        receipt-only push and chained sync (also as top-level\n  \
                        clone/fetch/pull/push verbs); exit 2 on invalid input\n  \
or explicit offline, exit 1 on operational failures\n\n\
Options:\n  \
--server <url>         https://host[:port] (http only for loopback)\n  \
--ca-cert <pem>        PEM CA bundle pinning the server certificate\n  \
--allow-origin-change  Approve repointing this profile name at a new destination\n  \
--token-env <VAR>      Read the login token from environment variable VAR\n  \
--store-token          Also store the token in the system secret store\n  \
--token-stdin          Read the login token from stdin and store it\n  \
--profile <name>       Act for this profile instead of the current selection\n  \
--json                 Print the server JSON document\n  \
-h, --help             Display this help\n\n\
Environment:\n  \
HODEI_BOARDS_REMOTE_PROFILES  Profiles file path (default: XDG config dir)\n  \
HODEI_BOARDS_REMOTE_TOKEN     Runtime token override for store profiles\n";

struct ArgCursor<'a> {
    args: &'a [String],
    index: usize,
}

impl<'a> ArgCursor<'a> {
    fn new(args: &'a [String]) -> Self {
        Self { args, index: 0 }
    }

    fn next(&mut self) -> Option<&'a str> {
        let value = self.args.get(self.index)?;
        self.index += 1;
        Some(value.as_str())
    }

    fn value(&mut self, flag: &str) -> Result<String, RemoteError> {
        self.next()
            .map(str::to_string)
            .ok_or_else(|| RemoteError::InvalidInput(format!("option '{flag}' requires a value")))
    }
}

fn fail(error: RemoteError) -> ExitCode {
    eprintln!("error: {error}");
    ExitCode::FAILURE
}

fn runtime_block<F: std::future::Future>(future: F) -> Result<F::Output, RemoteError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| RemoteError::Network(format!("cannot start the runtime: {e}")))?;
    Ok(runtime.block_on(future))
}

/// Runs the `remote` command group. Every failure is a typed
/// `REMOTE_*` error on stderr with exit 1; there is no local
/// fallback path in this module.
pub fn run_cli(args: &[String]) -> ExitCode {
    // Personal remotes (HDB-365) share the `remote` noun but have
    // their own registry, commands and typed exit codes; they
    // never touch the team profiles file handled below.
    if matches!(
        args.first().map(String::as_str),
        Some("add" | "list" | "clone" | "status" | "fetch" | "pull" | "push" | "sync")
    ) {
        return crate::interfaces::personal_remotes::run(args);
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") || args.is_empty() {
        print!("{REMOTE_HELP}");
        return ExitCode::SUCCESS;
    }
    match run_cli_inner(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(error),
    }
}

fn run_cli_inner(args: &[String]) -> Result<(), RemoteError> {
    let store = hodei_boards_backlog::SystemCredentialStore;
    let path = profiles_file_path()?;
    match args[0].as_str() {
        "login" => cmd_login(&store, &path, &args[1..]),
        "use" => {
            let name = args.get(1).ok_or_else(|| {
                RemoteError::InvalidInput("use requires a profile name".to_string())
            })?;
            let profile = use_profile(&path, name)?;
            println!("current {}", profile.summary());
            Ok(())
        }
        "current" => {
            let file = load_profiles(&path)?;
            let profile = select_profile(&file, None)?;
            println!("current {}", profile.summary());
            Ok(())
        }
        "profiles" => {
            let file = load_profiles(&path)?;
            if file.profiles.is_empty() {
                println!("no remote profiles configured");
            }
            for profile in &file.profiles {
                let marker = if file.current.as_deref() == Some(profile.name.as_str()) {
                    " current=true"
                } else {
                    " current=false"
                };
                println!("{}{marker}", profile.summary());
            }
            if let Some(previous) = &file.previous {
                println!("previous {}", previous.summary());
            }
            Ok(())
        }
        "logout" => {
            let mut named: Option<String> = None;
            let mut cursor = ArgCursor::new(&args[1..]);
            while let Some(flag) = cursor.next() {
                match flag {
                    "--profile" => named = Some(cursor.value(flag)?),
                    other => {
                        return Err(RemoteError::InvalidInput(format!(
                            "unknown option '{other}' for remote logout"
                        )));
                    }
                }
            }
            let profile = logout(&store, &path, named.as_deref())?;
            println!(
                "logged out profile={} server={}",
                profile.name, profile.server
            );
            Ok(())
        }
        "discover" => cmd_discover(&store, &path, &args[1..]),
        "restore-previous" => {
            let profile = restore_previous_profile(&store, &path)?;
            println!("restored {}", profile.summary());
            Ok(())
        }
        "task" => cmd_task(&store, &path, &args[1..]),
        other => Err(RemoteError::InvalidInput(format!(
            "unknown remote command '{other}' (see 'hodei-boards remote --help')"
        ))),
    }
}

fn cmd_login(store: &dyn CredentialStore, path: &Path, args: &[String]) -> Result<(), RemoteError> {
    let mut name: Option<String> = None;
    let mut server: Option<String> = None;
    let mut account: Option<String> = None;
    let mut source: Option<String> = None;
    let mut project: Option<String> = None;
    let mut ca_cert: Option<String> = None;
    let mut token_env: Option<String> = None;
    let mut token_stdin = false;
    let mut store_token = false;
    let mut allow_origin_change = false;
    let mut cursor = ArgCursor::new(args);
    while let Some(flag) = cursor.next() {
        match flag {
            "--profile" => name = Some(cursor.value(flag)?),
            "--server" => server = Some(cursor.value(flag)?),
            "--account" => account = Some(cursor.value(flag)?),
            "--source" => source = Some(cursor.value(flag)?),
            "--project" => project = Some(cursor.value(flag)?),
            "--ca-cert" => ca_cert = Some(cursor.value(flag)?),
            "--token-env" => token_env = Some(cursor.value(flag)?),
            "--token-stdin" => token_stdin = true,
            "--store-token" => store_token = true,
            "--allow-origin-change" => allow_origin_change = true,
            other => {
                return Err(RemoteError::InvalidInput(format!(
                    "unknown option '{other}' for remote login"
                )));
            }
        }
    }
    let name = match name {
        Some(value) => value,
        None => {
            return Err(RemoteError::InvalidInput(
                "--profile is required".to_string(),
            ))
        }
    };
    let server = match server {
        Some(value) => value,
        None => {
            return Err(RemoteError::InvalidInput(
                "--server is required".to_string(),
            ))
        }
    };
    let account = match account {
        Some(value) => value,
        None => {
            return Err(RemoteError::InvalidInput(
                "--account is required".to_string(),
            ))
        }
    };
    let source = match source {
        Some(value) => value,
        None => {
            return Err(RemoteError::InvalidInput(
                "--source is required".to_string(),
            ))
        }
    };
    let project = match project {
        Some(value) => value,
        None => {
            return Err(RemoteError::InvalidInput(
                "--project is required".to_string(),
            ))
        }
    };
    let (credential, token) = if token_stdin {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| RemoteError::InvalidInput(format!("cannot read token from stdin: {e}")))?;
        let token = text.trim_end_matches(['\n', '\r']).to_string();
        (CredentialRef::Store, token)
    } else if let Some(var) = &token_env {
        let token = std::env::var(var).map_err(|_| {
            RemoteError::CredentialRequired(format!(
                "environment variable {var} named by --token-env is not set"
            ))
        })?;
        let credential = if store_token {
            CredentialRef::Store
        } else {
            CredentialRef::Env { var: var.clone() }
        };
        (credential, token)
    } else {
        return Err(RemoteError::InvalidInput(
            "remote login requires --token-env <VAR> or --token-stdin".to_string(),
        ));
    };
    let profile = runtime_block(login(
        store,
        path,
        LoginRequest {
            name,
            server,
            account,
            source,
            project_id: project,
            ca_cert,
            credential,
            token,
            allow_origin_change,
        },
    ))??;
    println!("logged in {}", profile.summary());
    Ok(())
}

fn cmd_discover(
    store: &dyn CredentialStore,
    path: &Path,
    args: &[String],
) -> Result<(), RemoteError> {
    let mut server: Option<String> = None;
    let mut ca_cert: Option<String> = None;
    let mut named: Option<String> = None;
    let mut json = false;
    let mut cursor = ArgCursor::new(args);
    while let Some(flag) = cursor.next() {
        match flag {
            "--server" => server = Some(cursor.value(flag)?),
            "--ca-cert" => ca_cert = Some(cursor.value(flag)?),
            "--profile" => named = Some(cursor.value(flag)?),
            "--json" => json = true,
            other => {
                return Err(RemoteError::InvalidInput(format!(
                    "unknown option '{other}' for remote discover"
                )));
            }
        }
    }
    let (server, ca_cert, token) = if let Some(name) = &named {
        let file = load_profiles(path)?;
        let profile = select_profile(&file, Some(name))?.clone();
        let token = resolve_token(store, &profile)?;
        (profile.server.clone(), profile.ca_cert.clone(), Some(token))
    } else {
        let server = server.ok_or_else(|| {
            RemoteError::InvalidInput(
                "remote discover requires --server <url> or --profile <n>".to_string(),
            )
        })?;
        (server, ca_cert, None)
    };
    let outcome = runtime_block(fetch_discovery(
        &server,
        ca_cert.as_deref(),
        token.as_deref(),
    ))??;
    match outcome {
        ServerDiscovery::Document(document) => {
            if json {
                println!("{}", document.document);
            } else {
                println!(
                    "discovery schema={} protocol={} authenticated={}",
                    document.schema_version, document.protocol_version, document.authenticated
                );
                if document.spaces.is_empty() {
                    println!("spaces none");
                }
                for space in &document.spaces {
                    println!(
                        "space account={} project={} source={}",
                        space.account, space.project, space.source
                    );
                }
            }
            Ok(())
        }
        ServerDiscovery::Legacy => {
            if json {
                println!(
                    "{}",
                    json!({
                        "kind": DISCOVERY_KIND,
                        "legacy": true,
                        "spaces": [],
                    })
                );
            } else {
                println!(
                    "legacy server: no discovery document; explicit remote login probe applies"
                );
            }
            Ok(())
        }
    }
}

fn cmd_task(store: &dyn CredentialStore, path: &Path, args: &[String]) -> Result<(), RemoteError> {
    let Some(op) = args.first().map(String::as_str) else {
        return Err(RemoteError::InvalidInput(
            "remote task requires one of create, view or list".to_string(),
        ));
    };
    let file = load_profiles(path)?;
    let mut named: Option<String> = None;
    let mut json = false;
    let mut title: Option<String> = None;
    let mut description: Option<String> = None;
    let mut id: Option<String> = None;
    let mut cursor = ArgCursor::new(&args[1..]);
    while let Some(flag) = cursor.next() {
        match flag {
            "--profile" => named = Some(cursor.value(flag)?),
            "--json" => json = true,
            "--title" => title = Some(cursor.value(flag)?),
            "--description" => description = Some(cursor.value(flag)?),
            other if !other.starts_with('-') && id.is_none() && op == "view" => {
                id = Some(other.to_string());
            }
            other => {
                return Err(RemoteError::InvalidInput(format!(
                    "unknown option '{other}' for remote task {op}"
                )));
            }
        }
    }
    let client = resolve_client(store, &file, named.as_deref())?;
    let profile = client.profile().clone();
    println!(
        "remote profile={} server={} account={} source={} project={}",
        profile.name, profile.server, profile.account, profile.source, profile.project_id
    );
    match op {
        "create" => {
            let title = title.ok_or_else(|| {
                RemoteError::InvalidInput("--title is required for remote task create".to_string())
            })?;
            let created = runtime_block(client.create_task(&title, description.as_deref()))??;
            if json {
                println!("{created}");
            } else {
                println!(
                    "created id={} revision={}",
                    created.get("id").and_then(Value::as_str).unwrap_or("?"),
                    created
                        .get("revision")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                );
            }
            Ok(())
        }
        "view" => {
            let id = id.ok_or_else(|| {
                RemoteError::InvalidInput("remote task view requires a task id".to_string())
            })?;
            let viewed = runtime_block(client.view_task(&id))??;
            if json {
                println!("{viewed}");
            } else {
                println!(
                    "id={} title={} status={} revision={}",
                    viewed.get("id").and_then(Value::as_str).unwrap_or("?"),
                    viewed.get("title").and_then(Value::as_str).unwrap_or("?"),
                    viewed.get("status").and_then(Value::as_str).unwrap_or("?"),
                    viewed
                        .get("revision")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                );
            }
            Ok(())
        }
        "list" => {
            let tasks = runtime_block(client.list_tasks())??;
            if json {
                println!("{tasks}");
            } else if let Some(items) = tasks.as_array() {
                for item in items {
                    println!(
                        "id={} title={} status={}",
                        item.get("id").and_then(Value::as_str).unwrap_or("?"),
                        item.get("title").and_then(Value::as_str).unwrap_or("?"),
                        item.get("status").and_then(Value::as_str).unwrap_or("?")
                    );
                }
            } else {
                println!("{tasks}");
            }
            Ok(())
        }
        other => Err(RemoteError::InvalidInput(format!(
            "unknown remote task operation '{other}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct MemoryStore {
        entries: Mutex<HashMap<(String, String), String>>,
    }

    impl CredentialStore for MemoryStore {
        fn get(&self, service: &str, account: &str) -> Result<Option<String>, CredentialError> {
            Ok(self
                .entries
                .lock()
                .expect("store lock")
                .get(&(service.to_string(), account.to_string()))
                .cloned())
        }

        fn store(
            &self,
            service: &str,
            account: &str,
            _label: &str,
            secret: &str,
        ) -> Result<(), CredentialError> {
            self.entries.lock().expect("store lock").insert(
                (service.to_string(), account.to_string()),
                secret.to_string(),
            );
            Ok(())
        }

        fn forget(&self, service: &str, account: &str) -> Result<(), CredentialError> {
            self.entries
                .lock()
                .expect("store lock")
                .remove(&(service.to_string(), account.to_string()));
            Ok(())
        }
    }

    fn sample_profile() -> RemoteProfile {
        RemoteProfile {
            name: "team-a".to_string(),
            server: "https://127.0.0.1:6420".to_string(),
            account: "acme".to_string(),
            source: "src-main".to_string(),
            project_id: "proj-main".to_string(),
            ca_cert: None,
            token_digest: sha256_hex(b"synthetic-token"),
            credential: CredentialRef::Store,
        }
    }

    #[test]
    fn negotiation_accepts_current_and_legacy_absent_header_only() {
        assert_eq!(negotiate_protocol(Some(1)).expect("current"), 1);
        // N-1: a pre-HDB-287 server sends no header; the legacy
        // contract is version 1.
        assert_eq!(negotiate_protocol(None).expect("legacy"), 1);
        for unsupported in [0, 2, 99] {
            let error = negotiate_protocol(Some(unsupported)).expect_err("unsupported");
            assert_eq!(error.code(), "REMOTE_PROTOCOL_INCOMPATIBLE");
            assert!(matches!(error, RemoteError::IncompatibleProtocol(_)));
        }
    }

    #[test]
    fn server_url_rules_fail_closed() {
        let https = parse_server("https://boards.example:8443").expect("https");
        assert_eq!(https.port, 8443);
        assert_eq!(https.authority, "boards.example:8443");
        let loopback = parse_server("http://127.0.0.1:6420").expect("loopback http");
        assert_eq!(loopback.port, 6420);
        for raw in [
            "http://boards.example:8080",
            "https://user@boards.example",
            "https://boards.example/path",
            "https://boards.example?x=1",
            "ftp://boards.example",
            "boards.example",
            "https://",
            "https://boards.example:0",
        ] {
            let error = parse_server(raw).expect_err(raw);
            assert_eq!(error.code(), "REMOTE_INVALID_PROFILE", "{raw}");
        }
    }

    #[test]
    fn profiles_file_round_trips_without_any_token() {
        let dir = std::env::temp_dir().join(format!(
            "hdb287-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let path = dir.join("remote-profiles.json");
        let mut file = ProfileFile {
            current: Some("team-a".to_string()),
            profiles: vec![sample_profile()],
            previous: None,
        };
        save_profiles(&path, &file).expect("save");
        let text = std::fs::read_to_string(&path).expect("read back");
        assert!(!text.contains("synthetic-token"), "no raw token: {text}");
        assert!(text.contains(&sha256_hex(b"synthetic-token")));
        let loaded = load_profiles(&path).expect("load");
        assert_eq!(loaded, file);
        assert_eq!(loaded.selected().expect("selected").name, "team-a");

        // A credential-bearing file is refused whole.
        let bad = path.with_extension("bad.json");
        std::fs::write(
            &bad,
            r#"{"current":null,"profiles":[{"name":"x","server":"https://127.0.0.1","account":"acme","source":"s","project_id":"p","token_digest":"0000000000000000000000000000000000000000000000000000000000000000","credential":{"kind":"store"},"token":"leak"}]}"#,
        )
        .expect("write bad");
        let error = load_profiles(&bad).expect_err("credential key must fail closed");
        assert_eq!(error.code(), "REMOTE_INVALID_PROFILE");
        assert!(error.to_string().contains("must not be stored"));

        // Selection changes persist and missing selection is typed.
        file.current = None;
        save_profiles(&path, &file).expect("save unselected");
        let loaded = load_profiles(&path).expect("load unselected");
        let error = select_profile(&loaded, None).expect_err("no selection");
        assert_eq!(error.code(), "REMOTE_NO_PROFILE");
        assert_eq!(
            select_profile(&loaded, Some("team-a")).expect("named").name,
            "team-a"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_backed_token_resolution_uses_memory_store() {
        let store = MemoryStore::default();
        let profile = sample_profile();
        let missing = resolve_token(&store, &profile).expect_err("absent credential");
        assert_eq!(missing.code(), "REMOTE_CREDENTIAL_REQUIRED");
        store
            .store(
                CREDENTIAL_SERVICE,
                &CredentialRef::store_account(&profile.name),
                "label",
                "synthetic-token",
            )
            .expect("store");
        // The runtime env override must not leak into the store
        // path when unset; with no override set the store answers.
        if std::env::var(TOKEN_ENV_OVERRIDE).is_err() {
            assert_eq!(
                resolve_token(&store, &profile).expect("stored token"),
                "synthetic-token"
            );
        }
        store
            .forget(
                CREDENTIAL_SERVICE,
                &CredentialRef::store_account(&profile.name),
            )
            .expect("forget");
        let gone = resolve_token(&store, &profile).expect_err("forgotten credential");
        assert_eq!(gone.code(), "REMOTE_CREDENTIAL_REQUIRED");
        assert!(
            !gone.to_string().contains("synthetic-token"),
            "errors never carry the token"
        );
    }

    #[test]
    fn chunked_and_plain_responses_parse() {
        let chunked: &[u8] =
            b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\nx-hodei-boards-protocol: 1\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        let parsed = parse_response(chunked).expect("chunked");
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.header("x-hodei-boards-protocol"), Some("1"));
        assert_eq!(String::from_utf8_lossy(&parsed.body), "Wikipedia");
        let plain: &[u8] = b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 12\r\n\r\nunauthorized";
        let parsed = parse_response(plain).expect("plain");
        assert_eq!(parsed.status, 401);
        assert_eq!(parsed.excerpt_redacting(""), "unauthorized");
        assert!(parse_response(b"garbage").is_err());
    }

    #[test]
    fn malformed_or_future_protocol_header_fails_closed() {
        let client = RemoteClient::with_token(sample_profile(), "synthetic-token".to_string())
            .expect("client");
        for raw in ["banana", "99"] {
            let response = HttpResponse {
                status: 200,
                headers: vec![(PROTOCOL_HEADER.to_string(), raw.to_string())],
                body: b"{}".to_vec(),
            };
            let error = client
                .ensure_success(&response, "probe")
                .expect_err("unsupported protocol must fail closed");
            assert_eq!(error.code(), "REMOTE_PROTOCOL_INCOMPATIBLE", "{raw}");
        }
        // Absent header is the legacy N-1 contract and passes.
        let legacy = HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: b"{}".to_vec(),
        };
        client.ensure_success(&legacy, "probe").expect("legacy N-1");
        // A token that could inject headers is refused up front.
        // (Matched instead of expect_err: RemoteClient holds the
        // raw token and must never gain a Debug impl.)
        let injected = match RemoteClient::with_token(
            sample_profile(),
            "synthetic-token\r\nx-injected: 1".to_string(),
        ) {
            Ok(_) => panic!("CRLF token must be refused"),
            Err(error) => error,
        };
        assert_eq!(injected.code(), "REMOTE_INVALID_INPUT");
    }

    #[tokio::test]
    async fn capped_read_rejects_oversized_response_and_accepts_within_limit() {
        async fn pair(payload: &'static [u8]) -> Connection {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind pair listener");
            let addr = listener.local_addr().expect("pair addr");
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let _ = stream.write_all(payload).await;
            });
            let stream = tokio::net::TcpStream::connect(addr)
                .await
                .expect("connect pair");
            Connection::Plain(stream)
        }

        // Over the (test) limit: typed refusal, never an unbounded read.
        let mut oversized = pair(&[b'x'; 64]).await;
        let error = oversized
            .read_capped_limit(16)
            .await
            .expect_err("oversized response must fail closed");
        assert_eq!(error.code(), "REMOTE_SERVER_ERROR");
        assert!(error.to_string().contains("exceeds"), "{error}");

        // Exactly at the limit still reads to EOF.
        let mut within = pair(&[b'y'; 16]).await;
        let body = within
            .read_capped_limit(16)
            .await
            .expect("within-limit response");
        assert_eq!(body, vec![b'y'; 16]);
    }

    #[test]
    fn hostile_chunked_size_and_invalid_utf8_headers_are_typed_not_panics() {
        // Chunk size 0xffffffffffffffff: checked arithmetic must
        // turn this into a typed error, never an overflow panic.
        let extreme: &[u8] = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\nffffffffffffffff\r\nxxxx\r\n0\r\n\r\n";
        let error = match parse_response(extreme) {
            Ok(_) => panic!("extreme chunk size must fail"),
            Err(error) => error,
        };
        assert_eq!(error.code(), "REMOTE_SERVER_ERROR");
        assert!(error.to_string().contains("malformed"), "{error}");

        // Declared chunk longer than the body: truncated, typed.
        let truncated: &[u8] = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n5\r\nab";
        let error = match parse_response(truncated) {
            Ok(_) => panic!("truncated chunk must fail"),
            Err(error) => error,
        };
        assert_eq!(error.code(), "REMOTE_SERVER_ERROR");
        assert!(error.to_string().contains("truncated"), "{error}");

        // Invalid UTF-8 in headers expands under lossy decoding;
        // the body split must use raw byte offsets regardless.
        let mut raw: Vec<u8> = b"HTTP/1.1 401 Unauthorized\r\nx-junk: ".to_vec();
        raw.extend_from_slice(&[0xff, 0xfe, 0x80]);
        raw.extend_from_slice(b"\r\n\r\n{\"error\":\"nope\"}");
        let parsed = parse_response(&raw).expect("invalid UTF-8 headers still parse");
        assert_eq!(parsed.status, 401);
        assert_eq!(parsed.body, b"{\"error\":\"nope\"}");
    }

    #[test]
    fn ensure_success_redacts_token_echoed_by_hostile_server() {
        let token = "synthetic-token";
        let client = RemoteClient::with_token(sample_profile(), token.to_string()).expect("client");

        // Token echoed in an error body: redacted before excerpting.
        let echoed = HttpResponse {
            status: 401,
            headers: vec![(PROTOCOL_HEADER.to_string(), "1".to_string())],
            body: format!("denied: {token} / {token}").into_bytes(),
        };
        let error = client
            .ensure_success(&echoed, "project probe")
            .expect_err("401 must fail");
        assert_eq!(error.code(), "REMOTE_UNAUTHENTICATED");
        assert!(
            !error.to_string().contains(token),
            "token must never reach stderr/logs: {error}"
        );
        assert!(error.to_string().contains("[redacted]"), "{error}");

        // Token echoed inside a malformed protocol header value.
        let bad_header = HttpResponse {
            status: 200,
            headers: vec![(PROTOCOL_HEADER.to_string(), format!("banana-{token}"))],
            body: b"{}".to_vec(),
        };
        let error = client
            .ensure_success(&bad_header, "project probe")
            .expect_err("malformed header must fail");
        assert_eq!(error.code(), "REMOTE_PROTOCOL_INCOMPATIBLE");
        assert!(
            !error.to_string().contains(token),
            "token must never reach stderr/logs: {error}"
        );
        assert!(error.to_string().contains("[redacted]"), "{error}");
    }

    #[test]
    fn journal_cursor_expired_body_parses_typed_and_others_stay_conflicts() {
        let expired = parse_journal_cursor_expired(
            br#"{"error":"journal-cursor-expired","earliestAvailable":42}"#,
        );
        assert_eq!(expired, Some(42));
        // Any other 409 shape stays an ordinary conflict.
        assert_eq!(
            parse_journal_cursor_expired(br#"{"error":"sync-conflict"}"#),
            None
        );
        assert_eq!(parse_journal_cursor_expired(b"not json"), None);
        let error = RemoteError::JournalCursorExpired {
            earliest_available: 42,
        };
        assert_eq!(error.code(), "REMOTE_JOURNAL_CURSOR_EXPIRED");
        assert!(error.to_string().contains("42"), "{error}");
    }

    fn temp_profiles_path(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hdb387-unit-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("remote-profiles.json")
    }

    #[test]
    fn discovery_parsing_rejects_unauthenticated_enumeration_and_bad_versions() {
        let enumerated = br#"{"kind":"hodei-boards-discovery","schemaVersion":1,"protocolVersion":1,"authenticated":false,"spaces":[{"account":"acme","project":"proj-main","source":"src-main"}]}"#;
        let error = parse_discovery_document(enumerated).expect_err("anonymous enumeration");
        assert_eq!(error.code(), "REMOTE_SERVER_ERROR", "{error}");
        assert!(error.to_string().contains("must not enumerate"), "{error}");

        let future = br#"{"kind":"hodei-boards-discovery","schemaVersion":1,"protocolVersion":99,"authenticated":false,"spaces":[]}"#;
        let error = parse_discovery_document(future).expect_err("future protocol");
        assert_eq!(error.code(), "REMOTE_PROTOCOL_INCOMPATIBLE", "{error}");

        let future_schema = br#"{"kind":"hodei-boards-discovery","schemaVersion":99,"protocolVersion":1,"authenticated":false,"spaces":[]}"#;
        let error = parse_discovery_document(future_schema).expect_err("future schema");
        assert_eq!(error.code(), "REMOTE_PROTOCOL_INCOMPATIBLE", "{error}");

        let foreign = br#"{"kind":"other","schemaVersion":1,"protocolVersion":1,"authenticated":false,"spaces":[]}"#;
        let error = parse_discovery_document(foreign).expect_err("foreign kind");
        assert_eq!(error.code(), "REMOTE_SERVER_ERROR", "{error}");

        let authenticated = br#"{"kind":"hodei-boards-discovery","schemaVersion":1,"protocolVersion":1,"authenticated":true,"spaces":[{"account":"acme","project":"proj-main","source":"src-main"}]}"#;
        let document = parse_discovery_document(authenticated).expect("authenticated document");
        assert!(document.authenticated);
        assert!(document.serves("acme", "proj-main", "src-main"));
        assert!(!document.serves("acme", "proj-other", "src-main"));
    }

    #[test]
    fn profiles_file_without_previous_field_still_loads() {
        // N-1 file compatibility: a profiles document written
        // before `previous` existed reads back with none kept.
        let legacy = r#"{"current":"team-a","profiles":[{"name":"team-a","server":"https://127.0.0.1:6420","account":"acme","source":"src-main","project_id":"proj-main","token_digest":"0000000000000000000000000000000000000000000000000000000000000000","credential":{"kind":"store"}}]}"#;
        let file: ProfileFile = serde_json::from_str(legacy).expect("legacy profiles file");
        assert_eq!(file.previous, None);
        assert_eq!(file.selected().expect("selected").name, "team-a");
    }

    #[tokio::test]
    async fn anonymous_discovery_sends_no_credential_authenticated_sends_once() {
        use std::io::{Read as _, Write as _};

        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&requests);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind discovery listener");
        let port = listener.local_addr().expect("discovery addr").port();
        let server = std::thread::spawn(move || {
            let bodies = [
                r#"{"kind":"hodei-boards-discovery","schemaVersion":1,"protocolVersion":1,"authenticated":false,"spaces":[],"api":{},"sync":{},"mcp":{}}"#,
                r#"{"kind":"hodei-boards-discovery","schemaVersion":1,"protocolVersion":1,"authenticated":true,"spaces":[{"account":"acme","project":"proj-main","source":"src-main"}],"api":{},"sync":{},"mcp":{}}"#,
            ];
            for body in bodies {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut sink = [0u8; 4096];
                let mut got: Vec<u8> = Vec::new();
                while !got.windows(4).any(|w| w == b"\r\n\r\n") && got.len() < 4096 {
                    match stream.read(&mut sink) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => got.extend_from_slice(&sink[..count]),
                    }
                }
                captured
                    .lock()
                    .expect("captured lock")
                    .push(String::from_utf8_lossy(&got).into_owned());
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nx-hodei-boards-protocol: 1\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });

        let base = format!("http://127.0.0.1:{port}");
        let anonymous = fetch_discovery(&base, None, None)
            .await
            .expect("anonymous discovery");
        let document = anonymous.document().expect("document offered");
        assert!(!document.authenticated);
        assert!(document.spaces.is_empty());

        let authenticated = fetch_discovery(&base, None, Some("synthetic-token"))
            .await
            .expect("authenticated discovery");
        let document = authenticated.document().expect("document offered");
        assert!(document.authenticated);
        assert!(document.serves("acme", "proj-main", "src-main"));

        server.join().expect("discovery server thread");
        let captured = requests.lock().expect("captured lock");
        assert_eq!(captured.len(), 2, "two discovery fetches: {captured:?}");
        let anonymous_request = captured[0].to_ascii_lowercase();
        assert!(
            !anonymous_request.contains("authorization"),
            "anonymous discovery must send no credential: {}",
            captured[0]
        );
        assert!(
            captured[1].contains("authorization: Bearer synthetic-token"),
            "authenticated discovery presents the credential once: {}",
            captured[1]
        );
    }

    #[tokio::test]
    async fn origin_change_without_approval_is_rejected_before_any_network() {
        let path = temp_profiles_path("origin-guard");
        let store = MemoryStore::default();
        let existing = sample_profile();
        store
            .store(
                CREDENTIAL_SERVICE,
                &CredentialRef::store_account(&existing.name),
                "label",
                "synthetic-token",
            )
            .expect("seed credential");
        let file = ProfileFile {
            current: Some(existing.name.clone()),
            profiles: vec![existing.clone()],
            previous: None,
        };
        save_profiles(&path, &file).expect("seed profiles");
        let before = std::fs::read(&path).expect("seed bytes");

        // Same name, different port: a different destination.
        // The server URL below is unreachable on purpose — the
        // guard must fire before any network use.
        let request = LoginRequest {
            name: existing.name.clone(),
            server: "https://127.0.0.1:9".to_string(),
            account: existing.account.clone(),
            source: existing.source.clone(),
            project_id: existing.project_id.clone(),
            ca_cert: None,
            credential: CredentialRef::Store,
            token: "synthetic-token".to_string(),
            allow_origin_change: false,
        };
        let error = login(&store, &path, request)
            .await
            .expect_err("unapproved origin change");
        assert_eq!(error.code(), "REMOTE_INVALID_PROFILE", "{error}");
        assert!(
            error.to_string().contains("--allow-origin-change"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).expect("bytes after"), before);
        let kept = load_profiles(&path).expect("profile kept");
        assert_eq!(kept.selected(), Some(&existing));
        assert_eq!(
            store
                .get(
                    CREDENTIAL_SERVICE,
                    &CredentialRef::store_account(&existing.name)
                )
                .expect("read store"),
            Some("synthetic-token".to_string())
        );
    }

    #[test]
    fn restore_previous_swaps_profile_and_credential_back() {
        let path = temp_profiles_path("restore-previous");
        let store = MemoryStore::default();
        let mut old = sample_profile();
        old.server = "https://127.0.0.1:6420".to_string();
        let mut new = sample_profile();
        new.server = "https://127.0.0.1:6421".to_string();
        new.token_digest = sha256_hex(b"rotated-token");
        // State a completed approved replacement leaves behind:
        // new profile current, old one kept, tokens swapped.
        store
            .store(
                CREDENTIAL_SERVICE,
                &CredentialRef::store_account(&new.name),
                "label",
                "rotated-token",
            )
            .expect("store new token");
        store
            .store(
                CREDENTIAL_SERVICE,
                &previous_store_account(&new.name),
                "label",
                "synthetic-token",
            )
            .expect("store old token in backup");
        let file = ProfileFile {
            current: Some(new.name.clone()),
            profiles: vec![new.clone()],
            previous: Some(old.clone()),
        };
        save_profiles(&path, &file).expect("seed profiles");

        let restored = restore_previous_profile(&store, &path).expect("restore previous");
        assert_eq!(restored, old);
        let after = load_profiles(&path).expect("load after restore");
        assert_eq!(after.selected(), Some(&old));
        assert_eq!(after.previous, Some(new));
        assert_eq!(
            store
                .get(CREDENTIAL_SERVICE, &CredentialRef::store_account(&old.name))
                .expect("read main"),
            Some("synthetic-token".to_string())
        );
        assert_eq!(
            store
                .get(CREDENTIAL_SERVICE, &previous_store_account(&old.name))
                .expect("read backup"),
            Some("rotated-token".to_string())
        );

        // Restoring again swaps back: recovery is reversible.
        let restored_again = restore_previous_profile(&store, &path).expect("restore again");
        assert_eq!(restored_again.server, "https://127.0.0.1:6421");
        let after_again = load_profiles(&path).expect("load after second restore");
        assert_eq!(after_again.previous, Some(old));
    }

    #[test]
    fn restore_without_previous_or_credential_fails_closed_untouched() {
        let path = temp_profiles_path("restore-none");
        let store = MemoryStore::default();
        let profile = sample_profile();
        save_profiles(
            &path,
            &ProfileFile {
                current: Some(profile.name.clone()),
                profiles: vec![profile],
                previous: None,
            },
        )
        .expect("seed");
        let before = std::fs::read(&path).expect("seed bytes");
        let error = restore_previous_profile(&store, &path).expect_err("nothing to restore");
        assert_eq!(error.code(), "REMOTE_INVALID_PROFILE", "{error}");
        assert_eq!(std::fs::read(&path).expect("bytes after"), before);

        // A store-backed predecessor whose credential is gone
        // cannot be restored half-way.
        let mut predecessor = sample_profile();
        predecessor.server = "https://127.0.0.1:6420".to_string();
        save_profiles(
            &path,
            &ProfileFile {
                current: Some(predecessor.name.clone()),
                profiles: vec![sample_profile()],
                previous: Some(predecessor),
            },
        )
        .expect("seed predecessor");
        let before = std::fs::read(&path).expect("seed bytes 2");
        let error = restore_previous_profile(&store, &path).expect_err("credential missing");
        assert_eq!(error.code(), "REMOTE_CREDENTIAL_REQUIRED", "{error}");
        assert_eq!(std::fs::read(&path).expect("bytes after 2"), before);
    }

    #[tokio::test]
    async fn tls_failure_preserves_the_valid_profile_and_sends_no_token() {
        use std::io::Read as _;

        // A plain socket that reads the ClientHello and closes:
        // the TLS handshake must fail typed, the token (which
        // only travels inside TLS application data) is never
        // sent, and the stored profile stays byte-identical.
        let captured: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&captured);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind plain listener");
        let port = listener.local_addr().expect("plain addr").port();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut sink = [0u8; 4096];
                if let Ok(count) = stream.read(&mut sink) {
                    seen.lock()
                        .expect("captured lock")
                        .extend_from_slice(&sink[..count]);
                }
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });

        let path = temp_profiles_path("tls-preserves");
        let store = MemoryStore::default();
        let existing = sample_profile();
        store
            .store(
                CREDENTIAL_SERVICE,
                &CredentialRef::store_account(&existing.name),
                "label",
                "synthetic-token",
            )
            .expect("seed credential");
        save_profiles(
            &path,
            &ProfileFile {
                current: Some(existing.name.clone()),
                profiles: vec![existing.clone()],
                previous: None,
            },
        )
        .expect("seed profiles");
        let before = std::fs::read(&path).expect("seed bytes");

        let request = LoginRequest {
            name: existing.name.clone(),
            server: format!("https://127.0.0.1:{port}"),
            account: existing.account.clone(),
            source: existing.source.clone(),
            project_id: existing.project_id.clone(),
            ca_cert: None,
            credential: CredentialRef::Store,
            token: "synthetic-token".to_string(),
            allow_origin_change: true,
        };
        let error = login(&store, &path, request)
            .await
            .expect_err("TLS handshake against a plain socket");
        assert_eq!(error.code(), "REMOTE_TLS", "{error}");
        server.join().expect("plain server thread");
        let seen = captured.lock().expect("captured lock");
        assert!(!seen.is_empty(), "server saw the handshake attempt");
        assert!(
            !String::from_utf8_lossy(&seen).contains("synthetic-token"),
            "TLS failure must not send the credential in cleartext"
        );
        assert_eq!(std::fs::read(&path).expect("bytes after"), before);
        assert_eq!(
            store
                .get(
                    CREDENTIAL_SERVICE,
                    &CredentialRef::store_account(&existing.name)
                )
                .expect("read store"),
            Some("synthetic-token".to_string())
        );
        assert_eq!(
            store
                .get(CREDENTIAL_SERVICE, &previous_store_account(&existing.name))
                .expect("read backup"),
            None
        );
    }
}
