//! Task worktrees across repositories: durable per-task manifests
//! anchored at the clone-common Git directory, start/inspect/cleanup
//! reports and their plain and JSON renderings.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::discovery::absolute_lexical;
use super::promotion::write_atomic;

// --- Task worktrees across repositories (HDB-86 / DIST-WT1) ---
//
// `start` binds one task, one declared session and the affected
// repositories before any tree is created: the existing native claim
// (source + task scope, HDB-72/AG1) reserves the task and a durable
// manifest links it to one linked worktree per repository. The
// manifest is anchored at the clone-common Git directory of every
// affected repository (the same shared anchor the claims use), so it
// is discoverable from the primary checkout, from any prepared
// worktree, and after a partial failure. Checkout identity is never
// reinvented: verification reuses `CheckoutIdentity` (HDB-69).
//
// Failure and cleanup semantics are conservative by construction:
// a failed tree keeps the manifest and the reservation so the same
// start can resume without duplicating the trees that succeeded;
// cleanup previews before acting and only ever removes trees that
// are registered, identity-matching and clean, through
// `git worktree remove` without `--force`. Dirty, moved, foreign or
// other-session trees are preserved, foreign files are never
// deleted, and a lease timeout never confirms that a session
// stopped: nothing is released on expiry alone.

/// One repository taking part in a task-worktree start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeRepoRequest {
    /// Existing Git checkout (any directory inside it).
    pub source: PathBuf,
    /// Branch for this repository's tree; overrides the start branch.
    pub branch: Option<String>,
}

/// Request to prepare (or resume) the worktrees of one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeStartRequest {
    /// Task identifier as shown to the user (prefix-insensitive).
    pub task_id: String,
    /// Declared session identifier binding this preparation.
    pub session_id: String,
    /// Declared local actor holding the task reservation.
    pub actor: String,
    /// Affected repositories, in preparation order.
    pub repos: Vec<TaskWorktreeRepoRequest>,
    /// Parent directory for the new trees; defaults beside the
    /// primary checkout.
    pub worktrees_dir: Option<PathBuf>,
    /// Branch used for every repository without its own override.
    pub branch: Option<String>,
    /// Claim lease time-to-live in seconds.
    pub ttl_secs: i64,
    /// Current time as Unix seconds (injected for determinism).
    pub now_unix: i64,
}

/// Lifecycle status of one manifest entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskWorktreeEntryStatus {
    /// Reserved in the manifest; the tree is not created yet.
    Pending,
    /// The tree exists and its identity was verified.
    Ready,
    /// Creation or verification failed; the reservation stands.
    Failed,
    /// The tree was removed by a confirmed cleanup.
    Removed,
}

impl TaskWorktreeEntryStatus {
    /// Stable report label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Removed => "removed",
        }
    }
}

/// One repository bound to a task session by the manifest.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWorktreeManifestEntry {
    /// Source checkout top level when the entry was reserved.
    pub source: PathBuf,
    /// Clone-common Git directory of the source (physical identity).
    pub source_common_dir: PathBuf,
    /// Prepared linked-worktree path.
    pub worktree: PathBuf,
    /// Branch the worktree must be attached to.
    pub branch: String,
    /// Entry lifecycle status.
    pub status: TaskWorktreeEntryStatus,
    /// Last creation/verification failure, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Durable binding of one task + session to its repository trees.
///
/// A copy lives under the common Git directory of the primary and of
/// every affected repository, so the binding is found from any of
/// them. Copies are rewritten together on every transition.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWorktreeManifest {
    /// Manifest schema version (currently 1).
    pub version: u32,
    /// Canonical task identifier (claim scope).
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Declared local actor holding the reservation.
    pub actor: String,
    /// Claim scope (source + task through the shared store).
    pub claim_scope: String,
    /// Reservation generation confirmed at start/resume.
    pub claim_generation: u64,
    /// Primary project root that owns the task reservation.
    pub primary_root: PathBuf,
    /// Clone-common Git directory of the primary repository.
    pub primary_common_dir: PathBuf,
    /// One entry per affected repository, in request order.
    pub entries: Vec<TaskWorktreeManifestEntry>,
}

/// Failure of a task-worktree start, inspect or cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskWorktreeError {
    /// Caller input is invalid.
    Invalid(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system (or storage) message.
        message: String,
    },
    /// The underlying project could not be opened or read.
    Project(String),
    /// The native claim store refused or failed the reservation.
    Claim(crate::claims::ClaimStoreError),
    /// The task does not exist in the primary project.
    TaskNotFound(String),
    /// No manifest binds this task/session.
    ManifestNotFound {
        /// Task identifier requested.
        task_id: String,
        /// Session identifier requested, when given.
        session_id: Option<String>,
    },
    /// Several sessions bind this task; one must be named.
    AmbiguousSessions {
        /// Task identifier requested.
        task_id: String,
        /// Session identifiers that bind it.
        sessions: Vec<String>,
    },
    /// The named session/actor does not own the existing binding;
    /// nothing was changed.
    SessionMismatch(String),
    /// A manifest file exists but cannot be parsed.
    CorruptManifest {
        /// Manifest path involved.
        path: String,
        /// Parse failure message.
        message: String,
    },
    /// Preparation stopped partway: trees before the failure stay
    /// ready and reserved, the manifest records where it stopped,
    /// and re-running the same start resumes without duplicating.
    PartialFailure(TaskWorktreeStartReport),
}

impl std::fmt::Display for TaskWorktreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid task worktree input: {message}"),
            Self::Io { path, message } => write!(f, "cannot access {path}: {message}"),
            Self::Project(message) => write!(f, "{message}"),
            Self::Claim(error) => write!(f, "{error}"),
            Self::TaskNotFound(task_id) => write!(f, "task {task_id} was not found in this project"),
            Self::ManifestNotFound {
                task_id,
                session_id,
            } => match session_id {
                Some(session) => write!(
                    f,
                    "no task worktree reservation binds task {task_id} to session {session}"
                ),
                None => write!(f, "no task worktree reservation binds task {task_id}"),
            },
            Self::AmbiguousSessions { task_id, sessions } => write!(
                f,
                "task {task_id} is bound to several sessions ({}); name one with --session",
                sessions.join(", ")
            ),
            Self::SessionMismatch(message) => write!(f, "{message}"),
            Self::CorruptManifest { path, message } => {
                write!(f, "task worktree manifest at {path} is unreadable: {message}")
            }
            Self::PartialFailure(report) => write!(
                f,
                "task worktree preparation for {} stopped partway; reservation generation {} stands \
                 and the same start can be resumed",
                report.task_id, report.claim_generation
            ),
        }
    }
}

impl std::error::Error for TaskWorktreeError {}

impl From<crate::claims::ClaimStoreError> for TaskWorktreeError {
    fn from(error: crate::claims::ClaimStoreError) -> Self {
        Self::Claim(error)
    }
}

fn task_worktree_io(path: &Path, error: impl std::fmt::Display) -> TaskWorktreeError {
    TaskWorktreeError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Slug used for branch and directory names derived from an id.
fn task_worktree_slug(value: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in value.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

fn validate_task_worktree_session(session_id: &str) -> Result<(), TaskWorktreeError> {
    let invalid = || {
        TaskWorktreeError::Invalid(format!(
            "session id {session_id:?} must be a non-empty identifier without path separators or control characters"
        ))
    };
    if session_id.is_empty()
        || session_id.len() > 128
        || session_id == "."
        || session_id == ".."
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(())
}

fn canonical_or_lexical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| absolute_lexical(path))
}

