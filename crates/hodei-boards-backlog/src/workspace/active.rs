//! Active-project resolution (HDB-384): which project a working
//! directory, a named intention or a bound session belongs to, and
//! why — plus read-only discovery of projects below indicated roots.
//!
//! Precedence, highest first: an explicit user selection, a session
//! bound to a project, a linked Git worktree, the nearest enclosing
//! project root and the saved active-project preference. Every rung
//! yields a candidate identity plus a human-readable reason (the
//! *motivo*), so [`explain_active_project`] can always report who
//! won and why the others did not.
//!
//! Names resolve through the personal catalog only
//! ([`LocalCatalog::resolve_project`]: canonical HRN, then local
//! alias, then directory slug). Display names never resolve in the
//! catalog; for discovered clones outside the catalog an explicit
//! name is matched against visible project names, and two distinct
//! clones sharing one name are a tie, never a guess. Two aliases
//! pointing at one HRN are one project by design and are never a
//! tie; a tie is two distinct plausible identities (different
//! HRNs, sources or roots) for the same intention.
//!
//! A resolved catalog project is only writable when its directory
//! is [`PathStatus::Present`]: the catalog keeps resolving
//! [`PathStatus::Missing`] entries, so this module is the write
//! checkpoint — [`require_writable_active_project`] refuses them
//! (and ties and session conflicts) with typed errors instead of
//! writing anywhere. Reading and explaining are never blocked by a
//! tie or a conflict: the explanation always lists every candidate.
//!
//! An explicit selection that contradicts the project bound to a
//! session does not silently win and does not silently obey the
//! session either: resolution reports a typed conflict and writes
//! stay blocked until the session is explicitly detached with
//! [`detach_session_project`] (or bound again with
//! [`bind_session_project`]). Changing directory never detaches.
//!
//! Discovery below an indicated root ([`discover_projects_under`])
//! only reads directory entries and project configurations: it
//! never clones, never creates catalogs or folders, and never
//! follows symbolic links — a symlinked directory is skipped whole,
//! so nothing outside the indicated root is ever reached through
//! a link. Homonym clones below one root come back as distinct
//! candidates with their own roots and visible names.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::catalog::{CatalogError, LocalCatalog, PathStatus, ProjectEntry};
use super::dirs::{BoardsDirs, DirsError};
use super::discovery::absolute_lexical;
use super::promotion::write_atomic;

/// Schema version of the active-project explanation document.
/// Additive fields may appear within a version: `truncated` was
/// added to version 1 without breaking consumers that ignore
/// unknown fields or parse version 1 documents lacking it.
pub const ACTIVE_PROJECT_SCHEMA_VERSION: u32 = 1;

/// Environment variable naming the session whose project binding
/// participates in active-project resolution.
pub const ACTIVE_SESSION_ENV: &str = "HODEI_BOARDS_SESSION";

/// File holding the saved active-project preference, below the
/// config app directory.
const ACTIVE_PREFERENCE_FILE: &str = "active-project.toml";
/// Directory below the state app directory holding one binding
/// file per session.
const SESSION_BINDING_DIR: &str = "sessions";
/// Upper bound on directories visited by one discovery walk; past
/// it the walk stops and reports truncation instead of scanning
/// an unbounded tree.
const MAX_DISCOVERY_DIRS: usize = 20_000;
/// Directory names discovery never descends into.
const PRUNED_DISCOVERY_DIRS: [&str; 3] = [".git", "target", "node_modules"];

/// Which precedence rung produced a candidate (or won).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ActiveProjectSource {
    /// The user named the project explicitly (catalog name or root).
    ExplicitSelection,
    /// A session is bound to the project.
    Session,
    /// The start directory sits in a linked Git worktree of it.
    LinkedWorktree,
    /// Nearest enclosing project root of the start directory.
    NearestRoot,
    /// The saved active-project preference.
    SavedPreference,
    /// Found by discovery below an indicated root; informational
    /// only, never a rung that selects on its own.
    Discovery,
}

impl std::fmt::Display for ActiveProjectSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::ExplicitSelection => "explicitSelection",
            Self::Session => "session",
            Self::LinkedWorktree => "linkedWorktree",
            Self::NearestRoot => "nearestRoot",
            Self::SavedPreference => "savedPreference",
            Self::Discovery => "discovery",
        })
    }
}

/// One project identity an intention can resolve to: the catalog
/// identity when the project is catalogued, plus the checkout root
/// and the live path status. Two identities are the same project
/// when they share a catalog HRN (or source key), or the same
/// root; two catalogued clones with one display name but different
/// HRNs and roots are two identities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveProjectIdentity {
    /// Checkout root of the project, when known. Catalogued
    /// projects resolve to their managed directory even while it
    /// is [`PathStatus::Missing`].
    pub root: Option<String>,
    /// Visible project name (configuration `project_name`, else
    /// the catalog slug, else the folder name).
    pub display_name: String,
    /// Canonical catalog project HRN, when catalogued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_hrn: Option<String>,
    /// Managed directory slug, when catalogued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_slug: Option<String>,
    /// Canonical catalog workspace HRN, when catalogued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_hrn: Option<String>,
    /// Adopted local-only source key, when the directory is a
    /// catalogued local project without a registry record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_key: Option<String>,
    /// Live directory status: `present` iff the root exists now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_status: Option<PathStatus>,
}

impl ActiveProjectIdentity {
    /// Whether two identities name the same project: same catalog
    /// HRN wins, then same source key, then same root.
    #[must_use]
    pub fn same_project(&self, other: &Self) -> bool {
        if let (Some(left), Some(right)) = (&self.catalog_hrn, &other.catalog_hrn) {
            return left == right;
        }
        if let (Some(left), Some(right)) = (&self.source_key, &other.source_key) {
            return left == right;
        }
        match (&self.root, &other.root) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        }
    }

    /// Short human label: visible name plus the stable identity
    /// (HRN when catalogued, else the root path).
    #[must_use]
    pub fn label(&self) -> String {
        match (&self.catalog_hrn, &self.root) {
            (Some(hrn), _) => format!("{} ({hrn})", self.display_name),
            (None, Some(root)) => format!("{} ({root})", self.display_name),
            (None, None) => self.display_name.clone(),
        }
    }
}

/// One candidate considered during resolution, with the rung that
/// produced it and the reason it is plausible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveProjectCandidate {
    /// Candidate identity.
    #[serde(flatten)]
    pub identity: ActiveProjectIdentity,
    /// Rung that produced this candidate.
    pub source: ActiveProjectSource,
    /// Human-readable reason this candidate matches the intention.
    pub reason: String,
    /// Whether this candidate is the selected one.
    pub selected: bool,
}

/// An explicit selection contradicting the project bound to a
/// session: neither side applied, so no project is selected and
/// writes stay blocked until the session is explicitly detached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConflictExplanation {
    /// Session whose binding was contradicted.
    pub session: String,
    /// Project the session is bound to.
    pub session_identity: ActiveProjectIdentity,
    /// Project the explicit selection named instead.
    pub explicit_identity: ActiveProjectIdentity,
    /// What must happen before resolution can proceed.
    pub message: String,
}

/// Explanation of the active project for one intention: the
/// winning identity and its source rung, or why none won. Every
/// candidate considered is listed with its identity and reason,
/// selected or not, so callers can show the tie instead of
/// guessing through it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveProjectExplanation {
    /// Schema version of this document.
    pub schema_version: u32,
    /// Directory resolution started from (absolute, lexical).
    pub start: String,
    /// Winning rung, when one project was selected.
    pub source: Option<ActiveProjectSource>,
    /// Selected identity, when one project was selected.
    pub selected: Option<ActiveProjectIdentity>,
    /// Whether several distinct identities tie for the intention
    /// and none was explicitly selected.
    pub ambiguous: bool,
    /// Explicit selection contradicting a bound session, when so.
    pub conflict: Option<SessionConflictExplanation>,
    /// Every candidate considered, highest-precedence rung first.
    pub candidates: Vec<ActiveProjectCandidate>,
    /// Whether any discovery walk below a search root stopped at
    /// the visited-directory bound before covering the whole
    /// tree, so `candidates` may be incomplete. Additive in
    /// schema version 1: a truncated discovery is never presented
    /// as a complete one.
    pub truncated: bool,
}

/// An explicit user selection: a catalog name (HRN, alias or slug,
/// resolved by the catalog) or an exact project root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplicitProjectRef {
    /// Name resolved through the catalog first, then against
    /// discovered visible project names.
    Name(String),
    /// Exact root directory to select.
    Root(PathBuf),
}

/// Inputs of one active-project resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveProjectRequest {
    /// Directory the intention starts from.
    pub start: PathBuf,
    /// Explicit selection, when the user named one.
    pub explicit: Option<ExplicitProjectRef>,
    /// Supplying session id; its binding, when one exists, is the
    /// session rung.
    pub session: Option<String>,
    /// Indicated roots below which projects are discovered
    /// read-only and offered as candidates.
    pub search_roots: Vec<PathBuf>,
}

impl ActiveProjectRequest {
    /// A request starting at `start` with no other inputs.
    #[must_use]
    pub fn new(start: impl Into<PathBuf>) -> Self {
        Self {
            start: start.into(),
            explicit: None,
            session: None,
            search_roots: Vec::new(),
        }
    }

