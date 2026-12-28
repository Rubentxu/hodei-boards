//! Native claim reservations and eligibility explanation (HDB-29 / AG-01).
//!
//! The compatible profile keeps the incumbent file-lock provider of
//! [`crate::locks`]: a claim is a durable record under the backlog
//! `.locks` directory, serialized by a short-lived mutex directory so
//! competing processes never both observe a free scope. Generations,
//! leases and quarantine follow the shared pure contract in
//! `hodei_boards_core::claims`; this module only persists records and
//! runs the confirmation point that fences mutations.
//!
//! Declared seam: the HDB-22 operation journal is NOT composed into
//! the local CLI task-mutation flows. `confirm_mutation` is therefore
//! the real confirmation point for claim-gated mutations in this
//! profile (generation, holder, lease, quarantine and observed
//! revision revalidated while the claim mutex is held, before the
//! mutation closure runs); plain `task edit` without a claim keeps its
//! incumbent lock semantics and does not claim journal atomicity.
//!
//! Delegation: the compatible provider has no verified-principal
//! channel, so it declares verified delegation unsupported
//! (`delegation_supported = false` in every report) and refuses grant
//! presentations instead of treating a context reference as a grant.
//!
//! Shared exclusivity across sibling worktrees (HDB-72 / DIST-CLA1):
//! a store built for a project whose session pinned a Git checkout
//! identity (HDB-69) keeps its records under the clone's common Git
//! directory — the same anchor the create lock uses — discriminated
//! by the project-relative backlog location, so linked worktrees of
//! one clone contend for one reservation per source and task while
//! independent clones and distinct projects in one clone reserve
//! the same human task ID independently. Records written before the
//! shared location existed keep governing the checkout that wrote
//! them through a read fallback to its legacy `.locks` directory —
//! honored at home (holder, generation and lease continue
//! uninterrupted) without being converted into global reservations:
//! the first shared write for a scope becomes the record every
//! sibling worktree shares (new writes also mirror to the legacy
//! directory best-effort for older binaries in the same checkout),
//! and mutating operations revalidate the pinned checkout before
//! touching the store, mirroring the task locks.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hodei_boards_core::{
    check_confirmation, decide_claim, decide_release, decide_renew, with_unresolved, ClaimError,
    ClaimRecord, ClaimRequest, ClaimToken, VerifiedPrincipal, PROVIDER_COMPATIBLE_FILE,
};
use serde_json::{json, Value};

use crate::config::BacklogConfig;
use crate::locks::{content_record_lock_name, sha256_hex};
use crate::project::{CheckoutIdentity, ProjectContext, ProjectError};
use crate::task::{self, Task};

/// Failure of a file claim store operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimStoreError {
    /// Shared claim-contract failure.
    Claim(ClaimError),
    /// Filesystem failure (including a corrupt claim record; a record
    /// that cannot be read never counts as a free scope).
    Io {
        /// Path involved.
        path: String,
        /// Message.
        message: String,
    },
    /// The claim mutex was held past the acquisition timeout.
    LockTimeout {
        /// Scope whose mutex timed out.
        scope: String,
    },
    /// The checkout pinned when the session opened changed before
    /// the write (branch change, detached HEAD, or moved worktree).
    CheckoutChanged {
        /// Pinned-versus-current differences, in plain words.
        detail: String,
    },
}

impl fmt::Display for ClaimStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Claim(error) => write!(f, "{error}"),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
            Self::LockTimeout { scope } => {
                write!(f, "claim lock for {scope} was held past the timeout; retry")
            }
            Self::CheckoutChanged { detail } => write!(
                f,
                "Checkout changed since this session was opened: {detail}. Refusing to write; reopen the session in the intended checkout and retry."
            ),
        }
    }
}

impl std::error::Error for ClaimStoreError {}

impl From<ClaimError> for ClaimStoreError {
    fn from(error: ClaimError) -> Self {
        Self::Claim(error)
    }
}

fn io(path: &Path, error: impl fmt::Display) -> ClaimStoreError {
    ClaimStoreError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Current time as Unix seconds.
#[must_use]
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// SHA-256 revision of a file's bytes, when readable. This is the
/// revision a claim observes: an external writer moving it is detected
/// at confirmation without acquiring fencing for the mover.
#[must_use]
pub fn file_revision(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|bytes| sha256_hex(&bytes))
}

/// Observed revision of one loaded task file, when it has one.
#[must_use]
pub fn task_revision(task: &Task) -> Option<String> {
    task.file_path.as_deref().and_then(file_revision)
}

static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

struct ClaimMutex {
    dir: PathBuf,
}

