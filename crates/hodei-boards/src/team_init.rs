//! Resumable initialization for an empty team server (HDB-423 / R14).
//!
//! One shared initializer serves every installer (systemd user
//! service, Compose, Helm, OCI): the plan form validates
//! prerequisites without writing a byte, and the execution form
//! provisions the managed store, the minimal Cedar policy and the
//! initial identity step by step, recording each completed step in
//! a durable state machine so an interrupted run resumes without
//! reissuing credentials.
//!
//! Provisioned layout below the managed data directory:
//!
//! - \`backlog/\`: first project corpus, initialized without Git;
//! - \`.hodei-boards/init-state.json\`: provisioning state machine,
//!   workspace/project/source records and digests (never raw
//!   secrets);
//! - \`.hodei-boards/registry.json\`: one workspace, one source and
//!   one project (the registry manifest consumed by the server);
//! - \`.hodei-boards/policy.cedar\`: minimal default-deny bundle
//!   permitting only the initial owner the declared Boards actions;
//! - \`.hodei-boards/identities.tsv\`: durable identity digests only
//!   (the admin listener digest at first install); the one-use
//!   initial owner secret is never persisted there as a durable
//!   credential;
//! - \`.hodei-boards/initial-identity.json\`: one-use/expiry metadata
//!   of the initial owner (digest, subject, expiry and consumption
//!   instant); consumed exactly once at runtime.
//!
//! External secret references, never arguments: the initial owner
//! secret and the admin secret are read from operator-provided
//! files and only their SHA-256 digests reach managed state. The
//! one-use secret is never printed, logged or re-emitted by a
//! resume, and repeating the install never resets its consumed
//! marker. Authentication consults \`initial-identity.json\` before
//! durable identities in every serve mode that detects managed
//! state (\`--data-dir\` or explicit flags pointing at the managed
//! volume), so a consumed or expired initial secret refuses re-entry
//! on every surface and mode; durable identities keep working.
//!
//! A cut inside the store step with matching init-state is resumable
//! without reissuing credentials when the partial backlog tree only
//! holds the pristine directories the initializer creates, or when
//! the project corpus is valid and only the registry manifest is
//! missing. Foreign or corrupt partial content still requires
//! explicit recovery (fail-closed).
//!
//! Unknown state or a foreign partial volume (existing backlog
//! without managed state, unknown files, state from another
//! account/workspace/source, or an external secret that no longer
//! matches the provisioned digest) refuses with an explicit
//! recovery requirement and writes nothing; automatic recovery or
//! wiping is deliberately out of scope (HDB-435 restores complete
//! instances).
//!
//! Declared limits: TLS material is validated as a prerequisite but
//! never copied into managed state, so serving requires the
//! operator's certificate and key references; the registry manifest
//! records the workspace and first project while the served process
//! still composes the single-project profile (multi-space serving is
//! HDB-424); the initial one-use secret grants access once and is
//! not exchanged for a durable credential here (collaborator
//! invitations are HDB-430).

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::project::{initialize_project, InitOptions, ProjectContext};
use hodei_boards_core::{SourceId, HRN_BACKLOG_SOURCE_TYPE, HRN_SERVICE};
use hodei_hrn::Hrn;

use crate::authz::{DEFAULT_PARTITION, DEFAULT_REGION};
use crate::hosted::PolicyBundleDraft;
use crate::team_server::load_identities_with_initial_str;

/// Schema version of the managed initialization state.
pub const INIT_SCHEMA_VERSION: u32 = 1;

/// Managed state directory below the data directory.
pub const STATE_DIR_NAME: &str = ".hodei-boards";

/// Provisioning state machine file name.
pub const INIT_STATE_FILE_NAME: &str = "init-state.json";

/// Provisioned registry manifest file name.
pub const REGISTRY_FILE_NAME: &str = "registry.json";

/// Provisioned minimal policy bundle file name.
pub const POLICY_FILE_NAME: &str = "policy.cedar";

/// Provisioned identities digest file name.
pub const IDENTITIES_FILE_NAME: &str = "identities.tsv";

/// One-use initial identity runtime metadata file name.
pub const INITIAL_IDENTITY_FILE_NAME: &str = "initial-identity.json";

/// Policy revision label provisioned with the managed bundle.
pub const MANAGED_POLICY_REVISION: &str = "team-1";

/// Default lifetime of the external one-use initial secret (24 h).
pub const DEFAULT_INITIAL_SECRET_TTL_SECONDS: u64 = 86_400;

const LOCK_DIR_NAME: &str = ".hodei-boards-init.lock";
const LOCK_REAPER_DIR_NAME: &str = ".hodei-boards-init.lock.reap";
const LOCK_OWNER_FILE_NAME: &str = "owner.json";
const LOCK_TIMEOUT_MS: u64 = 15_000;
const LOCK_RETRY_MS: u64 = 50;
const LOCK_STALE_MS: u64 = 5_000;
const LOCK_HEARTBEAT_MS: u64 = 200;
const LOCK_CREATE_GRACE_MS: u64 = 2_000;
const LOCK_REAPER_STALE_MS: u64 = 5_000;
const ADMIN_SERVICE: &str = "iam";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Provisioning steps in execution order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InitStep {
    /// Managed store and first project corpus without Git.
    Store,
    /// Minimal default-deny Cedar policy bundle.
    Policy,
    /// Initial owner (one-use secret digest) and admin identities.
    Identity,
    /// Ready marker after verifying every artifact.
    Ready,
}

impl InitStep {
    /// Every step in execution order.
    pub const ALL: [InitStep; 4] = [
        InitStep::Store,
        InitStep::Policy,
        InitStep::Identity,
        InitStep::Ready,
    ];

    /// Stable lower-case identifier used by plans and reports.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            InitStep::Store => "store",
            InitStep::Policy => "policy",
            InitStep::Identity => "identity",
            InitStep::Ready => "ready",
        }
    }
}

impl fmt::Display for InitStep {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.id())
    }
}

/// Initialization failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitError {
    /// Invalid options or unreadable external references.
    InvalidConfig(String),
    /// A prerequisite failed before any write.
    Prerequisites(String),
    /// Unknown or foreign partial state: explicit recovery required.
    RecoveryRequired(String),
    /// Concurrent initializer busy past the wait window.
    Busy(String),
    /// Filesystem failure.
    Io(String),
}

impl InitError {
    /// Whether the failure demands explicit recovery before continuing.
    #[must_use]
    pub fn recovery_required(&self) -> bool {
        matches!(self, InitError::RecoveryRequired(_))
    }
}

impl fmt::Display for InitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InitError::InvalidConfig(message)
            | InitError::Prerequisites(message)
            | InitError::RecoveryRequired(message)
            | InitError::Busy(message)
            | InitError::Io(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for InitError {}

/// Configuration of the shared plan/execution initializer.
#[derive(Debug, Clone)]
pub struct InitConfig {
    /// Managed data directory (empty for a first install).
    pub data_dir: PathBuf,
    /// Owning account.
    pub account: String,
    /// Workspace (space) path segment.
    pub workspace: String,
    /// Workspace display name.
    pub workspace_name: String,
    /// First project path segment.
    pub project_id: String,
    /// First project display name.
    pub project_name: String,
    /// First backlog source identifier.
    pub source: String,
    /// External one-use initial owner secret reference.
    pub initial_secret_file: PathBuf,
    /// External admin listener secret reference.
    pub admin_secret_file: PathBuf,
    /// Lifetime of the initial one-use secret in seconds.
    pub initial_secret_ttl_seconds: u64,
    /// TLS certificate chain (PEM) validated before writing.
    pub tls_cert: PathBuf,
    /// TLS private key (PEM) validated before writing.
    pub tls_key: PathBuf,
    /// Emit machine-readable JSON instead of text.
    pub json: bool,
}

/// One prerequisite check reported by the plan.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    /// Check identifier.
    pub id: String,
    /// \`ok\` or \`blocked\`.
    pub status: String,
    /// Human-readable detail (never carries secret values).
    pub detail: String,
}