    /// Names a project explicitly by catalog name.
    #[must_use]
    pub fn with_explicit_name(mut self, name: impl Into<String>) -> Self {
        self.explicit = Some(ExplicitProjectRef::Name(name.into()));
        self
    }

    /// Selects an exact project root explicitly.
    #[must_use]
    pub fn with_explicit_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.explicit = Some(ExplicitProjectRef::Root(root.into()));
        self
    }

    /// Supplies the session whose binding participates.
    #[must_use]
    pub fn with_session(mut self, session: impl Into<String>) -> Self {
        self.session = Some(session.into());
        self
    }

    /// Adds one indicated root for read-only discovery.
    #[must_use]
    pub fn with_search_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.search_roots.push(root.into());
        self
    }
}

/// Failure of an active-project operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveProjectError {
    /// No rung produced a candidate.
    NotFound,
    /// The explicit selection matched no known project.
    UnknownExplicit(String),
    /// Several distinct identities tie; one must be selected
    /// explicitly before writing. Carries every tied identity.
    Ambiguous {
        /// Tied identities, in candidate order.
        candidates: Vec<ActiveProjectIdentity>,
    },
    /// The explicit selection contradicts the project bound to
    /// the session; detach the session explicitly first.
    SessionConflict {
        /// Session whose binding was contradicted.
        session: String,
        /// Project the session is bound to.
        session_identity: ActiveProjectIdentity,
        /// Project the explicit selection named instead.
        explicit_identity: ActiveProjectIdentity,
    },
    /// The selected catalogued project directory is missing, so
    /// writing is refused instead of recreating it. Reading and
    /// explaining stay available.
    WriteBlockedMissing {
        /// Selected identity whose directory is absent.
        identity: ActiveProjectIdentity,
    },
    /// Session id is not a single safe token.
    InvalidSession(String),
    /// A session binding or preference file exists but is invalid.
    InvalidPersonalFile {
        /// File that was rejected.
        path: String,
        /// Why it was rejected.
        message: String,
    },
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
    /// The personal catalog failed.
    Catalog(CatalogError),
    /// Per-user directory resolution failed.
    Dirs(DirsError),
}

impl std::fmt::Display for ActiveProjectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(
                formatter,
                "No active project found. Run `hodei-boards context explain --active` to inspect the candidates."
            ),
            Self::UnknownExplicit(name) => {
                write!(formatter, "No known project matches the explicit selection {name:?}")
            }
            Self::Ambiguous { candidates } => {
                let labels: Vec<String> = candidates.iter().map(ActiveProjectIdentity::label).collect();
                write!(
                    formatter,
                    "Ambiguous active project: {}. Select one explicitly (catalog HRN, alias, slug or exact root) before writing.",
                    labels.join(", ")
                )
            }
            Self::SessionConflict {
                session,
                session_identity,
                explicit_identity,
            } => write!(
                formatter,
                "Explicit selection {} contradicts session {session:?} bound to {}. Detach the session explicitly (`hodei-boards context detach-session --session {session}`) before writing.",
                explicit_identity.label(),
                session_identity.label()
            ),
            Self::WriteBlockedMissing { identity } => write!(
                formatter,
                "Active project {} is catalogued but its directory is missing; refusing to write or recreate it.",
                identity.label()
            ),
            Self::InvalidSession(session) => write!(
                formatter,
                "Invalid session id {session:?}: expected a single token of letters, digits, '.', '_' or '-' starting with a letter or digit"
            ),
            Self::InvalidPersonalFile { path, message } => {
                write!(formatter, "Invalid personal file {path}: {message}")
            }
            Self::Io { path, message } => write!(formatter, "Cannot access {path}: {message}"),
            Self::Catalog(error) => error.fmt(formatter),
            Self::Dirs(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ActiveProjectError {}

impl From<CatalogError> for ActiveProjectError {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

impl From<DirsError> for ActiveProjectError {
    fn from(error: DirsError) -> Self {
        Self::Dirs(error)
    }
}

fn active_io(path: &Path, error: std::io::Error) -> ActiveProjectError {
    ActiveProjectError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// A stored project reference: the catalog HRN when the project is
/// catalogued, the root path (always stored when known, so a
/// root-bound reference survives catalog loss), and the visible
/// name at bind time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredProjectRef {
    /// Canonical catalog project HRN, when catalogued.
    pub hrn: Option<String>,
    /// Checkout root path, when known.
    pub root: Option<PathBuf>,
    /// Visible project name when the reference was stored.
    pub display_name: String,
}

impl StoredProjectRef {
    fn from_identity(identity: &ActiveProjectIdentity) -> Self {
        Self {
            hrn: identity.catalog_hrn.clone(),
            root: identity.root.as_deref().map(PathBuf::from),
            display_name: identity.display_name.clone(),
        }
    }

    fn render(&self, file_kind: &str) -> Result<String, ActiveProjectError> {
        let field = |value: &str, what: &str| -> Result<String, ActiveProjectError> {
            if value.contains('"') || value.contains('\\') || value.chars().any(char::is_control) {
                return Err(ActiveProjectError::InvalidPersonalFile {
                    path: file_kind.to_string(),
                    message: format!("{what} {value:?} cannot be stored"),
                });
            }
            Ok(value.replace('"', "\\\""))
        };
        let mut content = String::from("version = 1\n");
        if let Some(hrn) = &self.hrn {
            content.push_str(&format!(
                "project_hrn = \"{}\"\n",
                field(hrn, "project HRN")?
            ));
        }
        if let Some(root) = &self.root {
            content.push_str(&format!(
                "root = \"{}\"\n",
                field(&root.display().to_string(), "root")?
            ));
        }
        content.push_str(&format!(
            "name = \"{}\"\n",
            field(&self.display_name, "project name")?
        ));
        Ok(content)
    }

    fn parse(content: &str, path: &Path) -> Result<Self, ActiveProjectError> {
        let invalid = |message: String| ActiveProjectError::InvalidPersonalFile {
            path: path.display().to_string(),
            message,
        };
        let mut reference = Self {
            hrn: None,
            root: None,
            display_name: String::new(),
        };
        let mut saw_version_one = false;
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let separator = [line.find('='), line.find(':')]
                .into_iter()
                .flatten()
                .min()
                .ok_or_else(|| invalid(format!("expected a `key = value` line, found {line:?}")))?;
            let key = line[..separator].trim();
            let value = line[separator + 1..]
                .trim()
                .trim_matches(|ch| ch == '"' || ch == '\'')
                .to_string();
            match key {
                "version" => {
                    if value != "1" {
                        return Err(invalid(format!(
                            "unsupported version {value:?}: expected 1"
                        )));
                    }
                    saw_version_one = true;
                }
                "project_hrn" => reference.hrn = Some(value),
                "root" => reference.root = Some(PathBuf::from(value)),
                "name" => reference.display_name = value,
                // Unknown keys are ignored so newer files stay
                // readable; they carry no authority.
                _ => {}
            }
        }
        if !saw_version_one {
            return Err(invalid("missing `version = 1` line".to_string()));
        }
        if reference.hrn.is_none() && reference.root.is_none() {
            return Err(invalid(
                "expected a `project_hrn` or `root` line naming the project".to_string(),
            ));
        }
        Ok(reference)
    }
}

/// Validates a session id as one safe file-name token (the same
/// rule task-worktree sessions use).
fn validate_session_id(session_id: &str) -> Result<(), ActiveProjectError> {
    let valid = !session_id.is_empty()
        && session_id.len() <= 128
        && session_id != "."
        && session_id != ".."
        && session_id
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(ActiveProjectError::InvalidSession(session_id.to_string()))
    }
}

/// Path of the binding file for one session, below the state app
/// directory. `None` when no state home resolves; the session then
/// simply has no binding.
pub fn session_binding_path(
    dirs: &BoardsDirs,
    session_id: &str,
) -> Result<Option<PathBuf>, ActiveProjectError> {
    validate_session_id(session_id)?;
    Ok(dirs.state_app_dir().map(|dir| {
        dir.join(SESSION_BINDING_DIR)
            .join(format!("{session_id}.toml"))
    }))
}

/// A session bound to a project, as stored on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBinding {
    /// Session identifier.
    pub session: String,
    /// Stored project reference.
    pub project: StoredProjectRef,
}

/// Loads the binding of one session; a missing file (or no state
/// home) means the session is bound to nothing.
pub fn load_session_binding(
    dirs: &BoardsDirs,
    session_id: &str,
) -> Result<Option<SessionBinding>, ActiveProjectError> {
    let Some(path) = session_binding_path(dirs, session_id)? else {
        return Ok(None);
    };
    if !path.is_file() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path).map_err(|error| active_io(&path, error))?;
    let project = StoredProjectRef::parse(&content, &path)?;
    Ok(Some(SessionBinding {
        session: session_id.to_string(),
        project,
    }))
}