impl ClaimMutex {
    fn acquire(dir: PathBuf, scope: &str) -> Result<Self, ClaimStoreError> {
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent).map_err(|error| io(parent, error))?;
        }
        let started = Instant::now();
        loop {
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self { dir }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if started.elapsed() >= Duration::from_secs(5) {
                        return Err(ClaimStoreError::LockTimeout {
                            scope: scope.to_string(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(io(&dir, error)),
            }
        }
    }
}

impl Drop for ClaimMutex {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Checkout identity pinned by the session that built this store
/// (HDB-69), revalidated before every mutating operation.
#[derive(Debug, Clone)]
struct CheckoutPin {
    root: PathBuf,
    checkout: CheckoutIdentity,
}

/// Source discriminator of a project's claims inside one clone: the
/// backlog location relative to the Git work-tree root. Sibling
/// worktrees of one clone resolve the same relative location, while
/// distinct projects sharing a clone (a monorepo root and an inner
/// project) resolve different ones, so the same human task ID is
/// reserved per source and task in both cases.
///
/// Public so the claim frontier in `hodei-boards` can bind a
/// reservation to the same source discriminator the store persists
/// under, instead of recomputing (and possibly drifting from) it.
#[must_use]
pub fn claim_source_key(project: &ProjectContext) -> String {
    let joined = |parts: &[&str]| {
        parts
            .iter()
            .filter(|part| !part.is_empty())
            .map(|part| part.replace('\\', "/"))
            .collect::<Vec<_>>()
            .join("/")
    };
    if let Some(worktree_root) = project
        .checkout
        .as_ref()
        .and_then(|checkout| checkout.worktree_root.as_deref())
    {
        if let Ok(relative) = project.backlog_path.strip_prefix(worktree_root) {
            let key = relative.to_string_lossy().replace('\\', "/");
            if !key.is_empty() {
                return key;
            }
        }
        if let Ok(relative) = project.root.strip_prefix(worktree_root) {
            let key = joined(&[
                &relative.to_string_lossy(),
                project.backlog_dir_name.as_str(),
            ]);
            if !key.is_empty() {
                return key;
            }
        }
    }
    if project.backlog_dir_name.is_empty() {
        ".".to_string()
    } else {
        project.backlog_dir_name.clone()
    }
}

/// Shared locks directory of a project's claims, anchored at the
/// clone's common Git directory like the create lock, or `None` when
/// the project carries no Git checkout identity to share through
/// (filesystem-only projects and synthesized contexts).
fn shared_claim_locks_dir(project: &ProjectContext) -> Option<PathBuf> {
    if project.config.filesystem_only == Some(true) {
        return None;
    }
    let common_dir = project.checkout.as_ref()?.common_dir.as_deref()?;
    Some(
        common_dir
            .join("backlog.md")
            .join("locks")
            .join("claims")
            .join(sha256_hex(claim_source_key(project).as_bytes())),
    )
}

/// Claim scope visibility: the reservation governs only this
/// checkout (filesystem-only projects and checkouts without a
/// shared common Git directory). It is never presented as a
/// shared authority (HDB-110).
pub const CLAIM_SCOPE_LOCAL: &str = "local";
/// Claim scope visibility: sibling worktrees of one clone contend
/// for one reservation through the clone's common Git directory.
pub const CLAIM_SCOPE_SHARED_CLONE: &str = "shared-clone";
/// Claim scope visibility: the hosted journal is the single
/// authority shared by every connected clone.
pub const CLAIM_SCOPE_SHARED_SERVICE: &str = "shared-service";
/// Claim scope visibility: no effective provider was composed for
/// the scope, so no authority is claimed at all.
pub const CLAIM_SCOPE_UNKNOWN: &str = "unknown";

/// Declared visibility of the effective local claim provider for a
/// project: `shared-clone` only when the project carries a Git
/// checkout identity with a common directory to share through,
/// `local` otherwise (filesystem-only projects, non-Git checkouts
/// and synthesized contexts).
#[must_use]
pub fn claim_scope_visibility_for_project(project: &ProjectContext) -> &'static str {
    if shared_claim_locks_dir(project).is_some() {
        CLAIM_SCOPE_SHARED_CLONE
    } else {
        CLAIM_SCOPE_LOCAL
    }
}

/// Durable compatible-profile claim store under one backlog directory.
///
/// Records live under the legacy `<backlog>/.locks` directory, or —
/// when built for a project with a pinned Git checkout identity —
/// under the shared clone directory of [`shared_claim_locks_dir`],
/// with the legacy directory kept as a read fallback and a
/// best-effort write mirror (HDB-72).
#[derive(Debug, Clone)]
pub struct FileClaimStore {
    backlog_path: PathBuf,
    shared_locks_dir: Option<PathBuf>,
    pin: Option<CheckoutPin>,
}

impl FileClaimStore {
    /// Builds a store for an explicit backlog path. Records stay
    /// under that backlog's own `.locks` directory: no sharing
    /// anchor can be derived from a bare path, so sibling worktrees
    /// must use [`Self::for_project`] to contend with each other.
    #[must_use]
    pub fn new(backlog_path: impl Into<PathBuf>) -> Self {
        Self {
            backlog_path: backlog_path.into(),
            shared_locks_dir: None,
            pin: None,
        }
    }

    /// Builds a store for a project context: shared across the
    /// sibling worktrees of the project's clone when the session
    /// pinned a checkout identity, legacy-local otherwise.
    #[must_use]
    pub fn for_project(project: &ProjectContext) -> Self {
        Self {
            backlog_path: project.backlog_path.clone(),
            shared_locks_dir: shared_claim_locks_dir(project),
            pin: project.checkout.as_ref().map(|checkout| CheckoutPin {
                root: project.root.clone(),
                checkout: checkout.clone(),
            }),
        }
    }

    /// Whether records are kept in a clone-shared directory rather
    /// than only under this checkout's legacy `.locks`.
    fn has_shared_dir(&self) -> bool {
        self.shared_locks_dir.is_some()
    }

    /// Declared visibility of this store's effective provider:
    /// `shared-clone` when records live in the clone's common Git
    /// directory, `local` when they stay under this checkout only.
    #[must_use]
    pub fn scope_visibility(&self) -> &'static str {
        if self.has_shared_dir() {
            CLAIM_SCOPE_SHARED_CLONE
        } else {
            CLAIM_SCOPE_LOCAL
        }
    }

    fn legacy_locks_dir(&self) -> PathBuf {
        self.backlog_path.join(".locks")
    }

    fn locks_dir(&self) -> PathBuf {
        self.shared_locks_dir
            .clone()
            .unwrap_or_else(|| self.legacy_locks_dir())
    }

    /// Revalidates the pinned checkout before a mutation (HDB-69):
    /// a session whose clone, worktree or HEAD attachment changed
    /// since it opened refuses instead of writing its reservation
    /// into a destination it no longer belongs to. Unpinned stores
    /// always pass.
    fn ensure_pinned_checkout_current(&self) -> Result<(), ClaimStoreError> {
        let Some(pin) = &self.pin else {
            return Ok(());
        };
        pin.checkout
            .ensure_current_at(&pin.root)
            .map_err(|error| match error {
                ProjectError::CheckoutChanged { message } => {
                    ClaimStoreError::CheckoutChanged { detail: message }
                }
                other => ClaimStoreError::Io {
                    path: pin.root.display().to_string(),
                    message: other.to_string(),
                },
            })
    }

    fn record_name(scope: &str) -> String {
        content_record_lock_name("claim", scope)
    }

    fn record_path(&self, scope: &str) -> PathBuf {
        self.locks_dir()
            .join(format!("{}.json", Self::record_name(scope)))
    }

    fn legacy_record_path(&self, scope: &str) -> PathBuf {
        self.legacy_locks_dir()
            .join(format!("{}.json", Self::record_name(scope)))
    }

    fn mutex_path(&self, scope: &str) -> PathBuf {
        self.locks_dir()
            .join(format!("{}.mutex", Self::record_name(scope)))
    }

    /// Reads the record stored at one explicit path. A corrupt
    /// record is an IO failure (fail-closed), never a free scope.
    fn read_record_at(path: &Path) -> Result<Option<ClaimRecord>, ClaimStoreError> {
        match fs::read_to_string(path) {
            Ok(content) => serde_json::from_str(&content)
                .map(Some)
                .map_err(|error| io(path, error)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io(path, error)),
        }
    }

    /// Reads the current record of a scope, when one exists. The
    /// shared record is authoritative; a reservation written before
    /// the shared location existed is still honored from this
    /// checkout's legacy directory when no shared record exists
    /// yet, so upgrading the checkout that wrote it never frees its
    /// live lease or resets its generation. Legacy records are not
    /// converted into global ones: they govern their own checkout
    /// until the first shared write supersedes them.
    /// A corrupt record is an IO failure (fail-closed), never a
    /// free scope.
    pub fn current(&self, scope: &str) -> Result<Option<ClaimRecord>, ClaimStoreError> {
        match Self::read_record_at(&self.record_path(scope))? {
            Some(record) => Ok(Some(record)),
            None if self.has_shared_dir() => Self::read_record_at(&self.legacy_record_path(scope)),
            None => Ok(None),
        }
    }

    fn write_record_to(&self, record: &ClaimRecord, dir: &Path) -> Result<(), ClaimStoreError> {
        fs::create_dir_all(dir).map_err(|error| io(dir, error))?;
        let path = dir.join(format!("{}.json", Self::record_name(&record.scope)));
        let counter = WRITE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let tmp = dir.join(format!(
            ".{}.{}.{}-{counter}.tmp",
            Self::record_name(&record.scope),
            std::process::id(),
            now_unix()
        ));
        let content = serde_json::to_string_pretty(record).map_err(|error| io(&path, error))?;
        fs::write(&tmp, content).map_err(|error| io(&tmp, error))?;
        fs::rename(&tmp, &path).map_err(|error| {
            let _ = fs::remove_file(&tmp);
            io(&path, error)
        })
    }

    fn write_record(&self, record: &ClaimRecord) -> Result<(), ClaimStoreError> {
        let dir = self.locks_dir();
        self.write_record_to(record, &dir)?;
        if self.has_shared_dir() {
            // Best-effort mirror to this checkout's legacy directory
            // so an older binary sharing this exact checkout still
            // sees the reservation. The shared record stays the
            // authority for every current reader; a mirror failure
            // never turns a committed claim into a reported failure.
            let legacy = self.legacy_locks_dir();
            let _ = self.write_record_to(record, &legacy);
        }
        Ok(())
    }

    /// Acquires or renews a claim under the compatible provider.
    ///
    /// The request principal must be a declared local principal: an
    /// assignee, session or claim reference never substitutes for it,
    /// and a hosted provider request is refused here instead of
    /// creating a second independent reservation.
    pub fn claim(&self, request: ClaimRequest) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        if request.provider != PROVIDER_COMPATIBLE_FILE {
            return Err(ClaimError::ProviderMismatch {
                current_provider: PROVIDER_COMPATIBLE_FILE.to_string(),
                presented_provider: request.provider.clone(),
            }
            .into());
        }
        let _mutex = ClaimMutex::acquire(self.mutex_path(&request.scope), &request.scope)?;
        let existing = self.current(&request.scope)?;
        let record = decide_claim(existing.as_ref(), &request)?;
        self.write_record(&record)?;
        Ok(record)
    }

    /// Renews the lease of the token's holder without changing its
    /// generation.
    pub fn renew(
        &self,
        token: &ClaimToken,
        lease_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        let _mutex = ClaimMutex::acquire(self.mutex_path(&token.scope), &token.scope)?;
        let existing = self.current(&token.scope)?;
        let record = decide_renew(existing.as_ref(), token, lease_ttl_secs, now_unix)?;
        self.write_record(&record)?;
        Ok(record)
    }

    /// Releases a claim, leaving a tombstone generation that fences
    /// every older token. Quarantine, when present, survives release.
    pub fn release(&self, token: &ClaimToken) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        let _mutex = ClaimMutex::acquire(self.mutex_path(&token.scope), &token.scope)?;
        let existing = self.current(&token.scope)?;
        let record = decide_release(existing.as_ref(), token)?;
        self.write_record(&record)?;
        Ok(record)
    }

    /// Records the unresolved-operation count of a scope from an
    /// explicit reconciliation outcome. This is the only operation
    /// that clears quarantine; neither silence nor lease expiry does.
    pub fn reconcile_unresolved(
        &self,
        scope: &str,
        unresolved_operations: u64,
    ) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        let _mutex = ClaimMutex::acquire(self.mutex_path(scope), scope)?;
        let Some(existing) = self.current(scope)? else {
            return Err(ClaimError::NotHeld.into());
        };
        let record = with_unresolved(existing, unresolved_operations);
        self.write_record(&record)?;
        Ok(record)
    }

    /// Runs `mutate` only when `token` still confirms at this point:
    /// holder, provider, generation, lease, quarantine and observed
    /// revision are revalidated with the claim mutex held, so a
    /// successor cannot interleave between the check and the mutation
    /// of a cooperating writer. A fenced token never runs the closure.
    pub fn confirm_mutation<T>(
        &self,
        token: &ClaimToken,
        now_unix: i64,
        current_revision: Option<&str>,
        mutate: impl FnOnce() -> T,
    ) -> Result<T, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        let _mutex = ClaimMutex::acquire(self.mutex_path(&token.scope), &token.scope)?;
        let existing = self.current(&token.scope)?;
        check_confirmation(existing.as_ref(), token, now_unix, current_revision)?;
        Ok(mutate())
    }
}