/// One step reported by the plan.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepReport {
    /// Step identifier.
    pub id: InitStep,
    /// \`pending\`, \`done\` or \`blocked\`.
    pub status: String,
    /// Human-readable detail.
    pub detail: String,
}

/// Result of planning initialization: computed without writing.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanReport {
    /// Report schema version.
    pub schema_version: u32,
    /// Layout state: \`empty\`, \`partial\`, \`initialized\` or \`blocked\`.
    pub state: String,
    /// Whether execution can proceed (now or by resuming).
    pub ready: bool,
    /// Whether explicit recovery is required before continuing.
    pub recovery_required: bool,
    /// Prerequisite checks.
    pub checks: Vec<CheckReport>,
    /// Step statuses.
    pub steps: Vec<StepReport>,
}

/// One executed step in an execution report.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutedStep {
    /// Step identifier.
    pub id: InitStep,
    /// \`executed\`, \`already-done\` or \`interrupted\`.
    pub outcome: String,
    /// Human-readable detail.
    pub detail: String,
}

/// Result of an execution pass.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitReport {
    /// Report schema version.
    pub schema_version: u32,
    /// Resulting state: \`initialized\` or \`interrupted\`.
    pub state: String,
    /// Whether initialization is complete.
    pub ready: bool,
    /// Whether explicit recovery is required.
    pub recovery_required: bool,
    /// Per-step outcomes.
    pub steps: Vec<ExecutedStep>,
}

/// Runtime view of the served managed volume.
#[derive(Debug, Clone)]
pub struct ManagedTeamState {
    /// Data directory serving as the project root.
    pub project: PathBuf,
    /// Owning account.
    pub account: String,
    /// Backlog source identifier.
    pub source: String,
    /// Project path segment.
    pub project_id: String,
    /// Minimal Cedar policy bundle.
    pub policy: PathBuf,
    /// Identities digest file.
    pub identities: PathBuf,
    /// One-use initial identity metadata file.
    pub initial_identity: PathBuf,
    /// Policy revision label recorded at initialization.
    pub policy_revision: String,
}

/// Mutable one-use metadata of the initial identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitialIdentityState {
    /// Metadata schema version.
    pub schema_version: u32,
    /// Initial owner subject HRN.
    pub subject: String,
    /// SHA-256 digest of the external one-use secret.
    pub token_digest: String,
    /// Expiry instant in Unix seconds.
    pub expires_at_unix: u64,
    /// First successful use instant in Unix seconds; \`None\` until used.
    pub used_at_unix: Option<u64>,
}

/// Outcome of consulting the initial one-use gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitialGateOutcome {
    /// The presented digest is not the initial secret.
    NotInitial,
    /// The initial secret was valid and has now been consumed.
    Consumed,
    /// The initial secret was already consumed.
    Used,
    /// The initial secret expired before use.
    Expired,
    /// The gate could not persist consumption; access fails closed.
    Unavailable(String),
}

/// Shared one-use gate for the initial identity. All surfaces
/// (hosted HTTP, gated browser API and remote MCP) consult the same
/// gate, which persists consumption atomically before granting.
#[derive(Debug)]
pub struct InitialIdentityGate {
    path: PathBuf,
    state: Mutex<InitialIdentityState>,
    account: String,
}

impl InitialIdentityGate {
    /// Loads and validates the runtime metadata file.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|error| {
            format!(
                "cannot read initial identity state {}: {error}",
                path.display()
            )
        })?;
        let state: InitialIdentityState = serde_json::from_str(&text)
            .map_err(|_| "initial identity state is malformed".to_string())?;
        validate_initial_state(&state)?;
        let hrn: Hrn = state
            .subject
            .parse()
            .map_err(|_| "initial identity subject is not a valid HRN".to_string())?;
        let account = hrn.account().to_string();
        if account.trim().is_empty() {
            return Err("initial identity subject has no account".to_string());
        }
        Ok(Self {
            path: path.to_path_buf(),
            state: Mutex::new(state),
            account,
        })
    }

    /// Account derived from the initial owner subject HRN.
    #[must_use]
    pub fn account(&self) -> &str {
        &self.account
    }

    /// Initial owner subject HRN.
    #[must_use]
    pub fn subject(&self) -> String {
        self.state
            .lock()
            .map(|state| state.subject.clone())
            .unwrap_or_default()
    }

    /// SHA-256 digest of the external one-use secret.
    #[must_use]
    pub fn token_digest(&self) -> String {
        self.state
            .lock()
            .map(|state| state.token_digest.clone())
            .unwrap_or_default()
    }

    /// Consults the gate for \`digest\` at \`now_unix\`. When the digest
    /// matches the initial secret and it is still valid, consumption
    /// is persisted before returning \`Consumed\`; any persistence
    /// failure fails closed.
    pub fn check_and_consume(&self, digest: &str, now_unix: u64) -> InitialGateOutcome {
        let Ok(mut state) = self.state.lock() else {
            return InitialGateOutcome::Unavailable(
                "initial identity gate lock poisoned".to_string(),
            );
        };
        if !constant_time_eq(state.token_digest.as_bytes(), digest.as_bytes()) {
            return InitialGateOutcome::NotInitial;
        }
        if state.used_at_unix.is_some() {
            return InitialGateOutcome::Used;
        }
        if now_unix >= state.expires_at_unix {
            return InitialGateOutcome::Expired;
        }
        let next = InitialIdentityState {
            used_at_unix: Some(now_unix),
            ..state.clone()
        };
        let encoded = match serde_json::to_string_pretty(&next) {
            Ok(text) => format!("{text}\n"),
            Err(_) => {
                return InitialGateOutcome::Unavailable(
                    "cannot serialize initial identity state".to_string(),
                )
            }
        };
        if let Err(error) = write_atomic(&self.path, encoded.as_bytes()) {
            return InitialGateOutcome::Unavailable(error.to_string());
        }
        *state = next;
        InitialGateOutcome::Consumed
    }
}