/// Binds a session to a project explicitly, replacing any previous
/// binding of that session. This is the only way a binding is
/// created or changed; resolution never binds implicitly.
pub fn bind_session_project(
    dirs: &BoardsDirs,
    session_id: &str,
    identity: &ActiveProjectIdentity,
) -> Result<PathBuf, ActiveProjectError> {
    let path = session_binding_path(dirs, session_id)?
        .ok_or_else(|| ActiveProjectError::Dirs(DirsError::HomeUnavailable))?;
    let reference = StoredProjectRef::from_identity(identity);
    let mut content = reference.render(&path.display().to_string())?;
    content.push_str(&format!("session = \"{session_id}\"\n"));
    write_atomic(&path, &content).map_err(|message| ActiveProjectError::Io {
        path: path.display().to_string(),
        message,
    })?;
    Ok(path)
}

/// Detaches a session from its project explicitly, removing the
/// binding file. Returns the previous binding, when one existed.
/// Detaching is never a side effect of changing directory or of
/// selecting another project.
pub fn detach_session_project(
    dirs: &BoardsDirs,
    session_id: &str,
) -> Result<Option<SessionBinding>, ActiveProjectError> {
    let Some(path) = session_binding_path(dirs, session_id)? else {
        return Ok(None);
    };
    let previous = load_session_binding(dirs, session_id)?;
    if previous.is_some() {
        fs::remove_file(&path).map_err(|error| active_io(&path, error))?;
    }
    Ok(previous)
}

/// Path of the saved active-project preference file.
#[must_use]
pub fn active_project_preference_path(dirs: &BoardsDirs) -> Option<PathBuf> {
    dirs.config_app_dir()
        .map(|dir| dir.join(ACTIVE_PREFERENCE_FILE))
}

/// Loads the saved active-project preference; a missing file (or
/// no config home) means no preference. An invalid file is a typed
/// error naming its origin.
pub fn load_active_project_preference(
    dirs: &BoardsDirs,
) -> Result<Option<StoredProjectRef>, ActiveProjectError> {
    let Some(path) = active_project_preference_path(dirs) else {
        return Ok(None);
    };
    if !path.is_file() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path).map_err(|error| active_io(&path, error))?;
    Ok(Some(StoredProjectRef::parse(&content, &path)?))
}

/// Saves the active-project preference for this user.
pub fn save_active_project_preference(
    dirs: &BoardsDirs,
    identity: &ActiveProjectIdentity,
) -> Result<PathBuf, ActiveProjectError> {
    let path = active_project_preference_path(dirs)
        .ok_or_else(|| ActiveProjectError::Dirs(DirsError::HomeUnavailable))?;
    let reference = StoredProjectRef::from_identity(identity);
    let content = reference.render(&path.display().to_string())?;
    write_atomic(&path, &content).map_err(|message| ActiveProjectError::Io {
        path: path.display().to_string(),
        message,
    })?;
    Ok(path)
}

/// Clears the saved active-project preference. Returns whether one
/// existed.
pub fn clear_active_project_preference(dirs: &BoardsDirs) -> Result<bool, ActiveProjectError> {
    let Some(path) = active_project_preference_path(dirs) else {
        return Ok(false);
    };
    if !path.is_file() {
        return Ok(false);
    }
    fs::remove_file(&path).map_err(|error| active_io(&path, error))?;
    Ok(true)
}

/// One project found below an indicated root by
/// [`discover_projects_under`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredProject {
    /// Project root directory.
    pub root: String,
    /// Visible project name (configuration, else folder name).
    pub display_name: String,
}

/// Outcome of discovering projects below one indicated root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDiscovery {
    /// Root the user indicated (absolute, lexical).
    pub indicated_root: String,
    /// Projects found below it, in root-path order. Homonym
    /// clones appear as distinct entries with distinct roots.
    pub projects: Vec<DiscoveredProject>,
    /// Whether the walk stopped at the visited-directory bound
    /// before covering the whole tree.
    pub truncated: bool,
}

/// Whether a directory is itself a Backlog project root (the same
/// test ancestor discovery uses).
fn is_project_root(directory: &Path) -> bool {
    crate::project::resolve_backlog_directory(directory)
        .config_path
        .is_some()
        || directory.join("backlog.json").is_file()
}

/// Visible name of a project root: configured `project_name` when
/// readable, else the folder name. Never fails: an unreadable
/// configuration explains by folder instead of aborting discovery.
fn project_display_name(root: &Path) -> String {
    let resolution = crate::project::resolve_backlog_directory(root);
    if let Some(config_path) = &resolution.config_path {
        if let Ok(content) = fs::read_to_string(config_path) {
            if let Ok(document) = crate::config::parse_config(&content, config_path) {
                let name = document.config.project_name.trim();
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
    }
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "local".to_string())
}

fn live_status(root: &Path) -> PathStatus {
    if root.is_dir() {
        PathStatus::Present
    } else {
        PathStatus::Missing
    }
}

/// Identity of one catalogued project, with live (not merely
/// recorded) path status: a `Missing` entry resolves here and is
/// still refused by the write gate.
fn identity_for_catalog_entry(
    dirs: &BoardsDirs,
    entry: &ProjectEntry,
) -> Result<ActiveProjectIdentity, ActiveProjectError> {
    let root = dirs.managed_project_path(&entry.slug)?;
    let status = live_status(&root);
    let display_name = if status == PathStatus::Present && is_project_root(&root) {
        project_display_name(&root)
    } else {
        entry.slug.clone()
    };
    Ok(ActiveProjectIdentity {
        root: Some(root.display().to_string()),
        display_name,
        catalog_hrn: Some(entry.hrn.canonical()),
        catalog_slug: Some(entry.slug.clone()),
        workspace_hrn: Some(entry.workspace_hrn.canonical()),
        source_key: None,
        path_status: Some(status),
    })
}

/// Identity for a root directory, enriched with catalog facts
/// when the root is a catalogued managed directory (registry
/// project or adopted local), under the catalog slug.
fn identity_for_root(
    dirs: &BoardsDirs,
    catalog: &LocalCatalog,
    root: &Path,
) -> Result<ActiveProjectIdentity, ActiveProjectError> {
    let absolute = absolute_lexical(root);
    for entry in catalog.projects() {
        if let Ok(managed) = dirs.managed_project_path(&entry.slug) {
            if absolute_lexical(&managed) == absolute {
                return identity_for_catalog_entry(dirs, &entry);
            }
        }
    }
    for local in catalog.locals() {
        if let Ok(managed) = dirs.managed_project_path(&local.slug) {
            if absolute_lexical(&managed) == absolute {
                let status = live_status(&managed);
                return Ok(ActiveProjectIdentity {
                    display_name: if status == PathStatus::Present && is_project_root(&managed) {
                        project_display_name(&managed)
                    } else {
                        local.slug.clone()
                    },
                    root: Some(managed.display().to_string()),
                    catalog_hrn: None,
                    catalog_slug: Some(local.slug.clone()),
                    workspace_hrn: None,
                    source_key: Some(local.source_key.clone()),
                    path_status: Some(status),
                });
            }
        }
    }
    Ok(ActiveProjectIdentity {
        display_name: project_display_name(&absolute),
        root: Some(absolute.display().to_string()),
        catalog_hrn: None,
        catalog_slug: None,
        workspace_hrn: None,
        source_key: None,
        path_status: Some(live_status(&absolute)),
    })
}

/// Identity named by a stored reference (session binding or
/// preference): the catalog entry when the HRN is catalogued,
/// else the stored root enriched when possible, else the bare
/// HRN with its stored name.
fn identity_for_stored_ref(
    dirs: &BoardsDirs,
    catalog: &LocalCatalog,
    stored: &StoredProjectRef,
) -> Result<ActiveProjectIdentity, ActiveProjectError> {
    if let Some(hrn) = &stored.hrn {
        if let Some(entry) = catalog
            .projects()
            .iter()
            .find(|entry| entry.hrn.canonical() == *hrn)
        {
            return identity_for_catalog_entry(dirs, entry);
        }
    }
    if let Some(root) = &stored.root {
        let mut identity = identity_for_root(dirs, catalog, root)?;
        if identity.catalog_hrn.is_none() {
            identity.catalog_hrn = stored.hrn.clone();
        }
        if !stored.display_name.is_empty() && identity.path_status != Some(PathStatus::Present) {
            identity.display_name = stored.display_name.clone();
        }
        return Ok(identity);
    }
    Ok(ActiveProjectIdentity {
        root: None,
        display_name: if stored.display_name.is_empty() {
            stored
                .hrn
                .as_deref()
                .and_then(|hrn| hrn.rsplit('/').next())
                .unwrap_or("local")
                .to_string()
        } else {
            stored.display_name.clone()
        },
        catalog_hrn: stored.hrn.clone(),
        catalog_slug: None,
        workspace_hrn: None,
        source_key: None,
        path_status: None,
    })
}

/// Discovers every project below one indicated root without
/// writing anything.
///
/// The walk only reads directory entries and project
/// configurations: nothing is cloned, no catalog or folder is
/// created, and symbolic links are never followed — a symlinked
/// directory is skipped whole, and every directory entered must
/// canonicalize inside the canonical indicated root, so a link
/// can never lead the walk outside it. `.git`, `target` and
/// `node_modules` directories and each found project's backlog
/// data directory are pruned; nested projects below a found
/// project are still reported. Homonym clones (same visible
/// name, distinct roots) are distinct entries.
pub fn discover_projects_under(root: &Path) -> Result<ProjectDiscovery, ActiveProjectError> {
    let indicated = absolute_lexical(root);
    let metadata = fs::metadata(&indicated).map_err(|error| active_io(&indicated, error))?;
    if !metadata.is_dir() {
        return Err(ActiveProjectError::Io {
            path: indicated.display().to_string(),
            message: "indicated root is not an existing directory".to_string(),
        });
    }
    let canonical_root =
        fs::canonicalize(&indicated).map_err(|error| active_io(&indicated, error))?;
    let mut projects = Vec::new();
    let mut truncated = false;
    let mut visited = 0usize;
    let mut stack = vec![indicated.clone()];
    while let Some(directory) = stack.pop() {
        visited += 1;
        if visited > MAX_DISCOVERY_DIRS {
            truncated = true;
            break;
        }
        let mut skip_backlog_dir: Option<PathBuf> = None;
        if is_project_root(&directory) {
            projects.push(DiscoveredProject {
                root: directory.display().to_string(),
                display_name: project_display_name(&directory),
            });
            if let Some(backlog_path) =
                crate::project::resolve_backlog_directory(&directory).backlog_path
            {
                skip_backlog_dir = Some(absolute_lexical(&backlog_path));
            }
        }
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if directory == indicated => {
                return Err(active_io(&indicated, error));
            }
            Err(_) => continue,
        };
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // Never follow a symbolic link, file or directory:
            // the walk stays inside the indicated root by
            // construction, and broken links cannot abort it.
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if PRUNED_DISCOVERY_DIRS.contains(&name.as_str()) {
                continue;
            }
            let child = entry.path();
            if skip_backlog_dir.as_deref() == Some(absolute_lexical(&child).as_path()) {
                continue;
            }
            let Ok(canonical) = fs::canonicalize(&child) else {
                continue;
            };
            if !canonical.starts_with(&canonical_root) {
                continue;
            }
            children.push(child);
        }
        children.sort();
        // Push reversed so pop() visits in sorted order.
        stack.extend(children.into_iter().rev());
    }
    projects.sort_by(|left, right| left.root.cmp(&right.root));
    Ok(ProjectDiscovery {
        indicated_root: indicated.display().to_string(),
        projects,
        truncated,
    })
}