/// Authorization dimension of an eligibility query, as decided by the
/// surface's profile: hosted surfaces pass the authorizer verdict,
/// the local compatible surface passes `LocalUnverified` honestly
/// (single-user filesystem, no credential channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationVerdict {
    /// The verified principal may write the task.
    Allowed,
    /// The verified principal may not write the task.
    Denied,
    /// Local profile: no verified authorization exists to report.
    LocalUnverified,
}

impl AuthorizationVerdict {
    /// Stable report label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Denied => "denied",
            Self::LocalUnverified => "local-unverified",
        }
    }
}

/// Claim lookup outcome for an eligibility query. `Unknown` is the
/// fail-closed state when a profile's claim provider is not composed
/// for the scope: eligibility then refuses instead of guessing free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimLookup {
    /// The provider was consulted and answered (record or none).
    Known(Option<ClaimRecord>),
    /// The provider could not be consulted for this scope.
    Unknown,
}

/// Inputs of the shared eligibility explanation. Hosted surfaces pass
/// only the tasks the principal may read as `visible_tasks`, so hidden
/// dependencies are counted without ever being named.
pub struct EligibilityInput<'a> {
    /// Task being explained.
    pub task: &'a Task,
    /// Corpus the caller may see (filtered in hosted profiles).
    pub visible_tasks: &'a [Task],
    /// Project configuration.
    pub config: &'a BacklogConfig,
    /// Claim lookup under the effective provider.
    pub claim: ClaimLookup,
    /// Declared effective provider for the scope.
    pub provider: String,
    /// Declared visibility of the effective provider's scope:
    /// `local`, `shared-clone`, `shared-service` or `unknown`.
    pub claim_scope_visibility: String,
    /// Authorization verdict for the requesting principal.
    pub authorization: AuthorizationVerdict,
    /// Principal asking, when the profile has one (holder matching).
    pub requesting_principal: Option<VerifiedPrincipal>,
    /// Current time as Unix seconds.
    pub now_unix: i64,
    /// Current canonical revision of the task file, when known.
    pub current_revision: Option<String>,
    /// Whether the holder subject may be disclosed to the asker.
    pub expose_holder: bool,
}