fn validate_initial_state(state: &InitialIdentityState) -> Result<(), String> {
    if state.schema_version != INIT_SCHEMA_VERSION {
        return Err("initial identity state has an unsupported schema version".to_string());
    }
    if state.subject.trim().is_empty() {
        return Err("initial identity state has no subject".to_string());
    }
    if state.token_digest.len() != 64
        || !state
            .token_digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err("initial identity state digest is not 64 lowercase hex characters".to_string());
    }
    if state.expires_at_unix == 0 {
        return Err("initial identity state has no expiry".to_string());
    }
    Ok(())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceRecord {
    slug: String,
    name: String,
    hrn: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceRecord {
    id: String,
    hrn: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectRecord {
    id: String,
    name: String,
    hrn: String,
    workspace_hrn: String,
    owner_source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitialIdentityRecord {
    subject: String,
    token_digest: String,
    expires_at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminIdentityRecord {
    subject: String,
    token_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitState {
    schema_version: u32,
    account: String,
    workspace: WorkspaceRecord,
    source: SourceRecord,
    project: ProjectRecord,
    policy_revision: String,
    initial_identity: InitialIdentityRecord,
    admin_identity: AdminIdentityRecord,
    completed_steps: Vec<InitStep>,
    ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistryManifest {
    schema_version: u32,
    workspace: WorkspaceRecord,
    source: SourceRecord,
    projects: Vec<ProjectRecord>,
}

#[derive(Debug, Clone)]
struct IdentityMaterial {
    initial_subject: String,
    initial_digest: String,
    admin_subject: String,
    admin_digest: String,
}

#[derive(Debug, Clone)]
enum Layout {
    Empty,
    PartialOwned(InitState),
    Initialized(InitState),
    Blocked { detail: String },
}

/// Current Unix time in seconds.
#[must_use]
pub fn unix_now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn read_external_secret(path: &Path, label: &str) -> Result<String, InitError> {
    let raw = fs::read_to_string(path).map_err(|error| {
        InitError::InvalidConfig(format!(
            "cannot read {label} secret file {}: {error}",
            path.display()
        ))
    })?;
    let secret = raw.trim_end_matches(['\r', '\n']).to_string();
    if secret.is_empty() {
        return Err(InitError::InvalidConfig(format!(
            "{label} secret file {} is empty",
            path.display()
        )));
    }
    if secret.contains('\n') || secret.contains('\r') {
        return Err(InitError::InvalidConfig(format!(
            "{label} secret file {} must contain a single secret line",
            path.display()
        )));
    }
    Ok(secret)
}

fn initial_subject(account: &str) -> Result<String, InitError> {
    Hrn::new(
        DEFAULT_PARTITION,
        ADMIN_SERVICE,
        DEFAULT_REGION,
        account,
        "User",
        "owner",
    )
    .map(|hrn| hrn.canonical())
    .map_err(|error| {
        InitError::InvalidConfig(format!("invalid account for initial subject: {error}"))
    })
}

fn admin_subject(account: &str) -> Result<String, InitError> {
    Hrn::new(
        DEFAULT_PARTITION,
        ADMIN_SERVICE,
        DEFAULT_REGION,
        account,
        "ServiceAccount",
        "admin",
    )
    .map(|hrn| hrn.canonical())
    .map_err(|error| {
        InitError::InvalidConfig(format!("invalid account for admin subject: {error}"))
    })
}

fn workspace_and_project_records(
    config: &InitConfig,
) -> Result<(WorkspaceRecord, SourceRecord, ProjectRecord), InitError> {
    if config.account.trim().is_empty()
        || config.workspace.trim().is_empty()
        || config.project_id.trim().is_empty()
        || config.source.trim().is_empty()
        || config.workspace_name.trim().is_empty()
        || config.project_name.trim().is_empty()
    {
        return Err(InitError::InvalidConfig(
            "account, workspace, project-id, source and their names must not be empty".to_string(),
        ));
    }
    let workspace = hodei_boards_core::Workspace::new(
        DEFAULT_PARTITION,
        DEFAULT_REGION,
        &config.account,
        &config.workspace,
        config.workspace_name.clone(),
    )
    .map_err(|error| InitError::InvalidConfig(format!("invalid workspace: {error}")))?;
    let source_id = SourceId::new(config.source.clone())
        .map_err(|error| InitError::InvalidConfig(format!("invalid source id: {error}")))?;
    let source_hrn = Hrn::new(
        DEFAULT_PARTITION,
        HRN_SERVICE,
        DEFAULT_REGION,
        &config.account,
        HRN_BACKLOG_SOURCE_TYPE,
        &config.source,
    )
    .map_err(|error| InitError::InvalidConfig(format!("invalid source identity: {error}")))?;
    let project = hodei_boards_core::Project::new(
        DEFAULT_PARTITION,
        DEFAULT_REGION,
        &config.account,
        &config.project_id,
        config.project_name.clone(),
        source_id,
        Vec::new(),
    )
    .map_err(|error| InitError::InvalidConfig(format!("invalid project: {error}")))?
    .with_workspace(&workspace)
    .map_err(|error| {
        InitError::InvalidConfig(format!("cannot attach project to workspace: {error}"))
    })?;
    let workspace_record = WorkspaceRecord {
        slug: config.workspace.clone(),
        name: config.workspace_name.clone(),
        hrn: workspace.hrn().canonical(),
    };
    let source_record = SourceRecord {
        id: config.source.clone(),
        hrn: source_hrn.canonical(),
    };
    let project_record = ProjectRecord {
        id: config.project_id.clone(),
        name: config.project_name.clone(),
        hrn: project.hrn().canonical(),
        workspace_hrn: workspace_record.hrn.clone(),
        owner_source: config.source.clone(),
    };
    Ok((workspace_record, source_record, project_record))
}

fn read_identity_material(config: &InitConfig) -> Result<IdentityMaterial, InitError> {
    if config.initial_secret_ttl_seconds == 0 {
        return Err(InitError::InvalidConfig(
            "initial secret TTL must be greater than zero".to_string(),
        ));
    }
    let initial_secret = read_external_secret(&config.initial_secret_file, "initial")?;
    let admin_secret = read_external_secret(&config.admin_secret_file, "admin")?;
    let initial_digest = sha256_hex(initial_secret.as_bytes());
    let admin_digest = sha256_hex(admin_secret.as_bytes());
    if initial_digest == admin_digest {
        return Err(InitError::InvalidConfig(
            "initial and admin secrets must be distinct".to_string(),
        ));
    }
    Ok(IdentityMaterial {
        initial_subject: initial_subject(&config.account)?,
        initial_digest,
        admin_subject: admin_subject(&config.account)?,
        admin_digest,
    })
}

fn validate_tls(config: &InitConfig) -> Result<(), InitError> {
    crate::tls_config::server_config_from_pem_files(&config.tls_cert, &config.tls_key)
        .map(|_| ())
        .map_err(|error| InitError::Prerequisites(format!("TLS material is not usable: {error}")))
}

fn state_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(STATE_DIR_NAME)
}

fn state_path(data_dir: &Path) -> PathBuf {
    state_dir(data_dir).join(INIT_STATE_FILE_NAME)
}

fn policy_path(data_dir: &Path) -> PathBuf {
    state_dir(data_dir).join(POLICY_FILE_NAME)
}

fn identities_path(data_dir: &Path) -> PathBuf {
    state_dir(data_dir).join(IDENTITIES_FILE_NAME)
}

fn initial_identity_path(data_dir: &Path) -> PathBuf {
    state_dir(data_dir).join(INITIAL_IDENTITY_FILE_NAME)
}

fn registry_path(data_dir: &Path) -> PathBuf {
    state_dir(data_dir).join(REGISTRY_FILE_NAME)
}

const KNOWN_STATE_FILES: [&str; 5] = [
    INIT_STATE_FILE_NAME,
    REGISTRY_FILE_NAME,
    POLICY_FILE_NAME,
    IDENTITIES_FILE_NAME,
    INITIAL_IDENTITY_FILE_NAME,
];

fn expected_state(
    config: &InitConfig,
    material: &IdentityMaterial,
) -> Result<InitState, InitError> {
    let (workspace, source, project) = workspace_and_project_records(config)?;
    Ok(InitState {
        schema_version: INIT_SCHEMA_VERSION,
        account: config.account.clone(),
        workspace,
        source,
        project,
        policy_revision: MANAGED_POLICY_REVISION.to_string(),
        initial_identity: InitialIdentityRecord {
            subject: material.initial_subject.clone(),
            token_digest: material.initial_digest.clone(),
            expires_at_unix: unix_now_seconds().saturating_add(config.initial_secret_ttl_seconds),
        },
        admin_identity: AdminIdentityRecord {
            subject: material.admin_subject.clone(),
            token_digest: material.admin_digest.clone(),
        },
        completed_steps: Vec::new(),
        ready: false,
    })
}

fn state_matches_expected(state: &InitState, expected: &InitState) -> bool {
    state.schema_version == expected.schema_version
        && state.account == expected.account
        && state.workspace == expected.workspace
        && state.source == expected.source
        && state.project == expected.project
        && state.policy_revision == expected.policy_revision
        && state.initial_identity.subject == expected.initial_identity.subject
        && state.initial_identity.token_digest == expected.initial_identity.token_digest
        && state.admin_identity == expected.admin_identity
}

fn inspect_layout(data_dir: &Path, expected: &InitState) -> Layout {
    if !data_dir.exists() {
        return Layout::Empty;
    }
    if !data_dir.is_dir() {
        return Layout::Blocked {
            detail: format!(
                "data path {} is not a directory; explicit recovery required",
                data_dir.display()
            ),
        };
    }
    let entries = match fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(error) => {
            return Layout::Blocked {
                detail: format!("cannot read data directory {}: {error}", data_dir.display()),
            }
        }
    };
    let mut top_level = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return Layout::Blocked {
                detail: "cannot inspect data directory entries; explicit recovery required"
                    .to_string(),
            };
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if name == LOCK_DIR_NAME || name == LOCK_REAPER_DIR_NAME {
            continue;
        }
        top_level.push(name);
    }
    if top_level.is_empty() {
        return Layout::Empty;
    }
    if top_level
        .iter()
        .any(|name| name != "backlog" && name != STATE_DIR_NAME)
    {
        return Layout::Blocked {
            detail: "data directory holds foreign content; explicit recovery required".to_string(),
        };
    }
    let state_dir = data_dir.join(STATE_DIR_NAME);
    if !state_dir.exists() {
        return Layout::Blocked {
            detail: "existing backlog data without managed state; explicit recovery required"
                .to_string(),
        };
    }
    if !state_dir.is_dir() {
        return Layout::Blocked {
            detail: "managed state path is not a directory; explicit recovery required".to_string(),
        };
    }
    let state_file = state_dir.join(INIT_STATE_FILE_NAME);
    if !state_file.is_file() {
        return Layout::Blocked {
            detail: "managed state directory without init-state.json; explicit recovery required"
                .to_string(),
        };
    }
    let Ok(contents) = fs::read_to_string(&state_file) else {
        return Layout::Blocked {
            detail: "managed init-state.json is unreadable; explicit recovery required".to_string(),
        };
    };
    let Ok(state) = serde_json::from_str::<InitState>(&contents) else {
        return Layout::Blocked {
            detail: "managed init-state.json is malformed; explicit recovery required".to_string(),
        };
    };
    if state.schema_version != INIT_SCHEMA_VERSION {
        return Layout::Blocked {
            detail: "managed init-state.json schema is unsupported; explicit recovery required"
                .to_string(),
        };
    }
    if !state_matches_expected(&state, expected) {
        return Layout::Blocked {
            detail: "managed state belongs to a different account, workspace, project, source or secret; explicit recovery required".to_string(),
        };
    }
    if let Ok(entries) = fs::read_dir(&state_dir) {
        for entry in entries {
            let Ok(entry) = entry else {
                return Layout::Blocked {
                    detail: "cannot inspect managed state contents; explicit recovery required"
                        .to_string(),
                };
            };
            let name = entry.file_name().to_string_lossy().to_string();
            if !KNOWN_STATE_FILES.contains(&name.as_str()) {
                return Layout::Blocked {
                    detail: format!(
                        "managed state holds unknown entry '{name}'; explicit recovery required"
                    ),
                };
            }
        }
    }
    let complete = InitStep::ALL
        .iter()
        .all(|step| state.completed_steps.contains(step));
    if state.ready != complete {
        return Layout::Blocked {
            detail: "managed state has inconsistent readiness; explicit recovery required"
                .to_string(),
        };
    }
    if complete {
        Layout::Initialized(state)
    } else {
        Layout::PartialOwned(state)
    }
}

fn expected_policy(state: &InitState) -> String {
    use crate::hosted::{
        ACTION_READ_DECISION, ACTION_READ_DOCUMENT, ACTION_WRITE_DECISION, ACTION_WRITE_DOCUMENT,
    };
    let actions = [
        crate::authz::ACTION_READ_SOURCE,
        crate::authz::ACTION_WRITE_SOURCE,
        crate::authz::ACTION_READ_PROJECT,
        crate::authz::ACTION_WRITE_PROJECT,
        crate::authz::ACTION_READ,
        crate::authz::ACTION_WRITE,
        ACTION_READ_DOCUMENT,
        ACTION_WRITE_DOCUMENT,
        ACTION_READ_DECISION,
        ACTION_WRITE_DECISION,
    ];
    let mut text = String::from(
        "// Managed team policy: default deny. Only the initial owner is\n// permitted, and only for the declared Boards actions; every other\n// principal, action or resource remains denied.\n",
    );
    for action in actions {
        text.push_str(&format!(
            "permit (\n    principal == Iam::User::\"{}\",\n    action == Boards::Action::\"{}\",\n    resource\n);\n",
            state.initial_identity.subject, action
        ));
    }
    text
}

fn expected_identities(state: &InitState) -> String {
    format!(
        "# Managed durable identities (digests only); generated by serve-team init.\n# The one-use initial owner secret is validated against initial-identity.json and is never listed here.\n{}\t{}\tadmin\t{}\n",
        state.admin_identity.subject,
        state.account,
        state.admin_identity.token_digest
    )
}

fn expected_initial_identity(state: &InitState) -> InitialIdentityState {
    InitialIdentityState {
        schema_version: INIT_SCHEMA_VERSION,
        subject: state.initial_identity.subject.clone(),
        token_digest: state.initial_identity.token_digest.clone(),
        expires_at_unix: state.initial_identity.expires_at_unix,
        used_at_unix: None,
    }
}

fn expected_registry(state: &InitState) -> RegistryManifest {
    RegistryManifest {
        schema_version: INIT_SCHEMA_VERSION,
        workspace: state.workspace.clone(),
        source: state.source.clone(),
        projects: vec![state.project.clone()],
    }
}

fn serialize_json<T: Serialize>(value: &T, what: &str) -> Result<String, InitError> {
    serde_json::to_string_pretty(value)
        .map(|mut text| {
            text.push('\n');
            text
        })
        .map_err(|error| InitError::Io(format!("cannot serialize {what}: {error}")))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), InitError> {
    let parent = path
        .parent()
        .ok_or_else(|| InitError::Io(format!("path {} has no parent directory", path.display())))?;
    fs::create_dir_all(parent)
        .map_err(|error| InitError::Io(format!("cannot create {}: {error}", parent.display())))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let suffix = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{name}.tmp.{}.{suffix}", std::process::id()));
    {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .map_err(|error| InitError::Io(format!("cannot create {}: {error}", temp.display())))?;
        file.write_all(bytes)
            .map_err(|error| InitError::Io(format!("cannot write {}: {error}", temp.display())))?;
        file.sync_all()
            .map_err(|error| InitError::Io(format!("cannot sync {}: {error}", temp.display())))?;
    }
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        InitError::Io(format!("cannot publish {}: {error}", path.display()))
    })?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LockOwner {
    pid: u32,
    token: String,
    heartbeat_at_unix_ms: u64,
}

struct InitLock {
    path: PathBuf,
    token: String,
    stop: Arc<AtomicBool>,
    heartbeat: Option<std::thread::JoinHandle<()>>,
}

static LOCK_TOKEN_COUNTER: AtomicU64 = AtomicU64::new(0);

fn new_lock_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = LOCK_TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{sequence}", std::process::id())
}

fn unix_now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

fn read_lock_owner(path: &Path) -> Option<LockOwner> {
    let text = fs::read_to_string(path.join(LOCK_OWNER_FILE_NAME)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_lock_owner(path: &Path, owner: &LockOwner) -> Result<(), InitError> {
    let encoded = serialize_json(owner, "lock owner")?;
    write_atomic(&path.join(LOCK_OWNER_FILE_NAME), encoded.as_bytes())
}

fn process_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        true
    }
}

fn path_age(path: &Path) -> Option<Duration> {
    fs::metadata(path).ok()?.modified().ok()?.elapsed().ok()
}

fn lock_is_stale(path: &Path) -> bool {
    let Some(age) = path_age(path) else {
        return false;
    };
    match read_lock_owner(path) {
        Some(owner) => {
            if !process_is_alive(owner.pid) {
                return true;
            }
            let heartbeat_age = unix_now_millis().saturating_sub(owner.heartbeat_at_unix_ms);
            heartbeat_age > LOCK_STALE_MS
        }
        None => age > Duration::from_millis(LOCK_CREATE_GRACE_MS),
    }
}

fn start_lock_heartbeat(
    path: &Path,
    token: &str,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let path = path.to_path_buf();
    let token = token.to_string();
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(LOCK_HEARTBEAT_MS));
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let Some(owner) = read_lock_owner(&path) else {
                break;
            };
            if owner.token != token {
                break;
            }
            let refreshed = LockOwner {
                heartbeat_at_unix_ms: unix_now_millis(),
                ..owner
            };
            let _ = write_lock_owner(&path, &refreshed);
        }
    })
}

