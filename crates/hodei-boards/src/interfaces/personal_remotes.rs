//! Personal remotes and copies without Git (HDB-365).
//!
//! A personal remote is a named Boards server space kept in a
//! per-user registry under the Boards dirs — deliberately separate
//! from the team-server profiles file, which this module never
//! reads or writes. The registry stores no secret: only the server
//! URL, an optional CA bundle path, the name of the environment
//! variable that carries the token at run time, and the space
//! identity (account, project, source) a clone selected.
//!
//! The commands compose the existing engines instead of adding a
//! parallel sync path:
//!
//! - `fetch` stages paged downloads (`SyncService::sync_fetch`,
//!   which pages over `fetch_all` and recovers through
//!   `rebuild_all`) into a local SQLite sync store and never
//!   touches the working tree;
//! - `pull` integrates staged events through the proposal preview
//!   and field merge (`preview_changes` + `pull_changes` +
//!   `publish_merged_change`), materializes staged upserts that
//!   have no local file yet (the initial-copy case), and keeps
//!   conflicted items retained with their candidate — never
//!   auto-resolved and never pushed;
//! - `push` publishes only local files that diverge from the last
//!   agreed content and are not conflict-retained, under an
//!   idempotency key derived from the batch content, and reports
//!   confirmation only from the remote receipt;
//! - `clone` creates or resumes a local project without Git,
//!   selects one discovered space, downloads its sources with
//!   `fetch_all_many` (coverage is declared per source), and then
//!   previews associations to existing catalogued directories
//!   (the P435 walk): previewing writes nothing anywhere, and
//!   confirming persists only the association in this registry —
//!   never metadata inside the associated directory and never a
//!   Git clone of code;
//! - `status` is a purely local observation (persisted cursor,
//!   staged replica, local files, agreed digests) that opens no
//!   network connection, so it works with the remote down;
//! - `sync` chains fetch, pull and push for one remote, keeping
//!   per-stage results and preserving pending work when a stage
//!   fails.
//!
//! Exit codes: 0 on success, 1 on a typed operational failure
//! (unreachable remote, credential missing, storage), 2 on
//! invalid input (unknown remote, conflicting redefinition,
//! explicit offline use of a network command).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards_backlog::project::{initialize_project, InitOptions, ProjectContext};
use hodei_boards_backlog::workspace::{app_dirs, BoardsDirs, LocalCatalog};
use hodei_boards_core::{
    sha256_hex, AuthorityMode, BacklogSource, CanonicalLocation, RemoteEvent, SourceCapabilities,
    SourceId, SyncCursorKey, SyncMode, SyncPolicy,
};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_boards_store::sqlite::SqliteOperationStore;
use hodei_boards_store::SyncStore;
use hodei_hrn::Hrn;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::remote_cli::{
    fetch_discovery, parse_server, CredentialRef, RemoteClient, RemoteError, RemoteProfile,
    ServerDiscovery,
};
use crate::audit::InMemoryAuditSink;
use crate::federation::{
    FederationError, HttpSyncAdapter, PublishBatch, PublishEvent, PublishSourceAdapter, SyncService,
};
use crate::hosted::{HostedAuthorizer, PolicyBundleDraft};
use crate::registry::{RegisterProject, RegisterSource, RegistryService};
use crate::sync_presentation::present_sync_report;
use crate::task_changes::{
    local_binding, preview_changes, publish_merged_change, pull_changes, ChangeEdit,
    FileClaimSource, PreviewItemRequest,
};

/// Environment variable naming the personal remotes registry file.
pub const REMOTES_ENV: &str = "HODEI_BOARDS_PERSONAL_REMOTES";
/// Default ref a personal remote syncs when none is configured.
pub const DEFAULT_REF: &str = "refs/heads/main";

/// Typed failure of a personal-remote command. The machine code is
/// stable across text and JSON surfaces; the exit code follows the
/// failure class documented at module level.
#[derive(Debug)]
pub enum PersonalRemoteError {
    /// Malformed command line or registry content.
    InvalidInput(String),
    /// The named remote (or space) does not exist.
    NotFound(String),
    /// The name is already defined with a different destination.
    Conflict(String),
    /// The command needs the network but explicit offline was asked.
    Offline,
    /// No token can be resolved for the remote.
    CredentialRequired(String),
    /// The remote could not be reached or refused the operation.
    Unavailable(String),
    /// Local storage failure; pending local state is preserved.
    Storage(String),
}

impl PersonalRemoteError {
    /// Stable machine code for the failure.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "PERSONAL_REMOTE_INVALID_INPUT",
            Self::NotFound(_) => "PERSONAL_REMOTE_NOT_FOUND",
            Self::Conflict(_) => "PERSONAL_REMOTE_CONFLICT",
            Self::Offline => "PERSONAL_REMOTE_OFFLINE",
            Self::CredentialRequired(_) => "PERSONAL_REMOTE_CREDENTIAL_REQUIRED",
            Self::Unavailable(_) => "PERSONAL_REMOTE_UNAVAILABLE",
            Self::Storage(_) => "PERSONAL_REMOTE_STORAGE",
        }
    }

    /// Process exit code for the failure class.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::InvalidInput(_) | Self::NotFound(_) | Self::Conflict(_) | Self::Offline => 2,
            Self::CredentialRequired(_) | Self::Unavailable(_) | Self::Storage(_) => 1,
        }
    }
}

impl std::fmt::Display for PersonalRemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::CredentialRequired(message)
            | Self::Unavailable(message)
            | Self::Storage(message) => f.write_str(message),
            Self::Offline => {
                f.write_str("explicit offline mode: the command needs the network and opened none")
            }
        }
    }
}

impl std::error::Error for PersonalRemoteError {}

impl From<RemoteError> for PersonalRemoteError {
    fn from(error: RemoteError) -> Self {
        match error {
            RemoteError::InvalidInput(message) | RemoteError::InvalidProfile(message) => {
                Self::InvalidInput(message)
            }
            RemoteError::CredentialRequired(message) | RemoteError::NoProfile(message) => {
                Self::CredentialRequired(message)
            }
            RemoteError::Unauthenticated(_)
            | RemoteError::Forbidden(_)
            | RemoteError::Network(_)
            | RemoteError::Tls(_)
            | RemoteError::NotFound(_)
            | RemoteError::Conflict(_)
            | RemoteError::ServerError(_)
            | RemoteError::IncompatibleProtocol(_)
            | RemoteError::DestinationMismatch(_)
            | RemoteError::CredentialStoreUnavailable(_)
            | RemoteError::JournalCursorExpired { .. } => {
                Self::Unavailable(format!("remote refused or unreachable: {error}"))
            }
        }
    }
}

impl From<FederationError> for PersonalRemoteError {
    fn from(error: FederationError) -> Self {
        match error {
            FederationError::NotFound => {
                Self::NotFound("source not visible to the acting principal".to_string())
            }
            FederationError::CursorExpired { earliest_available } => Self::Unavailable(
                format!("sync cursor expired (earliest available {earliest_available})"),
            ),
            FederationError::IncompleteSnapshot {
                earliest_available,
                expected_next,
            } => Self::Unavailable(format!(
                "incomplete snapshot (earliest available {earliest_available}, expected next {expected_next})"
            )),
            FederationError::InvalidInput(message) => Self::InvalidInput(message),
            FederationError::Storage => {
                Self::Storage("local sync storage unavailable".to_string())
            }
            other => Self::Unavailable(format!("remote sync failed: {other}")),
        }
    }
}

/// One named personal remote. No field ever holds a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalRemote {
    /// Local registry name (the `<remote>` in `clone <remote>/<space>`).
    pub name: String,
    /// Boards server base URL as validated at definition time.
    pub server: String,
    /// PEM CA bundle path pinning the server certificate, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<String>,
    /// Environment variable carrying the token at run time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    /// Acting principal name for local identity assertions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// Selected space account, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Selected space project segment, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Selected space source identifier, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Journal ref synchronized for this remote.
    pub ref_name: String,
    /// Local project directory bound by `clone`, when cloned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
}

impl PersonalRemote {
    /// The selected space identity, when fully known.
    #[must_use]
    pub fn space(&self) -> Option<(&str, &str, &str)> {
        match (&self.account, &self.project, &self.source) {
            (Some(account), Some(project), Some(source)) => {
                Some((account.as_str(), project.as_str(), source.as_str()))
            }
            _ => None,
        }
    }

    /// JSON projection shared by text and `--json` surfaces. It
    /// carries no credential material by construction.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "server": self.server,
            "caCert": self.ca_cert,
            "tokenEnv": self.token_env,
            "actor": self.actor,
            "account": self.account,
            "project": self.project,
            "source": self.source,
            "refName": self.ref_name,
            "localPath": self.local_path,
        })
    }
}

/// The personal remotes registry file content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalRemotesFile {
    /// Configured remotes, in definition order.
    pub remotes: Vec<PersonalRemote>,
}

/// Per-remote sync bookkeeping kept beside the registry: the last
/// integrated cursor sequence, the agreed content digest per item
/// (the last content both sides hold — staged and confirmed, or
/// pushed and receipted), conflict-retained item ids, and the
/// existing directories associated through the clone preview.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalSyncState {
    /// Cursor sequence integrated into the local tree.
    #[serde(default)]
    pub integrated_sequence: u64,
    /// Agreed content digest (SHA-256 hex) per item id.
    #[serde(default)]
    pub digests: BTreeMap<String, String>,
    /// Items whose last pull kept a conflict with its candidate.
    #[serde(default)]
    pub conflicted: BTreeSet<String>,
    /// Existing directories associated after preview confirmation.
    #[serde(default)]
    pub associations: Vec<String>,
}

/// All per-remote states, keyed by remote name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalStatesFile {
    /// State per remote name.
    #[serde(default)]
    pub remotes: BTreeMap<String, PersonalSyncState>,
}

/// Resolves the registry file path: the environment override wins,
/// then the BoardsDirs config app directory.
pub fn remotes_file_path() -> Result<PathBuf, PersonalRemoteError> {
    if let Ok(path) = std::env::var(REMOTES_ENV) {
        if !path.trim().is_empty() {
            return Ok(PathBuf::from(path));
        }
    }
    let dirs = app_dirs().map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot resolve user dirs: {error}"))
    })?;
    dirs.config_app_dir()
        .map(|dir| dir.join("personal-remotes.json"))
        .ok_or_else(|| {
            PersonalRemoteError::Storage(
                "no config dir available for the remotes registry".to_string(),
            )
        })
}

/// Resolves the sync-state file path beside the registry file.
pub fn states_file_path(remotes_path: &Path) -> PathBuf {
    remotes_path.with_file_name("personal-remotes.state.json")
}

/// Resolves the local SQLite sync store for one remote identity.
pub fn sync_store_path(
    dirs: &BoardsDirs,
    account: &str,
    source: &str,
    ref_name: &str,
) -> Result<PathBuf, PersonalRemoteError> {
    let base = dirs.state_app_dir().ok_or_else(|| {
        PersonalRemoteError::Storage("no state dir available for the sync store".to_string())
    })?;
    let digest = sha256_hex(format!("{account}|{source}|{ref_name}").as_bytes());
    Ok(base.join("sync").join(format!("{}.sqlite", &digest[..16])))
}

fn load_remotes(path: &Path) -> Result<PersonalRemotesFile, PersonalRemoteError> {
    if !path.is_file() {
        return Ok(PersonalRemotesFile::default());
    }
    let content = std::fs::read_to_string(path).map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot read {}: {error}", path.display()))
    })?;
    serde_json::from_str(&content).map_err(|error| {
        PersonalRemoteError::Storage(format!(
            "invalid personal remotes registry {}: {error}",
            path.display()
        ))
    })
}

fn load_states(path: &Path) -> Result<PersonalStatesFile, PersonalRemoteError> {
    if !path.is_file() {
        return Ok(PersonalStatesFile::default());
    }
    let content = std::fs::read_to_string(path).map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot read {}: {error}", path.display()))
    })?;
    serde_json::from_str(&content).map_err(|error| {
        PersonalRemoteError::Storage(format!(
            "invalid personal sync state {}: {error}",
            path.display()
        ))
    })
}

fn save_atomic(path: &Path, content: &str) -> Result<(), PersonalRemoteError> {
    let parent = path.parent().ok_or_else(|| {
        PersonalRemoteError::Storage(format!("registry path {} has no parent", path.display()))
    })?;
    std::fs::create_dir_all(parent).map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot create {}: {error}", parent.display()))
    })?;
    let temp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("personal-remotes"),
        std::process::id()
    ));
    std::fs::write(&temp, content).map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot write {}: {error}", temp.display()))
    })?;
    std::fs::rename(&temp, path).map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        PersonalRemoteError::Storage(format!("cannot persist {}: {error}", path.display()))
    })
}

fn save_remotes(path: &Path, file: &PersonalRemotesFile) -> Result<(), PersonalRemoteError> {
    let content = serde_json::to_string_pretty(file).map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot encode registry: {error}"))
    })?;
    save_atomic(path, &content)
}

fn save_states(path: &Path, file: &PersonalStatesFile) -> Result<(), PersonalRemoteError> {
    let content = serde_json::to_string_pretty(file).map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot encode sync state: {error}"))
    })?;
    save_atomic(path, &content)
}

/// Validates a registry name or space segment: a single slug
/// segment, so it is safe as a path component and inside HRNs.
fn validate_segment(value: &str, what: &str) -> Result<String, PersonalRemoteError> {
    let value = value.trim();
    let valid = !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    if !valid {
        return Err(PersonalRemoteError::InvalidInput(format!(
            "{what} {value:?} must be 1-64 chars of letters, digits, '.', '_' or '-', starting alphanumeric"
        )));
    }
    Ok(value.to_string())
}