/// Deterministic eligibility report shared by CLI, MCP and API.
///
/// `isReady` keeps the baseline semantics (dependencies resolved and
/// initial status) and never means "free": a ready task with a live
/// holder, a quarantine or a denied authorization is not eligible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibilityReport {
    /// Task identifier.
    pub task_id: String,
    /// Task status as written.
    pub status: String,
    /// Baseline readiness (dependencies resolved, initial status).
    pub is_ready: bool,
    /// Baseline blocked flag (unfinished or unresolved dependencies).
    pub is_blocked: bool,
    /// Visible unfinished dependency IDs (never hidden ones).
    pub visible_blocking_dependencies: Vec<String>,
    /// Count of dependencies with no visible resolution; their IDs
    /// and titles are never exposed.
    pub hidden_or_missing_dependencies: usize,
    /// Authorization dimension label.
    pub authorization: String,
    /// Claim dimension: `free`, `held-by-you`, `held-by-other`,
    /// `expired`, `released`, `quarantined` or `unknown`.
    pub claim_state: String,
    /// Holder subject, only when the caller may see it.
    pub claim_holder_subject: Option<String>,
    /// Claim generation, when a record exists.
    pub claim_generation: Option<u64>,
    /// Lease expiry as Unix seconds, when a record exists.
    pub lease_expires_at_unix: Option<i64>,
    /// Effective claim provider for the scope.
    pub provider: String,
    /// Declared visibility of the effective provider's scope. A
    /// `local` value states plainly that no shared authority
    /// exists for this reservation; it is never upgraded to a
    /// shared claim the project cannot back (HDB-110).
    pub claim_scope_visibility: String,
    /// Whether the provider supports verified delegation.
    pub delegation_supported: bool,
    /// Freshness dimension: `fresh`, `stale`, `expired` or `unknown`.
    pub freshness: String,
    /// Whether the asker may claim and start now.
    pub eligible: bool,
    /// Ordered deterministic reason codes.
    pub reasons: Vec<String>,
    /// Deterministic resume condition (what unblocks eligibility).
    pub resume_condition: String,
    /// Dependent task IDs impacted by this task, deduplicated.
    pub dependents: Vec<String>,
    /// Count of `dependents` (each dependent listed once).
    pub dependents_count: usize,
    /// A graph suggestion/recommendation never reserves or authorizes.
    pub suggestion_does_not_reserve: bool,
}