fn same_path(left: &Path, right: &Path) -> bool {
    canonical_or_lexical(left) == canonical_or_lexical(right)
}

/// Runs Git read/write helper returning trimmed stdout on success.
fn task_worktree_git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Runs Git returning stdout, or a typed message with Git's stderr.
fn task_worktree_git_run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if output.status.success() {
        Ok(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            stderr
        })
    }
}

/// One registered linked worktree as reported by Git.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RegisteredWorktree {
    path: PathBuf,
    branch: Option<String>,
    detached: bool,
    locked: Option<String>,
    prunable: Option<String>,
}

fn registered_worktrees(source: &Path) -> Vec<RegisteredWorktree> {
    let Some(text) = task_worktree_git_ok(source, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let mut trees = Vec::new();
    let mut current: Option<RegisteredWorktree> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            if let Some(done) = current.take() {
                trees.push(done);
            }
            current = Some(RegisteredWorktree {
                path: PathBuf::from(rest.trim()),
                branch: None,
                detached: false,
                locked: None,
                prunable: None,
            });
        } else if let Some(tree) = &mut current {
            if let Some(rest) = line.strip_prefix("branch refs/heads/") {
                tree.branch = Some(rest.trim().to_string());
            } else if line == "detached" {
                tree.detached = true;
            } else if let Some(rest) = line.strip_prefix("locked") {
                tree.locked = Some(
                    rest.trim()
                        .trim_start_matches(char::is_whitespace)
                        .to_string(),
                );
            } else if let Some(rest) = line.strip_prefix("prunable") {
                tree.prunable = Some(rest.trim().to_string());
            }
        }
    }
    if let Some(done) = current {
        trees.push(done);
    }
    trees
}

/// Directory holding the task-worktree manifests of one clone.
#[must_use]
pub fn task_worktree_manifest_dir(common_dir: &Path) -> PathBuf {
    common_dir.join("backlog.md").join("task-worktrees")
}

/// Deterministic manifest path for one task + session in a clone.
#[must_use]
pub fn task_worktree_manifest_path(common_dir: &Path, task_id: &str, session_id: &str) -> PathBuf {
    let key = crate::locks::sha256_hex(format!("{task_id}\u{0}{session_id}").as_bytes());
    task_worktree_manifest_dir(common_dir).join(format!("{key}.json"))
}

/// Loads one task-worktree manifest from disk.
pub fn load_task_worktree_manifest(path: &Path) -> Result<TaskWorktreeManifest, TaskWorktreeError> {
    let content = fs::read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            TaskWorktreeError::ManifestNotFound {
                task_id: String::new(),
                session_id: None,
            }
        } else {
            task_worktree_io(path, error)
        }
    })?;
    serde_json::from_str(&content).map_err(|error| TaskWorktreeError::CorruptManifest {
        path: path.display().to_string(),
        message: error.to_string(),
    })
}

/// Lists the manifests binding one task in a clone-common directory.
pub fn list_task_worktree_manifests(
    common_dir: &Path,
    task_id: &str,
) -> Result<Vec<TaskWorktreeManifest>, TaskWorktreeError> {
    let dir = task_worktree_manifest_dir(common_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(task_worktree_io(&dir, error)),
    };
    let mut manifests = Vec::new();
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    for path in paths {
        let manifest = load_task_worktree_manifest(&path)?;
        if task_worktree_ids_match(task_id, &manifest.task_id) {
            manifests.push(manifest);
        }
    }
    Ok(manifests)
}

fn persist_task_worktree_manifest(
    manifest: &TaskWorktreeManifest,
) -> Result<(), TaskWorktreeError> {
    let content = serde_json::to_string_pretty(manifest)
        .map_err(|error| task_worktree_io(Path::new("task-worktrees"), error))?;
    let mut commons: Vec<PathBuf> = vec![manifest.primary_common_dir.clone()];
    for entry in &manifest.entries {
        if !commons.contains(&entry.source_common_dir) {
            commons.push(entry.source_common_dir.clone());
        }
    }
    for common in &commons {
        let path = task_worktree_manifest_path(common, &manifest.task_id, &manifest.session_id);
        write_atomic(&path, &content).map_err(|message| task_worktree_io(&path, message))?;
    }
    Ok(())
}

fn remove_task_worktree_manifest_files(manifest: &TaskWorktreeManifest) {
    let mut commons: Vec<PathBuf> = vec![manifest.primary_common_dir.clone()];
    for entry in &manifest.entries {
        if !commons.contains(&entry.source_common_dir) {
            commons.push(entry.source_common_dir.clone());
        }
    }
    for common in &commons {
        let path = task_worktree_manifest_path(common, &manifest.task_id, &manifest.session_id);
        let _ = fs::remove_file(path);
    }
}

/// Primary clone-common directory of a project, when it has a Git
/// checkout identity to anchor shared task-worktree state.
fn primary_common_dir(
    project: &crate::project::ProjectContext,
) -> Result<PathBuf, TaskWorktreeError> {
    project
        .checkout
        .as_ref()
        .and_then(|checkout| checkout.common_dir.clone())
        .ok_or_else(|| {
            TaskWorktreeError::Invalid(
                "task worktrees require a Git checkout with a common directory; \
                 open the project from a Git worktree"
                    .to_string(),
            )
        })
}

/// Outcome of one prepared (or resumed) repository tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeStartEntry {
    /// Source checkout top level.
    pub source: PathBuf,
    /// Clone-common Git directory of the source.
    pub source_common_dir: PathBuf,
    /// Prepared linked-worktree path.
    pub worktree: PathBuf,
    /// Branch the tree is attached to.
    pub branch: String,
    /// Final entry status for this call.
    pub status: TaskWorktreeEntryStatus,
    /// Whether an already-registered tree was reused as-is.
    pub reused: bool,
    /// Checkout identity verified inside the prepared tree.
    pub identity_ok: bool,
    /// Failure detail, when this entry stopped the start.
    pub error: Option<String>,
}

/// Report of a task-worktree start, complete or partial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeStartReport {
    /// Canonical task identifier.
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Declared local actor.
    pub actor: String,
    /// Claim scope reserved in the primary project.
    pub claim_scope: String,
    /// Reservation generation confirmed by this call.
    pub claim_generation: u64,
    /// Whether a previous manifest for this task + session existed.
    pub resumed: bool,
    /// Per-repository outcomes in request order.
    pub entries: Vec<TaskWorktreeStartEntry>,
}

fn local_task_worktree_principal(
    actor: &str,
) -> Result<hodei_boards_core::VerifiedPrincipal, TaskWorktreeError> {
    hodei_boards_core::VerifiedPrincipal::new(
        actor.trim(),
        hodei_boards_core::PRINCIPAL_LOCAL,
        None,
        hodei_boards_core::PROVIDER_COMPATIBLE_FILE,
    )
    .map_err(|error| TaskWorktreeError::Invalid(error.to_string()))
}