/// Adds (or idempotently re-adds) one personal remote. Repeating
/// the identical definition converges on the same registry entry;
/// filling still-empty space fields of an entry added without a
/// space converges too. Changing the server, the ref, any already
/// set space field or the stored token variable is a conflict,
/// never a silent repoint.
pub fn add_remote(
    file: &mut PersonalRemotesFile,
    remote: PersonalRemote,
) -> Result<&PersonalRemote, PersonalRemoteError> {
    validate_segment(&remote.name, "remote name")?;
    parse_server(&remote.server).map_err(PersonalRemoteError::from)?;
    if let Some(existing) = file.remotes.iter().find(|entry| entry.name == remote.name) {
        // A space field still empty on the stored entry may be
        // filled by this re-add; a field already set must repeat
        // verbatim. Omitting a set field keeps the stored value.
        let field_compatible =
            |current: &Option<String>, incoming: &Option<String>| match (current, incoming) {
                (Some(current), Some(incoming)) => current == incoming,
                _ => true,
            };
        let same_destination = existing.server == remote.server
            && existing.ref_name == remote.ref_name
            && field_compatible(&existing.account, &remote.account)
            && field_compatible(&existing.project, &remote.project)
            && field_compatible(&existing.source, &remote.source);
        if !same_destination {
            return Err(PersonalRemoteError::Conflict(format!(
                "remote '{}' already points at {} (space {}/{}/{}); refusing to repoint it silently",
                existing.name,
                existing.server,
                existing.account.as_deref().unwrap_or("-"),
                existing.project.as_deref().unwrap_or("-"),
                existing.source.as_deref().unwrap_or("-")
            )));
        }
        if let (Some(current), Some(incoming)) = (&existing.token_env, &remote.token_env) {
            if current != incoming {
                return Err(PersonalRemoteError::Conflict(format!(
                    "remote '{}' already uses token variable {}; refusing to change it silently",
                    existing.name, current
                )));
            }
        }
        let index = file
            .remotes
            .iter()
            .position(|entry| entry.name == remote.name)
            .expect("existing remote located");
        // Fill only still-unknown optional fields; never rewrite
        // a bound local path or a space field already set.
        let entry = &mut file.remotes[index];
        if entry.account.is_none() {
            entry.account = remote.account;
        }
        if entry.project.is_none() {
            entry.project = remote.project;
        }
        if entry.source.is_none() {
            entry.source = remote.source;
        }
        if entry.token_env.is_none() {
            entry.token_env = remote.token_env;
        }
        if entry.ca_cert.is_none() {
            entry.ca_cert = remote.ca_cert;
        }
        if entry.actor.is_none() {
            entry.actor = remote.actor;
        }
        return Ok(&file.remotes[index]);
    }
    file.remotes.push(remote);
    Ok(file.remotes.last().expect("pushed remote"))
}

fn find_remote<'a>(
    file: &'a PersonalRemotesFile,
    name: &str,
) -> Result<&'a PersonalRemote, PersonalRemoteError> {
    file.remotes
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| {
            PersonalRemoteError::NotFound(format!(
                "unknown personal remote '{name}' (see 'hodei-boards remote list')"
            ))
        })
}

/// Resolves the acting principal name: explicit flag, stored
/// remote actor, then the environment user, then `local`.
fn resolve_actor(remote: &PersonalRemote, flag: Option<&str>) -> String {
    flag.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| remote.actor.clone())
        .or_else(|| {
            std::env::var("USER")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "local".to_string())
}

/// Resolves the runtime token for a remote. The token itself is
/// read from the named environment variable at execution time and
/// is never written to the registry, the state file or output.
fn resolve_token(
    remote: &PersonalRemote,
    token_env_flag: Option<&str>,
) -> Result<(String, String), PersonalRemoteError> {
    let var = token_env_flag
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| remote.token_env.clone())
        .ok_or_else(|| {
            PersonalRemoteError::CredentialRequired(format!(
                "remote '{}' has no token source; pass --token-env <VAR> or store one with remote add --token-env <VAR>",
                remote.name
            ))
        })?;
    let token = std::env::var(&var).map_err(|_| {
        PersonalRemoteError::CredentialRequired(format!(
            "environment variable {var} named for remote '{}' is not set",
            remote.name
        ))
    })?;
    if token.trim().is_empty() {
        return Err(PersonalRemoteError::CredentialRequired(format!(
            "environment variable {var} named for remote '{}' is empty",
            remote.name
        )));
    }
    Ok((token, var))
}

/// Local authenticator for the client-side composition: it mints
/// the acting principal from a presented bearer token. This is
/// the caller's own identity assertion for local registry and
/// policy selection; the server remains the authority — it
/// validates the same token and answers with typed refusals or
/// receipts, which this module reports verbatim.
struct PersonalAuthenticator {
    account: String,
    actor: String,
}

#[async_trait::async_trait]
impl PrincipalAuthenticator for PersonalAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        match credentials {
            Credentials::Bearer(token) if !token.trim().is_empty() => {
                let subject = format!("hrn:hodei:iam:global:{}:User/{}", self.account, self.actor);
                let subject = PrincipalId::new(subject)
                    .map_err(|_| AuthenticationError::InvalidCredentials)?;
                let account = AccountId::new(self.account.clone())
                    .map_err(|_| AuthenticationError::InvalidCredentials)?;
                Ok(PrincipalClaims::new(subject, account).with_attributes(BTreeMap::new()))
            }
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

async fn verified_context(
    account: &str,
    actor: &str,
    token: &str,
) -> Result<VerifiedContext, PersonalRemoteError> {
    let authenticator = PersonalAuthenticator {
        account: account.to_string(),
        actor: actor.to_string(),
    };
    let principal = verify_principal(&authenticator, &Credentials::bearer(token.to_string())).await;
    principal
        .map(VerifiedContext::from_principal)
        .map_err(|error| {
            PersonalRemoteError::Unavailable(format!("identity assertion refused: {error}"))
        })
}

fn source_hrn(account: &str, source: &str) -> Result<Hrn, PersonalRemoteError> {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        account,
        "BacklogSource",
        source,
    )
    .map_err(|error| {
        PersonalRemoteError::InvalidInput(format!("invalid source identity {source:?}: {error}"))
    })
}

fn project_hrn(account: &str, project: &str) -> Result<Hrn, PersonalRemoteError> {
    Hrn::new("hodei", "boards", "global", account, "Project", project).map_err(|error| {
        PersonalRemoteError::InvalidInput(format!("invalid project identity {project:?}: {error}"))
    })
}

/// Built client-side composition for one remote: the sync service
/// over the HTTP adapter and the local SQLite store, its store
/// handle, the verified context and the resolved source HRN.
pub struct PersonalComposition {
    /// Sync service (fetch/status surface).
    pub sync: Arc<SyncService>,
    /// Publish adapter over the same HTTP client.
    pub publisher: Arc<HttpSyncAdapter>,
    /// Local staged-replica store.
    pub store: Arc<SqliteOperationStore>,
    /// Verified acting context.
    pub context: VerifiedContext,
    /// Resolved source HRN.
    pub source_hrn: Hrn,
    /// Project HRN the source belongs to.
    pub project_hrn: Hrn,
    /// Registered source record used by the publish adapter.
    pub source: BacklogSource,
}

fn build_profile(
    remote: &PersonalRemote,
    account: &str,
    project: &str,
    source: &str,
    token: &str,
    token_var: &str,
) -> RemoteProfile {
    RemoteProfile {
        name: remote.name.clone(),
        server: remote.server.clone(),
        account: account.to_string(),
        source: source.to_string(),
        project_id: project.to_string(),
        ca_cert: remote.ca_cert.clone(),
        token_digest: sha256_hex(token.as_bytes()),
        credential: CredentialRef::Env {
            var: token_var.to_string(),
        },
    }
}