fn try_reap_stale(data_dir: &Path, lock_path: &Path) -> bool {
    let reaper = data_dir.join(LOCK_REAPER_DIR_NAME);
    match fs::create_dir(&reaper) {
        Ok(()) => {
            let removed = if lock_is_stale(lock_path) {
                fs::remove_dir_all(lock_path).is_ok()
            } else {
                false
            };
            let _ = fs::remove_dir(&reaper);
            removed
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if path_age(&reaper)
                .is_some_and(|age| age > Duration::from_millis(LOCK_REAPER_STALE_MS))
            {
                let _ = fs::remove_dir_all(&reaper);
            }
            false
        }
        Err(_) => false,
    }
}

impl InitLock {
    fn acquire(data_dir: &Path) -> Result<Self, InitError> {
        fs::create_dir_all(data_dir).map_err(|error| {
            InitError::Io(format!(
                "cannot create data directory {}: {error}",
                data_dir.display()
            ))
        })?;
        let path = data_dir.join(LOCK_DIR_NAME);
        let token = new_lock_token();
        let started = Instant::now();
        loop {
            match fs::create_dir(&path) {
                Ok(()) => {
                    let owner = LockOwner {
                        pid: std::process::id(),
                        token: token.clone(),
                        heartbeat_at_unix_ms: unix_now_millis(),
                    };
                    if let Err(error) = write_lock_owner(&path, &owner) {
                        let _ = fs::remove_dir_all(&path);
                        return Err(error);
                    }
                    let stop = Arc::new(AtomicBool::new(false));
                    let heartbeat = start_lock_heartbeat(&path, &token, Arc::clone(&stop));
                    return Ok(Self {
                        path,
                        token,
                        stop,
                        heartbeat: Some(heartbeat),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if lock_is_stale(&path) && try_reap_stale(data_dir, &path) {
                        continue;
                    }
                    if started.elapsed() >= Duration::from_millis(LOCK_TIMEOUT_MS) {
                        return Err(InitError::Busy(
                            "another initializer holds the managed volume lock; retry".to_string(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(LOCK_RETRY_MS));
                }
                Err(error) => {
                    return Err(InitError::Io(format!(
                        "cannot lock managed volume {}: {error}",
                        data_dir.display()
                    )));
                }
            }
        }
    }
}

impl Drop for InitLock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.heartbeat.take() {
            let _ = handle.join();
        }
        let ours = read_lock_owner(&self.path).is_some_and(|owner| owner.token == self.token);
        if ours {
            let _ = fs::remove_file(self.path.join(LOCK_OWNER_FILE_NAME));
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn verify_project_corpus(config: &InitConfig, state: &InitState) -> Result<(), InitError> {
    let project = ProjectContext::open(&config.data_dir).map_err(|error| {
        InitError::RecoveryRequired(format!(
            "managed project corpus is missing or unreadable ({error}); explicit recovery required"
        ))
    })?;
    if project.config.project_name != state.project.name {
        return Err(InitError::RecoveryRequired(
            "managed project corpus belongs to another project; explicit recovery required"
                .to_string(),
        ));
    }
    if project.config.filesystem_only != Some(true) {
        return Err(InitError::RecoveryRequired(
            "managed project corpus is not filesystem-only; explicit recovery required".to_string(),
        ));
    }
    Ok(())
}

fn verify_store(config: &InitConfig, state: &InitState) -> Result<(), InitError> {
    verify_project_corpus(config, state)?;
    let expected = serialize_json(&expected_registry(state), "registry manifest")?;
    let found = fs::read_to_string(registry_path(&config.data_dir)).map_err(|_| {
        InitError::RecoveryRequired(
            "managed registry manifest is missing; explicit recovery required".to_string(),
        )
    })?;
    if found != expected {
        return Err(InitError::RecoveryRequired(
            "managed registry manifest does not match provisioned state; explicit recovery required"
                .to_string(),
        ));
    }
    Ok(())
}

/// Whether a partial `backlog/` tree can only come from an interrupt
/// inside `initialize_project` under an owned init-state: an empty
/// directory or only the known empty directories it creates. Any
/// file or unknown directory keeps the fail-closed recovery refusal.
fn backlog_directory_is_pristine_partial(dir: &Path) -> bool {
    fn check(dir: &Path, allowed: &[&str]) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            let Ok(file_type) = entry.file_type() else {
                return false;
            };
            if !file_type.is_dir() {
                return false;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if !allowed.contains(&name.as_str()) {
                return false;
            }
            let children: &[&str] = if name == "archive" {
                &["drafts", "milestones", "tasks"]
            } else {
                &[]
            };
            if !check(&entry.path(), children) {
                return false;
            }
        }
        true
    }
    check(
        dir,
        &[
            "archive",
            "decisions",
            "docs",
            "drafts",
            "milestones",
            "tasks",
        ],
    )
}

fn init_project_options(state: &InitState) -> InitOptions {
    InitOptions {
        project_name: state.project.name.clone(),
        no_git: true,
        include_remote: Some(false),
        check_branches: Some(false),
        ..InitOptions::default()
    }
}

fn ensure_store(
    config: &InitConfig,
    state: &InitState,
    execute: bool,
) -> Result<&'static str, InitError> {
    let backlog_dir = config.data_dir.join("backlog");
    let config_file = backlog_dir.join("config.yml");
    if config_file.is_file() {
        // Owned state with a valid corpus but missing registry manifest
        // is the crash window inside the store step: finish the step
        // without reissuing credentials.
        verify_project_corpus(config, state)?;
        if execute && !registry_path(&config.data_dir).exists() {
            let encoded = serialize_json(&expected_registry(state), "registry manifest")?;
            write_atomic(&registry_path(&config.data_dir), encoded.as_bytes())?;
        }
        verify_store(config, state)?;
        return Ok("project corpus and registry manifest provisioned");
    }
    if backlog_dir.exists() {
        if !backlog_directory_is_pristine_partial(&backlog_dir) {
            return Err(InitError::RecoveryRequired(
                "partial backlog directory holds foreign content; explicit recovery required"
                    .to_string(),
            ));
        }
        if !execute {
            return Err(InitError::RecoveryRequired(
                "managed project corpus is missing; explicit recovery required".to_string(),
            ));
        }
        // Re-running the idempotent layout initializer over a pristine
        // partial tree is safe: it only creates missing directories and
        // writes the configuration file.
        initialize_project(&config.data_dir, &init_project_options(state))
            .map_err(|error| InitError::Io(format!("cannot initialize project corpus: {error}")))?;
    } else if execute {
        initialize_project(&config.data_dir, &init_project_options(state))
            .map_err(|error| InitError::Io(format!("cannot initialize project corpus: {error}")))?;
    } else {
        return Err(InitError::RecoveryRequired(
            "managed project corpus is missing; explicit recovery required".to_string(),
        ));
    }
    if execute && !registry_path(&config.data_dir).exists() {
        let encoded = serialize_json(&expected_registry(state), "registry manifest")?;
        write_atomic(&registry_path(&config.data_dir), encoded.as_bytes())?;
    }
    verify_store(config, state)?;
    Ok("project corpus and registry manifest provisioned")
}

fn verify_policy(config: &InitConfig, state: &InitState) -> Result<(), InitError> {
    let expected = expected_policy(state);
    let found = fs::read_to_string(policy_path(&config.data_dir)).map_err(|_| {
        InitError::RecoveryRequired(
            "managed policy bundle is missing; explicit recovery required".to_string(),
        )
    })?;
    if found != expected {
        return Err(InitError::RecoveryRequired(
            "managed policy bundle does not match provisioned state; explicit recovery required"
                .to_string(),
        ));
    }
    PolicyBundleDraft::new(
        state.policy_revision.clone(),
        Some(state.account.clone()),
        found,
    )
    .publish()
    .map_err(|_| {
        InitError::RecoveryRequired(
            "managed policy bundle does not publish; explicit recovery required".to_string(),
        )
    })?;
    Ok(())
}

fn ensure_policy(
    config: &InitConfig,
    state: &InitState,
    execute: bool,
) -> Result<&'static str, InitError> {
    let expected = expected_policy(state);
    let path = policy_path(&config.data_dir);
    if path.exists() {
        verify_policy(config, state)?;
        return Ok("minimal policy bundle already present");
    }
    if !execute {
        return Err(InitError::RecoveryRequired(
            "minimal policy bundle is missing; explicit recovery required".to_string(),
        ));
    }
    PolicyBundleDraft::new(
        state.policy_revision.clone(),
        Some(state.account.clone()),
        expected.clone(),
    )
    .publish()
    .map_err(|_| InitError::Prerequisites("minimal policy bundle does not publish".to_string()))?;
    write_atomic(&path, expected.as_bytes())?;
    verify_policy(config, state)?;
    Ok("minimal policy bundle provisioned")
}

fn verify_identity(config: &InitConfig, state: &InitState) -> Result<(), InitError> {
    let expected = expected_identities(state);
    let found = fs::read_to_string(identities_path(&config.data_dir)).map_err(|_| {
        InitError::RecoveryRequired(
            "managed identities file is missing; explicit recovery required".to_string(),
        )
    })?;
    if found != expected {
        return Err(InitError::RecoveryRequired(
            "managed identities file does not match provisioned digests; explicit recovery required"
                .to_string(),
        ));
    }
    load_identities_with_initial_str(&found, &state.account).map_err(|error| {
        InitError::RecoveryRequired(format!(
            "managed identities file is invalid ({error}); explicit recovery required"
        ))
    })?;
    let initial_path = initial_identity_path(&config.data_dir);
    let text = fs::read_to_string(&initial_path).map_err(|_| {
        InitError::RecoveryRequired(
            "managed initial identity state is missing; explicit recovery required".to_string(),
        )
    })?;
    let parsed: InitialIdentityState = serde_json::from_str(&text).map_err(|_| {
        InitError::RecoveryRequired(
            "managed initial identity state is malformed; explicit recovery required".to_string(),
        )
    })?;
    validate_initial_state(&parsed).map_err(InitError::RecoveryRequired)?;
    let expected_initial = expected_initial_identity(state);
    if parsed.schema_version != expected_initial.schema_version
        || parsed.subject != expected_initial.subject
        || parsed.token_digest != expected_initial.token_digest
        || parsed.expires_at_unix != expected_initial.expires_at_unix
    {
        return Err(InitError::RecoveryRequired(
            "managed initial identity state does not match provisioned state; explicit recovery required"
                .to_string(),
        ));
    }
    Ok(())
}

fn ensure_identity(
    config: &InitConfig,
    state: &InitState,
    execute: bool,
) -> Result<&'static str, InitError> {
    let identities = identities_path(&config.data_dir);
    let initial = initial_identity_path(&config.data_dir);
    if identities.exists() && initial.exists() {
        verify_identity(config, state)?;
        return Ok("identities and initial one-use metadata already present");
    }
    if !execute {
        return Err(InitError::RecoveryRequired(
            "managed identities are missing; explicit recovery required".to_string(),
        ));
    }
    if identities.exists() {
        verify_identity_rows(config, state)?;
    } else {
        let expected = expected_identities(state);
        load_identities_with_initial_str(&expected, &state.account).map_err(|error| {
            InitError::Prerequisites(format!("provisioned identities do not validate: {error}"))
        })?;
        write_atomic(&identities, expected.as_bytes())?;
    }
    if !initial.exists() {
        let expected = expected_initial_identity(state);
        let encoded = serialize_json(&expected, "initial identity state")?;
        write_atomic(&initial, encoded.as_bytes())?;
    }
    verify_identity(config, state)?;
    Ok("initial owner and admin identities provisioned (one-use external secret)")
}

fn verify_identity_rows(config: &InitConfig, state: &InitState) -> Result<(), InitError> {
    let expected = expected_identities(state);
    let found = fs::read_to_string(identities_path(&config.data_dir)).map_err(|_| {
        InitError::RecoveryRequired(
            "managed identities file is missing; explicit recovery required".to_string(),
        )
    })?;
    if found != expected {
        return Err(InitError::RecoveryRequired(
            "managed identities file does not match provisioned digests; explicit recovery required"
                .to_string(),
        ));
    }
    Ok(())
}

fn verify_step(config: &InitConfig, state: &InitState, step: InitStep) -> Result<(), InitError> {
    match step {
        InitStep::Store => verify_store(config, state),
        InitStep::Policy => verify_policy(config, state),
        InitStep::Identity => verify_identity(config, state),
        InitStep::Ready => {
            verify_store(config, state)?;
            verify_policy(config, state)?;
            verify_identity(config, state)
        }
    }
}

fn execute_step(
    config: &InitConfig,
    state: &InitState,
    step: InitStep,
) -> Result<&'static str, InitError> {
    match step {
        InitStep::Store => ensure_store(config, state, true),
        InitStep::Policy => ensure_policy(config, state, true),
        InitStep::Identity => ensure_identity(config, state, true),
        InitStep::Ready => {
            verify_store(config, state)?;
            verify_policy(config, state)?;
            verify_identity(config, state)?;
            Ok("all managed artifacts verified; ready")
        }
    }
}

fn load_state_file(data_dir: &Path) -> Result<InitState, InitError> {
    let text = fs::read_to_string(state_path(data_dir)).map_err(|error| {
        InitError::RecoveryRequired(format!(
            "managed state {} is unreadable: {error}; explicit recovery required",
            state_path(data_dir).display()
        ))
    })?;
    serde_json::from_str(&text).map_err(|_| {
        InitError::RecoveryRequired(
            "managed init-state.json is malformed; explicit recovery required".to_string(),
        )
    })
}

/// Computes the initialization plan for \`config\` without writing a byte.
#[must_use]
pub fn plan(config: &InitConfig) -> PlanReport {
    let mut checks = Vec::new();
    let mut steps = Vec::new();

    let records = workspace_and_project_records(config);
    match &records {
        Ok(_) => checks.push(CheckReport {
            id: "config".to_string(),
            status: "ok".to_string(),
            detail: "account, workspace, project and source identifiers are valid".to_string(),
        }),
        Err(error) => {
            checks.push(CheckReport {
                id: "config".to_string(),
                status: "blocked".to_string(),
                detail: error.to_string(),
            });
            return blocked_plan(checks, "invalid configuration", false);
        }
    }

    let material = match read_identity_material(config) {
        Ok(material) => {
            checks.push(CheckReport {
                id: "secrets".to_string(),
                status: "ok".to_string(),
                detail: "external secret references are readable and distinct (digests only)"
                    .to_string(),
            });
            material
        }
        Err(error) => {
            checks.push(CheckReport {
                id: "secrets".to_string(),
                status: "blocked".to_string(),
                detail: error.to_string(),
            });
            return blocked_plan(checks, "invalid external secret references", false);
        }
    };

    match validate_tls(config) {
        Ok(()) => checks.push(CheckReport {
            id: "tls".to_string(),
            status: "ok".to_string(),
            detail: "TLS certificate and key form a usable PEM pair".to_string(),
        }),
        Err(error) => {
            checks.push(CheckReport {
                id: "tls".to_string(),
                status: "blocked".to_string(),
                detail: error.to_string(),
            });
            return blocked_plan(checks, "TLS prerequisite blocked", false);
        }
    }

    let expected = match expected_state(config, &material) {
        Ok(expected) => expected,
        Err(error) => {
            checks.push(CheckReport {
                id: "layout".to_string(),
                status: "blocked".to_string(),
                detail: error.to_string(),
            });
            return blocked_plan(checks, "invalid configuration", false);
        }
    };

    match inspect_layout(&config.data_dir, &expected) {
        Layout::Blocked { detail } => {
            checks.push(CheckReport {
                id: "layout".to_string(),
                status: "blocked".to_string(),
                detail: detail.clone(),
            });
            return blocked_plan(checks, &detail, true);
        }
        Layout::Empty => {
            checks.push(CheckReport {
                id: "layout".to_string(),
                status: "ok".to_string(),
                detail: "empty managed directory; first install".to_string(),
            });
            for step in InitStep::ALL {
                steps.push(StepReport {
                    id: step,
                    status: "pending".to_string(),
                    detail: format!("will execute step {step}"),
                });
            }
            PlanReport {
                schema_version: INIT_SCHEMA_VERSION,
                state: "empty".to_string(),
                ready: true,
                recovery_required: false,
                checks,
                steps,
            }
        }
        Layout::PartialOwned(state) | Layout::Initialized(state) => {
            let complete = InitStep::ALL
                .iter()
                .all(|step| state.completed_steps.contains(step));
            let mut artifact_error: Option<String> = None;
            for step in InitStep::ALL {
                if state.completed_steps.contains(&step) {
                    if let Err(error) = verify_step(config, &state, step) {
                        artifact_error = Some(error.to_string());
                        break;
                    }
                    steps.push(StepReport {
                        id: step,
                        status: "done".to_string(),
                        detail: format!("step {step} already completed and verified"),
                    });
                } else {
                    // Adoptable partial artifact or pending step.
                    let detail = format!("step {step} pending (resume)");
                    steps.push(StepReport {
                        id: step,
                        status: "pending".to_string(),
                        detail,
                    });
                }
            }
            if let Some(detail) = artifact_error {
                checks.push(CheckReport {
                    id: "layout".to_string(),
                    status: "blocked".to_string(),
                    detail: detail.clone(),
                });
                return blocked_plan(checks, &detail, true);
            }
            checks.push(CheckReport {
                id: "layout".to_string(),
                status: "ok".to_string(),
                detail: if complete {
                    "managed volume is initialized".to_string()
                } else {
                    "managed volume holds an owned partial initialization; resumable".to_string()
                },
            });
            PlanReport {
                schema_version: INIT_SCHEMA_VERSION,
                state: if complete { "initialized" } else { "partial" }.to_string(),
                ready: true,
                recovery_required: false,
                checks,
                steps,
            }
        }
    }
}

fn blocked_plan(mut checks: Vec<CheckReport>, detail: &str, recovery_required: bool) -> PlanReport {
    let steps = InitStep::ALL
        .iter()
        .map(|step| StepReport {
            id: *step,
            status: "blocked".to_string(),
            detail: detail.to_string(),
        })
        .collect();
    if checks.iter().all(|check| check.id != "layout") {
        checks.push(CheckReport {
            id: "layout".to_string(),
            status: "blocked".to_string(),
            detail: detail.to_string(),
        });
    }
    PlanReport {
        schema_version: INIT_SCHEMA_VERSION,
        state: "blocked".to_string(),
        ready: false,
        recovery_required,
        checks,
        steps,
    }
}

/// Executes the initialization plan, resuming an owned partial run.
pub fn execute(config: &InitConfig) -> Result<InitReport, InitError> {
    execute_until(config, None)
}

/// Executes the initialization plan and deterministically halts after
/// \`halt_after\` when set, so tests and evidence can interrupt every
/// step boundary and resume. The CLI always passes \`None\`.
pub fn execute_until(
    config: &InitConfig,
    halt_after: Option<InitStep>,
) -> Result<InitReport, InitError> {
    // Prerequisites before any write: invalid config, secrets or TLS
    // never create a directory or touch the volume.
    workspace_and_project_records(config)?;
    let material = read_identity_material(config)?;
    validate_tls(config)?;
    let expected = expected_state(config, &material)?;

    // Foreign volumes or non-directory paths refuse before touching
    // them. Any existing managed state (including a concurrent
    // initializer that has created .hodei-boards/ or is publishing a
    // file atomically) is serialized on the lock and re-inspected so
    // transient partial writes are not mistaken for corrupt state.
    if let Layout::Blocked { detail } = inspect_layout(&config.data_dir, &expected) {
        let clearly_foreign = detail.starts_with("data path ")
            || detail.starts_with("cannot read data directory")
            || detail.starts_with("cannot inspect data directory entries")
            || detail.starts_with("data directory holds foreign content")
            || detail.starts_with("existing backlog data without managed state");
        if clearly_foreign {
            return Err(InitError::RecoveryRequired(detail));
        }
    }

    let lock = InitLock::acquire(&config.data_dir)?;
    let layout = inspect_layout(&config.data_dir, &expected);
    let mut state = match layout {
        Layout::Blocked { detail } => return Err(InitError::RecoveryRequired(detail)),
        Layout::Empty => {
            let state = expected;
            fs::create_dir_all(state_dir(&config.data_dir)).map_err(|error| {
                InitError::Io(format!("cannot create managed state directory: {error}"))
            })?;
            let encoded = serialize_json(&state, "init state")?;
            write_atomic(&state_path(&config.data_dir), encoded.as_bytes())?;
            state
        }
        Layout::PartialOwned(state) | Layout::Initialized(state) => state,
    };

    let mut report = InitReport {
        schema_version: INIT_SCHEMA_VERSION,
        state: "initialized".to_string(),
        ready: false,
        recovery_required: false,
        steps: Vec::new(),
    };

    for step in InitStep::ALL {
        if state.completed_steps.contains(&step) {
            verify_step(config, &state, step)?;
            report.steps.push(ExecutedStep {
                id: step,
                outcome: "already-done".to_string(),
                detail: format!("step {step} already completed and verified"),
            });
            continue;
        }
        let detail = execute_step(config, &state, step)?;
        state.completed_steps.push(step);
        if step == InitStep::Ready {
            state.ready = true;
        }
        let encoded = serialize_json(&state, "init state")?;
        write_atomic(&state_path(&config.data_dir), encoded.as_bytes())?;
        report.steps.push(ExecutedStep {
            id: step,
            outcome: "executed".to_string(),
            detail: detail.to_string(),
        });
        if halt_after == Some(step) {
            report.state = "interrupted".to_string();
            report.ready = false;
            drop(lock);
            return Ok(report);
        }
    }
    drop(lock);
    report.ready = true;
    Ok(report)
}

/// Loads the managed state needed to serve an initialized volume.
pub fn load_managed_state(data_dir: &Path) -> Result<ManagedTeamState, InitError> {
    let state_file = state_path(data_dir);
    if !state_file.is_file() {
        return Err(InitError::InvalidConfig(format!(
            "managed data directory {} is not initialized; run serve-team --init first",
            data_dir.display()
        )));
    }
    let state = load_state_file(data_dir)?;
    if !state.ready
        || !InitStep::ALL
            .iter()
            .all(|step| state.completed_steps.contains(step))
    {
        return Err(InitError::InvalidConfig(format!(
            "managed data directory {} is only partially initialized; resume with serve-team --init",
            data_dir.display()
        )));
    }
    for required in [
        data_dir.join("backlog").join("config.yml"),
        policy_path(data_dir),
        identities_path(data_dir),
        initial_identity_path(data_dir),
        registry_path(data_dir),
    ] {
        if !required.is_file() {
            return Err(InitError::RecoveryRequired(format!(
                "managed artifact {} is missing; explicit recovery required",
                required.display()
            )));
        }
    }
    Ok(ManagedTeamState {
        project: data_dir.to_path_buf(),
        account: state.account,
        source: state.source.id,
        project_id: state.project.id,
        policy: policy_path(data_dir),
        identities: identities_path(data_dir),
        initial_identity: initial_identity_path(data_dir),
        policy_revision: state.policy_revision,
    })
}

fn init_usage_error(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::FAILURE
}

/// CLI entry point for \`serve-team --plan\` and \`serve-team --init\`.
pub fn run_cli(args: &[String]) -> ExitCode {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{}", crate::team_server::TEAM_HELP);
        return ExitCode::SUCCESS;
    }
    let mut mode_plan = false;
    let mut mode_init = false;
    let mut data_dir: Option<PathBuf> = None;
    let mut account = String::new();
    let mut workspace: Option<String> = None;
    let mut workspace_name: Option<String> = None;
    let mut project_id = String::new();
    let mut project_name: Option<String> = None;
    let mut source = String::new();
    let mut initial_secret_file: Option<PathBuf> = None;
    let mut admin_secret_file: Option<PathBuf> = None;
    let mut ttl_seconds: u64 = DEFAULT_INITIAL_SECRET_TTL_SECONDS;
    let mut tls_cert: Option<PathBuf> = None;
    let mut tls_key: Option<PathBuf> = None;
    let mut json = false;
    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        let mut take_value = || -> Result<String, String> {
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("option '{flag}' requires a value"))
        };
        let required_value = |take: &mut dyn FnMut() -> Result<String, String>| match take() {
            Ok(value) => Ok(value),
            Err(message) => Err(init_usage_error(&message)),
        };
        match flag {
            "--plan" => mode_plan = true,
            "--init" => mode_init = true,
            "--json" => json = true,
            "--data-dir" => match required_value(&mut take_value) {
                Ok(value) => data_dir = Some(PathBuf::from(value)),
                Err(code) => return code,
            },
            "--account" => match required_value(&mut take_value) {
                Ok(value) => account = value,
                Err(code) => return code,
            },
            "--workspace" => match required_value(&mut take_value) {
                Ok(value) => workspace = Some(value),
                Err(code) => return code,
            },
            "--workspace-name" => match required_value(&mut take_value) {
                Ok(value) => workspace_name = Some(value),
                Err(code) => return code,
            },
            "--project-id" => match required_value(&mut take_value) {
                Ok(value) => project_id = value,
                Err(code) => return code,
            },
            "--project-name" => match required_value(&mut take_value) {
                Ok(value) => project_name = Some(value),
                Err(code) => return code,
            },
            "--source" => match required_value(&mut take_value) {
                Ok(value) => source = value,
                Err(code) => return code,
            },
            "--initial-secret-file" => match required_value(&mut take_value) {
                Ok(value) => initial_secret_file = Some(PathBuf::from(value)),
                Err(code) => return code,
            },
            "--admin-secret-file" => match required_value(&mut take_value) {
                Ok(value) => admin_secret_file = Some(PathBuf::from(value)),
                Err(code) => return code,
            },
            "--initial-secret-ttl-seconds" => match required_value(&mut take_value) {
                Ok(raw) => match raw.parse::<u64>() {
                    Ok(seconds) if seconds > 0 => ttl_seconds = seconds,
                    _ => {
                        return init_usage_error(
                            "--initial-secret-ttl-seconds requires a positive number",
                        )
                    }
                },
                Err(code) => return code,
            },
            "--tls-cert" => match required_value(&mut take_value) {
                Ok(value) => tls_cert = Some(PathBuf::from(value)),
                Err(code) => return code,
            },
            "--tls-key" => match required_value(&mut take_value) {
                Ok(value) => tls_key = Some(PathBuf::from(value)),
                Err(code) => return code,
            },
            other => return init_usage_error(&format!("unknown option '{other}'")),
        }
        index += 1;
    }
    if mode_plan == mode_init {
        return init_usage_error("use exactly one of --plan or --init");
    }
    let Some(data_dir) = data_dir else {
        return init_usage_error("--data-dir is required for --plan and --init");
    };
    let Some(workspace) = workspace else {
        return init_usage_error("--workspace is required for --plan and --init");
    };
    let Some(initial_secret_file) = initial_secret_file else {
        return init_usage_error("--initial-secret-file is required for --plan and --init");
    };
    let Some(admin_secret_file) = admin_secret_file else {
        return init_usage_error("--admin-secret-file is required for --plan and --init");
    };
    let Some(tls_cert) = tls_cert else {
        return init_usage_error("--tls-cert is required for --plan and --init");
    };
    let Some(tls_key) = tls_key else {
        return init_usage_error("--tls-key is required for --plan and --init");
    };
    let config = InitConfig {
        data_dir,
        account,
        workspace_name: workspace_name.unwrap_or_else(|| workspace.clone()),
        workspace,
        project_name: project_name.unwrap_or_else(|| project_id.clone()),
        project_id,
        source,
        initial_secret_file,
        admin_secret_file,
        initial_secret_ttl_seconds: ttl_seconds,
        tls_cert,
        tls_key,
        json,
    };
    if mode_plan {
        let report = plan(&config);
        if config.json {
            match serde_json::to_string_pretty(&report) {
                Ok(text) => println!("{text}"),
                Err(error) => return init_usage_error(&format!("cannot serialize plan: {error}")),
            }
        } else {
            print!("{}", render_plan(&report));
        }
        return if report.ready {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    match execute(&config) {
        Ok(report) => {
            if config.json {
                match serde_json::to_string_pretty(&report) {
                    Ok(text) => println!("{text}"),
                    Err(error) => {
                        return init_usage_error(&format!("cannot serialize report: {error}"))
                    }
                }
            } else {
                print!("{}", render_report(&report));
            }
            ExitCode::SUCCESS
        }
        Err(error) => init_usage_error(&error.to_string()),
    }
}

fn render_plan(report: &PlanReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("state: {}\n", report.state));
    out.push_str(&format!("ready: {}\n", report.ready));
    out.push_str(&format!("recoveryRequired: {}\n", report.recovery_required));
    out.push_str("checks:\n");
    for check in &report.checks {
        out.push_str(&format!(
            "  - {}: {} ({})\n",
            check.id, check.status, check.detail
        ));
    }
    out.push_str("steps:\n");
    for step in &report.steps {
        out.push_str(&format!(
            "  - {}: {} ({})\n",
            step.id, step.status, step.detail
        ));
    }
    out
}