fn claim_task_worktree(
    project: &crate::project::ProjectContext,
    task: &crate::task::Task,
    actor: &str,
    ttl_secs: i64,
    now_unix: i64,
) -> Result<hodei_boards_core::ClaimRecord, TaskWorktreeError> {
    let store = crate::claims::FileClaimStore::for_project(project);
    let record = store.claim(hodei_boards_core::ClaimRequest {
        scope: task.id.clone(),
        provider: hodei_boards_core::PROVIDER_COMPATIBLE_FILE.to_string(),
        principal: local_task_worktree_principal(actor)?,
        lease_ttl_secs: ttl_secs,
        now_unix,
        observed_revision: crate::claims::task_revision(task),
        delegation: None,
        delegator_may: false,
    })?;
    Ok(record)
}

/// Expected destination of one repository's tree. The source
/// segment carries a short hash of the clone-common directory, so
/// two physical clones sharing a directory name never collide.
fn task_worktree_destination(
    worktrees_dir: &Path,
    task_slug: &str,
    source_toplevel: &Path,
    source_common_dir: &Path,
) -> PathBuf {
    let source_name = source_toplevel
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "repo".to_string());
    let fingerprint =
        &crate::locks::sha256_hex(source_common_dir.to_string_lossy().as_bytes())[..8];
    worktrees_dir.join(task_slug).join(format!(
        "{}-{fingerprint}",
        task_worktree_slug(&source_name)
    ))
}

/// Whether two task identifiers name the same bound task: exact,
/// slug-equal, or a numeric shorthand matching the canonical suffix.
fn task_worktree_ids_match(left: &str, right: &str) -> bool {
    if left == right || task_worktree_slug(left) == task_worktree_slug(right) {
        return true;
    }
    let numeric_suffix = |value: &str| -> Option<String> {
        let slug = task_worktree_slug(value);
        let digits: String = slug
            .rsplit('-')
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|ch| ch.is_ascii_digit())
            .collect();
        if !digits.is_empty() && slug.ends_with(&digits) {
            Some(digits)
        } else {
            None
        }
    };
    let is_shorthand =
        |value: &str| !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit());
    (is_shorthand(left) && numeric_suffix(right).as_deref() == Some(left.trim_start_matches('0')))
        || (is_shorthand(right)
            && numeric_suffix(left).as_deref() == Some(right.trim_start_matches('0')))
}

/// Verifies one prepared tree against its expected identity (HDB-69).
fn verify_prepared_tree(
    entry: &TaskWorktreeManifestEntry,
) -> Result<crate::project::CheckoutIdentity, String> {
    let identity = crate::project::checkout_identity_at(&entry.worktree)
        .ok_or_else(|| "the prepared tree does not resolve through Git".to_string())?;
    if identity.common_dir.as_deref() != Some(entry.source_common_dir.as_path()) {
        return Err(
            "prepared tree belongs to a different clone (common directory differs)".to_string(),
        );
    }
    if identity.branch.as_deref() != Some(entry.branch.as_str()) {
        return Err(format!(
            "prepared tree is attached to {:?}, expected branch {:?}",
            identity.branch, entry.branch
        ));
    }
    match &identity.worktree_root {
        Some(root) if same_path(root, &entry.worktree) => {}
        other => {
            return Err(format!(
                "prepared tree resolves to a different worktree root ({})",
                other
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".to_string())
            ));
        }
    }
    Ok(identity)
}

/// Creates one tree, or reuses the registered one. Never deletes or
/// overwrites anything already at the destination.
fn ensure_task_worktree_tree(entry: &TaskWorktreeManifestEntry) -> Result<bool, String> {
    let registered = registered_worktrees(&entry.source);
    if let Some(found) = registered
        .iter()
        .find(|tree| same_path(&tree.path, &entry.worktree))
    {
        if found.prunable.is_some() {
            return Err(format!(
                "a prunable registration points at {}; the tree was moved or removed and is preserved untouched",
                entry.worktree.display()
            ));
        }
        verify_prepared_tree(entry)?;
        return Ok(true);
    }
    if fs::symlink_metadata(&entry.worktree).is_ok() {
        return Err(format!(
            "destination {} already exists and is not a registered worktree of {}; preserved untouched",
            entry.worktree.display(),
            entry.source.display()
        ));
    }
    if let Some(parent) = entry.worktree.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let branch_ref = format!("refs/heads/{}", entry.branch);
    let branch_exists = task_worktree_git_ok(
        &entry.source,
        &["rev-parse", "--verify", "--quiet", &branch_ref],
    )
    .is_some();
    let mut args: Vec<&str> = vec!["worktree", "add"];
    if branch_exists {
        args.push(
            entry
                .worktree
                .to_str()
                .ok_or_else(|| "worktree destination is not valid UTF-8".to_string())?,
        );
        args.push(&entry.branch);
    } else {
        args.push("-b");
        args.push(&entry.branch);
        args.push(
            entry
                .worktree
                .to_str()
                .ok_or_else(|| "worktree destination is not valid UTF-8".to_string())?,
        );
    }
    task_worktree_git_run(&entry.source, &args)?;
    verify_prepared_tree(entry)?;
    Ok(false)
}

fn start_report_from(
    manifest: &TaskWorktreeManifest,
    resumed: bool,
    reused: &[bool],
    identity_ok: &[bool],
) -> TaskWorktreeStartReport {
    TaskWorktreeStartReport {
        task_id: manifest.task_id.clone(),
        session_id: manifest.session_id.clone(),
        actor: manifest.actor.clone(),
        claim_scope: manifest.claim_scope.clone(),
        claim_generation: manifest.claim_generation,
        resumed,
        entries: manifest
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| TaskWorktreeStartEntry {
                source: entry.source.clone(),
                source_common_dir: entry.source_common_dir.clone(),
                worktree: entry.worktree.clone(),
                branch: entry.branch.clone(),
                status: entry.status,
                reused: reused.get(index).copied().unwrap_or(false),
                identity_ok: identity_ok.get(index).copied().unwrap_or(false),
                error: entry.error.clone(),
            })
            .collect(),
    }
}