/// Builds the composition from a fully identified remote. The
/// registry and authorizer are local replicas derived from the
/// selected space identity (the same composition the sync tests
/// exercise); server-side authorization still decides every
/// answer, through the presented token.
pub async fn build_composition(
    remote: &PersonalRemote,
    actor: &str,
    token: &str,
    token_var: &str,
    store_path: &Path,
) -> Result<PersonalComposition, PersonalRemoteError> {
    let (account, project, source) = remote.space().ok_or_else(|| {
        PersonalRemoteError::InvalidInput(format!(
            "remote '{}' has no selected space yet; run clone <remote>/<space> first",
            remote.name
        ))
    })?;
    let account = account.to_string();
    let project = project.to_string();
    let source = source.to_string();
    let context = verified_context(&account, actor, token).await?;
    let principal = format!("hrn:hodei:iam:global:{account}:User/{actor}");
    let project_hrn = project_hrn(&account, &project)?;
    let source_hrn = source_hrn(&account, &source)?;
    let policy = format!(
        "permit(principal == Iam::User::\"{principal}\", action == Boards::Action::\"ReadProject\", resource == Boards::Project::\"{}\");\n\
         permit(principal == Iam::User::\"{principal}\", action == Boards::Action::\"ReadSource\", resource == Boards::BacklogSource::\"{}\");\n\
         permit(principal == Iam::User::\"{principal}\", action == Boards::Action::\"WriteSource\", resource == Boards::BacklogSource::\"{}\");\n",
        project_hrn.canonical(),
        source_hrn.canonical(),
        source_hrn.canonical()
    );
    let bundle = PolicyBundleDraft::new("personal-remote-v1", None, &policy)
        .publish()
        .map_err(|error| {
            PersonalRemoteError::Storage(format!("local policy bundle refused: {error}"))
        })?;
    let authorizer = Arc::new(HostedAuthorizer::new(bundle));
    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::new(InMemoryAuditSink::new()),
    ));
    let registered_source = registry
        .register_source(
            &context,
            RegisterSource {
                source_id: SourceId::new(source.clone()).map_err(|error| {
                    PersonalRemoteError::InvalidInput(format!("invalid source id: {error}"))
                })?,
                canonical_location: CanonicalLocation::new(format!(
                    "{}/{account}/{source}",
                    remote.server.trim_end_matches('/')
                ))
                .map_err(|error| {
                    PersonalRemoteError::InvalidInput(format!("invalid source location: {error}"))
                })?,
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .map_err(|error| {
            PersonalRemoteError::Storage(format!("local registry refused the source: {error}"))
        })?;
    registry
        .register_project(
            &context,
            RegisterProject {
                project_path: project.clone(),
                name: project.clone(),
                owner_source: SourceId::new(source.clone()).map_err(|error| {
                    PersonalRemoteError::InvalidInput(format!("invalid source id: {error}"))
                })?,
                repositories: vec![],
            },
        )
        .map_err(|error| {
            PersonalRemoteError::Storage(format!("local registry refused the project: {error}"))
        })?;
    let profile = build_profile(remote, &account, &project, &source, token, token_var);
    let client =
        RemoteClient::with_token(profile, token.to_string()).map_err(PersonalRemoteError::from)?;
    let adapter = Arc::new(HttpSyncAdapter::new(client));
    let store = Arc::new(
        SqliteOperationStore::open_local(store_path).map_err(|error| {
            PersonalRemoteError::Storage(format!(
                "cannot open local sync store {}: {error}",
                store_path.display()
            ))
        })?,
    );
    let fetch_adapter: Arc<dyn crate::federation::FetchSourceAdapter> = adapter.clone();
    let sync = Arc::new(SyncService::new(
        authorizer,
        registry,
        fetch_adapter,
        store.clone(),
    ));
    Ok(PersonalComposition {
        sync,
        publisher: adapter,
        store,
        context,
        source_hrn,
        project_hrn,
        source: registered_source,
    })
}

/// Opens (creating when needed) the local project at `root` as a
/// backlog project context.
pub fn open_project(root: &Path) -> Result<ProjectContext, PersonalRemoteError> {
    ProjectContext::open(root).map_err(|error| {
        PersonalRemoteError::InvalidInput(format!(
            "local path {} is not an operative Boards project: {error}",
            root.display()
        ))
    })
}

/// One local task file as scanned from the working tree.
#[derive(Debug, Clone)]
pub struct LocalTaskFile {
    /// Task id parsed from the file frontmatter.
    pub id: String,
    /// File path.
    pub path: PathBuf,
    /// Whole file content.
    pub content: String,
}

/// Scans the project's task files, keyed by the id in each file's
/// frontmatter. Files without a parseable id are skipped (they
/// are not sync items); the scan never writes.
pub fn scan_local_tasks(
    project: &ProjectContext,
) -> Result<BTreeMap<String, LocalTaskFile>, PersonalRemoteError> {
    let tasks_dir = project.backlog_path.join("tasks");
    let mut found = BTreeMap::new();
    let entries = match std::fs::read_dir(&tasks_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => {
            return Err(PersonalRemoteError::Storage(format!(
                "cannot scan {}: {error}",
                tasks_dir.display()
            )))
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("md") {
            continue;
        }
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(_) => continue,
        };
        let Some(id) = frontmatter_id(&content) else {
            continue;
        };
        found.insert(
            id,
            LocalTaskFile {
                id: String::new(),
                path,
                content,
            },
        );
    }
    for (id, file) in found.iter_mut() {
        file.id = id.clone();
    }
    Ok(found)
}

fn frontmatter_id(content: &str) -> Option<String> {
    let mut lines = content.lines();
    if lines.next().map(str::trim) != Some("---") {
        return None;
    }
    for line in lines {
        let line = line.trim();
        if line == "---" {
            break;
        }
        if let Some(value) = line.strip_prefix("id:") {
            let value = value.trim().trim_matches('"').trim_matches('\'');
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// Digest of agreed/local content for one item: SHA-256 hex, the
/// same digest the journal receipts commit with.
pub fn content_digest(content: &str) -> String {
    sha256_hex(content.as_bytes())
}

/// Latest staged event per item id, plus tombstoned ids.
pub fn latest_staged(staged: &[RemoteEvent]) -> (BTreeMap<String, RemoteEvent>, BTreeSet<String>) {
    let mut latest: BTreeMap<String, RemoteEvent> = BTreeMap::new();
    for event in staged {
        latest.insert(event.item_id().to_string(), event.clone());
    }
    let tombstoned = latest
        .iter()
        .filter(|(_, event)| event.kind().is_tombstone())
        .map(|(id, _)| id.clone())
        .collect();
    (latest, tombstoned)
}

/// File name a materialized staged upsert is written to. The
/// backlog loader keys tasks by frontmatter id, not file name, so
/// a stable id-derived name keeps re-materialization convergent.
fn materialized_name(item_id: &str) -> String {
    let slug: String = item_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("{slug}.md")
}

/// Writes staged latest upserts for items that have no local file
/// (or whose local file still holds previously agreed content),
/// and removes untouched files for staged tombstones. Local
/// divergences are never overwritten here — `pull` owns those
/// through the merge. Items in `exclude` are skipped entirely
/// (the merge path owns them). Returns the ids written or removed.
pub fn materialize_staged(
    project: &ProjectContext,
    staged: &[RemoteEvent],
    state: &mut PersonalSyncState,
    exclude: &BTreeSet<String>,
) -> Result<Vec<String>, PersonalRemoteError> {
    let local = scan_local_tasks(project)?;
    let (latest, _) = latest_staged(staged);
    let tasks_dir = project.backlog_path.join("tasks");
    let mut touched = Vec::new();
    for (id, event) in &latest {
        if exclude.contains(id) {
            continue;
        }
        let agreed = state.digests.get(id).cloned();
        let local_file = local.get(id);
        match event.kind().content() {
            Some(content) => {
                let can_write = match local_file {
                    None => true,
                    Some(file) => agreed.as_deref() == Some(content_digest(&file.content).as_str()),
                };
                if can_write {
                    std::fs::create_dir_all(&tasks_dir).map_err(|error| {
                        PersonalRemoteError::Storage(format!(
                            "cannot create {}: {error}",
                            tasks_dir.display()
                        ))
                    })?;
                    let target = local_file
                        .map(|file| file.path.clone())
                        .unwrap_or_else(|| tasks_dir.join(materialized_name(id)));
                    std::fs::write(&target, content).map_err(|error| {
                        PersonalRemoteError::Storage(format!(
                            "cannot write {}: {error}",
                            target.display()
                        ))
                    })?;
                    state.digests.insert(id.clone(), content_digest(content));
                    state.conflicted.remove(id);
                    touched.push(id.clone());
                }
            }
            None => {
                // Tombstone: remove only an untouched local file.
                if let Some(file) = local_file {
                    if agreed.as_deref() == Some(content_digest(&file.content).as_str()) {
                        std::fs::remove_file(&file.path).map_err(|error| {
                            PersonalRemoteError::Storage(format!(
                                "cannot remove {}: {error}",
                                file.path.display()
                            ))
                        })?;
                        state.digests.remove(id);
                        state.conflicted.remove(id);
                        touched.push(id.clone());
                    }
                }
            }
        }
    }
    Ok(touched)
}

/// Outcome of integrating a staged replica into the local tree.
#[derive(Debug, Clone, Default)]
pub struct PullOutcome {
    /// Items merged and written locally.
    pub converged: Vec<String>,
    /// Items kept conflicted with their preserved candidate.
    pub conflicted: Vec<String>,
    /// Staged-only items materialized as new local files (or
    /// untouched tombstones removed).
    pub materialized: Vec<String>,
    /// The `pull_changes` report value, when a merge ran.
    pub report: Option<Value>,
}

/// Whether a `pull_changes` item outcome converged. Only
/// `converged` and `deleted` may promote or drop the agreed
/// digest; every other outcome (`conflicted`, `delete-vs-edit`,
/// `stale-remote`, `unparsed`, ...) keeps the item conflicted.
fn pull_outcome_converged(outcome: &str) -> bool {
    matches!(outcome, "converged" | "deleted")
}

/// Integrates staged events into the local project: items present
/// on both sides go through preview + field merge (conflicts stay
/// retained, never auto-resolved); staged-only items materialize
/// directly. Agreed digests and the conflict set in `state`
/// follow the outcome; the caller persists the state.
///
/// An item whose local file diverged from the agreed content
/// *and* whose staged latest also diverged differently is never
/// sent to the empty-edit merge: there the working file would be
/// the merge base and the remote would silently win over the
/// uncommitted local edit. Such items stay untouched in the tree,
/// are recorded conflict-retained (local candidate in the tree,
/// remote candidate in the staged replica), and clear on a later
/// pull once the tree again matches the agreed base or the
/// staged content. A local file with no agreed digest facing a
/// remote tombstone is retained the same way: the absence of a
/// baseline is not agreement with the deletion. Items that do
/// reach the merge keep every outcome other than `converged` or
/// `deleted` conflict-retained as well, so no digest is ever
/// promoted for an item the merge did not converge.
pub fn integrate_pull(
    project: &ProjectContext,
    actor: &str,
    operation_id: &str,
    staged: &[RemoteEvent],
    state: &mut PersonalSyncState,
    now_unix: i64,
) -> Result<PullOutcome, PersonalRemoteError> {
    let local = scan_local_tasks(project)?;
    let (latest, _) = latest_staged(staged);
    let intersecting_all: Vec<String> = latest
        .keys()
        .filter(|id| local.contains_key(id.as_str()))
        .cloned()
        .collect();
    let mut outcome = PullOutcome::default();
    let mut intersecting: Vec<String> = Vec::new();
    for id in &intersecting_all {
        let local_digest = content_digest(&local[id].content);
        let agreed_digest = state.digests.get(id);
        let staged_digest = latest[id]
            .kind()
            .content()
            .map(|content| content_digest(content));
        // A tombstone staged against a never-agreed local file
        // diverges too: with no agreed digest both digests are
        // `None`, but a remote deletion facing an unpublished
        // local creation is a conflict, not agreement.
        let staged_diverged = staged_digest.as_deref() != agreed_digest.map(String::as_str)
            || (agreed_digest.is_none() && latest[id].kind().is_tombstone());
        let both_diverged = agreed_digest.map(String::as_str) != Some(local_digest.as_str())
            && staged_diverged
            && Some(local_digest.as_str()) != staged_digest.as_deref();
        if both_diverged {
            state.conflicted.insert(id.clone());
            outcome.conflicted.push(id.clone());
        } else {
            intersecting.push(id.clone());
        }
    }
    if !intersecting.is_empty() {
        let binding = local_binding(project, actor);
        let claims = FileClaimSource::for_project(project);
        let requests: Vec<PreviewItemRequest> = intersecting
            .iter()
            .map(|id| PreviewItemRequest {
                task_id: id.clone(),
                edit: ChangeEdit::default(),
            })
            .collect();
        let preview = preview_changes(project, &binding, &requests, &claims, now_unix, None)
            .map_err(|error| {
                PersonalRemoteError::Storage(format!("pull preview refused: {error}"))
            })?;
        let token = preview["token"]
            .as_str()
            .ok_or_else(|| {
                PersonalRemoteError::Storage("pull preview issued no token".to_string())
            })?
            .to_string();
        let pulled = pull_changes(project, &token, &binding, staged, &claims, now_unix, None)
            .map_err(|error| {
                PersonalRemoteError::Storage(format!("pull merge refused: {error}"))
            })?;
        if let Some(items) = pulled["items"].as_array() {
            for item in items {
                let Some(task_id) = item["taskId"].as_str() else {
                    continue;
                };
                if pull_outcome_converged(item["outcome"].as_str().unwrap_or_default()) {
                    outcome.converged.push(task_id.to_string());
                } else {
                    state.conflicted.insert(task_id.to_string());
                    outcome.conflicted.push(task_id.to_string());
                }
            }
        }
        if let Some(merged_token) = pulled["previewToken"].as_str() {
            publish_merged_change(
                project,
                merged_token,
                &binding,
                Some(operation_id),
                &claims,
                now_unix,
                None,
            )
            .map_err(|error| {
                PersonalRemoteError::Storage(format!("pull publication refused: {error}"))
            })?;
        }
        outcome.report = Some(pulled);
        // Agreed digests follow the merged tree: converged items
        // agree on their new local content (or on absence after a
        // deletion); conflicted items keep the previous digest.
        let after = scan_local_tasks(project)?;
        for id in &outcome.converged {
            state.conflicted.remove(id);
            match after.get(id) {
                Some(file) => {
                    state
                        .digests
                        .insert(id.clone(), content_digest(&file.content));
                }
                None => {
                    state.digests.remove(id);
                }
            }
        }
    }
    let exclude: BTreeSet<String> = intersecting_all.into_iter().collect();
    outcome.materialized = materialize_staged(project, staged, state, &exclude)?;
    Ok(outcome)
}

/// Local items that diverge from the agreed content and are not
/// conflict-retained: exactly what `push` may publish.
pub fn pending_push(
    project: &ProjectContext,
    state: &PersonalSyncState,
) -> Result<Vec<String>, PersonalRemoteError> {
    let local = scan_local_tasks(project)?;
    Ok(local
        .iter()
        .filter(|(id, file)| {
            !state.conflicted.contains(id.as_str())
                && state.digests.get(id.as_str()).map(String::as_str)
                    != Some(content_digest(&file.content).as_str())
        })
        .map(|(id, _)| id.clone())
        .collect())
}

/// Outcome of a push attempt.
#[derive(Debug, Clone)]
pub struct PushOutcome {
    /// Item ids published (or, on a dry run, that would publish).
    pub pending: Vec<String>,
    /// Remote receipt JSON when the remote confirmed; `None` on a
    /// dry run or when nothing was pending. Confirmation is only
    /// ever reported from this receipt.
    pub receipt: Option<Value>,
}

/// Publishes pending local items as one idempotent batch. The
/// batch key derives from the remote identity and the exact
/// contents, so repeating the same push after a lost response
/// presents the identical batch and recovers the original
/// receipt instead of duplicating events.
pub async fn push_pending(
    composition: &PersonalComposition,
    remote: &PersonalRemote,
    actor: &str,
    project: &ProjectContext,
    state: &mut PersonalSyncState,
    dry_run: bool,
) -> Result<PushOutcome, PersonalRemoteError> {
    let pending = pending_push(project, state)?;
    if dry_run || pending.is_empty() {
        return Ok(PushOutcome {
            pending,
            receipt: None,
        });
    }
    let local = scan_local_tasks(project)?;
    let mut events = Vec::with_capacity(pending.len());
    let mut key_material = format!(
        "{}|{}|{}|{actor}",
        remote.name,
        composition.source_hrn.canonical(),
        remote.ref_name
    );
    for id in &pending {
        let content = local
            .get(id)
            .map(|file| file.content.clone())
            .unwrap_or_default();
        key_material.push('|');
        key_material.push_str(id);
        key_material.push('=');
        key_material.push_str(&content_digest(&content));
        events.push(PublishEvent {
            item_id: id.clone(),
            content: Some(content),
        });
    }
    let batch = PublishBatch {
        idempotency_key: sha256_hex(key_material.as_bytes()),
        writer_id: actor.to_string(),
        events,
    };
    let receipt = composition
        .publisher
        .publish_events(&composition.source, &remote.ref_name, &batch)
        .await
        .map_err(|failure| {
            PersonalRemoteError::Unavailable(format!(
                "remote refused the push; local pending work is preserved: {failure}"
            ))
        })?;
    for event in &batch.events {
        if let Some(content) = &event.content {
            state
                .digests
                .insert(event.item_id.clone(), content_digest(content));
        }
        state.conflicted.remove(&event.item_id);
    }
    let receipt_json = json!({
        "idempotencyKey": receipt.idempotency_key,
        "writerId": receipt.writer_id,
        "generation": receipt.generation,
        "confirmedCommit": receipt.confirmed_commit,
        "confirmedRefValue": receipt.confirmed_ref_value,
        "sequences": receipt.sequences,
        "state": "confirmed",
    });
    Ok(PushOutcome {
        pending,
        receipt: Some(receipt_json),
    })
}

/// Purely local status observation for one remote. Opens no
/// network connection: the remote-observed facts come from the
/// persisted cursor, ahead/behind from local files versus agreed
/// digests and the staged replica, and conflicts from the state
/// the last pull left behind. The per-item states are the
/// `sync_presentation` states of a report built from those same
/// facts, so text and JSON render one projection.
pub async fn status_json(
    store: &dyn SyncStore,
    remote: &PersonalRemote,
    project: Option<&ProjectContext>,
    state: &PersonalSyncState,
    now_unix: i64,
) -> Result<Value, PersonalRemoteError> {
    let (account, project_id, source) = remote.space().ok_or_else(|| {
        PersonalRemoteError::InvalidInput(format!(
            "remote '{}' has no selected space yet; run clone <remote>/<space> first",
            remote.name
        ))
    })?;
    let source_hrn = source_hrn(account, source)?;
    let key =
        SyncCursorKey::new(account, source_hrn.clone(), &remote.ref_name).map_err(|error| {
            PersonalRemoteError::InvalidInput(format!("invalid sync cursor key: {error}"))
        })?;
    let cursor = store.load_cursor(&key).await.map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot read sync cursor: {error}"))
    })?;
    let staged = store.staged_events(&key).await.map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot read staged replica: {error}"))
    })?;
    let local = match project {
        Some(project) => scan_local_tasks(project)?,
        None => BTreeMap::new(),
    };
    let (latest, _) = latest_staged(&staged);
    let behind_events = staged
        .iter()
        .filter(|event| event.sequence() > state.integrated_sequence)
        .count();
    let mut ahead: Vec<String> = Vec::new();
    let mut behind: Vec<String> = Vec::new();
    let mut conflicted: Vec<String> = Vec::new();
    let mut agreed: Vec<String> = Vec::new();
    let mut all_ids: BTreeSet<String> = BTreeSet::new();
    all_ids.extend(local.keys().cloned());
    all_ids.extend(latest.keys().cloned());
    all_ids.extend(state.digests.keys().cloned());
    all_ids.extend(state.conflicted.iter().cloned());
    for id in &all_ids {
        let local_digest = local.get(id).map(|file| content_digest(&file.content));
        let agreed_digest = state.digests.get(id);
        let staged_digest = latest.get(id).and_then(|event| {
            event
                .kind()
                .content()
                .map(|content| content_digest(content))
        });
        let is_ahead =
            local_digest.is_some() && local_digest.as_deref() != agreed_digest.map(String::as_str);
        let is_behind = staged_digest.as_deref() != agreed_digest.map(String::as_str)
            && (staged_digest.is_some() || agreed_digest.is_some());
        if state.conflicted.contains(id) {
            conflicted.push(id.clone());
        }
        if is_ahead {
            ahead.push(id.clone());
        }
        if is_behind {
            behind.push(id.clone());
        }
        if !is_ahead && !is_behind && !state.conflicted.contains(id) {
            agreed.push(id.clone());
        }
    }
    let (cursor_sequence, observed_at, age_seconds, revision_text, needs_rebuild) = match &cursor {
        Some(cursor) => (
            cursor.sequence(),
            Some(cursor.observed_at_unix()),
            Some(now_unix.saturating_sub(cursor.observed_at_unix()).max(0) as u64),
            cursor.revision().map(ToString::to_string),
            cursor.needs_rebuild(),
        ),
        None => (0, None, None, None, false),
    };
    // Presentation projection: ahead items would publish on the
    // next push (`publish` disposition), behind/agreed items are
    // prepared, conflicts are retained. Agreed stays a local
    // observation (the `agreed` list above: local, staged and
    // agreed digests coincide); status opens no network and
    // presents no server receipt, so agreed items never claim
    // `confirmed_by_receipt` here.
    let mut items = Vec::new();
    for id in &all_ids {
        let (outcome, disposition) = if conflicted.contains(id) {
            ("conflicted", "conflict-retained")
        } else if ahead.contains(id) {
            ("converged", "publish")
        } else {
            ("converged", "preview-only")
        };
        items.push(json!({
            "taskId": id,
            "outcome": outcome,
            "disposition": disposition,
        }));
    }
    let report = json!({
        "items": items,
    });
    let presentation = present_sync_report(&report);
    Ok(json!({
        "remote": remote.name,
        "server": remote.server,
        "account": account,
        "project": project_id,
        "source": source,
        "sourceHrn": source_hrn.canonical(),
        "refName": remote.ref_name,
        "localPath": remote.local_path,
        "cursorSequence": cursor_sequence,
        "needsRebuild": needs_rebuild,
        "remoteObserved": {
            "revision": revision_text,
            "observedAtUnix": observed_at,
            "ageSeconds": age_seconds,
        },
        "staged": {
            "events": staged.len(),
            "upserts": staged.iter().filter(|e| !e.kind().is_tombstone()).count(),
            "tombstones": staged.iter().filter(|e| e.kind().is_tombstone()).count(),
        },
        "ahead": ahead,
        "behind": behind,
        "behindEvents": behind_events,
        "conflicted": conflicted,
        "agreed": agreed,
        "integratedSequence": state.integrated_sequence,
        "presentation": presentation.to_json(),
    }))
}