/// Every task that (transitively) depends on `task_id`, listed once.
///
/// The reverse graph is walked with a visited set, so a diamond
/// (A -> B, A -> C, B -> D, C -> D) reports D exactly once instead of
/// once per path. Cycles terminate through the same set.
#[must_use]
pub fn dependents_impact(task_id: &str, tasks: &[Task], config: &BacklogConfig) -> Vec<String> {
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    // Resolve the starting task to its canonical id in the corpus.
    let start = tasks
        .iter()
        .find(|candidate| task::task_ids_equal(task_id, &candidate.id, &prefix))
        .map(|candidate| candidate.id.clone())
        .unwrap_or_else(|| task_id.to_string());
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    visited.insert(start.clone());
    queue.push_back(start);
    let mut found: Vec<String> = Vec::new();
    while let Some(current) = queue.pop_front() {
        // Direct dependents: tasks whose dependency list matches
        // `current` under the shared identifier equality.
        for candidate in tasks {
            if visited.contains(&candidate.id) {
                continue;
            }
            if candidate
                .dependencies
                .iter()
                .any(|dependency| task::task_ids_equal(dependency, &current, &prefix))
            {
                visited.insert(candidate.id.clone());
                found.push(candidate.id.clone());
                queue.push_back(candidate.id.clone());
            }
        }
    }
    found.sort_by(|left, right| task::compare_task_ids(left, right));
    found.dedup();
    found
}

/// Explains eligibility deterministically from the shared inputs.
///
/// The same function backs CLI, MCP and API in both profiles; surfaces
/// differ only in which corpus they may pass (hosted surfaces pass the
/// filtered visible corpus) and which authorization verdict they
/// computed. Baseline readiness is preserved exactly: a task is ready
/// when its visible dependencies resolved and it sits in the initial
/// status — readiness alone never implies free or eligible.
#[must_use]
pub fn explain_eligibility(input: EligibilityInput<'_>) -> EligibilityReport {
    let task = input.task;
    let config = input.config;
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let terminal_or_archived = task.archived || task::is_terminal_status(&task.status, config);
    let mut visible_blocking: Vec<String> = Vec::new();
    let mut hidden_or_missing: usize = 0;
    if !terminal_or_archived {
        for dependency in &task.dependencies {
            let matches: Vec<&Task> = input
                .visible_tasks
                .iter()
                .filter(|candidate| task::task_ids_equal(dependency, &candidate.id, &prefix))
                .collect();
            if matches.len() != 1 {
                hidden_or_missing += 1;
            } else if !task::is_terminal_status(&matches[0].status, config) {
                visible_blocking.push(matches[0].id.clone());
            }
        }
    }
    let is_blocked = !visible_blocking.is_empty() || hidden_or_missing > 0;
    let is_ready =
        !terminal_or_archived && !is_blocked && task::is_initial_status(&task.status, config);

    let (claim_state, claim_generation, lease_expires_at_unix, claim_holder_subject, freshness) =
        match &input.claim {
            ClaimLookup::Unknown => (
                "unknown".to_string(),
                None,
                None,
                None,
                "unknown".to_string(),
            ),
            ClaimLookup::Known(None) => {
                ("free".to_string(), None, None, None, "unknown".to_string())
            }
            ClaimLookup::Known(Some(record)) => {
                let holder = if input.expose_holder {
                    record.holder_subject.clone()
                } else {
                    None
                };
                let state = if record.quarantined || record.unresolved_operations > 0 {
                    "quarantined"
                } else if record.status == "released" {
                    "released"
                } else if input.now_unix >= record.lease_expires_at_unix {
                    "expired"
                } else if input
                    .requesting_principal
                    .as_ref()
                    .is_some_and(|principal| record.holder_matches(principal))
                {
                    "held-by-you"
                } else {
                    "held-by-other"
                };
                let freshness = if state == "expired" {
                    "expired"
                } else if let (Some(observed), Some(current)) =
                    (&record.observed_revision, &input.current_revision)
                {
                    if observed == current {
                        "fresh"
                    } else {
                        "stale"
                    }
                } else if record.status == "active" {
                    "fresh"
                } else {
                    "unknown"
                };
                (
                    state.to_string(),
                    Some(record.generation),
                    Some(record.lease_expires_at_unix),
                    holder,
                    freshness.to_string(),
                )
            }
        };

    let claimable_state = matches!(
        claim_state.as_str(),
        "free" | "held-by-you" | "released" | "expired"
    );
    let eligible = is_ready
        && claimable_state
        && input.authorization != AuthorizationVerdict::Denied
        && freshness != "stale";

    let mut reasons: Vec<String> = Vec::new();
    if terminal_or_archived {
        reasons.push("terminal-or-archived".to_string());
    } else if is_ready {
        reasons.push("dependencies-resolved".to_string());
    } else if is_blocked {
        reasons.push("blocked-by-dependencies".to_string());
    } else {
        reasons.push("status-not-initial".to_string());
    }
    if hidden_or_missing > 0 {
        reasons.push("hidden-or-missing-dependencies".to_string());
    }
    reasons.push(
        match input.authorization {
            AuthorizationVerdict::Allowed => "authorized",
            AuthorizationVerdict::Denied => "not-authorized",
            AuthorizationVerdict::LocalUnverified => "local-profile-unverified",
        }
        .to_string(),
    );
    reasons.push(
        match claim_state.as_str() {
            "free" => "no-confirmed-reservation",
            "held-by-you" => "held-by-you",
            "held-by-other" => "held-by-other",
            "expired" => "lease-expired",
            "released" => "reservation-released",
            "quarantined" => "quarantined-unresolved-operations",
            _ => "reservation-unknown",
        }
        .to_string(),
    );
    if freshness == "stale" {
        reasons.push("canonical-revision-moved".to_string());
    }

    let resume_condition = if terminal_or_archived {
        "none; task is terminal or archived"
    } else if claim_state == "quarantined" {
        "reconcile unresolved operations before any successor claim"
    } else if input.authorization == AuthorizationVerdict::Denied {
        "obtain write authorization for this task"
    } else if freshness == "stale" {
        "re-read the canonical revision and re-claim"
    } else if !visible_blocking.is_empty() {
        "finish blocking dependencies first"
    } else if hidden_or_missing > 0 {
        "resolve visibility of hidden or missing dependencies"
    } else if claim_state == "held-by-other" {
        "wait for holder release or lease expiry, then claim"
    } else if claim_state == "unknown" {
        "compose the effective claim provider for this scope"
    } else if eligible {
        "may claim now; a confirmed claim is still required before mutating"
    } else {
        "move the task to its initial status"
    };

    let dependents = dependents_impact(&task.id, input.visible_tasks, config);
    EligibilityReport {
        task_id: task.id.clone(),
        status: task.status.clone(),
        is_ready,
        is_blocked: !terminal_or_archived && is_blocked,
        visible_blocking_dependencies: visible_blocking,
        hidden_or_missing_dependencies: hidden_or_missing,
        authorization: input.authorization.as_str().to_string(),
        claim_state,
        claim_holder_subject,
        claim_generation,
        lease_expires_at_unix,
        provider: input.provider.clone(),
        claim_scope_visibility: input.claim_scope_visibility.clone(),
        delegation_supported: hodei_boards_core::provider_supports_verified_delegation(
            &input.provider,
        ),
        freshness,
        eligible,
        reasons,
        resume_condition: resume_condition.to_string(),
        dependents_count: dependents.len(),
        dependents,
        suggestion_does_not_reserve: true,
    }
}