/// Prepares (or resumes) one linked worktree per affected repository
/// for a task held by `actor` in `session_id`.
///
/// The native claim of the primary project (source + task scope) is
/// acquired first; a contended claim creates nothing and changes no
/// other session. The manifest is persisted before the first tree is
/// created and after every tree, so a failure on a later repository
/// leaves the earlier trees ready, the reservation standing, and
/// the same call resumable: trees already registered for this
/// session are reused, never duplicated. A destination that exists
/// without being this repository's registered worktree is refused
/// and preserved untouched.
pub fn start_task_worktrees(
    project: &crate::project::ProjectContext,
    request: &TaskWorktreeStartRequest,
) -> Result<TaskWorktreeStartReport, TaskWorktreeError> {
    validate_task_worktree_session(&request.session_id)?;
    if request.actor.trim().is_empty() {
        return Err(TaskWorktreeError::Invalid(
            "actor must be a non-empty declared local principal".to_string(),
        ));
    }
    if request.task_id.trim().is_empty() || request.task_id.chars().any(char::is_control) {
        return Err(TaskWorktreeError::Invalid(
            "task id must be non-empty and free of control characters".to_string(),
        ));
    }
    if request.ttl_secs <= 0 {
        return Err(TaskWorktreeError::Invalid(
            "claim ttl must be positive".to_string(),
        ));
    }
    if request.repos.is_empty() {
        return Err(TaskWorktreeError::Invalid(
            "at least one affected repository is required".to_string(),
        ));
    }
    let primary_common = primary_common_dir(project)?;
    let tasks = crate::task::load_all_tasks(project)
        .map_err(|error| TaskWorktreeError::Project(error.to_string()))?;
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let task = tasks
        .iter()
        .find(|candidate| crate::task::task_ids_equal(&request.task_id, &candidate.id, &prefix))
        .cloned()
        .ok_or_else(|| TaskWorktreeError::TaskNotFound(request.task_id.clone()))?;
    let task_slug = task_worktree_slug(&task.id);
    if task_slug.is_empty() {
        return Err(TaskWorktreeError::Invalid(format!(
            "task id {:?} cannot name a worktree branch or directory",
            task.id
        )));
    }
    let default_branch = request
        .branch
        .clone()
        .unwrap_or_else(|| format!("hodei/{task_slug}"));
    let worktrees_dir = match &request.worktrees_dir {
        Some(dir) => absolute_lexical(dir),
        None => {
            let parent = project
                .root
                .parent()
                .ok_or_else(|| {
                    TaskWorktreeError::Invalid(
                        "cannot derive the default worktrees directory from the project root"
                            .to_string(),
                    )
                })?
                .to_path_buf();
            let name = project
                .root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "project".to_string());
            parent.join(format!("{}-worktrees", task_worktree_slug(&name)))
        }
    };
    // Resolve every source physically before touching anything: two
    // entries for one clone would contend for one physical resource.
    let mut resolved: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    for repo in &request.repos {
        let identity = crate::project::checkout_identity_at(&repo.source).ok_or_else(|| {
            TaskWorktreeError::Invalid(format!(
                "repository {} is not inside a Git work tree",
                repo.source.display()
            ))
        })?;
        let common = identity.common_dir.clone().ok_or_else(|| {
            TaskWorktreeError::Invalid(format!(
                "repository {} has no common Git directory",
                repo.source.display()
            ))
        })?;
        let toplevel = identity
            .worktree_root
            .clone()
            .unwrap_or_else(|| repo.source.clone());
        if resolved.iter().any(|(_, existing, _)| existing == &common) {
            return Err(TaskWorktreeError::Invalid(format!(
                "repository {} is the same physical clone as an earlier entry; each clone appears once",
                repo.source.display()
            )));
        }
        let branch = repo
            .branch
            .clone()
            .unwrap_or_else(|| default_branch.clone());
        if task_worktree_git_ok(
            &repo.source,
            &["check-ref-format", &format!("refs/heads/{branch}")],
        )
        .is_none()
        {
            return Err(TaskWorktreeError::Invalid(format!(
                "branch {branch:?} is not a valid branch name"
            )));
        }
        resolved.push((toplevel, common, branch));
    }
    // Another session's binding for this task is never disturbed:
    // refuse before claiming or creating anything when a computed
    // destination already belongs to a different session, and also
    // when the live reservation still matches that other session's
    // manifest — even past lease expiry, which never proves the
    // owning session stopped. Without this second check, starting
    // the same task in a different worktrees directory would mint
    // the succession and strand the owner's trees under a foreign
    // reservation that cleanup must then preserve. The owning
    // session itself is exempt and may resume (its expired lease
    // succeeds to the next generation through the claim store).
    let destinations: Vec<PathBuf> = resolved
        .iter()
        .map(|(toplevel, common, _)| {
            task_worktree_destination(&worktrees_dir, &task_slug, toplevel, common)
        })
        .collect();
    let live_claim = crate::claims::FileClaimStore::for_project(project).current(&task.id)?;
    for other in list_task_worktree_manifests(&primary_common, &task.id)? {
        if other.session_id == request.session_id {
            continue;
        }
        let overlaps = other.entries.iter().any(|entry| {
            destinations
                .iter()
                .any(|dest| same_path(&entry.worktree, dest))
        });
        let claim_still_binds_other = live_claim.as_ref().is_some_and(|held| {
            held.status == "active"
                && held.holder_subject.as_deref() == Some(other.actor.as_str())
                && held.generation == other.claim_generation
        });
        if overlaps || claim_still_binds_other {
            return Err(TaskWorktreeError::SessionMismatch(format!(
                "task {} worktrees already belong to session {} (actor {}, generation {}); refusing to change another agent's session",
                task.id, other.session_id, other.actor, other.claim_generation
            )));
        }
    }
    let manifest_path = task_worktree_manifest_path(&primary_common, &task.id, &request.session_id);
    // A binding owned by another actor refuses before any claim is
    // minted: even an expired lease is never used to take a session.
    if manifest_path.is_file() {
        let existing = load_task_worktree_manifest(&manifest_path)?;
        if existing.actor != request.actor.trim() {
            return Err(TaskWorktreeError::SessionMismatch(format!(
                "task {} session {} is bound to actor {}; refusing to change another agent's session",
                task.id, request.session_id, existing.actor
            )));
        }
    }
    let record = claim_task_worktree(
        project,
        &task,
        &request.actor,
        request.ttl_secs,
        request.now_unix,
    )?;
    let mut resumed = false;
    let mut manifest = if manifest_path.is_file() {
        resumed = true;
        let existing = load_task_worktree_manifest(&manifest_path)?;
        if existing.actor != request.actor.trim() {
            return Err(TaskWorktreeError::SessionMismatch(format!(
                "task {} session {} is bound to actor {}; refusing to change another agent's session",
                task.id, request.session_id, existing.actor
            )));
        }
        let existing_shape: Vec<(PathBuf, String)> = existing
            .entries
            .iter()
            .map(|entry| (entry.source_common_dir.clone(), entry.branch.clone()))
            .collect();
        let wanted_shape: Vec<(PathBuf, String)> = resolved
            .iter()
            .map(|(_, common, branch)| (common.clone(), branch.clone()))
            .collect();
        if existing_shape != wanted_shape {
            return Err(TaskWorktreeError::SessionMismatch(format!(
                "task {} session {} already reserves different repositories or branches; refusing to change it",
                task.id, request.session_id
            )));
        }
        existing
    } else {
        TaskWorktreeManifest {
            version: 1,
            task_id: task.id.clone(),
            session_id: request.session_id.clone(),
            actor: request.actor.trim().to_string(),
            claim_scope: task.id.clone(),
            claim_generation: record.generation,
            primary_root: project.root.clone(),
            primary_common_dir: primary_common.clone(),
            entries: resolved
                .iter()
                .enumerate()
                .map(
                    |(index, (toplevel, common, branch))| TaskWorktreeManifestEntry {
                        source: toplevel.clone(),
                        source_common_dir: common.clone(),
                        worktree: destinations[index].clone(),
                        branch: branch.clone(),
                        status: TaskWorktreeEntryStatus::Pending,
                        error: None,
                    },
                )
                .collect(),
        }
    };
    manifest.claim_generation = record.generation;
    // The reservation is durable before the first tree exists.
    persist_task_worktree_manifest(&manifest)?;
    let mut reused: Vec<bool> = vec![false; manifest.entries.len()];
    let mut identity_ok: Vec<bool> = vec![false; manifest.entries.len()];
    for index in 0..manifest.entries.len() {
        let entry = manifest.entries[index].clone();
        match ensure_task_worktree_tree(&entry) {
            Ok(was_reused) => {
                reused[index] = was_reused;
                identity_ok[index] = true;
                manifest.entries[index].status = TaskWorktreeEntryStatus::Ready;
                manifest.entries[index].error = None;
            }
            Err(detail) => {
                manifest.entries[index].status = TaskWorktreeEntryStatus::Failed;
                manifest.entries[index].error = Some(detail);
                let report = start_report_from(&manifest, resumed, &reused, &identity_ok);
                persist_task_worktree_manifest(&manifest)?;
                return Err(TaskWorktreeError::PartialFailure(report));
            }
        }
        persist_task_worktree_manifest(&manifest)?;
    }
    // The reservation must still be ours when preparation completes.
    let store = crate::claims::FileClaimStore::for_project(project);
    let current = store.current(&manifest.claim_scope)?;
    let still_ours = current.as_ref().is_some_and(|held| {
        held.holder_subject.as_deref() == Some(request.actor.trim())
            && held.generation == manifest.claim_generation
            && held.status == "active"
    });
    if !still_ours {
        for entry in &mut manifest.entries {
            entry.status = TaskWorktreeEntryStatus::Failed;
            entry.error = Some(
                "the task reservation changed during preparation; trees are preserved and the start can be reviewed and resumed"
                    .to_string(),
            );
        }
        let report = start_report_from(&manifest, resumed, &reused, &identity_ok);
        persist_task_worktree_manifest(&manifest)?;
        return Err(TaskWorktreeError::PartialFailure(report));
    }
    Ok(start_report_from(&manifest, resumed, &reused, &identity_ok))
}