/// Renders a status JSON value as plain text lines, reading the
/// per-item states from the embedded presentation — the same
/// objects the JSON surface serializes.
pub fn status_text(status: &Value) -> String {
    let mut lines = vec![format!(
        "remote {} server={} space={}/{}/{}",
        status["remote"].as_str().unwrap_or("?"),
        status["server"].as_str().unwrap_or("?"),
        status["account"].as_str().unwrap_or("?"),
        status["project"].as_str().unwrap_or("?"),
        status["source"].as_str().unwrap_or("?"),
    )];
    lines.push(format!(
        "source {} ref={} cursor={} needsRebuild={} remoteObserved={} ageSeconds={} stagedEvents={}",
        status["sourceHrn"].as_str().unwrap_or("?"),
        status["refName"].as_str().unwrap_or("?"),
        status["cursorSequence"].as_u64().unwrap_or(0),
        status["needsRebuild"].as_bool().unwrap_or(false),
        status["remoteObserved"]["revision"]
            .as_str()
            .unwrap_or("none"),
        status["remoteObserved"]["ageSeconds"]
            .as_u64()
            .map(|age| age.to_string())
            .unwrap_or_else(|| "-".to_string()),
        status["staged"]["events"].as_u64().unwrap_or(0),
    ));
    let ahead: Vec<String> = status["ahead"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let behind: Vec<String> = status["behind"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let conflicted: Vec<String> = status["conflicted"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    lines.push(format!(
        "local {} ahead={} behind={} behindEvents={} conflicts={} agreed={}",
        status["localPath"].as_str().unwrap_or("-"),
        ahead.len(),
        behind.len(),
        status["behindEvents"].as_u64().unwrap_or(0),
        conflicted.len(),
        status["agreed"].as_array().map(Vec::len).unwrap_or(0),
    ));
    if let Some(items) = status["presentation"]["items"].as_array() {
        for item in items {
            let id = item["taskId"].as_str().unwrap_or("?");
            let mut flags = String::new();
            if ahead.iter().any(|entry| entry == id) {
                flags.push_str(" ahead");
            }
            if behind.iter().any(|entry| entry == id) {
                flags.push_str(" behind");
            }
            if conflicted.iter().any(|entry| entry == id) {
                flags.push_str(" conflict-retained");
            }
            lines.push(format!(
                "item {id} state={}{flags}",
                item["state"].as_str().unwrap_or("?")
            ));
        }
    }
    lines.join("\n")
}

/// Help text shared by `remote <personal verb>` and the top-level
/// clone/fetch/pull/push verbs (DoD: examples and exit codes).
pub const PERSONAL_HELP: &str =
    "Usage: hodei-boards remote <add|list|clone|status|fetch|pull|push|sync> [options]\n\
       hodei-boards <clone|fetch|pull|push> [options]\n\n\
Personal remotes and copies without Git (HDB-365). A personal remote is a named\n\
Boards server space in a per-user registry under the Boards dirs; it never reads\n\
or alters the team-server profiles file, and it stores no secret (only the server\n\
URL, an optional CA bundle path, and the name of the environment variable that\n\
carries the token at run time).\n\n\
Commands:\n\
  add <name> <url> [--account <a>] [--source <s>] [--project <p>] [--ref <refname>]\n\
      [--token-env <VAR>] [--ca-cert <pem>] [--actor <name>] [--json]\n\
      Register a personal remote. Repeating the identical definition is\n\
      idempotent; repointing a name at another destination is refused.\n\
  list [--json]           List personal remotes (text or JSON, no secrets).\n\
  clone <remote>/<space> [--into <path>] [--token-env <VAR>] [--actor <name>]\n\
      [--yes] [--offline] [--json]\n\
      Create (or resume) a local project without Git for the selected space,\n\
      download its sources page by page and declare per-source coverage.\n\
      Afterwards prints a preview of existing catalogued directories that can\n\
      be associated with the space; --yes confirms the association. Previewing\n\
      writes nothing in the candidate directories.\n\
  status <remote> [--path <dir>] [--json]\n\
      Offline observation only: local pending (ahead), staged not yet\n\
      integrated (behind), conflicts retained, remote observed revision and\n\
      age. Opens no network connection.\n\
  fetch <remote> [--mode <mode>] [--dry-run] [--offline] [--token-env <VAR>]\n\
      [--actor <name>] [--json]\n\
      Stage paged downloads and advance the cursor; never modifies the\n\
      working tree. --dry-run previews the whole paged download and persists\n\
      nothing.\n\
  pull <remote> [--path <dir>] [--mode <mode>] [--allow <task-id>]... [--dry-run]\n\
      [--offline] [--token-env <VAR>] [--actor <name>] [--json]\n\
      Fetch, then integrate staged events through the field merge: conflicts\n\
      stay retained with their candidate and are never published. Assisted\n\
      mode integrates only --allow ids. --dry-run writes nothing.\n\
  push <remote> [--path <dir>] [--dry-run] [--offline] [--token-env <VAR>]\n\
      [--actor <name>] [--json]\n\
      Publish only pending items (never conflict-retained ones). Confirmation\n\
      is shown only with the remote receipt. Repeating the same push is\n\
      idempotent. boards push publishes board items, never code.\n\
  sync <remote> [--path <dir>] [--mode <mode>] [--dry-run] [--offline]\n\
      [--token-env <VAR>] [--actor <name>] [--json]\n\
      Chain fetch, pull and push for one remote with a result per stage;\n\
      a failed stage preserves pending work and the staged replica.\n\n\
Options:\n\
  --mode <manual|assisted|automatic|offline>  Sync mode (default manual).\n\
  --offline            Explicit offline: network commands fail typed\n\
                       (PERSONAL_REMOTE_OFFLINE) without opening the network.\n\
  --dry-run            Preview only; persist nothing.\n\
  --token-env <VAR>    Environment variable carrying the token.\n\
  --actor <name>       Acting principal name.\n\
  --json               Print the JSON document.\n\n\
Exit codes: 0 success; 1 operational failure (remote unreachable or refused,\n\
credential required, local storage); 2 invalid input (unknown remote,\n\
conflicting redefinition, explicit offline use of a network command).\n\
With the remote down or in explicit offline mode, fetch/pull/push fail typed\n\
(PERSONAL_REMOTE_UNAVAILABLE, or PERSONAL_REMOTE_OFFLINE for --offline)\n\
without losing local state; repeating a command converges without duplicating\neffects.\n";

/// Parsed command-line flags for the personal commands.
#[derive(Default)]
struct Flags {
    positional: Vec<String>,
    mode: Option<String>,
    token_env: Option<String>,
    actor: Option<String>,
    ca_cert: Option<String>,
    account: Option<String>,
    source: Option<String>,
    project: Option<String>,
    ref_name: Option<String>,
    path: Option<String>,
    into: Option<String>,
    allow: Vec<String>,
    json: bool,
    dry_run: bool,
    offline: bool,
    yes: bool,
}

fn parse_flags(args: &[String], command: &str) -> Result<Flags, PersonalRemoteError> {
    let mut flags = Flags::default();
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].clone();
        let value = |index: &mut usize| -> Result<String, PersonalRemoteError> {
            *index += 1;
            args.get(*index).cloned().ok_or_else(|| {
                PersonalRemoteError::InvalidInput(format!(
                    "option '{arg}' requires a value for remote {command}"
                ))
            })
        };
        match arg.as_str() {
            "--json" => flags.json = true,
            "--dry-run" => flags.dry_run = true,
            "--offline" => flags.offline = true,
            "--yes" | "--confirm" => flags.yes = true,
            "--mode" => flags.mode = Some(value(&mut index)?),
            "--token-env" => flags.token_env = Some(value(&mut index)?),
            "--actor" => flags.actor = Some(value(&mut index)?),
            "--ca-cert" => flags.ca_cert = Some(value(&mut index)?),
            "--account" => flags.account = Some(value(&mut index)?),
            "--source" => flags.source = Some(value(&mut index)?),
            "--project" => flags.project = Some(value(&mut index)?),
            "--ref" => flags.ref_name = Some(value(&mut index)?),
            "--path" => flags.path = Some(value(&mut index)?),
            "--into" => flags.into = Some(value(&mut index)?),
            "--allow" => flags.allow.push(value(&mut index)?),
            other if other.starts_with('-') => {
                return Err(PersonalRemoteError::InvalidInput(format!(
                    "unknown option '{other}' for remote {command}"
                )));
            }
            other => flags.positional.push(other.to_string()),
        }
        index += 1;
    }
    Ok(flags)
}

fn parse_mode(flags: &Flags) -> Result<SyncMode, PersonalRemoteError> {
    match flags.mode.as_deref() {
        None | Some("manual") => Ok(SyncMode::Manual),
        Some("assisted") => Ok(SyncMode::Assisted),
        Some("automatic") => Ok(SyncMode::Automatic),
        Some("offline") => Ok(SyncMode::Offline),
        Some(other) => Err(PersonalRemoteError::InvalidInput(format!(
            "unknown sync mode '{other}' (manual, assisted, automatic, offline)"
        ))),
    }
}

fn runtime_block<F: std::future::Future>(future: F) -> Result<F::Output, PersonalRemoteError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            PersonalRemoteError::Storage(format!("cannot start the runtime: {error}"))
        })?;
    Ok(runtime.block_on(future))
}