fn render_report(report: &InitReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("state: {}\n", report.state));
    out.push_str(&format!("ready: {}\n", report.ready));
    out.push_str("steps:\n");
    for step in &report.steps {
        out.push_str(&format!(
            "  - {}: {} ({})\n",
            step.id, step.outcome, step.detail
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hodei-boards-hdb423-lock-{label}-{}-{}",
            std::process::id(),
            new_lock_token()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    #[test]
    fn long_run_heartbeat_keeps_lock_owned_and_foreign_lock_is_not_removed() {
        let dir = test_dir("heartbeat");
        let lock = InitLock::acquire(&dir).expect("acquire lock");
        let lock_path = dir.join(LOCK_DIR_NAME);
        let first = read_lock_owner(&lock_path).expect("initial owner");
        std::thread::sleep(Duration::from_millis(LOCK_STALE_MS + LOCK_HEARTBEAT_MS * 3));
        let refreshed = read_lock_owner(&lock_path).expect("refreshed owner");
        assert_eq!(refreshed.token, first.token);
        assert!(
            refreshed.heartbeat_at_unix_ms > first.heartbeat_at_unix_ms,
            "heartbeat must advance during a long run"
        );
        assert!(
            !lock_is_stale(&lock_path),
            "a live heartbeat keeps the lock owned past the stale window"
        );
        let foreign = LockOwner {
            pid: std::process::id(),
            token: "foreign-token".to_string(),
            heartbeat_at_unix_ms: unix_now_millis(),
        };
        write_lock_owner(&lock_path, &foreign).expect("write foreign owner");
        drop(lock);
        assert!(
            lock_path.exists(),
            "drop must not remove a lock owned by another token"
        );
        assert_eq!(
            read_lock_owner(&lock_path).expect("foreign owner").token,
            "foreign-token"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