/// Classification of one bound tree at inspection time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskWorktreeClassification {
    /// Registered, identity-matching and clean.
    Ready,
    /// Registered and identity-matching, with uncommitted changes.
    Dirty,
    /// Not at the reserved path (moved, removed, or prunable).
    MovedOrMissing,
    /// Something exists there that is not this repository's tree.
    Foreign,
    /// Registered tree whose Git identity does not match the binding.
    IdentityMismatch,
    /// Already removed by an earlier confirmed cleanup.
    Removed,
}

impl TaskWorktreeClassification {
    /// Stable report label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Dirty => "dirty",
            Self::MovedOrMissing => "moved-or-missing",
            Self::Foreign => "foreign",
            Self::IdentityMismatch => "identity-mismatch",
            Self::Removed => "removed",
        }
    }
}

/// Inspection facts for one bound tree. Reading them changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeInspectionEntry {
    /// Manifest entry inspected.
    pub entry: TaskWorktreeManifestEntry,
    /// Whether the reserved path currently exists.
    pub exists: bool,
    /// Whether Git registers a worktree at the reserved path.
    pub registered: bool,
    /// Git lock reason of the registration, when locked.
    pub locked: Option<String>,
    /// Checkout identity captured at the tree, when resolvable.
    pub identity: Option<crate::project::CheckoutIdentity>,
    /// Whether identity matches source clone, root and branch.
    pub identity_ok: bool,
    /// Classification of the tree.
    pub classification: TaskWorktreeClassification,
    /// Human-readable classification detail.
    pub detail: String,
    /// Uncommitted entries (`git status --porcelain`), when clean-checked.
    pub dirty_entries: Vec<String>,
}

/// Reservation facts relevant to one binding at inspection time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeClaimInfo {
    /// Recorded holder subject, when a record exists.
    pub holder: Option<String>,
    /// Recorded generation, when a record exists.
    pub generation: Option<u64>,
    /// Recorded status (`active`/`released`), when a record exists.
    pub status: Option<String>,
    /// Lease expiry as Unix seconds, when a record exists.
    pub lease_expires_at_unix: Option<i64>,
    /// Whether the lease is active at inspection time.
    pub active: bool,
    /// Whether holder and generation still match the manifest.
    pub matches_manifest: bool,
    /// Whether the matching lease has expired without any confirmed
    /// stop; expiry alone never proves the session ended.
    pub expired_unconfirmed: bool,
}

/// Read-only inspection report of one task-worktree binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeInspectReport {
    /// Canonical task identifier.
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Declared local actor in the manifest.
    pub actor: String,
    /// Primary project root recorded in the manifest.
    pub primary_root: PathBuf,
    /// Reservation facts at inspection time.
    pub claim: TaskWorktreeClaimInfo,
    /// Per-repository inspections in manifest order.
    pub entries: Vec<TaskWorktreeInspectionEntry>,
}

fn task_worktree_claim_info(
    project: &crate::project::ProjectContext,
    manifest: &TaskWorktreeManifest,
    now_unix: i64,
) -> Result<TaskWorktreeClaimInfo, TaskWorktreeError> {
    let store = crate::claims::FileClaimStore::for_project(project);
    let record = store.current(&manifest.claim_scope)?;
    Ok(match record {
        Some(held) => {
            let matches = held.holder_subject.as_deref() == Some(manifest.actor.as_str())
                && held.generation == manifest.claim_generation
                && held.status == "active";
            TaskWorktreeClaimInfo {
                holder: held.holder_subject.clone(),
                generation: Some(held.generation),
                status: Some(held.status.clone()),
                lease_expires_at_unix: Some(held.lease_expires_at_unix),
                active: held.is_active_at(now_unix),
                matches_manifest: matches,
                expired_unconfirmed: matches && !held.is_active_at(now_unix),
            }
        }
        None => TaskWorktreeClaimInfo {
            holder: None,
            generation: None,
            status: None,
            lease_expires_at_unix: None,
            active: false,
            matches_manifest: false,
            expired_unconfirmed: false,
        },
    })
}