fn now_unix() -> i64 {
    crate::federation::now_unix()
}

/// Registry, states and the paths they were loaded from.
struct Loaded {
    remotes_path: PathBuf,
    states_path: PathBuf,
    file: PersonalRemotesFile,
    states: PersonalStatesFile,
}

fn load_all() -> Result<Loaded, PersonalRemoteError> {
    let remotes_path = remotes_file_path()?;
    let states_path = states_file_path(&remotes_path);
    Ok(Loaded {
        file: load_remotes(&remotes_path)?,
        states: load_states(&states_path)?,
        remotes_path,
        states_path,
    })
}

impl Loaded {
    fn state_mut(&mut self, remote_name: &str) -> &mut PersonalSyncState {
        self.states
            .remotes
            .entry(remote_name.to_string())
            .or_default()
    }

    fn save_states(&self) -> Result<(), PersonalRemoteError> {
        save_states(&self.states_path, &self.states)
    }

    fn save_remotes(&self) -> Result<(), PersonalRemoteError> {
        save_remotes(&self.remotes_path, &self.file)
    }
}

fn store_path_for(remote: &PersonalRemote) -> Result<PathBuf, PersonalRemoteError> {
    let (account, _, source) = remote.space().ok_or_else(|| {
        PersonalRemoteError::InvalidInput(format!(
            "remote '{}' has no selected space yet; run clone <remote>/<space> first",
            remote.name
        ))
    })?;
    let dirs = app_dirs().map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot resolve user dirs: {error}"))
    })?;
    sync_store_path(&dirs, account, source, &remote.ref_name)
}

/// Builds the composition for a remote from its stored token
/// source, returning the composition, the acting principal and
/// the token-variable name (never the token itself).
async fn composition_for(
    remote: &PersonalRemote,
    flags: &Flags,
) -> Result<(PersonalComposition, String), PersonalRemoteError> {
    let actor = resolve_actor(remote, flags.actor.as_deref());
    validate_segment(&actor, "actor")?;
    let (token, token_var) = resolve_token(remote, flags.token_env.as_deref())?;
    let path = store_path_for(remote)?;
    let composition = build_composition(remote, &actor, &token, &token_var, &path).await?;
    Ok((composition, actor))
}

/// Resolves the local project for pull/push/status: an explicit
/// --path, the path bound by clone, or the current directory when
/// it opens as a project.
fn resolve_project(
    remote: &PersonalRemote,
    flags: &Flags,
) -> Result<Option<PathBuf>, PersonalRemoteError> {
    if let Some(path) = &flags.path {
        return Ok(Some(PathBuf::from(path)));
    }
    if let Some(path) = &remote.local_path {
        return Ok(Some(PathBuf::from(path)));
    }
    let cwd = std::env::current_dir().map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot resolve current dir: {error}"))
    })?;
    if ProjectContext::open(&cwd).is_ok() {
        return Ok(Some(cwd));
    }
    Ok(None)
}

fn coverage_word(coverage: hodei_boards_core::CoverageStatus) -> &'static str {
    match coverage {
        hodei_boards_core::CoverageStatus::Complete => "complete",
        hodei_boards_core::CoverageStatus::Partial => "partial",
        hodei_boards_core::CoverageStatus::Unknown => "unknown",
    }
}

fn fetch_report_json(report: &crate::federation::FetchReport) -> Value {
    json!({
        "sourceHrn": report.source_hrn.canonical(),
        "refName": report.ref_name,
        "alreadyUpToDate": report.already_up_to_date,
        "applied": report.applied,
        "tombstonesApplied": report.tombstones_applied,
        "duplicatesSkipped": report.duplicates_skipped,
        "cursorBefore": report.cursor_before,
        "cursorAfter": report.cursor_after,
        "revision": report.revision.as_ref().map(ToString::to_string),
        "coverage": coverage_word(report.coverage),
        "needsRebuild": report.needs_rebuild,
    })
}

async fn stage_fetch(
    composition: &PersonalComposition,
    remote: &PersonalRemote,
    mode: SyncMode,
    dry_run: bool,
) -> Result<Value, PersonalRemoteError> {
    let policy = SyncPolicy::new(mode).with_dry_run(dry_run);
    let advance = composition
        .sync
        .sync_fetch(
            &composition.context,
            &composition.source_hrn,
            &remote.ref_name,
            now_unix(),
            &policy,
        )
        .await
        .map_err(PersonalRemoteError::from)?;
    Ok(json!({
        "networkOpened": advance.network_opened,
        "dryRun": advance.dry_run,
        "provisional": advance.provisional,
        "skippedReason": advance.skipped_reason,
        "report": advance.report.as_ref().map(fetch_report_json),
        "stagedCount": advance.staged.len(),
    }))
}

async fn staged_events(
    composition: &PersonalComposition,
    remote: &PersonalRemote,
) -> Result<Vec<RemoteEvent>, PersonalRemoteError> {
    let (account, _, source) = remote.space().expect("selected space checked by caller");
    let key = SyncCursorKey::new(account, composition.source_hrn.clone(), &remote.ref_name)
        .map_err(|error| {
            PersonalRemoteError::InvalidInput(format!("invalid cursor key: {error}"))
        })?;
    let _ = source;
    composition
        .store
        .staged_events(&key)
        .await
        .map_err(|error| {
            PersonalRemoteError::Storage(format!("cannot read staged replica: {error}"))
        })
}

fn print_json_or_text(flags: &Flags, value: &Value, text: &str) {
    if flags.json {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
        );
    } else {
        println!("{text}");
    }
}

fn cmd_add(args: &[String]) -> Result<(), PersonalRemoteError> {
    let flags = parse_flags(args, "add")?;
    let [name, url] = flags.positional.as_slice() else {
        return Err(PersonalRemoteError::InvalidInput(
            "remote add requires <name> <url>".to_string(),
        ));
    };
    let mut loaded = load_all()?;
    let remote = PersonalRemote {
        name: name.clone(),
        server: url.clone(),
        ca_cert: flags.ca_cert.clone(),
        token_env: flags.token_env.clone(),
        actor: flags.actor.clone(),
        account: flags.account.clone(),
        project: flags.project.clone(),
        source: flags.source.clone(),
        ref_name: flags
            .ref_name
            .clone()
            .unwrap_or_else(|| DEFAULT_REF.to_string()),
        local_path: None,
    };
    let stored = add_remote(&mut loaded.file, remote)?.clone();
    loaded.save_remotes()?;
    let text = format!(
        "remote {} server={} space={}/{}/{} ref={}",
        stored.name,
        stored.server,
        stored.account.as_deref().unwrap_or("-"),
        stored.project.as_deref().unwrap_or("-"),
        stored.source.as_deref().unwrap_or("-"),
        stored.ref_name
    );
    print_json_or_text(&flags, &stored.to_json(), &text);
    Ok(())
}

fn cmd_list(args: &[String]) -> Result<(), PersonalRemoteError> {
    let flags = parse_flags(args, "list")?;
    if !flags.positional.is_empty() {
        return Err(PersonalRemoteError::InvalidInput(
            "remote list takes no arguments".to_string(),
        ));
    }
    let loaded = load_all()?;
    let value = json!({
        "remotes": loaded.file.remotes.iter().map(PersonalRemote::to_json).collect::<Vec<_>>(),
    });
    let mut lines: Vec<String> = loaded
        .file
        .remotes
        .iter()
        .map(|remote| {
            format!(
                "remote {} server={} space={}/{}/{} ref={} local={}",
                remote.name,
                remote.server,
                remote.account.as_deref().unwrap_or("-"),
                remote.project.as_deref().unwrap_or("-"),
                remote.source.as_deref().unwrap_or("-"),
                remote.ref_name,
                remote.local_path.as_deref().unwrap_or("-")
            )
        })
        .collect();
    if lines.is_empty() {
        lines.push("no personal remotes configured".to_string());
    }
    print_json_or_text(&flags, &value, &lines.join("\n"));
    Ok(())
}

fn cmd_fetch(args: &[String]) -> Result<(), PersonalRemoteError> {
    let flags = parse_flags(args, "fetch")?;
    let [name] = flags.positional.as_slice() else {
        return Err(PersonalRemoteError::InvalidInput(
            "remote fetch requires <remote>".to_string(),
        ));
    };
    let loaded = load_all()?;
    let remote = find_remote(&loaded.file, name)?.clone();
    if flags.offline {
        return Err(PersonalRemoteError::Offline);
    }
    let mode = parse_mode(&flags)?;
    let (composition, _actor) = runtime_block(composition_for(&remote, &flags))??;
    let report = runtime_block(stage_fetch(&composition, &remote, mode, flags.dry_run))??;
    let fetch = report["report"].clone();
    let text = format!(
        "fetch remote={} applied={} tombstones={} duplicates={} cursor={}->{} coverage={} needsRebuild={} dryRun={} networkOpened={}",
        remote.name,
        fetch["applied"].as_u64().unwrap_or(0),
        fetch["tombstonesApplied"].as_u64().unwrap_or(0),
        fetch["duplicatesSkipped"].as_u64().unwrap_or(0),
        fetch["cursorBefore"].as_u64().unwrap_or(0),
        fetch["cursorAfter"].as_u64().unwrap_or(0),
        fetch["coverage"].as_str().unwrap_or("?"),
        fetch["needsRebuild"].as_bool().unwrap_or(false),
        report["dryRun"].as_bool().unwrap_or(false),
        report["networkOpened"].as_bool().unwrap_or(false),
    );
    print_json_or_text(
        &flags,
        &json!({ "remote": remote.name, "fetch": report }),
        &text,
    );
    Ok(())
}