/// JSON form of one claim record (shared by CLI/MCP/API surfaces).
/// The record alone cannot know whether its provider is shared, so
/// the caller declares the effective provider's scope visibility
/// (`local`, `shared-clone`, `shared-service` or `unknown`); a
/// local reservation is never presented as shared authority.
#[must_use]
pub fn claim_record_json(record: &ClaimRecord, claim_scope_visibility: &str) -> Value {
    json!({
        "scope": record.scope,
        "provider": record.provider,
        "claimScopeVisibility": claim_scope_visibility,
        "status": record.status,
        "holderSubject": record.holder_subject,
        "holderKind": record.holder_kind,
        "holderAccount": record.holder_account,
        "generation": record.generation,
        "leaseExpiresAtUnix": record.lease_expires_at_unix,
        "observedRevision": record.observed_revision,
        "quarantined": record.quarantined,
        "unresolvedOperations": record.unresolved_operations,
        "delegationSupported": hodei_boards_core::provider_supports_verified_delegation(&record.provider),
    })
}

/// JSON form of an eligibility report (shared by CLI/MCP/API).
#[must_use]
pub fn eligibility_json(report: &EligibilityReport) -> Value {
    json!({
        "taskId": report.task_id,
        "status": report.status,
        "isReady": report.is_ready,
        "isBlocked": report.is_blocked,
        "visibleBlockingDependencies": report.visible_blocking_dependencies,
        "hiddenOrMissingDependencies": report.hidden_or_missing_dependencies,
        "authorization": report.authorization,
        "claimState": report.claim_state,
        "claimHolderSubject": report.claim_holder_subject,
        "claimGeneration": report.claim_generation,
        "leaseExpiresAtUnix": report.lease_expires_at_unix,
        "provider": report.provider,
        "claimScopeVisibility": report.claim_scope_visibility,
        "delegationSupported": report.delegation_supported,
        "freshness": report.freshness,
        "eligible": report.eligible,
        "reasons": report.reasons,
        "resumeCondition": report.resume_condition,
        "dependents": report.dependents,
        "dependentsCount": report.dependents_count,
        "suggestionDoesNotReserve": report.suggestion_does_not_reserve,
    })
}