fn push_candidate(
    candidates: &mut Vec<ActiveProjectCandidate>,
    identity: ActiveProjectIdentity,
    source: ActiveProjectSource,
    reason: String,
) {
    if candidates
        .iter()
        .any(|candidate| candidate.identity.same_project(&identity))
    {
        return;
    }
    candidates.push(ActiveProjectCandidate {
        identity,
        source,
        reason,
        selected: false,
    });
}

/// The linked-worktree rung: when the start directory sits in a
/// Git linked worktree (its per-worktree Git directory differs
/// from the clone common directory), the worktree's own project
/// root wins when known, else the clone sharing the common
/// directory. A plain checkout (one worktree) is not this rung.
fn linked_worktree_candidate(
    dirs: &BoardsDirs,
    catalog: &LocalCatalog,
    start: &Path,
    pool_roots: &[PathBuf],
) -> Result<Option<(ActiveProjectIdentity, String)>, ActiveProjectError> {
    let Some(checkout) = crate::project::checkout_identity_at(start) else {
        return Ok(None);
    };
    let (Some(git_dir), Some(common_dir)) = (&checkout.git_dir, &checkout.common_dir) else {
        return Ok(None);
    };
    if git_dir == common_dir {
        return Ok(None);
    }
    let toplevel = crate::project::git_toplevel_at(start)
        .or_else(|| checkout.worktree_root.clone())
        .map(|path| absolute_lexical(&path));
    if let Some(toplevel) = &toplevel {
        if pool_roots
            .iter()
            .any(|root| absolute_lexical(root) == *toplevel)
        {
            let identity = identity_for_root(dirs, catalog, toplevel)?;
            return Ok(Some((
                identity,
                format!(
                    "start directory is inside linked worktree {} of this clone",
                    toplevel.display()
                ),
            )));
        }
    }
    let mut clone_roots: Vec<PathBuf> = pool_roots.to_vec();
    for entry in catalog.projects() {
        if let Ok(managed) = dirs.managed_project_path(&entry.slug) {
            if managed.is_dir() {
                clone_roots.push(managed);
            }
        }
    }
    for root in &clone_roots {
        if let Some(candidate) = crate::project::checkout_identity_at(root) {
            if candidate.common_dir.as_ref() == Some(common_dir) {
                let identity = identity_for_root(dirs, catalog, root)?;
                return Ok(Some((
                    identity,
                    format!(
                        "start directory is inside a linked worktree of clone {}",
                        root.display()
                    ),
                )));
            }
        }
    }
    Ok(None)
}