/// Runs the pull integration stage (no network of its own beyond
/// the caller's fetch): merges intersecting items, materializes
/// staged-only items, and advances the integrated sequence.
fn run_pull_stage(
    composition: &PersonalComposition,
    remote: &PersonalRemote,
    actor: &str,
    project: &ProjectContext,
    flags: &Flags,
    state: &mut PersonalSyncState,
) -> Result<Value, PersonalRemoteError> {
    // One runtime for the whole stage: composition_for already
    // ran on its own runtime, and futures here are store reads.
    let staged = runtime_block(staged_events(composition, remote))??;
    let mode = parse_mode(flags)?;
    let effective: Vec<RemoteEvent> = if mode == SyncMode::Assisted {
        let allow: BTreeSet<String> = flags.allow.iter().cloned().collect();
        staged
            .into_iter()
            .filter(|event| allow.contains(event.item_id()))
            .collect()
    } else {
        staged
    };
    let key_material = effective
        .iter()
        .map(|event| {
            format!(
                "{}:{}",
                event.item_id(),
                event
                    .kind()
                    .content()
                    .map(content_digest)
                    .unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("|");
    let operation_id = format!(
        "personal-pull-{}-{}",
        remote.name,
        &sha256_hex(key_material.as_bytes())[..16]
    );
    let outcome = integrate_pull(project, actor, &operation_id, &effective, state, now_unix())?;
    let cursor_after = runtime_block(async {
        let (account, _, _) = remote.space().expect("selected space");
        let key = SyncCursorKey::new(account, composition.source_hrn.clone(), &remote.ref_name)
            .map_err(|error| {
                PersonalRemoteError::InvalidInput(format!("invalid cursor key: {error}"))
            })?;
        composition
            .store
            .load_cursor(&key)
            .await
            .map_err(|error| {
                PersonalRemoteError::Storage(format!("cannot read sync cursor: {error}"))
            })
            .map(|cursor| cursor.map_or(0, |cursor| cursor.sequence()))
    })??;
    state.integrated_sequence = state.integrated_sequence.max(cursor_after);
    Ok(json!({
        "converged": outcome.converged,
        "conflicted": outcome.conflicted,
        "materialized": outcome.materialized,
        "integratedSequence": state.integrated_sequence,
        "report": outcome.report,
    }))
}

fn cmd_pull(args: &[String]) -> Result<(), PersonalRemoteError> {
    let flags = parse_flags(args, "pull")?;
    let [name] = flags.positional.as_slice() else {
        return Err(PersonalRemoteError::InvalidInput(
            "remote pull requires <remote>".to_string(),
        ));
    };
    let mut loaded = load_all()?;
    let remote = find_remote(&loaded.file, name)?.clone();
    if flags.offline {
        return Err(PersonalRemoteError::Offline);
    }
    let mode = parse_mode(&flags)?;
    let project_path = resolve_project(&remote, &flags)?.ok_or_else(|| {
        PersonalRemoteError::InvalidInput(format!(
            "remote '{name}' has no local project; clone it first or pass --path <dir>"
        ))
    })?;
    let project = open_project(&project_path)?;
    let (composition, actor) = runtime_block(composition_for(&remote, &flags))??;
    let fetch_report = runtime_block(stage_fetch(&composition, &remote, mode, flags.dry_run))??;
    if flags.dry_run {
        let staged = runtime_block(staged_events(&composition, &remote))??;
        let local = scan_local_tasks(&project)?;
        let (latest, _) = latest_staged(&staged);
        let merge_ids: Vec<String> = latest
            .keys()
            .filter(|id| local.contains_key(id.as_str()))
            .cloned()
            .collect();
        let materialize_ids: Vec<String> = latest
            .keys()
            .filter(|id| !local.contains_key(id.as_str()))
            .cloned()
            .collect();
        let value = json!({
            "remote": remote.name,
            "dryRun": true,
            "fetch": fetch_report,
            "wouldIntegrate": { "merge": merge_ids, "materialize": materialize_ids },
        });
        let text = format!(
            "pull remote={} dryRun=true wouldMerge={} wouldMaterialize={} nothingWritten=true",
            remote.name,
            value["wouldIntegrate"]["merge"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0),
            value["wouldIntegrate"]["materialize"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0),
        );
        print_json_or_text(&flags, &value, &text);
        return Ok(());
    }
    let state = loaded.state_mut(&remote.name);
    let pull = run_pull_stage(&composition, &remote, &actor, &project, &flags, state)?;
    loaded.save_states()?;
    let text = format!(
        "pull remote={} converged={} conflicted={} materialized={} integratedSequence={}",
        remote.name,
        pull["converged"].as_array().map(Vec::len).unwrap_or(0),
        pull["conflicted"].as_array().map(Vec::len).unwrap_or(0),
        pull["materialized"].as_array().map(Vec::len).unwrap_or(0),
        pull["integratedSequence"].as_u64().unwrap_or(0),
    );
    print_json_or_text(
        &flags,
        &json!({ "remote": remote.name, "fetch": fetch_report, "pull": pull }),
        &text,
    );
    Ok(())
}

fn cmd_push(args: &[String]) -> Result<(), PersonalRemoteError> {
    let flags = parse_flags(args, "push")?;
    let [name] = flags.positional.as_slice() else {
        return Err(PersonalRemoteError::InvalidInput(
            "remote push requires <remote>".to_string(),
        ));
    };
    let mut loaded = load_all()?;
    let remote = find_remote(&loaded.file, name)?.clone();
    if flags.offline {
        return Err(PersonalRemoteError::Offline);
    }
    let project_path = resolve_project(&remote, &flags)?.ok_or_else(|| {
        PersonalRemoteError::InvalidInput(format!(
            "remote '{name}' has no local project; clone it first or pass --path <dir>"
        ))
    })?;
    let project = open_project(&project_path)?;
    let (composition, actor) = runtime_block(composition_for(&remote, &flags))??;
    let state = loaded.state_mut(&remote.name);
    let outcome = runtime_block(push_pending(
        &composition,
        &remote,
        &actor,
        &project,
        state,
        flags.dry_run,
    ))??;
    if outcome.receipt.is_some() {
        loaded.save_states()?;
    }
    let value = json!({
        "remote": remote.name,
        "dryRun": flags.dry_run,
        "pending": outcome.pending,
        "receipt": outcome.receipt,
    });
    let text = match &outcome.receipt {
        Some(receipt) => format!(
            "push remote={} published={} receiptIdempotencyKey={} generation={} sequences={} state=confirmed",
            remote.name,
            outcome.pending.len(),
            receipt["idempotencyKey"].as_str().unwrap_or("?"),
            receipt["generation"].as_i64().unwrap_or(0),
            receipt["sequences"]
                .as_array()
                .map(|items| items
                    .iter()
                    .filter_map(Value::as_u64)
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(","))
                .unwrap_or_default(),
        ),
        None => format!(
            "push remote={} pending={} receipt=none{}",
            remote.name,
            outcome.pending.len(),
            if flags.dry_run { " dryRun=true" } else { "" }
        ),
    };
    print_json_or_text(&flags, &value, &text);
    Ok(())
}

fn cmd_status(args: &[String]) -> Result<(), PersonalRemoteError> {
    let flags = parse_flags(args, "status")?;
    let [name] = flags.positional.as_slice() else {
        return Err(PersonalRemoteError::InvalidInput(
            "remote status requires <remote>".to_string(),
        ));
    };
    let loaded = load_all()?;
    let remote = find_remote(&loaded.file, name)?.clone();
    // Offline by construction: the store is opened locally and
    // no adapter or HTTP client is built.
    let project = match resolve_project(&remote, &flags)? {
        Some(path) => Some(open_project(&path)?),
        None => None,
    };
    let state = loaded
        .states
        .remotes
        .get(&remote.name)
        .cloned()
        .unwrap_or_default();
    let path = store_path_for(&remote)?;
    let store = SqliteOperationStore::open_local(&path).map_err(|error| {
        PersonalRemoteError::Storage(format!(
            "cannot open local sync store {}: {error}",
            path.display()
        ))
    })?;
    let value = runtime_block(status_json(
        &store,
        &remote,
        project.as_ref(),
        &state,
        now_unix(),
    ))??;
    let text = status_text(&value);
    print_json_or_text(&flags, &value, &text);
    Ok(())
}

/// One existing catalogued directory that may belong to a cloned
/// space (the P435 association preview row).
fn catalog_candidates(
    dirs: &BoardsDirs,
    account: &str,
    project: &str,
    source: &str,
    exclude: &Path,
) -> Vec<Value> {
    let catalog = match LocalCatalog::load(dirs) {
        Ok(catalog) => catalog,
        Err(_) => return Vec::new(),
    };
    let source_key = source_hrn(account, source)
        .map(|hrn| hrn.canonical())
        .unwrap_or_default();
    let mut rows: Vec<Value> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut consider = |slug: &str, source_key_row: &str, matched: bool, rows: &mut Vec<Value>| {
        if !matched {
            return;
        }
        let path = dirs
            .managed_project_path(slug)
            .unwrap_or_else(|_| PathBuf::from(slug));
        if path == exclude {
            return;
        }
        let key = path.display().to_string();
        if !seen.insert(key.clone()) {
            return;
        }
        rows.push(json!({
            "slug": slug,
            "path": key,
            "sourceKey": source_key_row,
        }));
    };
    for entry in catalog.projects() {
        let matched = entry.slug == project
            || entry.alias.as_deref() == Some(project)
            || entry.hrn.resource_path() == project;
        let key = entry.hrn.canonical();
        consider(&entry.slug, &key, matched, &mut rows);
    }
    for entry in catalog.locals() {
        let matched = entry.slug == project || entry.source_key == source_key;
        consider(&entry.slug, &entry.source_key.clone(), matched, &mut rows);
    }
    rows
}

/// Refuses to rebind an already-bound remote to another space or
/// local path by clone. The per-remote sync state (agreed
/// digests, retained conflicts, integrated sequence) is keyed by
/// remote name, so silently rebinding the name to a second space
/// would mix the first space's digests into the second. Binding
/// still-empty fields and repeating the identical clone (same
/// space, same path: the resume case) converge.
fn ensure_clone_binding(
    existing: &PersonalRemote,
    account: &str,
    project: &str,
    source: &str,
    target: &Path,
) -> Result<(), PersonalRemoteError> {
    let field_conflicts = |current: &Option<String>, incoming: &str| {
        current.as_deref().is_some_and(|value| value != incoming)
    };
    if field_conflicts(&existing.account, account)
        || field_conflicts(&existing.project, project)
        || field_conflicts(&existing.source, source)
    {
        return Err(PersonalRemoteError::Conflict(format!(
            "remote '{}' is already bound to space {}/{}/{}; refusing to rebind it to {account}/{project}/{source} by clone (register another remote name for the other space)",
            existing.name,
            existing.account.as_deref().unwrap_or("-"),
            existing.project.as_deref().unwrap_or("-"),
            existing.source.as_deref().unwrap_or("-")
        )));
    }
    if let Some(bound) = &existing.local_path {
        if Path::new(bound) != target {
            return Err(PersonalRemoteError::Conflict(format!(
                "remote '{}' is already bound to local project {bound}; refusing to rebind it to {} by clone (register another remote name or clone into the bound path)",
                existing.name,
                target.display()
            )));
        }
    }
    Ok(())
}

fn cmd_clone(args: &[String]) -> Result<(), PersonalRemoteError> {
    let flags = parse_flags(args, "clone")?;
    let [spec] = flags.positional.as_slice() else {
        return Err(PersonalRemoteError::InvalidInput(
            "clone requires <remote>/<space>".to_string(),
        ));
    };
    let (remote_name, space_segment) = spec.split_once('/').ok_or_else(|| {
        PersonalRemoteError::InvalidInput(format!(
            "clone target {spec:?} must look like <remote>/<space>"
        ))
    })?;
    let mut loaded = load_all()?;
    let mut remote = find_remote(&loaded.file, remote_name)?.clone();
    if flags.offline {
        return Err(PersonalRemoteError::Offline);
    }
    let (token, _token_var) = resolve_token(&remote, flags.token_env.as_deref())?;
    let discovery = runtime_block(fetch_discovery(
        &remote.server,
        remote.ca_cert.as_deref(),
        Some(&token),
    ))??;
    // Select exactly one space for the segment: homonymous
    // matches are an explicit selection error, never a guess.
    let triple: (String, String, String) = {
        let mut matches_found: Vec<(String, String, String)> = Vec::new();
        if let ServerDiscovery::Document(document) = &discovery {
            for space in &document.spaces {
                let joined = format!("{}/{}/{}", space.account, space.project, space.source);
                if space_segment == space.account
                    || space_segment == space.project
                    || space_segment == space.source
                    || space_segment == joined
                {
                    let triple = (
                        space.account.clone(),
                        space.project.clone(),
                        space.source.clone(),
                    );
                    if !matches_found.contains(&triple) {
                        matches_found.push(triple);
                    }
                }
            }
        }
        match matches_found.len() {
            1 => matches_found.into_iter().next().expect("one match"),
            0 => match remote.space() {
                Some((account, project, source))
                    if space_segment == account
                        || space_segment == project
                        || space_segment == source =>
                {
                    (account.to_string(), project.to_string(), source.to_string())
                }
                _ => {
                    let available = match &discovery {
                        ServerDiscovery::Document(document) => document
                            .spaces
                            .iter()
                            .map(|space| {
                                format!("{}/{}/{}", space.account, space.project, space.source)
                            })
                            .collect::<Vec<_>>()
                            .join(", "),
                        ServerDiscovery::Legacy => {
                            "legacy server without discovery; store the space with remote add --account/--project/--source".to_string()
                        }
                    };
                    return Err(PersonalRemoteError::NotFound(format!(
                        "space segment {space_segment:?} matches no discovered space of remote '{remote_name}' (available: {available})"
                    )));
                }
            },
            _ => {
                return Err(PersonalRemoteError::InvalidInput(format!(
                    "space segment {space_segment:?} is ambiguous on remote '{remote_name}': {} match; name the exact space",
                    matches_found
                        .iter()
                        .map(|(a, p, s)| format!("{a}/{p}/{s}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
    };
    let (account, project, source) = triple;
    let target: PathBuf = match &flags.into {
        Some(into) => PathBuf::from(into),
        None => {
            let cwd = std::env::current_dir().map_err(|error| {
                PersonalRemoteError::Storage(format!("cannot resolve current dir: {error}"))
            })?;
            cwd.join(validate_segment(&project, "space project")?)
        }
    };
    let target = if target.is_absolute() {
        target
    } else {
        std::env::current_dir()
            .map_err(|error| {
                PersonalRemoteError::Storage(format!("cannot resolve current dir: {error}"))
            })?
            .join(target)
    };
    // Same repoint rule as `add`: a name already bound to another
    // space or local path refuses before anything is rebound,
    // created or saved; the identical repeat clone resumes.
    ensure_clone_binding(&remote, &account, &project, &source, &target)?;
    // Bind the selected identity and, below, the local path in
    // the registry before downloading, so an interrupted clone
    // resumes against the same space instead of re-selecting.
    {
        let entry = loaded
            .file
            .remotes
            .iter_mut()
            .find(|entry| entry.name == remote_name)
            .expect("remote located");
        entry.account = Some(account.clone());
        entry.project = Some(project.clone());
        entry.source = Some(source.clone());
    }
    remote.account = Some(account.clone());
    remote.project = Some(project.clone());
    remote.source = Some(source.clone());
    let created = !target.exists();
    if created {
        initialize_project(
            &target,
            &InitOptions {
                project_name: project.clone(),
                no_git: true,
                ..InitOptions::default()
            },
        )
        .map_err(|error| {
            PersonalRemoteError::Storage(format!(
                "cannot create local project at {}: {error}",
                target.display()
            ))
        })?;
    } else {
        open_project(&target)?;
    }
    {
        let entry = loaded
            .file
            .remotes
            .iter_mut()
            .find(|entry| entry.name == remote_name)
            .expect("remote located");
        entry.local_path = Some(target.display().to_string());
    }
    remote.local_path = Some(target.display().to_string());
    loaded.save_remotes()?;
    let (composition, _actor) = runtime_block(composition_for(&remote, &flags))??;
    let now = now_unix();
    let outcomes = runtime_block(composition.sync.fetch_all_many(
        &composition.context,
        &[(composition.source_hrn.clone(), remote.ref_name.clone())],
        now,
    ))?;
    let project_ctx = open_project(&target)?;
    let staged = runtime_block(staged_events(&composition, &remote))??;
    let dirs = app_dirs().map_err(|error| {
        PersonalRemoteError::Storage(format!("cannot resolve user dirs: {error}"))
    })?;
    let candidates = catalog_candidates(&dirs, &account, &project, &source, &target);
    // State mutation is scoped so the registry can be saved
    // afterwards; only the outcome values escape the block.
    let (materialized, source_rows, any_failed, associations) = {
        let state = loaded.state_mut(&remote.name);
        let materialized = materialize_staged(&project_ctx, &staged, state, &BTreeSet::new())?;
        let mut any_failed = false;
        let mut source_rows = Vec::new();
        for outcome in &outcomes {
            match &outcome.result {
                Ok(report) => {
                    state.integrated_sequence = state.integrated_sequence.max(report.cursor_after);
                    source_rows.push(json!({
                        "sourceHrn": outcome.source_hrn.canonical(),
                        "refName": outcome.ref_name,
                        "ok": true,
                        "report": fetch_report_json(report),
                    }));
                }
                Err(error) => {
                    any_failed = true;
                    source_rows.push(json!({
                        "sourceHrn": outcome.source_hrn.canonical(),
                        "refName": outcome.ref_name,
                        "ok": false,
                        "error": error.to_string(),
                    }));
                }
            }
        }
        if flags.yes {
            for row in &candidates {
                if let Some(path) = row["path"].as_str() {
                    if !state.associations.iter().any(|entry| entry == path) {
                        state.associations.push(path.to_string());
                    }
                }
            }
        }
        (
            materialized,
            source_rows,
            any_failed,
            state.associations.clone(),
        )
    };
    loaded.save_states()?;
    let value = json!({
        "remote": remote.name,
        "space": { "account": account, "project": project, "source": source },
        "localPath": target.display().to_string(),
        "created": created,
        "sources": source_rows,
        "materialized": materialized,
        "associationPreview": candidates,
        "associationsConfirmed": flags.yes,
        "associations": associations,
    });
    let mut text = format!(
        "clone remote={} space={}/{}/{} local={} created={}",
        remote.name,
        account,
        project,
        source,
        target.display(),
        created
    );
    for row in &source_rows {
        if row["ok"].as_bool().unwrap_or(false) {
            let report = &row["report"];
            text.push_str(&format!(
                "\nsource {} ref={} applied={} cursor={}->{} coverage={} needsRebuild={}",
                row["sourceHrn"].as_str().unwrap_or("?"),
                row["refName"].as_str().unwrap_or("?"),
                report["applied"].as_u64().unwrap_or(0),
                report["cursorBefore"].as_u64().unwrap_or(0),
                report["cursorAfter"].as_u64().unwrap_or(0),
                report["coverage"].as_str().unwrap_or("?"),
                report["needsRebuild"].as_bool().unwrap_or(false),
            ));
        } else {
            text.push_str(&format!(
                "\nsource {} ref={} failed error={}",
                row["sourceHrn"].as_str().unwrap_or("?"),
                row["refName"].as_str().unwrap_or("?"),
                row["error"].as_str().unwrap_or("?")
            ));
        }
    }
    text.push_str(&format!(
        "\nmaterialized={} associationPreview={} associationsConfirmed={}",
        materialized.len(),
        candidates.len(),
        flags.yes
    ));
    print_json_or_text(&flags, &value, &text);
    if any_failed {
        return Err(PersonalRemoteError::Unavailable(
            "clone incomplete: at least one source failed; completed sources stay staged and pending sources keep their state (see status)".to_string(),
        ));
    }
    Ok(())
}

fn cmd_sync(args: &[String]) -> Result<(), PersonalRemoteError> {
    let flags = parse_flags(args, "sync")?;
    let [name] = flags.positional.as_slice() else {
        return Err(PersonalRemoteError::InvalidInput(
            "remote sync requires <remote>".to_string(),
        ));
    };
    let mut loaded = load_all()?;
    let remote = find_remote(&loaded.file, name)?.clone();
    if flags.offline {
        return Err(PersonalRemoteError::Offline);
    }
    let mode = parse_mode(&flags)?;
    let project_path = resolve_project(&remote, &flags)?.ok_or_else(|| {
        PersonalRemoteError::InvalidInput(format!(
            "remote '{name}' has no local project; clone it first or pass --path <dir>"
        ))
    })?;
    let project = open_project(&project_path)?;
    let (composition, actor) = runtime_block(composition_for(&remote, &flags))??;
    let mut stages = json!({});
    let mut failure: Option<PersonalRemoteError> = None;
    match runtime_block(stage_fetch(&composition, &remote, mode, flags.dry_run)) {
        Ok(Ok(fetch_report)) => {
            stages["fetch"] = fetch_report;
        }
        Ok(Err(error)) => {
            stages["fetch"] = json!({ "error": error.to_string(), "code": error.code() });
            failure = Some(error);
        }
        Err(error) => {
            stages["fetch"] = json!({ "error": error.to_string(), "code": error.code() });
            failure = Some(error);
        }
    }
    if failure.is_none() && !flags.dry_run {
        let state = loaded.state_mut(&remote.name);
        match run_pull_stage(&composition, &remote, &actor, &project, &flags, state) {
            Ok(pull) => {
                stages["pull"] = pull;
                if let Err(error) = loaded.save_states() {
                    failure = Some(error);
                }
            }
            Err(error) => {
                stages["pull"] = json!({ "error": error.to_string(), "code": error.code() });
                failure = Some(error);
            }
        }
    }
    if failure.is_none() && flags.dry_run {
        // A dry run previews fetch and push only; the pull stage
        // is skipped, never previewed, so say so instead of
        // implying the whole chain was previewed.
        stages["pull"] = json!({
            "skipped": true,
            "reason": "dry-run previews fetch and push only; pull integration is not previewed",
        });
    }
    if failure.is_none() {
        let state = loaded.state_mut(&remote.name);
        match runtime_block(push_pending(
            &composition,
            &remote,
            &actor,
            &project,
            state,
            flags.dry_run,
        )) {
            Ok(Ok(outcome)) => {
                stages["push"] = json!({
                    "pending": outcome.pending,
                    "receipt": outcome.receipt,
                });
                if stages["push"]["receipt"].is_object() {
                    if let Err(error) = loaded.save_states() {
                        failure = Some(error);
                    }
                }
            }
            Ok(Err(error)) => {
                stages["push"] = json!({ "error": error.to_string(), "code": error.code() });
                failure = Some(error);
            }
            Err(error) => {
                stages["push"] = json!({ "error": error.to_string(), "code": error.code() });
                failure = Some(error);
            }
        }
    }
    let value = json!({
        "remote": remote.name,
        "dryRun": flags.dry_run,
        "stages": stages,
        "ok": failure.is_none(),
    });
    let stage_word = |stage: &str, stages: &Value| -> String {
        let entry = &stages[stage];
        if entry["skipped"].as_bool() == Some(true) {
            format!("{stage}=skipped(dry-run)")
        } else if entry.is_null() {
            format!("{stage}=skipped")
        } else if let Some(error) = entry["error"].as_str() {
            format!("{stage}=failed({error})")
        } else {
            format!("{stage}=ok")
        }
    };
    let text = format!(
        "sync remote={} {} {} {} dryRun={}",
        remote.name,
        stage_word("fetch", &value["stages"]),
        stage_word("pull", &value["stages"]),
        stage_word("push", &value["stages"]),
        flags.dry_run
    );
    print_json_or_text(&flags, &value, &text);
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Runs one personal-remote command. The first argument is the
/// verb (`add`, `list`, `clone`, `status`, `fetch`, `pull`,
/// `push` or `sync`); the top-level clone/fetch/pull/push verbs
/// and the `remote` subcommands share this entry point.
pub fn run(args: &[String]) -> ExitCode {
    let Some(verb) = args.first().map(String::as_str) else {
        print!("{PERSONAL_HELP}");
        return ExitCode::SUCCESS;
    };
    if matches!(verb, "-h" | "--help" | "help")
        || args.iter().any(|arg| arg == "-h" || arg == "--help")
    {
        print!("{PERSONAL_HELP}");
        return ExitCode::SUCCESS;
    }
    let result = match verb {
        "add" => cmd_add(&args[1..]),
        "list" => cmd_list(&args[1..]),
        "clone" => cmd_clone(&args[1..]),
        "status" => cmd_status(&args[1..]),
        "fetch" => cmd_fetch(&args[1..]),
        "pull" => cmd_pull(&args[1..]),
        "push" => cmd_push(&args[1..]),
        "sync" => cmd_sync(&args[1..]),
        other => Err(PersonalRemoteError::InvalidInput(format!(
            "unknown personal remote command '{other}' (see 'hodei-boards remote --help')"
        ))),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {}: {error}", error.code());
            ExitCode::from(error.exit_code())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_core::SourceRevision;

    fn sample_remote(server: &str) -> PersonalRemote {
        PersonalRemote {
            name: "origin".to_string(),
            server: server.to_string(),
            ca_cert: None,
            token_env: Some("HDB365_TEST_TOKEN".to_string()),
            actor: Some("alice".to_string()),
            account: Some("acme".to_string()),
            project: Some("proj".to_string()),
            source: Some("src-a".to_string()),
            ref_name: DEFAULT_REF.to_string(),
            local_path: None,
        }
    }

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-hdb365-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp root");
        root
    }

    fn temp_project(tag: &str) -> PathBuf {
        let root = temp_root(tag).join("project");
        initialize_project(
            &root,
            &InitOptions {
                project_name: "Personal Test".to_string(),
                no_git: true,
                ..InitOptions::default()
            },
        )
        .expect("init project");
        root
    }

    const TASK_CONTENT: &str = "---\nid: TASK-1\ntitle: Alpha\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n\n- [ ] criterion one\n\n## Comments\n\n<!-- COMMENTS:BEGIN -->\nauthor: alice\ncreated: 2026-01-02 10:00\n---\nbase note\n---\n<!-- COMMENTS:END -->\n";

    #[test]
    fn add_is_idempotent_and_repointing_conflicts() {
        let mut file = PersonalRemotesFile::default();
        let first = add_remote(&mut file, sample_remote("http://127.0.0.1:6420"))
            .expect("first add")
            .clone();
        assert_eq!(file.remotes.len(), 1);
        let again = add_remote(&mut file, sample_remote("http://127.0.0.1:6420"))
            .expect("idempotent re-add")
            .clone();
        assert_eq!(again, first);
        assert_eq!(file.remotes.len(), 1, "re-add must not duplicate");
        let error = add_remote(&mut file, sample_remote("http://127.0.0.1:6421"))
            .expect_err("repoint must conflict");
        assert_eq!(error.code(), "PERSONAL_REMOTE_CONFLICT");
        assert_eq!(error.exit_code(), 2);
        let bad_name = PersonalRemote {
            name: "../escape".to_string(),
            ..sample_remote("http://127.0.0.1:6420")
        };
        let error = add_remote(&mut file, bad_name).expect_err("bad name refused");
        assert_eq!(error.code(), "PERSONAL_REMOTE_INVALID_INPUT");
    }

    #[test]
    fn add_fills_empty_space_fields_and_refuses_set_field_changes() {
        let mut file = PersonalRemotesFile::default();
        let mut bare = sample_remote("http://127.0.0.1:6420");
        bare.account = None;
        bare.project = None;
        bare.source = None;
        add_remote(&mut file, bare).expect("bare add");
        // Filling the still-empty triple on re-add converges.
        let filled = add_remote(&mut file, sample_remote("http://127.0.0.1:6420"))
            .expect("fill triple on re-add")
            .clone();
        assert_eq!(filled.space(), Some(("acme", "proj", "src-a")));
        // Changing an already set field still conflicts and
        // leaves the stored entry untouched.
        let mut other = sample_remote("http://127.0.0.1:6420");
        other.account = Some("other".to_string());
        let error = add_remote(&mut file, other).expect_err("set field change refused");
        assert_eq!(error.code(), "PERSONAL_REMOTE_CONFLICT");
        assert_eq!(error.exit_code(), 2);
        // Omitting the triple on re-add keeps the bound space.
        let mut sparse = sample_remote("http://127.0.0.1:6420");
        sparse.account = None;
        sparse.project = None;
        sparse.source = None;
        let again = add_remote(&mut file, sparse)
            .expect("sparse re-add keeps bound space")
            .clone();
        assert_eq!(again.space(), Some(("acme", "proj", "src-a")));
        // A different token variable once set conflicts instead
        // of being silently ignored.
        let mut retoken = sample_remote("http://127.0.0.1:6420");
        retoken.token_env = Some("OTHER_TOKEN".to_string());
        let error = add_remote(&mut file, retoken).expect_err("token var change refused");
        assert_eq!(error.code(), "PERSONAL_REMOTE_CONFLICT");
        assert_eq!(file.remotes.len(), 1);
        assert_eq!(
            file.remotes[0].space(),
            Some(("acme", "proj", "src-a")),
            "refused re-adds leave the stored entry intact"
        );
        assert_eq!(
            file.remotes[0].token_env.as_deref(),
            Some("HDB365_TEST_TOKEN")
        );
    }

    #[test]
    fn pull_outcomes_other_than_converged_or_deleted_stay_conflicted() {
        assert!(pull_outcome_converged("converged"));
        assert!(pull_outcome_converged("deleted"));
        for outcome in [
            "conflicted",
            "delete-vs-edit",
            "stale-remote",
            "unparsed",
            "",
        ] {
            assert!(
                !pull_outcome_converged(outcome),
                "{outcome:?} must stay conflict-retained"
            );
        }
    }

    #[test]
    fn clone_binding_refuses_rebinding_to_another_space_or_path() {
        let bound = PersonalRemote {
            local_path: Some("/tmp/hdb365-bound-proj".to_string()),
            ..sample_remote("http://127.0.0.1:6420")
        };
        // Identical repeat clone (same space, same path) resumes.
        ensure_clone_binding(
            &bound,
            "acme",
            "proj",
            "src-a",
            Path::new("/tmp/hdb365-bound-proj"),
        )
        .expect("identical resume binds");
        // Another space under the same remote name conflicts.
        let error = ensure_clone_binding(
            &bound,
            "acme",
            "proj",
            "src-b",
            Path::new("/tmp/hdb365-bound-proj"),
        )
        .expect_err("other space refused");
        assert_eq!(error.code(), "PERSONAL_REMOTE_CONFLICT");
        assert_eq!(error.exit_code(), 2);
        // Same space into another local path conflicts too.
        let error = ensure_clone_binding(
            &bound,
            "acme",
            "proj",
            "src-a",
            Path::new("/tmp/hdb365-elsewhere"),
        )
        .expect_err("other path refused");
        assert_eq!(error.code(), "PERSONAL_REMOTE_CONFLICT");
        // A remote added without space or path binds freely.
        let unbound = PersonalRemote {
            account: None,
            project: None,
            source: None,
            local_path: None,
            ..sample_remote("http://127.0.0.1:6420")
        };
        ensure_clone_binding(
            &unbound,
            "acme",
            "proj",
            "src-a",
            Path::new("/tmp/hdb365-anywhere"),
        )
        .expect("first bind");
    }

    #[test]
    fn token_resolution_names_the_variable_never_the_value() {
        let remote = sample_remote("http://127.0.0.1:6420");
        std::env::remove_var("HDB365_TEST_TOKEN_MISSING");
        let missing = PersonalRemote {
            token_env: Some("HDB365_TEST_TOKEN_MISSING".to_string()),
            ..remote.clone()
        };
        let error = resolve_token(&missing, None).expect_err("missing env token");
        assert_eq!(error.code(), "PERSONAL_REMOTE_CREDENTIAL_REQUIRED");
        std::env::set_var("HDB365_TEST_TOKEN_PRESENT", "synthetic-token");
        let present = PersonalRemote {
            token_env: Some("HDB365_TEST_TOKEN_PRESENT".to_string()),
            ..remote
        };
        let (token, var) = resolve_token(&present, None).expect("token resolves");
        assert_eq!(token, "synthetic-token");
        assert_eq!(var, "HDB365_TEST_TOKEN_PRESENT");
        std::env::remove_var("HDB365_TEST_TOKEN_PRESENT");
    }

    #[test]
    fn explicit_offline_fails_typed_before_any_network() {
        let root = temp_root("offline");
        let registry = root.join("personal-remotes.json");
        save_remotes(
            &registry,
            &PersonalRemotesFile {
                remotes: vec![sample_remote("http://127.0.0.1:1")],
            },
        )
        .expect("seed registry");
        std::env::set_var(REMOTES_ENV, &registry);
        let result = cmd_fetch(&["origin".to_string(), "--offline".to_string()]);
        std::env::remove_var(REMOTES_ENV);
        let error = result.expect_err("offline fetch must fail");
        assert_eq!(error.code(), "PERSONAL_REMOTE_OFFLINE");
        assert_eq!(error.exit_code(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn materialize_writes_absent_items_and_never_overwrites_diverged_ones() {
        let root = temp_project("materialize");
        let project = open_project(&root).expect("open project");
        let mut state = PersonalSyncState::default();
        let staged = vec![RemoteEvent::upsert(1, "TASK-1", TASK_CONTENT).expect("event")];
        let touched = materialize_staged(&project, &staged, &mut state, &BTreeSet::new())
            .expect("materialize");
        assert_eq!(touched, vec!["TASK-1".to_string()]);
        let local = scan_local_tasks(&project).expect("scan");
        assert_eq!(local["TASK-1"].content, TASK_CONTENT);
        // A local divergence is never overwritten by staging.
        let edited = TASK_CONTENT.replace("Alpha", "Local edit");
        std::fs::write(&local["TASK-1"].path, &edited).expect("write edit");
        let staged2 =
            vec![
                RemoteEvent::upsert(2, "TASK-1", TASK_CONTENT.replace("Alpha", "Remote newer"))
                    .expect("event2"),
            ];
        let touched2 = materialize_staged(&project, &staged2, &mut state, &BTreeSet::new())
            .expect("materialize diverged");
        assert!(
            touched2.is_empty(),
            "diverged file must be left to the merge"
        );
        let local2 = scan_local_tasks(&project).expect("rescan");
        assert_eq!(local2["TASK-1"].content, edited);
        let _ = std::fs::remove_dir_all(root.parent().expect("temp parent"));
    }

    #[test]
    fn pending_push_excludes_conflict_retained_items() {
        let root = temp_project("pending");
        let project = open_project(&root).expect("open project");
        let mut state = PersonalSyncState::default();
        materialize_staged(
            &project,
            &[RemoteEvent::upsert(1, "TASK-1", TASK_CONTENT).expect("event")],
            &mut state,
            &BTreeSet::new(),
        )
        .expect("materialize");
        assert!(
            pending_push(&project, &state).expect("pending").is_empty(),
            "agreed content is not pending"
        );
        let local = scan_local_tasks(&project).expect("scan");
        std::fs::write(
            &local["TASK-1"].path,
            TASK_CONTENT.replace("Alpha", "Changed"),
        )
        .expect("write change");
        assert_eq!(
            pending_push(&project, &state).expect("pending"),
            vec!["TASK-1".to_string()]
        );
        state.conflicted.insert("TASK-1".to_string());
        assert!(
            pending_push(&project, &state).expect("pending").is_empty(),
            "conflict-retained items never publish"
        );
        let _ = std::fs::remove_dir_all(root.parent().expect("temp parent"));
    }

    #[test]
    fn pull_retains_both_sided_divergence_and_converges_behind_only() {
        let root = temp_project("pull-divergence");
        let project = open_project(&root).expect("open project");
        let mut state = PersonalSyncState::default();
        materialize_staged(
            &project,
            &[RemoteEvent::upsert(1, "TASK-1", TASK_CONTENT).expect("v1")],
            &mut state,
            &BTreeSet::new(),
        )
        .expect("materialize v1");
        // Behind only: staged v2 replaces the agreed local file.
        let v2 = TASK_CONTENT.replace("title: Alpha", "title: Remote v2");
        let outcome = integrate_pull(
            &project,
            "alice",
            "personal-pull-test-behind",
            &[RemoteEvent::upsert(2, "TASK-1", &v2).expect("v2")],
            &mut state,
            1_800_000_100,
        )
        .expect("pull behind only");
        assert_eq!(outcome.converged, vec!["TASK-1".to_string()]);
        assert!(outcome.conflicted.is_empty());
        let local = scan_local_tasks(&project).expect("scan v2");
        // The merge writes through the task pipeline (it stamps
        // updated_date), so the agreed content is the merged file,
        // not the staged bytes verbatim.
        assert!(
            local["TASK-1"].content.contains("title: Remote v2"),
            "{}",
            local["TASK-1"].content
        );
        // Both sides diverge from the new agreed content: the
        // local edit must be retained untouched and flagged,
        // never silently overwritten by the remote.
        let local_edit = local["TASK-1"]
            .content
            .replace("title: Remote v2", "title: Local edit");
        std::fs::write(&local["TASK-1"].path, &local_edit).expect("write local edit");
        let v3 = v2.replace("title: Remote v2", "title: Remote v3");
        let outcome2 = integrate_pull(
            &project,
            "alice",
            "personal-pull-test-conflict",
            &[RemoteEvent::upsert(3, "TASK-1", &v3).expect("v3")],
            &mut state,
            1_800_000_200,
        )
        .expect("pull both diverged");
        assert_eq!(outcome2.conflicted, vec!["TASK-1".to_string()]);
        assert!(outcome2.converged.is_empty());
        assert!(state.conflicted.contains("TASK-1"));
        let local2 = scan_local_tasks(&project).expect("scan retained");
        assert_eq!(local2["TASK-1"].content, local_edit);
        assert!(
            pending_push(&project, &state).expect("pending").is_empty(),
            "the retained candidate must never be pushed"
        );
        let _ = std::fs::remove_dir_all(root.parent().expect("temp parent"));
    }

    #[test]
    fn pull_without_agreed_digest_retains_remote_tombstone_as_conflict() {
        let root = temp_project("pull-tombstone-no-agreed");
        let project = open_project(&root).expect("open project");
        // A local file created before the first pull has no agreed
        // digest. A remote tombstone for the same id faces that
        // never-agreed creation: it must stay conflict-retained,
        // its file untouched, and its digest never promoted.
        let mut seed = PersonalSyncState::default();
        materialize_staged(
            &project,
            &[RemoteEvent::upsert(1, "TASK-1", TASK_CONTENT).expect("seed event")],
            &mut seed,
            &BTreeSet::new(),
        )
        .expect("seed local file");
        let mut state = PersonalSyncState::default();
        let local_before = scan_local_tasks(&project).expect("scan before")["TASK-1"]
            .content
            .clone();
        let outcome = integrate_pull(
            &project,
            "alice",
            "personal-pull-test-tombstone-no-agreed",
            &[RemoteEvent::tombstone(1, "TASK-1").expect("tombstone")],
            &mut state,
            1_800_000_300,
        )
        .expect("pull tombstone without agreed digest");
        assert_eq!(outcome.conflicted, vec!["TASK-1".to_string()]);
        assert!(outcome.converged.is_empty(), "must not converge");
        assert!(state.conflicted.contains("TASK-1"));
        assert!(
            !state.digests.contains_key("TASK-1"),
            "never-agreed content must not be promoted to agreed"
        );
        let local_after = scan_local_tasks(&project).expect("scan after");
        assert_eq!(local_after["TASK-1"].content, local_before);
        assert!(
            pending_push(&project, &state).expect("pending").is_empty(),
            "the retained candidate must never be pushed"
        );
        let _ = std::fs::remove_dir_all(root.parent().expect("temp parent"));
    }

    #[tokio::test]
    async fn status_is_a_local_observation_with_presentation_states() {
        let root = temp_project("status");
        let project = open_project(&root).expect("open project");
        let remote = sample_remote("http://127.0.0.1:6420");
        let mut state = PersonalSyncState::default();
        materialize_staged(
            &project,
            &[RemoteEvent::upsert(1, "TASK-1", TASK_CONTENT).expect("event")],
            &mut state,
            &BTreeSet::new(),
        )
        .expect("materialize");
        state.integrated_sequence = 1;
        let store = Arc::new(SqliteOperationStore::in_memory().expect("store"));
        let key = SyncCursorKey::new(
            "acme",
            source_hrn("acme", "src-a").expect("hrn"),
            DEFAULT_REF,
        )
        .expect("key");
        let revision = SourceRevision::git_sha(format!("{:064x}", 7u64), "HEAD").expect("revision");
        store
            .persist_fetch(
                &key,
                &[RemoteEvent::upsert(1, "TASK-1", TASK_CONTENT).expect("event")],
                &revision,
                None,
                1_000,
                true,
                false,
            )
            .await
            .expect("persist staged");
        // Local divergence: ahead by one, presentation pending_remote.
        let local = scan_local_tasks(&project).expect("scan");
        std::fs::write(
            &local["TASK-1"].path,
            TASK_CONTENT.replace("Alpha", "Local"),
        )
        .expect("write local edit");
        let value = status_json(&*store, &remote, Some(&project), &state, 1_600)
            .await
            .expect("status");
        assert_eq!(value["ahead"], json!(["TASK-1"]));
        assert_eq!(value["behind"], json!([]));
        assert_eq!(value["remoteObserved"]["ageSeconds"], json!(600));
        let items = value["presentation"]["items"].as_array().expect("items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["taskId"], json!("TASK-1"));
        assert_eq!(items[0]["state"], json!("pending_remote"));
        let text = status_text(&value);
        assert!(text.contains("ahead=1"), "{text}");
        assert!(text.contains("state=pending_remote"), "{text}");
        let _ = std::fs::remove_dir_all(root.parent().expect("temp parent"));
    }

    #[tokio::test]
    async fn status_agreed_items_claim_no_receipt_confirmation() {
        let root = temp_project("status-agreed");
        let project = open_project(&root).expect("open project");
        let remote = sample_remote("http://127.0.0.1:6420");
        let mut state = PersonalSyncState::default();
        materialize_staged(
            &project,
            &[RemoteEvent::upsert(1, "TASK-1", TASK_CONTENT).expect("event")],
            &mut state,
            &BTreeSet::new(),
        )
        .expect("materialize");
        state.integrated_sequence = 1;
        let store = Arc::new(SqliteOperationStore::in_memory().expect("store"));
        let key = SyncCursorKey::new(
            "acme",
            source_hrn("acme", "src-a").expect("hrn"),
            DEFAULT_REF,
        )
        .expect("key");
        let revision = SourceRevision::git_sha(format!("{:064x}", 7u64), "HEAD").expect("revision");
        store
            .persist_fetch(
                &key,
                &[RemoteEvent::upsert(1, "TASK-1", TASK_CONTENT).expect("event")],
                &revision,
                None,
                1_000,
                true,
                false,
            )
            .await
            .expect("persist staged");
        // No local edit: the item is agreed, but status presents
        // no server receipt, so it must not claim confirmation.
        let value = status_json(&*store, &remote, Some(&project), &state, 1_600)
            .await
            .expect("status");
        assert_eq!(value["agreed"], json!(["TASK-1"]));
        assert_eq!(
            value["presentation"]["summary"]["confirmedByReceipt"],
            json!(0)
        );
        assert_eq!(value["presentation"]["remoteReceiptPresent"], json!(false));
        let items = value["presentation"]["items"].as_array().expect("items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["state"], json!("prepared"));
        assert_eq!(items[0]["remoteReceiptConfirmed"], json!(false));
        let text = status_text(&value);
        assert!(text.contains("agreed=1"), "{text}");
        assert!(text.contains("state=prepared"), "{text}");
        assert!(!text.contains("confirmed_by_receipt"), "{text}");
        let _ = std::fs::remove_dir_all(root.parent().expect("temp parent"));
    }
}