fn inspect_task_worktree_entry(entry: &TaskWorktreeManifestEntry) -> TaskWorktreeInspectionEntry {
    let registered_trees = registered_worktrees(&entry.source);
    let at_dest = registered_trees
        .iter()
        .find(|tree| same_path(&tree.path, &entry.worktree));
    let elsewhere = registered_trees.iter().any(|tree| {
        !same_path(&tree.path, &entry.worktree)
            && tree.branch.as_deref() == Some(entry.branch.as_str())
    });
    let exists = fs::symlink_metadata(&entry.worktree).is_ok();
    let base = |classification: TaskWorktreeClassification,
                detail: &str,
                identity: Option<crate::project::CheckoutIdentity>,
                identity_ok: bool,
                dirty_entries: Vec<String>,
                locked: Option<String>| {
        TaskWorktreeInspectionEntry {
            entry: entry.clone(),
            exists,
            registered: at_dest.is_some(),
            locked,
            identity,
            identity_ok,
            classification,
            detail: detail.to_string(),
            dirty_entries,
        }
    };
    if entry.status == TaskWorktreeEntryStatus::Removed {
        return base(
            TaskWorktreeClassification::Removed,
            "already removed by an earlier confirmed cleanup",
            None,
            false,
            Vec::new(),
            None,
        );
    }
    if !exists {
        let detail = if at_dest.is_some() || elsewhere {
            "the reserved path is gone but Git still knows the tree under the reserved branch; it was moved or removed and is preserved untouched"
        } else {
            "the reserved path does not exist and no matching registration remains"
        };
        return base(
            TaskWorktreeClassification::MovedOrMissing,
            detail,
            None,
            false,
            Vec::new(),
            None,
        );
    }
    let Some(found) = at_dest else {
        return base(
            TaskWorktreeClassification::Foreign,
            "the reserved path exists but is not a registered worktree of the source repository; preserved untouched",
            crate::project::checkout_identity_at(&entry.worktree),
            false,
            Vec::new(),
            None,
        );
    };
    if found.prunable.is_some() {
        return base(
            TaskWorktreeClassification::MovedOrMissing,
            "Git reports the registration as prunable; the tree was moved or removed and is preserved untouched",
            None,
            false,
            Vec::new(),
            found.locked.clone(),
        );
    }
    let identity = crate::project::checkout_identity_at(&entry.worktree);
    let identity_ok = identity.as_ref().is_some_and(|captured| {
        captured.common_dir.as_deref() == Some(entry.source_common_dir.as_path())
            && captured.branch.as_deref() == Some(entry.branch.as_str())
            && captured
                .worktree_root
                .as_ref()
                .is_some_and(|root| same_path(root, &entry.worktree))
    });
    if !identity_ok {
        return base(
            TaskWorktreeClassification::IdentityMismatch,
            "the registered tree no longer matches the reserved clone, root or branch",
            identity,
            false,
            Vec::new(),
            found.locked.clone(),
        );
    }
    let dirty_entries: Vec<String> =
        task_worktree_git_ok(&entry.worktree, &["status", "--porcelain"])
            .map(|text| {
                text.lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
    if dirty_entries.is_empty() {
        base(
            TaskWorktreeClassification::Ready,
            "registered, identity-matching and clean",
            identity,
            true,
            dirty_entries,
            found.locked.clone(),
        )
    } else {
        base(
            TaskWorktreeClassification::Dirty,
            "the tree has uncommitted changes and is preserved untouched",
            identity,
            true,
            dirty_entries,
            found.locked.clone(),
        )
    }
}

/// Inspects one manifest without changing anything: identity is
/// verified from each prepared folder through the pinned checkout
/// facts, and the live reservation is reported as found.
pub fn inspect_task_worktree_manifest(
    project: &crate::project::ProjectContext,
    manifest: &TaskWorktreeManifest,
    now_unix: i64,
) -> Result<TaskWorktreeInspectReport, TaskWorktreeError> {
    let claim = task_worktree_claim_info(project, manifest, now_unix)?;
    Ok(TaskWorktreeInspectReport {
        task_id: manifest.task_id.clone(),
        session_id: manifest.session_id.clone(),
        actor: manifest.actor.clone(),
        primary_root: manifest.primary_root.clone(),
        claim,
        entries: manifest
            .entries
            .iter()
            .map(inspect_task_worktree_entry)
            .collect(),
    })
}

fn find_task_worktree_manifest(
    project: &crate::project::ProjectContext,
    task_id: &str,
    session_id: Option<&str>,
) -> Result<TaskWorktreeManifest, TaskWorktreeError> {
    let common = primary_common_dir(project)?;
    let mut manifests = list_task_worktree_manifests(&common, task_id)?;
    if let Some(session) = session_id {
        manifests.retain(|manifest| manifest.session_id == session);
        return manifests
            .into_iter()
            .next()
            .ok_or_else(|| TaskWorktreeError::ManifestNotFound {
                task_id: task_id.to_string(),
                session_id: Some(session.to_string()),
            });
    }
    match manifests.len() {
        0 => Err(TaskWorktreeError::ManifestNotFound {
            task_id: task_id.to_string(),
            session_id: None,
        }),
        1 => manifests.pop().map(Ok).unwrap_or_else(|| {
            Err(TaskWorktreeError::ManifestNotFound {
                task_id: task_id.to_string(),
                session_id: None,
            })
        }),
        _ => {
            let mut sessions: Vec<String> =
                manifests.iter().map(|m| m.session_id.clone()).collect();
            sessions.sort();
            Err(TaskWorktreeError::AmbiguousSessions {
                task_id: task_id.to_string(),
                sessions,
            })
        }
    }
}

/// Inspects the binding of one task (and session, when named) as
/// discoverable from `project`'s clone.
pub fn inspect_task_worktrees(
    project: &crate::project::ProjectContext,
    task_id: &str,
    session_id: Option<&str>,
    now_unix: i64,
) -> Result<TaskWorktreeInspectReport, TaskWorktreeError> {
    let manifest = find_task_worktree_manifest(project, task_id, session_id)?;
    inspect_task_worktree_manifest(project, &manifest, now_unix)
}

/// What a cleanup would do with one bound tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskWorktreeCleanupDecision {
    /// Remove through `git worktree remove` (never `--force`).
    Remove,
    /// Preserve: uncommitted changes are present.
    PreserveDirty,
    /// Preserve: the tree moved, vanished, or is prunable.
    PreserveMovedOrMissing,
    /// Preserve: foreign files or an identity mismatch.
    PreserveForeign,
    /// Preserve: Git reports the worktree as locked.
    PreserveLocked,
    /// Preserve: the reservation belongs to another session/actor
    /// (or no longer matches); expiry never releases it.
    PreserveActiveSession,
    /// Preserve: Git refused the removal despite the preview.
    PreserveRemoveFailed,
}

impl TaskWorktreeCleanupDecision {
    /// Stable report label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Remove => "remove",
            Self::PreserveDirty => "preserve-dirty",
            Self::PreserveMovedOrMissing => "preserve-moved-or-missing",
            Self::PreserveForeign => "preserve-foreign",
            Self::PreserveLocked => "preserve-locked",
            Self::PreserveActiveSession => "preserve-active-session",
            Self::PreserveRemoveFailed => "preserve-remove-failed",
        }
    }
}

/// One cleanup decision with its inspection detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeCleanupEntry {
    /// Inspected entry this decision covers.
    pub inspection: TaskWorktreeInspectionEntry,
    /// Decision taken (or previewed).
    pub decision: TaskWorktreeCleanupDecision,
    /// Human-readable reason.
    pub detail: String,
    /// Whether this call actually removed the tree.
    pub removed: bool,
}

/// Outcome of a task-worktree cleanup, preview or confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeCleanupReport {
    /// Canonical task identifier.
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Actor that requested the cleanup.
    pub actor: String,
    /// Whether removal was explicitly confirmed (`--yes`).
    pub confirmed: bool,
    /// Whether the own-session reservation was released.
    pub claim_released: bool,
    /// Why the reservation was kept, when it was.
    pub claim_note: Option<String>,
    /// Per-tree decisions.
    pub entries: Vec<TaskWorktreeCleanupEntry>,
    /// Reservation facts before any release.
    pub claim: TaskWorktreeClaimInfo,
}

impl TaskWorktreeCleanupReport {
    /// Whether every bound tree is gone (removed now or earlier).
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.entries.iter().all(|entry| {
            entry.decision == TaskWorktreeCleanupDecision::Remove && entry.removed_or_prior()
        })
    }
}

impl TaskWorktreeCleanupEntry {
    fn removed_or_prior(&self) -> bool {
        self.removed || self.inspection.entry.status == TaskWorktreeEntryStatus::Removed
    }
}