/// Plain-text form of an eligibility report.
#[must_use]
pub fn render_eligibility_plain(report: &EligibilityReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("Task {} ({})\n", report.task_id, report.status));
    out.push_str(&format!(
        "Ready: {} (baseline readiness; not the same as free)\n",
        report.is_ready
    ));
    out.push_str(&format!("Eligible: {}\n", report.eligible));
    out.push_str(&format!("Authorization: {}\n", report.authorization));
    out.push_str(&format!(
        "Claim: {} (provider {}, generation {})\n",
        report.claim_state,
        report.provider,
        report
            .claim_generation
            .map(|generation| generation.to_string())
            .unwrap_or_else(|| "-".to_string())
    ));
    out.push_str(&format!(
        "Claim scope visibility: {}\n",
        report.claim_scope_visibility
    ));
    if let Some(holder) = &report.claim_holder_subject {
        out.push_str(&format!("Holder: {holder}\n"));
    }
    out.push_str(&format!("Freshness: {}\n", report.freshness));
    out.push_str(&format!(
        "Visible blocking dependencies: {}\n",
        if report.visible_blocking_dependencies.is_empty() {
            "-".to_string()
        } else {
            report.visible_blocking_dependencies.join(", ")
        }
    ));
    out.push_str(&format!(
        "Hidden or missing dependencies: {}\n",
        report.hidden_or_missing_dependencies
    ));
    out.push_str(&format!(
        "Dependents impact: {} ({})\n",
        report.dependents_count,
        if report.dependents.is_empty() {
            "-".to_string()
        } else {
            report.dependents.join(", ")
        }
    ));
    out.push_str(&format!(
        "Delegation supported: {}\n",
        report.delegation_supported
    ));
    out.push_str(&format!("Reasons: {}\n", report.reasons.join(", ")));
    out.push_str(&format!("Resume: {}\n", report.resume_condition));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_core::{ClaimError as CoreClaimError, PRINCIPAL_LOCAL};

    fn scratch(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hodei-claims-{tag}-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("backlog")).expect("scratch backlog");
        root
    }

    fn local(subject: &str) -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: subject.to_string(),
            kind: PRINCIPAL_LOCAL.to_string(),
            account: None,
        }
    }

    fn claim_request(subject: &str, now: i64) -> ClaimRequest {
        ClaimRequest {
            scope: "TASK-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            principal: local(subject),
            lease_ttl_secs: 60,
            now_unix: now,
            observed_revision: None,
            delegation: None,
            delegator_may: false,
        }
    }

    fn shared_store(backlog: PathBuf, shared: PathBuf) -> FileClaimStore {
        FileClaimStore {
            backlog_path: backlog,
            shared_locks_dir: Some(shared),
            pin: None,
        }
    }

    fn task(id: &str, status: &str, dependencies: &[&str]) -> Task {
        Task {
            id: id.to_string(),
            title: format!("Title {id}"),
            status: status.to_string(),
            dependencies: dependencies.iter().map(|value| value.to_string()).collect(),
            ..Task::default()
        }
    }

    fn config() -> BacklogConfig {
        BacklogConfig {
            statuses: vec!["To Do".to_string(), "Done".to_string()],
            task_prefix: Some("TASK".to_string()),
            ..BacklogConfig::default()
        }
    }

    #[test]
    fn file_store_race_succession_and_stale_confirmation() {
        let root = scratch("race");
        let store = FileClaimStore::new(root.join("backlog"));
        let first = store
            .claim(claim_request("alice", 100))
            .expect("alice claims");
        assert_eq!(first.generation, 1);
        let error = store
            .claim(claim_request("bob", 110))
            .expect_err("bob contends with the live lease");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Contended { .. })
            ),
            "{error:?}"
        );
        let old_token = first.token().expect("token");
        // Successor after expiry; the old token must never confirm.
        let second = store
            .claim(claim_request("bob", 1_000))
            .expect("bob succeeds");
        assert_eq!(second.generation, 2);
        let marker = root.join("mutated.txt");
        let error = store
            .confirm_mutation(&old_token, 1_010, None, || {
                fs::write(&marker, "stale-writer").expect("write");
            })
            .expect_err("stale token is fenced");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::StaleGeneration { .. })
            ),
            "{error:?}"
        );
        assert!(!marker.exists(), "fenced mutation must not run");
        let new_token = second.token().expect("token");
        store
            .confirm_mutation(&new_token, 1_010, None, || {
                fs::write(&marker, "bob").expect("write");
            })
            .expect("current holder confirms");
        assert_eq!(fs::read_to_string(&marker).expect("read"), "bob");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn expired_lease_plus_indeterminate_stays_quarantined_until_reconciled() {
        let root = scratch("quarantine");
        let store = FileClaimStore::new(root.join("backlog"));
        store
            .claim(claim_request("alice", 100))
            .expect("alice claims");
        store
            .reconcile_unresolved("TASK-1", 1)
            .expect("record indeterminate operation");
        let error = store
            .claim(claim_request("bob", 1_000_000))
            .expect_err("expired lease does not free a quarantined scope");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Quarantined { .. })
            ),
            "{error:?}"
        );
        store
            .reconcile_unresolved("TASK-1", 0)
            .expect("explicit reconciliation clears quarantine");
        let second = store
            .claim(claim_request("bob", 1_000_000))
            .expect("successor after reconciliation");
        assert_eq!(second.generation, 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn external_writer_moving_the_revision_is_detected() {
        let root = scratch("revision");
        let task_file = root.join("backlog").join("TASK-1.md");
        fs::write(&task_file, "v1").expect("seed task file");
        let store = FileClaimStore::new(root.join("backlog"));
        let mut req = claim_request("alice", 100);
        req.observed_revision = file_revision(&task_file);
        let record = store.claim(req).expect("alice claims");
        let token = record.token().expect("token");
        // External writer outside the protocol edits the file.
        fs::write(&task_file, "v2-external").expect("external edit");
        let error = store
            .confirm_mutation(&token, 110, file_revision(&task_file).as_deref(), || {
                fs::write(&task_file, "holder-write").expect("write");
            })
            .expect_err("moved revision fails closed");
        assert!(
            matches!(error, ClaimStoreError::Claim(CoreClaimError::RevisionMoved)),
            "{error:?}"
        );
        assert_eq!(
            fs::read_to_string(&task_file).expect("read"),
            "v2-external",
            "the external edit neither gains fencing nor is overwritten"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_sibling_stores_honor_legacy_record_and_fence_succession() {
        let root = scratch("shared-legacy");
        fs::create_dir_all(root.join("backlog-a")).expect("backlog a");
        fs::create_dir_all(root.join("backlog-b")).expect("backlog b");
        let shared = root.join("clone-shared");
        // Reservation written by a legacy-only store in checkout A.
        let legacy = FileClaimStore::new(root.join("backlog-a"));
        let first = legacy
            .claim(claim_request("alice", 100))
            .expect("legacy alice claims");
        let old_token = first.token().expect("token");
        // The legacy lease governs its own checkout: the upgraded
        // store in A still contends for successors, and its holder
        // renews the same generation there. That first shared write
        // is what the sibling in B then shares.
        let home = shared_store(root.join("backlog-a"), shared.clone());
        let error = home
            .claim(claim_request("bob", 110))
            .expect_err("legacy lease contends at home");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Contended { .. })
            ),
            "{error:?}"
        );
        let renewed = home
            .renew(&old_token, 60, 110)
            .expect("holder renews her legacy lease at home");
        assert_eq!(renewed.generation, 1);
        let sibling = shared_store(root.join("backlog-b"), shared.clone());
        let error = sibling
            .claim(claim_request("bob", 110))
            .expect_err("shared lease contends in the sibling");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Contended { .. })
            ),
            "{error:?}"
        );
        // Successor in B after the renewed lease expires.
        let second = sibling
            .claim(claim_request("bob", 1_000))
            .expect("bob succeeds in the sibling");
        assert_eq!(second.generation, 2);
        // From checkout A the old token is fenced for every operation.
        let error = home
            .renew(&old_token, 60, 1_010)
            .expect_err("stale renew is fenced");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::StaleGeneration { .. })
            ),
            "{error:?}"
        );
        let error = home
            .release(&old_token)
            .expect_err("stale release is fenced");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::StaleGeneration { .. })
            ),
            "{error:?}"
        );
        let marker = root.join("mutated.txt");
        let error = home
            .confirm_mutation(&old_token, 1_010, None, || {
                fs::write(&marker, "stale-writer").expect("write");
            })
            .expect_err("stale confirmation is fenced");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::StaleGeneration { .. })
            ),
            "{error:?}"
        );
        assert!(!marker.exists(), "fenced mutation must not run");
        let new_token = second.token().expect("token");
        home.confirm_mutation(&new_token, 1_010, None, || {
            fs::write(&marker, "bob").expect("write");
        })
        .expect("successor confirms");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn independent_shared_dirs_reserve_the_same_scope_independently() {
        let root = scratch("shared-sources");
        let source_a = shared_store(root.join("backlog-a"), root.join("shared-a"));
        let first = source_a
            .claim(claim_request("alice", 100))
            .expect("alice claims in source a");
        assert_eq!(first.generation, 1);
        let source_b = shared_store(root.join("backlog-b"), root.join("shared-b"));
        let second = source_b
            .claim(claim_request("bob", 100))
            .expect("bob claims the same scope in source b");
        assert_eq!(second.generation, 1);
        // Alice's generation-1 token from source A is not bob's
        // property (nor hers) in source B.
        let alice_token = first.token().expect("token");
        let error = source_b
            .renew(&alice_token, 60, 110)
            .expect_err("foreign token must not renew in source b");
        assert!(
            matches!(error, ClaimStoreError::Claim(CoreClaimError::WrongHolder)),
            "{error:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pinned_checkout_change_refuses_claim_before_writing() {
        let root = scratch("pin");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).expect("repo dir");
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&repo)
            .output()
            .expect("git init");
        assert!(init.status.success(), "git init failed");
        let mut identity = CheckoutIdentity::capture_at(&repo).expect("capture checkout");
        identity.head_ref = Some("refs/heads/moved".to_string());
        identity.branch = Some("moved".to_string());
        let shared = root.join("shared");
        let store = FileClaimStore {
            backlog_path: repo.join("backlog"),
            shared_locks_dir: Some(shared.clone()),
            pin: Some(CheckoutPin {
                root: repo.clone(),
                checkout: identity,
            }),
        };
        let error = store
            .claim(claim_request("alice", 100))
            .expect_err("changed checkout refuses the claim");
        assert!(
            matches!(error, ClaimStoreError::CheckoutChanged { .. }),
            "{error:?}"
        );
        assert!(
            !shared.exists(),
            "nothing is written for a changed checkout"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn diamond_impact_counts_each_dependent_once() {
        let config = config();
        let tasks = vec![
            task("TASK-1", "To Do", &[]),
            task("TASK-2", "To Do", &["TASK-1"]),
            task("TASK-3", "To Do", &["TASK-1"]),
            task("TASK-4", "To Do", &["TASK-2", "TASK-3"]),
        ];
        let impact = dependents_impact("TASK-1", &tasks, &config);
        assert_eq!(impact, vec!["TASK-2", "TASK-3", "TASK-4"]);
        // One pending diamond branch keeps TASK-4 not ready.
        let report = explain_eligibility(EligibilityInput {
            task: &tasks[3],
            visible_tasks: &tasks,
            config: &config,
            claim: ClaimLookup::Known(None),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            claim_scope_visibility: CLAIM_SCOPE_LOCAL.to_string(),
            authorization: AuthorizationVerdict::LocalUnverified,
            requesting_principal: None,
            now_unix: 100,
            current_revision: None,
            expose_holder: true,
        });
        assert!(!report.is_ready && report.is_blocked, "{report:?}");
        assert!(!report.eligible);
        assert_eq!(report.dependents_count, 0);
    }

    #[test]
    fn ready_is_not_free_when_a_holder_is_live() {
        let config = config();
        let tasks = vec![task("TASK-1", "To Do", &[])];
        let held = ClaimRecord {
            scope: "TASK-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            status: "active".to_string(),
            holder_subject: Some("alice".to_string()),
            holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
            holder_account: None,
            generation: 3,
            lease_expires_at_unix: 9_999,
            observed_revision: None,
            quarantined: false,
            unresolved_operations: 0,
        };
        let report = explain_eligibility(EligibilityInput {
            task: &tasks[0],
            visible_tasks: &tasks,
            config: &config,
            claim: ClaimLookup::Known(Some(held)),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            claim_scope_visibility: CLAIM_SCOPE_LOCAL.to_string(),
            authorization: AuthorizationVerdict::Allowed,
            requesting_principal: Some(local("bob")),
            now_unix: 100,
            current_revision: None,
            expose_holder: true,
        });
        assert!(report.is_ready, "baseline readiness holds: {report:?}");
        assert!(!report.eligible, "ready does not mean free: {report:?}");
        assert_eq!(report.claim_state, "held-by-other");
        assert!(report.suggestion_does_not_reserve);
        assert!(!report.delegation_supported);
    }

    #[test]
    fn hidden_dependencies_are_counted_never_named() {
        let config = config();
        let visible = vec![task("TASK-1", "To Do", &["TASK-9-secret", "TASK-2"])];
        let report = explain_eligibility(EligibilityInput {
            task: &visible[0],
            visible_tasks: &visible,
            config: &config,
            claim: ClaimLookup::Known(None),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            claim_scope_visibility: CLAIM_SCOPE_LOCAL.to_string(),
            authorization: AuthorizationVerdict::Allowed,
            requesting_principal: None,
            now_unix: 100,
            current_revision: None,
            expose_holder: true,
        });
        assert_eq!(report.hidden_or_missing_dependencies, 2);
        assert!(!report.is_ready && !report.eligible);
        let rendered = format!("{report:?}{}", render_eligibility_plain(&report));
        let _ = eligibility_json(&report);
        assert!(!rendered.contains("TASK-9-secret"), "{rendered}");
        assert!(!rendered.contains("TASK-2"), "{rendered}");
    }
}