/// Explains the active project for one intention: identity and
/// reason for the winner, and identity plus reason for every
/// other candidate considered. Never blocks on a tie or a
/// session conflict — those are reported in the document;
/// [`require_writable_active_project`] is the blocking gate.
pub fn explain_active_project(
    dirs: &BoardsDirs,
    catalog: &LocalCatalog,
    request: &ActiveProjectRequest,
) -> Result<ActiveProjectExplanation, ActiveProjectError> {
    let start = absolute_lexical(&request.start);
    let ancestor_roots = crate::project::find_project_candidates(&start);
    let mut discovered: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut discovery_truncated = false;
    for indicated in &request.search_roots {
        let discovery = discover_projects_under(indicated)?;
        if discovery.truncated {
            discovery_truncated = true;
        }
        for project in discovery.projects {
            discovered.push((PathBuf::from(project.root), indicated.clone()));
        }
    }
    let pool_roots: Vec<PathBuf> = ancestor_roots
        .iter()
        .cloned()
        .chain(discovered.iter().map(|(root, _)| root.clone()))
        .collect();

    // Rung 1: explicit selection.
    let mut explicit_unique: Option<(ActiveProjectIdentity, String)> = None;
    let mut explicit_tied: Vec<(ActiveProjectIdentity, String)> = Vec::new();
    match &request.explicit {
        Some(ExplicitProjectRef::Name(name)) => {
            if let Some(entry) = catalog.resolve_project(name) {
                let identity = identity_for_catalog_entry(dirs, &entry)?;
                explicit_unique = Some((
                    identity,
                    format!(
                        "explicit selection {name:?} resolved in the catalog to {} (slug {})",
                        entry.hrn.canonical(),
                        entry.slug
                    ),
                ));
            } else {
                let mut matches: Vec<ActiveProjectIdentity> = Vec::new();
                for root in &pool_roots {
                    let identity = identity_for_root(dirs, catalog, root)?;
                    let folder_name = root
                        .file_name()
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if identity.display_name == *name || folder_name == *name {
                        if !matches.iter().any(|seen| seen.same_project(&identity)) {
                            matches.push(identity);
                        }
                    }
                }
                match matches.len() {
                    0 => return Err(ActiveProjectError::UnknownExplicit(name.clone())),
                    1 => {
                        let identity = matches.into_iter().next().expect("one match");
                        explicit_unique = Some((
                            identity.clone(),
                            format!(
                                "explicit selection matched the one project named {name:?} at {}",
                                identity.root.as_deref().unwrap_or("-")
                            ),
                        ));
                    }
                    _ => {
                        for identity in matches {
                            explicit_tied.push((
                                identity.clone(),
                                format!(
                                    "explicit selection {name:?} matches this homonym clone at {}; select by exact root or catalog HRN before writing",
                                    identity.root.as_deref().unwrap_or("-")
                                ),
                            ));
                        }
                    }
                }
            }
        }
        Some(ExplicitProjectRef::Root(root)) => {
            let absolute = absolute_lexical(root);
            let mut in_catalog = false;
            for entry in catalog.projects() {
                if let Ok(managed) = dirs.managed_project_path(&entry.slug) {
                    if absolute_lexical(&managed) == absolute {
                        in_catalog = true;
                    }
                }
            }
            for local in catalog.locals() {
                if let Ok(managed) = dirs.managed_project_path(&local.slug) {
                    if absolute_lexical(&managed) == absolute {
                        in_catalog = true;
                    }
                }
            }
            let in_pool = pool_roots
                .iter()
                .any(|candidate| absolute_lexical(candidate) == absolute);
            if !in_pool && !in_catalog && !(absolute.is_dir() && is_project_root(&absolute)) {
                return Err(ActiveProjectError::UnknownExplicit(
                    absolute.display().to_string(),
                ));
            }
            let identity = identity_for_root(dirs, catalog, &absolute)?;
            explicit_unique = Some((
                identity,
                format!("explicit selection by exact root {}", absolute.display()),
            ));
        }
        None => {}
    }

    // Rung 2: session binding.
    let mut session_candidate: Option<(ActiveProjectIdentity, String)> = None;
    if let Some(session_id) = &request.session {
        if let Some(binding) = load_session_binding(dirs, session_id)? {
            let identity = identity_for_stored_ref(dirs, catalog, &binding.project)?;
            session_candidate = Some((
                identity,
                format!("session {session_id:?} is bound to this project"),
            ));
        }
    }

    // Rung 3: linked worktree.
    let worktree_candidate = linked_worktree_candidate(dirs, catalog, &start, &pool_roots)?;

    // Rung 4: nearest enclosing root (the existing ancestor rule:
    // a single candidate, or the start directory itself a root).
    let mut ancestor_candidates: Vec<(ActiveProjectIdentity, String)> = Vec::new();
    let exact_ancestor = ancestor_roots
        .iter()
        .any(|root| absolute_lexical(root) == start);
    for root in &ancestor_roots {
        let identity = identity_for_root(dirs, catalog, root)?;
        let reason = if exact_ancestor && absolute_lexical(root) == start {
            "start directory is itself this project root".to_string()
        } else if ancestor_roots.len() == 1 {
            "nearest enclosing project root of the start directory".to_string()
        } else {
            "enclosing project root contains the start directory; the tie needs an explicit selection".to_string()
        };
        ancestor_candidates.push((identity, reason));
    }

    // Rung 5: saved preference (only reached below).
    let mut preference_candidate: Option<(ActiveProjectIdentity, String)> = None;
    if let Some(stored) = load_active_project_preference(dirs)? {
        let identity = identity_for_stored_ref(dirs, catalog, &stored)?;
        preference_candidate = Some((identity, "saved active-project preference".to_string()));
    }

    // Assemble every candidate, highest rung first, one entry per
    // distinct identity.
    let mut candidates: Vec<ActiveProjectCandidate> = Vec::new();
    if let Some((identity, reason)) = &explicit_unique {
        push_candidate(
            &mut candidates,
            identity.clone(),
            ActiveProjectSource::ExplicitSelection,
            reason.clone(),
        );
    }
    for (identity, reason) in &explicit_tied {
        push_candidate(
            &mut candidates,
            identity.clone(),
            ActiveProjectSource::ExplicitSelection,
            reason.clone(),
        );
    }
    if let Some((identity, reason)) = &session_candidate {
        push_candidate(
            &mut candidates,
            identity.clone(),
            ActiveProjectSource::Session,
            reason.clone(),
        );
    }
    if let Some((identity, reason)) = &worktree_candidate {
        push_candidate(
            &mut candidates,
            identity.clone(),
            ActiveProjectSource::LinkedWorktree,
            reason.clone(),
        );
    }
    for (identity, reason) in &ancestor_candidates {
        push_candidate(
            &mut candidates,
            identity.clone(),
            ActiveProjectSource::NearestRoot,
            reason.clone(),
        );
    }
    if let Some((identity, reason)) = &preference_candidate {
        push_candidate(
            &mut candidates,
            identity.clone(),
            ActiveProjectSource::SavedPreference,
            reason.clone(),
        );
    }
    for (root, indicated) in &discovered {
        if let Ok(identity) = identity_for_root(dirs, catalog, root) {
            push_candidate(
                &mut candidates,
                identity,
                ActiveProjectSource::Discovery,
                format!(
                    "discovered under {}; not selected by any rung",
                    indicated.display()
                ),
            );
        }
    }

    // Decide. An explicit selection contrary to a bound session
    // selects nothing: the conflict is reported and writes stay
    // blocked until an explicit detach.
    let mut selected: Option<ActiveProjectIdentity> = None;
    let mut source: Option<ActiveProjectSource> = None;
    let mut ambiguous = false;
    let mut conflict: Option<SessionConflictExplanation> = None;
    if let Some((explicit_identity, _)) = &explicit_unique {
        match &session_candidate {
            Some((session_identity, _)) if !explicit_identity.same_project(session_identity) => {
                conflict = Some(SessionConflictExplanation {
                    session: request.session.clone().unwrap_or_default(),
                    session_identity: session_identity.clone(),
                    explicit_identity: explicit_identity.clone(),
                    message: "explicit selection contradicts the project bound to this session; detach the session explicitly before writing".to_string(),
                });
            }
            _ => {
                selected = Some(explicit_identity.clone());
                source = Some(ActiveProjectSource::ExplicitSelection);
            }
        }
    } else if !explicit_tied.is_empty() {
        ambiguous = true;
    } else if let Some((session_identity, _)) = &session_candidate {
        selected = Some(session_identity.clone());
        source = Some(ActiveProjectSource::Session);
    } else if let Some((worktree_identity, _)) = &worktree_candidate {
        selected = Some(worktree_identity.clone());
        source = Some(ActiveProjectSource::LinkedWorktree);
    } else if !ancestor_candidates.is_empty() {
        let exact = ancestor_candidates.iter().find(|(identity, _)| {
            identity.root.as_deref() == Some(start.display().to_string().as_str())
        });
        if let Some((identity, _)) = exact {
            selected = Some(identity.clone());
            source = Some(ActiveProjectSource::NearestRoot);
        } else if ancestor_candidates.len() == 1 {
            selected = Some(ancestor_candidates[0].0.clone());
            source = Some(ActiveProjectSource::NearestRoot);
        } else {
            ambiguous = true;
        }
    } else if let Some((preference_identity, _)) = &preference_candidate {
        selected = Some(preference_identity.clone());
        source = Some(ActiveProjectSource::SavedPreference);
    }

    if let Some(winner) = &selected {
        for candidate in &mut candidates {
            if candidate.identity.same_project(winner) {
                candidate.selected = true;
            }
        }
    }

    Ok(ActiveProjectExplanation {
        schema_version: ACTIVE_PROJECT_SCHEMA_VERSION,
        start: start.display().to_string(),
        source,
        selected,
        ambiguous,
        conflict,
        candidates,
        truncated: discovery_truncated,
    })
}

fn tied_identities(explanation: &ActiveProjectExplanation) -> Vec<ActiveProjectIdentity> {
    let explicit: Vec<ActiveProjectIdentity> = explanation
        .candidates
        .iter()
        .filter(|candidate| candidate.source == ActiveProjectSource::ExplicitSelection)
        .map(|candidate| candidate.identity.clone())
        .collect();
    if explicit.len() > 1 {
        return explicit;
    }
    explanation
        .candidates
        .iter()
        .filter(|candidate| candidate.source == ActiveProjectSource::NearestRoot)
        .map(|candidate| candidate.identity.clone())
        .collect()
}

/// Resolves the one active project for reading: the selected
/// identity, or a typed refusal (`Ambiguous`, `SessionConflict`,
/// `NotFound`, `UnknownExplicit`). A tie therefore never resolves
/// by list order; callers that only need to *show* the situation
/// use [`explain_active_project`], which never refuses on ties.
pub fn resolve_active_project(
    dirs: &BoardsDirs,
    catalog: &LocalCatalog,
    request: &ActiveProjectRequest,
) -> Result<ActiveProjectIdentity, ActiveProjectError> {
    let explanation = explain_active_project(dirs, catalog, request)?;
    if let Some(conflict) = &explanation.conflict {
        return Err(ActiveProjectError::SessionConflict {
            session: conflict.session.clone(),
            session_identity: conflict.session_identity.clone(),
            explicit_identity: conflict.explicit_identity.clone(),
        });
    }
    if let Some(selected) = explanation.selected {
        return Ok(selected);
    }
    if explanation.ambiguous {
        return Err(ActiveProjectError::Ambiguous {
            candidates: tied_identities(&explanation),
        });
    }
    Err(ActiveProjectError::NotFound)
}

/// The write gate: like [`resolve_active_project`], plus refusing
/// a selected catalogued project whose directory is
/// [`PathStatus::Missing`]. Any refusal happens before the caller
/// writes anywhere — nothing is written to any candidate.
pub fn require_writable_active_project(
    dirs: &BoardsDirs,
    catalog: &LocalCatalog,
    request: &ActiveProjectRequest,
) -> Result<ActiveProjectIdentity, ActiveProjectError> {
    let identity = resolve_active_project(dirs, catalog, request)?;
    if identity.path_status == Some(PathStatus::Missing) {
        return Err(ActiveProjectError::WriteBlockedMissing { identity });
    }
    Ok(identity)
}

/// Resolves an explicit personal selection (HDB-386) through the
/// personal catalog only: [`LocalCatalog::resolve_project`]
/// (canonical HRN, then local alias, then directory slug), plus
/// adopted locals by slug. A session bound to a different project
/// is the typed [`ActiveProjectError::SessionConflict`]; an
/// agreeing or absent session resolves normally.
///
/// Unlike [`resolve_active_project`], this never walks the
/// caller's ancestors and never runs the linked-worktree rung or
/// any Git probe: an unknown selector is
/// [`ActiveProjectError::UnknownExplicit`] even when a legacy
/// project root containing the working directory shares the
/// selector as its folder name. The general resolution above
/// keeps every rung; this variant is only for the explicit
/// `--personal` path.
pub fn resolve_personal_project(
    dirs: &BoardsDirs,
    catalog: &LocalCatalog,
    selector: &str,
    session: Option<&str>,
) -> Result<ActiveProjectIdentity, ActiveProjectError> {
    let identity = if let Some(entry) = catalog.resolve_project(selector) {
        identity_for_catalog_entry(dirs, &entry)?
    } else if let Some(local) = catalog.resolve_local(selector) {
        let root = dirs.managed_project_path(&local.slug)?;
        identity_for_root(dirs, catalog, &root)?
    } else {
        return Err(ActiveProjectError::UnknownExplicit(selector.to_string()));
    };
    if let Some(session_id) = session.map(str::trim).filter(|value| !value.is_empty()) {
        if let Some(binding) = load_session_binding(dirs, session_id)? {
            let session_identity = identity_for_stored_ref(dirs, catalog, &binding.project)?;
            if !identity.same_project(&session_identity) {
                return Err(ActiveProjectError::SessionConflict {
                    session: session_id.to_string(),
                    session_identity,
                    explicit_identity: identity,
                });
            }
        }
    }
    Ok(identity)
}