/// Request for a task-worktree cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeCleanupRequest {
    /// Task identifier as shown to the user.
    pub task_id: String,
    /// Declared session identifier owning the binding.
    pub session_id: String,
    /// Actor requesting the cleanup; must own the binding.
    pub actor: String,
    /// Explicit confirmation to remove; preview otherwise.
    pub confirm: bool,
    /// Current time as Unix seconds (injected for determinism).
    pub now_unix: i64,
}

fn cleanup_decision_for(
    inspection: &TaskWorktreeInspectionEntry,
    claim: &TaskWorktreeClaimInfo,
) -> (TaskWorktreeCleanupDecision, String) {
    if inspection.entry.status == TaskWorktreeEntryStatus::Removed {
        return (
            TaskWorktreeCleanupDecision::Remove,
            "already removed by an earlier confirmed cleanup".to_string(),
        );
    }
    if !claim.matches_manifest {
        let detail = match (&claim.holder, claim.generation) {
            (Some(holder), Some(generation)) => format!(
                "the reservation is held by {holder} (generation {generation}); preserved without releasing another session"
            ),
            _ => "no reservation matches this binding; preserved without releasing anything"
                .to_string(),
        };
        return (TaskWorktreeCleanupDecision::PreserveActiveSession, detail);
    }
    match inspection.classification {
        TaskWorktreeClassification::Ready => {
            if let Some(reason) = &inspection.locked {
                (
                    TaskWorktreeCleanupDecision::PreserveLocked,
                    format!("Git reports the worktree as locked ({reason}); preserved"),
                )
            } else {
                (
                    TaskWorktreeCleanupDecision::Remove,
                    "registered, identity-matching and clean".to_string(),
                )
            }
        }
        TaskWorktreeClassification::Dirty => (
            TaskWorktreeCleanupDecision::PreserveDirty,
            inspection.detail.clone(),
        ),
        TaskWorktreeClassification::MovedOrMissing => (
            TaskWorktreeCleanupDecision::PreserveMovedOrMissing,
            inspection.detail.clone(),
        ),
        TaskWorktreeClassification::Removed => (
            TaskWorktreeCleanupDecision::Remove,
            inspection.detail.clone(),
        ),
        TaskWorktreeClassification::Foreign | TaskWorktreeClassification::IdentityMismatch => (
            TaskWorktreeCleanupDecision::PreserveForeign,
            inspection.detail.clone(),
        ),
    }
}

/// Cleans up one binding with an explicit preview/confirm split.
///
/// Without confirmation this only previews: nothing is removed and
/// the reservation is never released, not even on lease expiry. With
/// confirmation, only trees classified removable are removed through
/// `git worktree remove` (no `--force`); dirty, moved, foreign,
/// locked and other-session trees are preserved with their reason.
/// The own reservation is released only when every tree is gone, and
/// a preserved tree keeps both its manifest entry and the
/// reservation so the session can resume.
pub fn cleanup_task_worktree_manifest(
    project: &crate::project::ProjectContext,
    manifest: &TaskWorktreeManifest,
    request: &TaskWorktreeCleanupRequest,
) -> Result<TaskWorktreeCleanupReport, TaskWorktreeError> {
    if request.actor.trim() != manifest.actor {
        return Err(TaskWorktreeError::SessionMismatch(format!(
            "cleanup actor {:?} does not own task {} session {}; nothing was changed",
            request.actor.trim(),
            manifest.task_id,
            manifest.session_id
        )));
    }
    if request.session_id != manifest.session_id {
        return Err(TaskWorktreeError::SessionMismatch(format!(
            "cleanup session {:?} does not match the binding of task {}; nothing was changed",
            request.session_id, manifest.task_id
        )));
    }
    let inspection = inspect_task_worktree_manifest(project, manifest, request.now_unix)?;
    let claim_before = inspection.claim.clone();
    let mut entries: Vec<TaskWorktreeCleanupEntry> = inspection
        .entries
        .iter()
        .map(|item| {
            let (decision, detail) = cleanup_decision_for(item, &claim_before);
            TaskWorktreeCleanupEntry {
                inspection: item.clone(),
                decision,
                detail,
                removed: false,
            }
        })
        .collect();
    if !request.confirm {
        return Ok(TaskWorktreeCleanupReport {
            task_id: manifest.task_id.clone(),
            session_id: manifest.session_id.clone(),
            actor: request.actor.trim().to_string(),
            confirmed: false,
            claim_released: false,
            claim_note: Some(
                "preview only: nothing was removed and the reservation stands".to_string(),
            ),
            entries,
            claim: claim_before,
        });
    }
    for entry in &mut entries {
        if entry.decision != TaskWorktreeCleanupDecision::Remove
            || entry.inspection.entry.status == TaskWorktreeEntryStatus::Removed
        {
            continue;
        }
        match task_worktree_git_run(
            &entry.inspection.entry.source,
            &[
                "worktree",
                "remove",
                entry.inspection.entry.worktree.to_str().unwrap_or_default(),
            ],
        ) {
            Ok(_) => entry.removed = true,
            Err(detail) => {
                entry.decision = TaskWorktreeCleanupDecision::PreserveRemoveFailed;
                entry.detail = format!("git worktree remove refused: {detail}");
            }
        }
    }
    let all_gone = entries.iter().all(|entry| {
        entry.decision == TaskWorktreeCleanupDecision::Remove && entry.removed_or_prior()
    });
    let (claim_released, claim_note) = if !all_gone {
        (
            false,
            Some(
                "preserved trees keep the reservation; it is released only when every tree is gone"
                    .to_string(),
            ),
        )
    } else {
        let store = crate::claims::FileClaimStore::for_project(project);
        let principal = local_task_worktree_principal(&manifest.actor)?;
        let token = hodei_boards_core::ClaimToken::new(
            &manifest.claim_scope,
            hodei_boards_core::PROVIDER_COMPATIBLE_FILE,
            &principal,
            manifest.claim_generation,
        );
        match store.release(&token) {
            Ok(_) => (true, None),
            Err(error) => (
                false,
                Some(format!(
                    "trees are removed but releasing the reservation failed ({error}); the binding is kept for a retry"
                )),
            ),
        }
    };
    let mut next_manifest = manifest.clone();
    if claim_released {
        remove_task_worktree_manifest_files(manifest);
    } else {
        next_manifest.entries = entries
            .iter()
            .filter(|entry| {
                !(entry.decision == TaskWorktreeCleanupDecision::Remove && entry.removed)
            })
            .map(|entry| {
                let mut kept = entry.inspection.entry.clone();
                if entry.removed_or_prior() {
                    kept.status = TaskWorktreeEntryStatus::Removed;
                }
                kept
            })
            .collect();
        if all_gone && !next_manifest.entries.is_empty() {
            for kept in &mut next_manifest.entries {
                kept.status = TaskWorktreeEntryStatus::Removed;
            }
        }
        persist_task_worktree_manifest(&next_manifest)?;
    }
    Ok(TaskWorktreeCleanupReport {
        task_id: manifest.task_id.clone(),
        session_id: manifest.session_id.clone(),
        actor: request.actor.trim().to_string(),
        confirmed: true,
        claim_released,
        claim_note,
        entries,
        claim: claim_before,
    })
}

/// Cleans up the binding discoverable from `project`'s clone.
pub fn cleanup_task_worktrees(
    project: &crate::project::ProjectContext,
    request: &TaskWorktreeCleanupRequest,
) -> Result<TaskWorktreeCleanupReport, TaskWorktreeError> {
    validate_task_worktree_session(&request.session_id)?;
    let manifest =
        find_task_worktree_manifest(project, &request.task_id, Some(&request.session_id))?;
    cleanup_task_worktree_manifest(project, &manifest, request)
}

/// Versioned JSON form of a start report.
#[must_use]
pub fn task_worktree_start_json(report: &TaskWorktreeStartReport) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "taskId": report.task_id,
        "sessionId": report.session_id,
        "actor": report.actor,
        "claimScope": report.claim_scope,
        "claimGeneration": report.claim_generation,
        "resumed": report.resumed,
        "complete": report.entries.iter().all(|e| e.status == TaskWorktreeEntryStatus::Ready),
        "entries": report.entries.iter().map(|entry| serde_json::json!({
            "source": entry.source,
            "sourceCommonDir": entry.source_common_dir,
            "worktree": entry.worktree,
            "branch": entry.branch,
            "status": entry.status.as_str(),
            "reused": entry.reused,
            "identityOk": entry.identity_ok,
            "error": entry.error,
        })).collect::<Vec<_>>(),
    })
}

/// Plain-text form of a start report.
#[must_use]
pub fn render_task_worktree_start_plain(report: &TaskWorktreeStartReport) -> String {
    let mut text = format!(
        "Task worktrees for {} session {} (actor {}, generation {}{}):\n",
        report.task_id,
        report.session_id,
        report.actor,
        report.claim_generation,
        if report.resumed { ", resumed" } else { "" }
    );
    for entry in &report.entries {
        text.push_str(&format!(
            "  {} [{}] {} from {}\n",
            entry.worktree.display(),
            entry.branch,
            entry.status.as_str(),
            entry.source.display()
        ));
        if entry.reused {
            text.push_str("    reused existing tree\n");
        }
        if let Some(error) = &entry.error {
            text.push_str(&format!("    error: {error}\n"));
        }
    }
    text
}

fn task_worktree_claim_json(claim: &TaskWorktreeClaimInfo) -> serde_json::Value {
    serde_json::json!({
        "holder": claim.holder,
        "generation": claim.generation,
        "status": claim.status,
        "leaseExpiresAtUnix": claim.lease_expires_at_unix,
        "active": claim.active,
        "matchesManifest": claim.matches_manifest,
        "expiredUnconfirmed": claim.expired_unconfirmed,
    })
}

fn task_worktree_identity_json(
    identity: &Option<crate::project::CheckoutIdentity>,
) -> serde_json::Value {
    match identity {
        Some(captured) => serde_json::json!({
            "worktreeRoot": captured.worktree_root,
            "gitDir": captured.git_dir,
            "commonDir": captured.common_dir,
            "branch": captured.branch,
            "headRef": captured.head_ref,
            "detached": captured.detached,
        }),
        None => serde_json::Value::Null,
    }
}

/// Versioned JSON form of an inspect report.
#[must_use]
pub fn task_worktree_inspect_json(report: &TaskWorktreeInspectReport) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "taskId": report.task_id,
        "sessionId": report.session_id,
        "actor": report.actor,
        "primaryRoot": report.primary_root,
        "claim": task_worktree_claim_json(&report.claim),
        "entries": report.entries.iter().map(|entry| serde_json::json!({
            "source": entry.entry.source,
            "sourceCommonDir": entry.entry.source_common_dir,
            "worktree": entry.entry.worktree,
            "branch": entry.entry.branch,
            "status": entry.entry.status.as_str(),
            "exists": entry.exists,
            "registered": entry.registered,
            "locked": entry.locked,
            "identity": task_worktree_identity_json(&entry.identity),
            "identityOk": entry.identity_ok,
            "classification": entry.classification.as_str(),
            "detail": entry.detail,
            "dirtyEntries": entry.dirty_entries,
        })).collect::<Vec<_>>(),
    })
}

/// Plain-text form of an inspect report.
#[must_use]
pub fn render_task_worktree_inspect_plain(report: &TaskWorktreeInspectReport) -> String {
    let mut text = format!(
        "Task worktrees for {} session {} (actor {}):\n",
        report.task_id, report.session_id, report.actor
    );
    text.push_str(&format!(
        "  Claim: holder {}, generation {}, status {}, active {}, expired-unconfirmed {}\n",
        report.claim.holder.as_deref().unwrap_or("-"),
        report
            .claim
            .generation
            .map(|g| g.to_string())
            .unwrap_or_else(|| "-".to_string()),
        report.claim.status.as_deref().unwrap_or("-"),
        report.claim.active,
        report.claim.expired_unconfirmed
    ));
    for entry in &report.entries {
        text.push_str(&format!(
            "  {} [{}] {}: {}\n",
            entry.entry.worktree.display(),
            entry.entry.branch,
            entry.classification.as_str(),
            entry.detail
        ));
        if let Some(identity) = &entry.identity {
            text.push_str(&format!(
                "    identity: common {}, git dir {}, branch {}\n",
                identity
                    .common_dir
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".to_string()),
                identity
                    .git_dir
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".to_string()),
                identity.branch.as_deref().unwrap_or("-")
            ));
        }
        for dirty in &entry.dirty_entries {
            text.push_str(&format!("    dirty: {dirty}\n"));
        }
    }
    text
}

/// Versioned JSON form of a cleanup report.
#[must_use]
pub fn task_worktree_cleanup_json(report: &TaskWorktreeCleanupReport) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "taskId": report.task_id,
        "sessionId": report.session_id,
        "actor": report.actor,
        "confirmed": report.confirmed,
        "complete": report.is_complete(),
        "claimReleased": report.claim_released,
        "claimNote": report.claim_note,
        "claim": task_worktree_claim_json(&report.claim),
        "entries": report.entries.iter().map(|entry| serde_json::json!({
            "source": entry.inspection.entry.source,
            "worktree": entry.inspection.entry.worktree,
            "branch": entry.inspection.entry.branch,
            "classification": entry.inspection.classification.as_str(),
            "decision": entry.decision.as_str(),
            "detail": entry.detail,
            "removed": entry.removed,
        })).collect::<Vec<_>>(),
    })
}

/// Plain-text form of a cleanup report.
#[must_use]
pub fn render_task_worktree_cleanup_plain(report: &TaskWorktreeCleanupReport) -> String {
    let mut text = format!(
        "Task worktree cleanup for {} session {} ({}{}):\n",
        report.task_id,
        report.session_id,
        report.actor,
        if report.confirmed {
            ", confirmed"
        } else {
            ", preview"
        }
    );
    for entry in &report.entries {
        text.push_str(&format!(
            "  {} [{}] {}: {}\n",
            entry.inspection.entry.worktree.display(),
            entry.inspection.entry.branch,
            entry.decision.as_str(),
            entry.detail
        ));
    }
    if let Some(note) = &report.claim_note {
        text.push_str(&format!("  Claim: {note}\n"));
    } else if report.claim_released {
        text.push_str("  Claim: released\n");
    }
    text
}