/// The write gate for [`resolve_personal_project`]: like it, plus
/// refusing a catalogued project whose directory is
/// [`PathStatus::Missing`]. Any refusal happens before the caller
/// writes anywhere.
pub fn require_writable_personal_project(
    dirs: &BoardsDirs,
    catalog: &LocalCatalog,
    selector: &str,
    session: Option<&str>,
) -> Result<ActiveProjectIdentity, ActiveProjectError> {
    let identity = resolve_personal_project(dirs, catalog, selector, session)?;
    if identity.path_status == Some(PathStatus::Missing) {
        return Err(ActiveProjectError::WriteBlockedMissing { identity });
    }
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_core::{Project, SourceId, Workspace};
    use std::collections::BTreeMap;
    use std::process::Command;

    const PARTITION: &str = "hodei";
    const REGION: &str = "global";
    const ACCOUNT: &str = "acme";

    fn temp_dirs(tag: &str) -> BoardsDirs {
        let base = std::env::temp_dir().join(format!(
            "hb-active-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let _ = fs::remove_dir_all(&base);
        BoardsDirs {
            config_home: Some(base.join("config")),
            data_home: Some(base.join("data")),
            state_home: Some(base.join("state")),
            cache_home: Some(base.join("cache")),
            runtime_dir: Some(base.join("runtime")),
        }
    }

    fn cleanup_base(dirs: &BoardsDirs) {
        if let Some(config_home) = &dirs.config_home {
            if let Some(base) = config_home.parent() {
                let _ = fs::remove_dir_all(base);
            }
        }
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hb-active-scratch-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Seeds a plain Backlog project checkout (no catalog record).
    fn seed_clone(root: &Path, project_name: &str) {
        let backlog = root.join("backlog");
        fs::create_dir_all(backlog.join("tasks")).expect("clone dirs");
        fs::write(
            backlog.join("config.yml"),
            format!("project_name: {project_name}\nstatuses: [To Do, Done]\ntask_prefix: T\n"),
        )
        .expect("clone config");
    }

    fn root_identity(root: &Path, display_name: &str) -> ActiveProjectIdentity {
        ActiveProjectIdentity {
            root: Some(root.display().to_string()),
            display_name: display_name.to_string(),
            catalog_hrn: None,
            catalog_slug: None,
            workspace_hrn: None,
            source_key: None,
            path_status: Some(PathStatus::Present),
        }
    }

    fn make_project(path: &str, name: &str, source_id: &str, workspace: &Workspace) -> Project {
        Project::new(
            PARTITION,
            REGION,
            ACCOUNT,
            path,
            name,
            SourceId::new(source_id).expect("source id"),
            Vec::new(),
        )
        .expect("project")
        .with_workspace(workspace)
        .expect("with workspace")
    }

    /// Catalog with Alpha (alpha) and Beta (beta) in one workspace;
    /// returns (catalog, alpha entry, beta entry).
    fn catalog_fixture(dirs: &BoardsDirs) -> (LocalCatalog, ProjectEntry, ProjectEntry) {
        let workspace = Workspace::new(PARTITION, REGION, ACCOUNT, "ws", "Ws").expect("workspace");
        let alpha = make_project("alpha", "Alpha", "src-alpha", &workspace);
        let beta = make_project("beta", "Beta", "src-beta", &workspace);
        let (mut catalog, _) =
            LocalCatalog::rebuild(dirs, &[workspace], &[alpha, beta], &[]).expect("rebuild");
        let entry_a = catalog
            .projects()
            .into_iter()
            .find(|entry| entry.slug.contains("alpha"))
            .expect("alpha entry");
        let entry_b = catalog
            .projects()
            .into_iter()
            .find(|entry| entry.slug.contains("beta"))
            .expect("beta entry");
        catalog
            .set_project_alias(&entry_b.hrn, "beta-alias")
            .expect("alias");
        (catalog, entry_a, entry_b)
    }

    fn git(directory: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(directory)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn explicit_catalog_name_wins_and_alias_is_the_same_project() {
        let dirs = temp_dirs("explicit");
        let scratch = scratch_dir("explicit");
        let (catalog, _alpha, beta) = catalog_fixture(&dirs);
        // HRN, alias and slug all name the same single project.
        for reference in [
            beta.hrn.canonical(),
            "beta-alias".to_string(),
            beta.slug.clone(),
        ] {
            let request = ActiveProjectRequest::new(&scratch).with_explicit_name(reference);
            let explanation = explain_active_project(&dirs, &catalog, &request).expect("explain");
            let selected = explanation.selected.expect("selected");
            assert_eq!(selected.catalog_hrn, Some(beta.hrn.canonical()));
            assert_eq!(
                explanation.source,
                Some(ActiveProjectSource::ExplicitSelection)
            );
            assert!(
                explanation.candidates[0].reason.contains("catalog"),
                "reason must explain the catalog resolution: {}",
                explanation.candidates[0].reason
            );
            assert!(explanation.candidates[0].selected);
        }
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn session_conflict_blocks_until_explicit_detach() {
        let dirs = temp_dirs("conflict");
        let scratch = scratch_dir("conflict");
        let (catalog, alpha, beta) = catalog_fixture(&dirs);
        // Seed both managed directories so the write gate below
        // can only refuse on the conflict, never on Missing.
        for entry in [&alpha, &beta] {
            let root = dirs
                .managed_project_path(&entry.slug)
                .expect("managed path");
            fs::create_dir_all(root.join("backlog/tasks")).expect("seed managed dirs");
            fs::write(
                root.join("backlog/config.yml"),
                format!(
                    "project_name: {}\nstatuses: [To Do, Done]\ntask_prefix: T\n",
                    entry.slug
                ),
            )
            .expect("seed managed config");
        }
        let alpha_identity = identity_for_catalog_entry(&dirs, &alpha).expect("alpha identity");
        bind_session_project(&dirs, "agent-1", &alpha_identity).expect("bind");

        let request = ActiveProjectRequest::new(&scratch)
            .with_explicit_name(beta.slug.clone())
            .with_session("agent-1");
        let explanation = explain_active_project(&dirs, &catalog, &request).expect("explain");
        assert!(explanation.selected.is_none(), "conflict selects nothing");
        let conflict = explanation.conflict.expect("conflict reported");
        assert_eq!(conflict.session, "agent-1");
        assert_eq!(
            conflict.session_identity.catalog_hrn,
            Some(alpha.hrn.canonical())
        );
        assert_eq!(
            conflict.explicit_identity.catalog_hrn,
            Some(beta.hrn.canonical())
        );
        let error = require_writable_active_project(&dirs, &catalog, &request)
            .expect_err("contrary selection must block");
        assert!(
            matches!(error, ActiveProjectError::SessionConflict { .. }),
            "{error}"
        );

        // Explicit with the session-bound project itself is fine.
        let agreeing = ActiveProjectRequest::new(&scratch)
            .with_explicit_name(alpha.slug.clone())
            .with_session("agent-1");
        let resolved = resolve_active_project(&dirs, &catalog, &agreeing).expect("agreeing");
        assert_eq!(resolved.catalog_hrn, Some(alpha.hrn.canonical()));

        // Only the explicit detach unblocks the contrary selection;
        // detachment is an operation, not a side effect.
        let detached = detach_session_project(&dirs, "agent-1").expect("detach");
        assert!(detached.is_some(), "binding existed");
        assert!(detach_session_project(&dirs, "agent-1")
            .expect("detach again")
            .is_none());
        let resolved = require_writable_active_project(&dirs, &catalog, &request)
            .expect("explicit wins after detach");
        assert_eq!(resolved.catalog_hrn, Some(beta.hrn.canonical()));
        let explanation = explain_active_project(&dirs, &catalog, &request).expect("explain after");
        assert_eq!(
            explanation
                .selected
                .expect("selected after detach")
                .catalog_hrn,
            Some(beta.hrn.canonical())
        );
        assert_eq!(
            explanation.source,
            Some(ActiveProjectSource::ExplicitSelection)
        );
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn personal_resolution_uses_the_catalog_only() {
        let dirs = temp_dirs("personal-only");
        let scratch = scratch_dir("personal-only");
        let (catalog, alpha, beta) = catalog_fixture(&dirs);
        let legacy = scratch.join("legacyproj");
        seed_clone(&legacy, "LegacyProj");
        let inside = legacy.join("sub");
        fs::create_dir_all(&inside).expect("inside legacy root");

        // The general resolution still matches the legacy ancestor
        // by folder name; the personal variant must not.
        let general = resolve_active_project(
            &dirs,
            &catalog,
            &ActiveProjectRequest::new(&inside).with_explicit_name("legacyproj"),
        )
        .expect("general resolution matches the ancestor");
        assert!(
            general
                .root
                .as_deref()
                .is_some_and(|root| root.ends_with("legacyproj")),
            "{general:?}"
        );
        let error = resolve_personal_project(&dirs, &catalog, "legacyproj", None)
            .expect_err("unknown personal selector must not match the ancestor");
        assert!(
            matches!(error, ActiveProjectError::UnknownExplicit(ref name) if name == "legacyproj"),
            "{error}"
        );

        // A catalogued slug resolves for reading even while its
        // directory is Missing; the writable gate refuses it.
        let identity = resolve_personal_project(&dirs, &catalog, &alpha.slug, None)
            .expect("catalogued slug resolves");
        assert_eq!(identity.catalog_hrn, Some(alpha.hrn.canonical()));
        assert_eq!(identity.path_status, Some(PathStatus::Missing));
        let error = require_writable_personal_project(&dirs, &catalog, &alpha.slug, None)
            .expect_err("Missing must block personal writes");
        assert!(
            matches!(error, ActiveProjectError::WriteBlockedMissing { .. }),
            "{error}"
        );

        // Session rules apply unchanged: a contrary explicit
        // selection conflicts, an agreeing one resolves.
        for entry in [&alpha, &beta] {
            let root = dirs
                .managed_project_path(&entry.slug)
                .expect("managed path");
            fs::create_dir_all(root.join("backlog/tasks")).expect("seed managed dirs");
            fs::write(
                root.join("backlog/config.yml"),
                format!(
                    "project_name: {}\nstatuses: [To Do, Done]\ntask_prefix: T\n",
                    entry.slug
                ),
            )
            .expect("seed managed config");
        }
        let alpha_identity = identity_for_catalog_entry(&dirs, &alpha).expect("alpha identity");
        bind_session_project(&dirs, "agent-1", &alpha_identity).expect("bind");
        let error = require_writable_personal_project(&dirs, &catalog, &beta.slug, Some("agent-1"))
            .expect_err("contrary personal selection must conflict");
        assert!(
            matches!(error, ActiveProjectError::SessionConflict { .. }),
            "{error}"
        );
        let resolved =
            require_writable_personal_project(&dirs, &catalog, &alpha.slug, Some("agent-1"))
                .expect("agreeing personal selection resolves");
        assert_eq!(resolved.catalog_hrn, Some(alpha.hrn.canonical()));

        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn session_wins_over_nearest_root_and_preference() {
        let dirs = temp_dirs("session-order");
        let scratch = scratch_dir("session-order");
        let catalog = LocalCatalog::new();
        let nearest = scratch.join("nearest");
        seed_clone(&nearest, "Nearest");
        let session_root = scratch.join("session-clone");
        seed_clone(&session_root, "SessionProject");
        let preference_root = scratch.join("pref-clone");
        seed_clone(&preference_root, "PrefProject");
        bind_session_project(&dirs, "s1", &root_identity(&session_root, "SessionProject"))
            .expect("bind");
        save_active_project_preference(&dirs, &root_identity(&preference_root, "PrefProject"))
            .expect("preference");

        let inside = nearest.join("deep").join("deeper");
        fs::create_dir_all(&inside).expect("inside");
        let with_session = ActiveProjectRequest::new(&inside).with_session("s1");
        let explanation = explain_active_project(&dirs, &catalog, &with_session).expect("explain");
        assert_eq!(explanation.source, Some(ActiveProjectSource::Session));
        assert_eq!(
            explanation.selected.expect("selected").root,
            Some(session_root.display().to_string())
        );

        // Without the session, the nearest root outranks the
        // saved preference (the pre-existing cwd behaviour).
        let without = ActiveProjectRequest::new(&inside);
        let explanation = explain_active_project(&dirs, &catalog, &without).expect("explain");
        assert_eq!(explanation.source, Some(ActiveProjectSource::NearestRoot));
        assert_eq!(
            explanation.selected.expect("selected").root,
            Some(nearest.display().to_string())
        );
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn saved_preference_is_the_last_rung() {
        let dirs = temp_dirs("preference");
        let scratch = scratch_dir("preference");
        let catalog = LocalCatalog::new();
        let preferred = scratch.join("preferred");
        seed_clone(&preferred, "Preferred");
        save_active_project_preference(&dirs, &root_identity(&preferred, "Preferred"))
            .expect("save preference");
        let loaded = load_active_project_preference(&dirs)
            .expect("load")
            .expect("present");
        assert_eq!(loaded.root, Some(preferred.clone()));

        let empty = scratch.join("empty");
        fs::create_dir_all(&empty).expect("empty");
        let request = ActiveProjectRequest::new(&empty);
        let explanation = explain_active_project(&dirs, &catalog, &request).expect("explain");
        assert_eq!(
            explanation.source,
            Some(ActiveProjectSource::SavedPreference)
        );
        assert_eq!(
            explanation.selected.expect("selected").root,
            Some(preferred.display().to_string())
        );

        assert!(clear_active_project_preference(&dirs).expect("clear"));
        assert!(!clear_active_project_preference(&dirs).expect("clear again"));
        let explanation = explain_active_project(&dirs, &catalog, &request).expect("explain");
        assert!(explanation.selected.is_none());
        assert!(!explanation.ambiguous);
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn homonym_clones_tie_on_explicit_name_until_root_selected() {
        let dirs = temp_dirs("homonyms");
        let scratch = scratch_dir("homonyms");
        let catalog = LocalCatalog::new();
        let clone_a = scratch.join("zone-a").join("boards");
        let clone_b = scratch.join("zone-b").join("boards");
        seed_clone(&clone_a, "Boards");
        seed_clone(&clone_b, "Boards");

        let request = ActiveProjectRequest::new(&scratch)
            .with_explicit_name("Boards")
            .with_search_root(&scratch);
        let explanation = explain_active_project(&dirs, &catalog, &request).expect("explain");
        assert!(explanation.ambiguous, "homonyms tie: {explanation:?}");
        assert!(explanation.selected.is_none());
        let tied: Vec<&ActiveProjectCandidate> = explanation
            .candidates
            .iter()
            .filter(|c| c.source == ActiveProjectSource::ExplicitSelection)
            .collect();
        assert_eq!(
            tied.len(),
            2,
            "both clones explained: {:?}",
            explanation.candidates
        );
        let roots: std::collections::BTreeSet<&str> = tied
            .iter()
            .filter_map(|c| c.identity.root.as_deref())
            .collect();
        assert!(roots.contains(clone_a.display().to_string().as_str()));
        assert!(roots.contains(clone_b.display().to_string().as_str()));
        assert!(tied.iter().all(|c| c.identity.display_name == "Boards"));
        assert!(tied.iter().all(|c| c.reason.contains("homonym")));

        let error = require_writable_active_project(&dirs, &catalog, &request)
            .expect_err("tie must block writes");
        match error {
            ActiveProjectError::Ambiguous { candidates } => {
                assert_eq!(candidates.len(), 2);
                assert!(candidates
                    .iter()
                    .all(|c| !c.same_project(&candidates[0]) || std::ptr::eq(c, &candidates[0])));
            }
            other => panic!("expected Ambiguous, got {other}"),
        }

        // Selecting one clone by exact root breaks the tie.
        let by_root = ActiveProjectRequest::new(&scratch)
            .with_explicit_root(&clone_b)
            .with_search_root(&scratch);
        let resolved = require_writable_active_project(&dirs, &catalog, &by_root)
            .expect("root selection resolves");
        assert_eq!(resolved.root, Some(clone_b.display().to_string()));
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn missing_catalog_project_blocks_writes_but_not_reads() {
        let dirs = temp_dirs("missing");
        let scratch = scratch_dir("missing");
        let (catalog, _alpha, beta) = catalog_fixture(&dirs);
        // Beta was never seeded on disk: catalogued Missing.
        let request = ActiveProjectRequest::new(&scratch).with_explicit_name(beta.slug.clone());
        let explanation = explain_active_project(&dirs, &catalog, &request).expect("explain");
        let selected = explanation.selected.expect("selected");
        assert_eq!(selected.path_status, Some(PathStatus::Missing));
        // Reads resolve; writes are refused typed, before any write.
        assert!(resolve_active_project(&dirs, &catalog, &request).is_ok());
        let error = require_writable_active_project(&dirs, &catalog, &request)
            .expect_err("missing must block writes");
        assert!(
            matches!(error, ActiveProjectError::WriteBlockedMissing { .. }),
            "{error}"
        );
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn ancestor_tie_is_ambiguous_and_exact_root_wins() {
        let dirs = temp_dirs("ancestor-tie");
        let scratch = scratch_dir("ancestor-tie");
        let catalog = LocalCatalog::new();
        let outer = scratch.join("outer");
        seed_clone(&outer, "Outer");
        let inner = outer.join("inner");
        seed_clone(&inner, "Inner");
        let deep = inner.join("sub").join("deep");
        fs::create_dir_all(&deep).expect("deep");

        let tied = explain_active_project(&dirs, &catalog, &ActiveProjectRequest::new(&deep))
            .expect("explain");
        assert!(tied.ambiguous && tied.selected.is_none(), "{tied:?}");

        let exact = explain_active_project(&dirs, &catalog, &ActiveProjectRequest::new(&inner))
            .expect("explain exact");
        assert_eq!(
            exact.selected.expect("exact selected").root,
            Some(inner.display().to_string())
        );
        assert_eq!(exact.source, Some(ActiveProjectSource::NearestRoot));
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    fn snapshot_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for entry in fs::read_dir(dir).expect("read dir").flatten() {
                let path = entry.path();
                let relative = path
                    .strip_prefix(root)
                    .expect("inside root")
                    .display()
                    .to_string();
                let metadata = fs::symlink_metadata(&path).expect("metadata");
                if metadata.file_type().is_symlink() {
                    out.insert(format!("{relative} (link)"), Vec::new());
                } else if path.is_dir() {
                    walk(&path, root, out);
                } else {
                    out.insert(relative, fs::read(&path).expect("read file"));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    #[test]
    fn discovery_is_readonly_and_never_follows_links_outside_root() {
        let scratch = scratch_dir("discovery");
        let root = scratch.join("indicated");
        let clone_a = root.join("zone-a").join("boards");
        let clone_b = root.join("zone-b").join("boards");
        seed_clone(&clone_a, "Boards");
        seed_clone(&clone_b, "Boards");
        // A project hidden inside a pruned .git directory.
        seed_clone(&clone_a.join(".git").join("hidden"), "Hidden");
        // A project outside the indicated root, reachable only
        // through a symlink inside it.
        let outside = scratch.join("outside").join("boards");
        seed_clone(&outside, "Boards");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("link-out")).expect("symlink out");
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("does-not-exist"), root.join("broken-link"))
            .expect("broken symlink");

        let before = snapshot_tree(&scratch);
        let discovery = discover_projects_under(&root).expect("discover");
        let after = snapshot_tree(&scratch);
        assert_eq!(before, after, "discovery must not modify anything");
        assert!(!discovery.truncated);
        let roots: Vec<&str> = discovery
            .projects
            .iter()
            .map(|project| project.root.as_str())
            .collect();
        assert_eq!(
            roots,
            vec![
                clone_a.display().to_string().as_str(),
                clone_b.display().to_string().as_str()
            ],
            "homonyms distinct, outside project and .git hidden project excluded: {discovery:?}"
        );
        assert!(discovery
            .projects
            .iter()
            .all(|project| project.display_name == "Boards"));
        let _ = fs::remove_dir_all(&scratch);
    }

    #[test]
    fn explanation_exposes_truncated_discovery() {
        let dirs = temp_dirs("truncated-explanation");
        let scratch = scratch_dir("truncated-explanation");
        let catalog = LocalCatalog::new();

        // A complete small discovery reports truncated=false.
        let small_root = scratch.join("small");
        seed_clone(&small_root.join("boards"), "Boards");
        let small_request = ActiveProjectRequest::new(&scratch).with_search_root(&small_root);
        let small =
            explain_active_project(&dirs, &catalog, &small_request).expect("explain small");
        assert!(
            !small.truncated,
            "complete discovery must not be truncated: {small:?}"
        );
        let small_json = serde_json::to_string(&small).expect("serialize small");
        assert!(small_json.contains("\"truncated\":false"), "{small_json}");
        assert!(small_json.contains("\"schemaVersion\":1"), "{small_json}");

        // Past MAX_DISCOVERY_DIRS visited directories the walk
        // stops early; the explanation must say so instead of
        // presenting the partial candidate list as complete.
        let big_root = scratch.join("big");
        seed_clone(&big_root.join("a-project"), "Boards");
        for index in 0..=MAX_DISCOVERY_DIRS {
            fs::create_dir(big_root.join(format!("d{index:05}"))).expect("empty dir");
        }
        let request = ActiveProjectRequest::new(&scratch).with_search_root(&big_root);
        let explanation =
            explain_active_project(&dirs, &catalog, &request).expect("explain big");
        assert!(
            explanation.truncated,
            "truncated discovery must be exposed: {explanation:?}"
        );
        assert!(
            explanation
                .candidates
                .iter()
                .any(|candidate| candidate.source == ActiveProjectSource::Discovery),
            "the project found before the bound stays a candidate: {explanation:?}"
        );
        let json = serde_json::to_string(&explanation).expect("serialize");
        assert!(json.contains("\"truncated\":true"), "{json}");
        assert!(json.contains("\"schemaVersion\":1"), "{json}");
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn linked_worktree_outranks_nearest_root() {
        let dirs = temp_dirs("worktree");
        let scratch = scratch_dir("worktree");
        let catalog = LocalCatalog::new();
        let clone = scratch.join("clone");
        fs::create_dir_all(&clone).expect("clone dir");
        git(&clone, &["init", "-b", "main"]);
        git(&clone, &["config", "user.email", "t@example.invalid"]);
        git(&clone, &["config", "user.name", "Tester"]);
        fs::write(clone.join("README.md"), "readme\n").expect("readme");
        git(&clone, &["add", "README.md"]);
        git(&clone, &["commit", "-m", "test: seed"]);
        // The backlog lives untracked in the main clone only, so
        // the linked worktree checks out without a project root.
        seed_clone(&clone, "CloneProject");
        let worktree = scratch.join("linked");
        git(
            &clone,
            &[
                "worktree",
                "add",
                "--detach",
                worktree.to_str().expect("utf8"),
            ],
        );
        let linked_sub = worktree.join("sub");
        fs::create_dir_all(&linked_sub).expect("linked sub");
        let clone_sub = clone.join("sub");
        fs::create_dir_all(&clone_sub).expect("clone sub");

        let from_linked = ActiveProjectRequest::new(&linked_sub).with_search_root(&scratch);
        let explanation =
            explain_active_project(&dirs, &catalog, &from_linked).expect("explain linked");
        assert_eq!(
            explanation.source,
            Some(ActiveProjectSource::LinkedWorktree)
        );
        assert_eq!(
            explanation.selected.as_ref().expect("selected").root,
            Some(clone.display().to_string()),
            "the clone sharing the common dir is the identity: {explanation:?}"
        );

        // A plain checkout is not the worktree rung.
        let from_clone = ActiveProjectRequest::new(&clone_sub);
        let explanation =
            explain_active_project(&dirs, &catalog, &from_clone).expect("explain clone");
        assert_eq!(explanation.source, Some(ActiveProjectSource::NearestRoot));
        assert_eq!(
            explanation.selected.expect("selected").root,
            Some(clone.display().to_string())
        );
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn session_ids_and_stored_files_are_validated() {
        let dirs = temp_dirs("validation");
        let identity = root_identity(Path::new("/somewhere"), "Somewhere");
        for bad in ["", "../escape", "a/b", ".hidden", "with space"] {
            let error = bind_session_project(&dirs, bad, &identity)
                .expect_err("invalid session id must be refused");
            assert!(
                matches!(error, ActiveProjectError::InvalidSession(_)),
                "{bad:?}: {error}"
            );
        }
        // Roundtrip through bind/load.
        bind_session_project(&dirs, "agent-2", &identity).expect("bind");
        let binding = load_session_binding(&dirs, "agent-2")
            .expect("load")
            .expect("bound");
        assert_eq!(binding.project.root, Some(PathBuf::from("/somewhere")));
        assert_eq!(binding.project.display_name, "Somewhere");

        // A preference file of an unknown version is a typed error.
        let path = active_project_preference_path(&dirs).expect("preference path");
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(&path, "version = 99\nroot = \"/x\"\n").expect("seed bad preference");
        let error = load_active_project_preference(&dirs).expect_err("bad version");
        assert!(
            matches!(error, ActiveProjectError::InvalidPersonalFile { .. }),
            "{error}"
        );
        cleanup_base(&dirs);
    }

    #[test]
    fn unknown_explicit_name_is_a_typed_error() {
        let dirs = temp_dirs("unknown");
        let scratch = scratch_dir("unknown");
        let catalog = LocalCatalog::new();
        let request = ActiveProjectRequest::new(&scratch).with_explicit_name("no-such-project");
        let error = explain_active_project(&dirs, &catalog, &request)
            .expect_err("unknown explicit must fail");
        assert!(
            matches!(error, ActiveProjectError::UnknownExplicit(_)),
            "{error}"
        );
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }

    #[test]
    fn single_ancestor_resolution_matches_legacy_discovery() {
        let dirs = temp_dirs("compat");
        let scratch = scratch_dir("compat");
        let catalog = LocalCatalog::new();
        let clone = scratch.join("only");
        seed_clone(&clone, "Only");
        let deep = clone.join("a").join("b");
        fs::create_dir_all(&deep).expect("deep");
        let legacy = crate::project::find_project_candidates(&deep);
        assert_eq!(legacy.len(), 1);
        let explanation =
            explain_active_project(&dirs, &catalog, &ActiveProjectRequest::new(&deep))
                .expect("explain");
        assert_eq!(explanation.source, Some(ActiveProjectSource::NearestRoot));
        assert_eq!(
            explanation.selected.expect("selected").root,
            Some(legacy[0].display().to_string())
        );
        let _ = fs::remove_dir_all(&scratch);
        cleanup_base(&dirs);
    }
}
