//! Federated queries over registered sources (HST-04 / HDB-32).
//!
//! The service projects work from every task source registered in the
//! verified account into one rebuildable, non-atomic view. Each item carries
//! its owning source identity and per-source revision; a failing, denied or
//! limited provider produces partial or unknown coverage instead of a false
//! absence. Mutations are routed to the single editable owner source and
//! revalidate its revision before touching any file or ref.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::git_write::{commit_files_hosted, stage_changed_paths};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput, MutationError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    build_status_view, check_owner_revision, decide_fetch, index_decision, project_navigation,
    AuthorityMode, BacklogSource, CoverageStatus, ExternalReference, FederationModelError,
    FetchDecision, FetchPage, GlobalWorkItemId, IndexDecision, NavigationEntry, ProviderFailure,
    ProviderStatus, RefCheck, RemoteEvent, SourceFreshness, SourceRevision, SyncCursorKey,
    SyncInvocation,
    SyncMode, SyncPolicy, SyncStatusView,
};
use hodei_boards_store::{OpStoreError, SyncStore};
use hodei_hrn::Hrn;

use crate::hosted::{HostedAuthorizer, HostedError, TrustedScope};
use crate::registry::{RegistryService, ScopeError};

/// Failure of a federation use case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FederationError {
    /// Resource absent, foreign or not visible to the principal.
    NotFound,
    /// Input does not satisfy the federation contract.
    InvalidInput(String),
    /// The owning source does not accept edits through Boards.
    NotEditable(String),
    /// The owner ref advanced past the revision the caller observed.
    RefConflict {
        /// Expected revision.
        expected: SourceRevision,
        /// Current owner revision.
        actual: SourceRevision,
        /// Conflicts are recoverable by refreshing and retrying.
        recoverable: bool,
    },
    /// The canonical file changed since the caller observed it.
    StaleFileRevision {
        /// Conflicts are recoverable by refreshing and retrying.
        recoverable: bool,
    },
    /// A source adapter reported a provider failure on a mutation path.
    Provider(ProviderFailure),
    /// Model validation failed.
    Model(FederationModelError),
    /// Trusted authorization scope failed.
    Hosted(HostedError),
    /// Registry or storage failure.
    Storage,
}

impl fmt::Display for FederationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("resource not found"),
            Self::InvalidInput(reason) => write!(f, "invalid request: {reason}"),
            Self::NotEditable(identity) => write!(f, "source is not editable: {identity}"),
            Self::RefConflict {
                expected, actual, ..
            } => write!(
                f,
                "owner ref advanced: expected {expected}, actual {actual}"
            ),
            Self::StaleFileRevision { .. } => {
                f.write_str("task file changed since it was observed")
            }
            Self::Provider(failure) => write!(f, "provider failure: {failure}"),
            Self::Model(error) => write!(f, "{error}"),
            Self::Hosted(error) => write!(f, "{error}"),
            Self::Storage => f.write_str("federation storage unavailable"),
        }
    }
}

impl std::error::Error for FederationError {}

impl From<ScopeError> for FederationError {
    fn from(error: ScopeError) -> Self {
        match error {
            ScopeError::NotFound => Self::NotFound,
            ScopeError::InvalidInput(reason) => Self::InvalidInput(reason),
            ScopeError::Conflict(identity) => Self::InvalidInput(format!("conflict: {identity}")),
            ScopeError::NotEditable(identity) => Self::NotEditable(identity),
            ScopeError::Storage(_) => Self::Storage,
        }
    }
}

impl From<HostedError> for FederationError {
    fn from(error: HostedError) -> Self {
        match error {
            HostedError::NotFound => Self::NotFound,
            HostedError::Storage => Self::Storage,
            other => Self::Hosted(other),
        }
    }
}

impl From<FederationModelError> for FederationError {
    fn from(error: FederationModelError) -> Self {
        Self::Model(error)
    }
}

/// Observable snapshot read from one source adapter.
#[derive(Debug, Clone)]
pub struct SourceSnapshot {
    /// Current revision or generation of the source.
    pub revision: SourceRevision,
    /// Optional content digest used to detect uncommitted external changes.
    pub content_digest: Option<String>,
    /// Tasks currently stored in the source.
    pub tasks: Vec<Task>,
    /// External references keyed by visible task id, carried through the
    /// owning product contract.
    pub external_references: BTreeMap<String, Vec<ExternalReference>>,
}

/// Conditional edit addressed to the single owning source.
#[derive(Debug, Clone)]
pub struct SourceMutationRequest {
    /// Visible task id inside the source.
    pub item_id: String,
    /// Replacement title, when requested.
    pub title: Option<String>,
    /// Replacement status, when requested.
    pub status: Option<String>,
    /// Revision the caller observed before requesting the edit.
    pub expected_revision: SourceRevision,
    /// Optional file digest the caller observed.
    pub expected_file_revision: Option<String>,
}

/// Result of applying a mutation in the owning source.
#[derive(Debug, Clone)]
pub struct SourceMutationResult {
    /// New revision of the owning source after the effect.
    pub revision: SourceRevision,
    /// New content digest of the edited task file, when available.
    pub file_revision: Option<String>,
    /// Confirmed commit or provider receipt, when available.
    pub commit: Option<String>,
}

/// Adapter port for one or more federated sources.
pub trait FederationSourceAdapter: Send + Sync {
    /// Reads one source with its current revision, or reports a typed failure.
    fn read_source(&self, source: &BacklogSource) -> Result<SourceSnapshot, ProviderFailure>;

    /// Applies a conditional edit to the owning source, revalidating the
    /// expected revision and file digest before overwriting anything.
    fn apply_edit(
        &self,
        source: &BacklogSource,
        request: &SourceMutationRequest,
    ) -> Result<SourceMutationResult, FederationError>;
}

/// Built-in adapter for local Git-backed Backlog projects.
///
/// The source location is bound to a project root at composition time. The
/// revision is the Git commit SHA resolved from the configured ref (HEAD by
/// default), and a content digest of task files detects uncommitted external
/// changes so the projection index is invalidated on any human edit.
#[derive(Debug, Default)]
pub struct LocalGitSourceAdapter {
    roots: Mutex<BTreeMap<String, PathBuf>>,
    refs: Mutex<BTreeMap<String, String>>,
}

impl LocalGitSourceAdapter {
    /// Builds an empty local Git source adapter.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds a source HRN to a project root directory.
    pub fn insert(&self, source_hrn: &Hrn, root: impl Into<PathBuf>) {
        self.roots
            .lock()
            .expect("adapter lock")
            .insert(source_hrn.canonical(), root.into());
    }

    /// Binds a source HRN to a project root and explicit Git ref.
    pub fn insert_with_ref(
        &self,
        source_hrn: &Hrn,
        root: impl Into<PathBuf>,
        git_ref: impl Into<String>,
    ) {
        let key = source_hrn.canonical();
        self.roots
            .lock()
            .expect("adapter lock")
            .insert(key.clone(), root.into());
        self.refs
            .lock()
            .expect("adapter lock")
            .insert(key, git_ref.into());
    }

    fn root(&self, source: &BacklogSource) -> Result<PathBuf, ProviderFailure> {
        self.roots
            .lock()
            .expect("adapter lock")
            .get(&source.hrn().canonical())
            .cloned()
            .ok_or(ProviderFailure::Unavailable)
    }

    fn git_ref(&self, source: &BacklogSource) -> String {
        self.refs
            .lock()
            .expect("adapter lock")
            .get(&source.hrn().canonical())
            .cloned()
            .unwrap_or_else(|| "HEAD".to_string())
    }

    fn current_revision(
        &self,
        source: &BacklogSource,
        root: &std::path::Path,
    ) -> Result<SourceRevision, ProviderFailure> {
        let git_ref = self.git_ref(source);
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "--verify", &git_ref])
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .map_err(|_| ProviderFailure::Unavailable)?;
        if !output.status.success() {
            return Err(ProviderFailure::Unavailable);
        }
        let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
        SourceRevision::git_sha(sha, git_ref).map_err(|_| ProviderFailure::Unavailable)
    }
}

fn task_prefix(project: &ProjectContext) -> String {
    project
        .config
        .task_prefix
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "task".to_string())
}

/// Task store directories of one source, in the same list the
/// hosted corpus loader passes to the shared HST-05 criterion.
fn task_store_dirs(project: &ProjectContext) -> Vec<PathBuf> {
    vec![
        project.tasks_dir(),
        project.archived_tasks_dir(),
        project.backlog_path.join("completed"),
        project.drafts_dir(),
        project.archived_drafts_dir(),
    ]
}

/// Whether a task file stays confined to its source root under
/// the canonical [`crate::hosted_isolation::file_confined_to_root`]
/// criterion: final component not a symlink, canonical file and
/// containing directory inside the canonical root, and canonical
/// file under a canonical task store directory.
fn task_file_confined_to_source(project: &ProjectContext, path: &Path) -> bool {
    crate::hosted_isolation::file_confined_to_root(&project.root, path, &task_store_dirs(project))
}

fn load_source_tasks(project: &ProjectContext) -> Result<Vec<Task>, ProviderFailure> {
    let mut tasks = task::load_tasks(project).map_err(|_| ProviderFailure::Unavailable)?;
    tasks.extend(task::load_archived_tasks(project).map_err(|_| ProviderFailure::Unavailable)?);
    // HST-05 confinement at this seam, mirroring the retain in
    // `FilesystemCorpusLoader::load_corpus`: only confined task
    // files enter the snapshot, so titles, content digests and
    // the derived index never see a record reached through a
    // symlinked tasks directory or subdir escaping the root, or a
    // symlinked task file. Unconfined records are absent, while
    // confined items of the same source stay served.
    let task_dirs = task_store_dirs(project);
    tasks.retain(|task| {
        task.file_path.as_ref().is_none_or(|path| {
            crate::hosted_isolation::file_confined_to_root(&project.root, path, &task_dirs)
        })
    });
    Ok(tasks)
}

fn content_digest(tasks: &[Task]) -> String {
    let mut entries: Vec<(String, Vec<u8>)> = tasks
        .iter()
        .filter_map(|task| {
            let path = task.file_path.as_ref()?;
            let bytes = std::fs::read(path).ok()?;
            Some((task.id.clone(), bytes))
        })
        .collect();
    entries.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    let mut material = Vec::new();
    for (id, bytes) in entries {
        material.extend_from_slice(id.as_bytes());
        material.push(0);
        material.extend_from_slice(&bytes);
        material.push(0);
    }
    sha256_hex(&material)
}

fn file_digest(path: &std::path::Path) -> Result<String, FederationError> {
    let bytes = std::fs::read(path).map_err(|_| FederationError::Storage)?;
    Ok(sha256_hex(&bytes))
}

impl FederationSourceAdapter for LocalGitSourceAdapter {
    fn read_source(&self, source: &BacklogSource) -> Result<SourceSnapshot, ProviderFailure> {
        let root = self.root(source)?;
        let revision = self.current_revision(source, &root)?;
        let project = ProjectContext::open(&root).map_err(|_| ProviderFailure::Unavailable)?;
        let tasks = load_source_tasks(&project)?;
        let digest = Some(content_digest(&tasks));
        Ok(SourceSnapshot {
            revision,
            content_digest: digest,
            tasks,
            external_references: BTreeMap::new(),
        })
    }

    fn apply_edit(
        &self,
        source: &BacklogSource,
        request: &SourceMutationRequest,
    ) -> Result<SourceMutationResult, FederationError> {
        if !source.is_editable() || source.authority_mode() != AuthorityMode::Owner {
            return Err(FederationError::NotEditable(source.source_id().to_string()));
        }
        if request.title.is_none() && request.status.is_none() {
            return Err(FederationError::InvalidInput(
                "edit requires a title or status change".to_string(),
            ));
        }
        let root = self.root(source).map_err(FederationError::Provider)?;
        let actual = self
            .current_revision(source, &root)
            .map_err(FederationError::Provider)?;
        match check_owner_revision(&request.expected_revision, &actual) {
            RefCheck::Proceed => {}
            RefCheck::Conflict { expected, actual } => {
                return Err(FederationError::RefConflict {
                    expected,
                    actual,
                    recoverable: true,
                });
            }
        }
        let project = ProjectContext::open(&root).map_err(|_| FederationError::Storage)?;
        let prefix = task_prefix(&project);
        let tasks = load_source_tasks(&project).map_err(FederationError::Provider)?;
        let task = tasks
            .iter()
            .find(|task| task::task_ids_equal(&task.id, &request.item_id, &prefix))
            .ok_or(FederationError::NotFound)?;
        let path = task.file_path.clone().ok_or(FederationError::Storage)?;
        // Write seam: refuse before reading the file digest or
        // delegating to `edit_task` when the final task path is
        // not confined to the source root (symlinked task file or
        // symlinked parent directory escaping the root). The
        // filtered load above already excludes such records; this
        // recheck keeps the write guard explicit at the seam.
        // `NotFound` matches the absent-item contract and leaks
        // no server path, so neither side is touched.
        if !task_file_confined_to_source(&project, &path) {
            return Err(FederationError::NotFound);
        }
        let current_file = file_digest(&path)?;
        if let Some(expected) = &request.expected_file_revision {
            if expected != &current_file {
                return Err(FederationError::StaleFileRevision { recoverable: true });
            }
        }
        let input = EditTaskInput {
            title: request.title.clone(),
            status: request.status.clone(),
            expected_revision: Some(current_file),
            ..EditTaskInput::default()
        };
        let mutated = match edit_task(&project, &task.id, input) {
            Ok(mutated) => mutated,
            Err(MutationError::TaskChanged { .. }) => {
                return Err(FederationError::StaleFileRevision { recoverable: true });
            }
            Err(MutationError::NotFound { .. }) | Err(MutationError::InvalidId { .. }) => {
                return Err(FederationError::NotFound);
            }
            Err(MutationError::Validation(message)) => {
                return Err(FederationError::InvalidInput(message));
            }
            Err(_) => return Err(FederationError::Storage),
        };
        let edited_path = mutated.file_path.clone();
        let mut touched = vec![path.clone()];
        if edited_path != path {
            touched.push(edited_path.clone());
        }
        stage_changed_paths(&project, &touched).map_err(|_| FederationError::Storage)?;
        commit_files_hosted(
            &project,
            &format!("feat(federation): edit {}", task.id),
            &touched,
        )
        .map_err(|_| FederationError::Storage)?;
        let new_file = file_digest(&edited_path)?;
        drop(mutated);
        let revision = self
            .current_revision(source, &root)
            .map_err(FederationError::Provider)?;
        Ok(SourceMutationResult {
            commit: Some(revision.value().to_string()),
            revision,
            file_revision: Some(new_file),
        })
    }
}

/// Item projected from one source into a federated query.
#[derive(Debug, Clone)]
pub struct FederatedItem {
    /// Global identity qualified by the owning source HRN.
    pub global_id: GlobalWorkItemId,
    /// Owning source HRN.
    pub source_hrn: Hrn,
    /// Owning stable source id.
    pub source_id: String,
    /// Visible id inside the owning source.
    pub visible_id: String,
    /// Title as stored in the canonical source.
    pub title: String,
    /// Status as stored in the canonical source.
    pub status: String,
    /// Revision observed for the owning source when the item was indexed.
    pub revision: SourceRevision,
    /// Observation timestamp used for freshness.
    pub observed_at_unix: i64,
    /// Digest of the canonical task file observed when the item was indexed.
    /// Callers pass it back as expectedFileRevision to detect uncommitted
    /// human edits before requesting an effect.
    pub file_revision: Option<String>,
    /// External references carried through their owner contract.
    pub external_references: Vec<ExternalReference>,
}

/// Per-provider report in a federated response.
#[derive(Debug, Clone)]
pub struct FederatedProvider {
    /// Stable source id, redacted when the source itself is not readable.
    pub source_id: Option<String>,
    /// Owning source HRN, redacted together with the source id.
    pub source_hrn: Option<Hrn>,
    /// Provider read status.
    pub status: ProviderStatus,
    /// Current or last known revision, when known.
    pub revision: Option<SourceRevision>,
    /// Freshness of the observation backing this provider entry.
    pub freshness: Option<SourceFreshness>,
    /// Whether the cached index entry was reused or rebuilt.
    pub index_state: IndexState,
    /// Anonymous count of items withheld inside an otherwise readable source.
    pub withheld_items: usize,
}

/// Whether the service rebuilt or reused a cached index entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexState {
    /// Index was rebuilt from a fresh source observation.
    Rebuilt,
    /// Cached index entry matched the observed revision and digest.
    Cached,
    /// No projection was produced because the provider failed or was denied.
    Unavailable,
}

impl IndexState {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rebuilt => "rebuilt",
            Self::Cached => "cached",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Federated account projection returned by a query.
#[derive(Debug, Clone)]
pub struct FederatedQueryResult {
    /// Verified account the projection belongs to.
    pub account: String,
    /// Selection anchor project, when the query was project-scoped.
    pub project_hrn: Option<Hrn>,
    /// Always false: the projection composes per-source observations, not an
    /// atomic cross-repository snapshot.
    pub atomic_snapshot: bool,
    /// Aggregate coverage status.
    pub coverage_status: CoverageStatus,
    /// Number of authorized providers that failed.
    pub failed_sources: usize,
    /// Anonymous count of registered sources the principal cannot read.
    pub withheld_sources: usize,
    /// Per-provider reports in deterministic source order.
    pub providers: Vec<FederatedProvider>,
    /// Projected items in deterministic global-id order.
    pub items: Vec<FederatedItem>,
    /// Navigation entries when the query is project-scoped.
    pub navigation: Vec<NavigationEntry>,
}

/// Result of routing an edit to its single owner.
#[derive(Debug, Clone)]
pub struct FederatedMutation {
    /// Global identity of the edited item.
    pub global_id: GlobalWorkItemId,
    /// Owning source HRN.
    pub source_hrn: Hrn,
    /// Owning stable source id.
    pub source_id: String,
    /// New owner revision.
    pub revision: SourceRevision,
    /// New file digest, when available.
    pub file_revision: Option<String>,
    /// Confirmed commit or receipt, when available.
    pub commit: Option<String>,
}

/// Input of a federated edit request.
#[derive(Debug, Clone)]
pub struct FederatedEditRequest {
    /// Owner source HRN.
    pub source_hrn: Hrn,
    /// Visible item id inside the owner source.
    pub item_id: String,
    /// Replacement title, when requested.
    pub title: Option<String>,
    /// Replacement status, when requested.
    pub status: Option<String>,
    /// Revision observed by the caller.
    pub expected_revision: SourceRevision,
    /// Optional file digest observed by the caller.
    pub expected_file_revision: Option<String>,
}

#[derive(Debug, Clone)]
struct IndexedSource {
    revision: SourceRevision,
    content_digest: Option<String>,
    observed_at_unix: i64,
    items: Vec<FederatedItem>,
    withheld_items: usize,
}

/// Current wall-clock time in Unix seconds.
#[must_use]
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Federated query and mutation service over the registry and adapters.
pub struct FederationService {
    authorizer: Arc<HostedAuthorizer>,
    registry: Arc<RegistryService>,
    adapter: Arc<dyn FederationSourceAdapter>,
    index: RwLock<BTreeMap<String, BTreeMap<String, IndexedSource>>>,
}

impl FederationService {
    /// Builds the service over the shared evaluator, registry and adapter.
    #[must_use]
    pub fn new(
        authorizer: Arc<HostedAuthorizer>,
        registry: Arc<RegistryService>,
        adapter: Arc<dyn FederationSourceAdapter>,
    ) -> Self {
        Self {
            authorizer,
            registry,
            adapter,
            index: RwLock::new(BTreeMap::new()),
        }
    }

    /// Shared evaluator handle.
    #[must_use]
    pub fn authorizer(&self) -> Arc<HostedAuthorizer> {
        Arc::clone(&self.authorizer)
    }

    /// Clears the derived index of the verified account.
    ///
    /// This only drops derived state; canonical sources, registry records and
    /// durable records are never touched.
    pub fn clear_index(&self, context: &VerifiedContext) {
        self.index
            .write()
            .expect("index lock")
            .remove(context.account().as_str());
    }

    /// Removes one source entry from the derived index.
    fn invalidate_source(&self, account: &str, source_key: &str) {
        let mut guard = self.index.write().expect("index lock");
        if let Some(entries) = guard.get_mut(account) {
            entries.remove(source_key);
        }
    }

    fn scope_for_source(
        &self,
        context: &VerifiedContext,
        source: &BacklogSource,
    ) -> Result<TrustedScope, FederationError> {
        let project_hrn = self
            .registry
            .find_project_hrn_for_source(context, source.source_id())
            .map_err(FederationError::from)?;
        TrustedScope::new(
            context.account().as_str(),
            project_hrn,
            source.hrn().clone(),
        )
        .map_err(FederationError::from)
    }

    /// Queries the federated projection for the verified account.
    pub fn query(
        &self,
        context: &VerifiedContext,
        project_hrn: Option<&Hrn>,
        now_unix: i64,
    ) -> Result<FederatedQueryResult, FederationError> {
        let account = context.account().as_str().to_string();
        let mut navigation = Vec::new();
        if let Some(project_hrn) = project_hrn {
            let selection = self.registry.select_project(context, project_hrn)?;
            let scope = TrustedScope::from_selection(&selection);
            if !self.authorizer.can_read_project(context, &scope) {
                return Err(FederationError::NotFound);
            }
            navigation =
                project_navigation(selection.project(), selection.source(), selection.views())?;
        }

        let sources = self.registry.list_sources(context)?;
        let mut providers = Vec::with_capacity(sources.len());
        let mut items = Vec::new();
        let mut failed_sources = 0usize;
        let mut withheld_sources = 0usize;
        let mut withheld_items_total = 0usize;
        let mut unreadable_sources = 0usize;

        for source in &sources {
            let scope = self.scope_for_source(context, source)?;
            if !self.authorizer.can_read_source(context, &scope) {
                withheld_sources += 1;
                unreadable_sources += 1;
                providers.push(FederatedProvider {
                    source_id: None,
                    source_hrn: None,
                    status: ProviderStatus::PermissionDenied,
                    revision: None,
                    freshness: None,
                    index_state: IndexState::Unavailable,
                    withheld_items: 0,
                });
                continue;
            }
            let source_key = source.hrn().canonical();
            let cached = self
                .index
                .read()
                .expect("index lock")
                .get(&account)
                .and_then(|entries| entries.get(&source_key))
                .cloned();
            match self.adapter.read_source(source) {
                Err(failure) => {
                    failed_sources += 1;
                    unreadable_sources += 1;
                    providers.push(FederatedProvider {
                        source_id: Some(source.source_id().to_string()),
                        source_hrn: Some(source.hrn().clone()),
                        status: ProviderStatus::from_failure(failure),
                        revision: cached.as_ref().map(|entry| entry.revision.clone()),
                        freshness: cached
                            .as_ref()
                            .map(|entry| SourceFreshness::new(entry.observed_at_unix)),
                        index_state: IndexState::Unavailable,
                        withheld_items: 0,
                    });
                }
                Ok(snapshot) => {
                    let decision = index_decision(
                        cached
                            .as_ref()
                            .map(|entry| (&entry.revision, entry.content_digest.as_deref())),
                        &snapshot.revision,
                        snapshot.content_digest.as_deref(),
                    );
                    let (entry, index_state) = match (decision, cached) {
                        (IndexDecision::Fresh, Some(entry)) => (entry, IndexState::Cached),
                        _ => {
                            let mut visible_items = Vec::new();
                            let mut withheld_items = 0usize;
                            for task in &snapshot.tasks {
                                if !self.authorizer.can_read_task(context, &scope, &task.id) {
                                    withheld_items += 1;
                                    continue;
                                }
                                let global_id =
                                    GlobalWorkItemId::new(source.hrn().clone(), task.id.clone())?;
                                let external_references = snapshot
                                    .external_references
                                    .get(&task.id)
                                    .cloned()
                                    .unwrap_or_default();
                                let file_revision = task
                                    .file_path
                                    .as_ref()
                                    .and_then(|path| std::fs::read(path).ok())
                                    .map(|bytes| sha256_hex(&bytes));
                                visible_items.push(FederatedItem {
                                    global_id,
                                    source_hrn: source.hrn().clone(),
                                    source_id: source.source_id().to_string(),
                                    visible_id: task.id.clone(),
                                    title: task.title.clone(),
                                    status: task.status.clone(),
                                    revision: snapshot.revision.clone(),
                                    observed_at_unix: now_unix,
                                    file_revision,
                                    external_references,
                                });
                            }
                            let entry = IndexedSource {
                                revision: snapshot.revision.clone(),
                                content_digest: snapshot.content_digest.clone(),
                                observed_at_unix: now_unix,
                                items: visible_items,
                                withheld_items,
                            };
                            self.index
                                .write()
                                .expect("index lock")
                                .entry(account.clone())
                                .or_default()
                                .insert(source_key.clone(), entry.clone());
                            (entry, IndexState::Rebuilt)
                        }
                    };
                    withheld_items_total += entry.withheld_items;
                    items.extend(entry.items.iter().cloned());
                    providers.push(FederatedProvider {
                        source_id: Some(source.source_id().to_string()),
                        source_hrn: Some(source.hrn().clone()),
                        status: ProviderStatus::Ok,
                        revision: Some(entry.revision.clone()),
                        freshness: Some(SourceFreshness::new(entry.observed_at_unix)),
                        index_state,
                        withheld_items: entry.withheld_items,
                    });
                }
            }
        }

        items.sort_by_key(|item| item.global_id.canonical());
        let coverage_status =
            if unreadable_sources > 0 && providers.iter().all(|p| !p.status.is_ok()) {
                CoverageStatus::Unknown
            } else if failed_sources > 0 || withheld_sources > 0 || withheld_items_total > 0 {
                CoverageStatus::Partial
            } else {
                CoverageStatus::Complete
            };
        Ok(FederatedQueryResult {
            account,
            project_hrn: project_hrn.cloned(),
            atomic_snapshot: false,
            coverage_status,
            failed_sources,
            withheld_sources,
            providers,
            items,
            navigation,
        })
    }

    /// Clears the derived index and rebuilds it from canonical sources.
    pub fn rebuild_index(
        &self,
        context: &VerifiedContext,
        project_hrn: Option<&Hrn>,
        now_unix: i64,
    ) -> Result<FederatedQueryResult, FederationError> {
        self.clear_index(context);
        self.query(context, project_hrn, now_unix)
    }

    /// Routes an edit to its single editable owner source.
    pub fn edit_item(
        &self,
        context: &VerifiedContext,
        request: FederatedEditRequest,
    ) -> Result<FederatedMutation, FederationError> {
        let source = self
            .registry
            .select_source_hrn(context, &request.source_hrn)?;
        let scope = self.scope_for_source(context, &source)?;
        if !self.authorizer.can_write_source(context, &scope)
            || !self
                .authorizer
                .can_write_task(context, &scope, &request.item_id)
        {
            return Err(FederationError::NotFound);
        }
        if !source.is_editable() || source.authority_mode() != AuthorityMode::Owner {
            return Err(FederationError::NotEditable(source.source_id().to_string()));
        }
        let global_id = GlobalWorkItemId::new(source.hrn().clone(), request.item_id.clone())?;
        let mutation_request = SourceMutationRequest {
            item_id: request.item_id,
            title: request.title,
            status: request.status,
            expected_revision: request.expected_revision,
            expected_file_revision: request.expected_file_revision,
        };
        let result = self.adapter.apply_edit(&source, &mutation_request)?;
        self.invalidate_source(context.account().as_str(), &source.hrn().canonical());
        Ok(FederatedMutation {
            global_id,
            source_hrn: source.hrn().clone(),
            source_id: source.source_id().to_string(),
            revision: result.revision,
            file_revision: result.file_revision,
            commit: result.commit,
        })
    }

    /// Serializes a query result to the wire JSON shape.
    pub fn query_json(
        &self,
        context: &VerifiedContext,
        project_hrn: Option<&Hrn>,
        now_unix: i64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(query_result_json(
            &self.query(context, project_hrn, now_unix)?,
            now_unix,
        ))
    }

    /// Rebuilds the index and serializes the resulting wire JSON.
    pub fn rebuild_json(
        &self,
        context: &VerifiedContext,
        project_hrn: Option<&Hrn>,
        now_unix: i64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(query_result_json(
            &self.rebuild_index(context, project_hrn, now_unix)?,
            now_unix,
        ))
    }

    /// Routes an edit and serializes the result.
    pub fn edit_json(
        &self,
        context: &VerifiedContext,
        request: FederatedEditRequest,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(mutation_json(&self.edit_item(context, request)?))
    }
}

/// Adapter port for incremental fetch (HDB-73 / DIST-SYN1).
///
/// Implementations download one sequenced page after
/// `after_sequence` without integrating anything: no source file, ref
/// or projection is modified by a fetch. Deterministic fakes at this
/// edge are the SYN1 test seam; production transports implement the
/// same page contract afterwards.
pub trait FetchSourceAdapter: Send + Sync {
    /// Downloads the page after `after_sequence`, or reports a typed
    /// provider failure (the local cursor then stays unmoved).
    fn fetch_events(
        &self,
        source: &BacklogSource,
        ref_name: &str,
        after_sequence: u64,
    ) -> Result<FetchPage, ProviderFailure>;
}

/// Outcome of one fetch or authorized rebuild.
#[derive(Debug, Clone)]
pub struct FetchReport {
    /// Owning source HRN.
    pub source_hrn: Hrn,
    /// Ref that was fetched.
    pub ref_name: String,
    /// Whether the remote had nothing fresh at the cursor.
    pub already_up_to_date: bool,
    /// Events newly persisted into the staged replica.
    pub applied: usize,
    /// Persisted events that remove their item (tombstones).
    pub tombstones_applied: usize,
    /// Page events skipped because the cursor already covered them.
    pub duplicates_skipped: usize,
    /// Cursor sequence before the call.
    pub cursor_before: u64,
    /// Cursor sequence after persisting (unchanged on failure/gap).
    pub cursor_after: u64,
    /// Remote revision observed with the page, when known.
    pub revision: Option<SourceRevision>,
    /// Coverage of the observation behind this report.
    pub coverage: CoverageStatus,
    /// Whether an authorized rebuild is required before resuming.
    pub needs_rebuild: bool,
}

/// Outcome of a mode-gated sync advance (HDB-77 / DIST-SYN5).
///
/// `network_opened` is the evidence that offline and unordered
/// manual runs never touched the adapter; `dry_run` previews call
/// the adapter but persist nothing (no staged rows, no cursor).
/// `staged` is the already-persisted replica the caller feeds to
/// the SYN3 merge orchestration, loaded without integrating it.
#[derive(Debug, Clone)]
pub struct SyncFetchAdvance {
    /// Mode of the run that produced this advance.
    pub mode: SyncMode,
    /// Whether the fetch adapter was called at all.
    pub network_opened: bool,
    /// Whether this advance only previewed a download.
    pub dry_run: bool,
    /// Whether the outcome is provisional (offline or unordered).
    pub provisional: bool,
    /// Why no download happened, when applicable.
    pub skipped_reason: Option<&'static str>,
    /// Fetch report, when a download was attempted. In a dry run
    /// its counts describe what would be persisted and its cursor
    /// never moved.
    pub report: Option<FetchReport>,
    /// Staged events persisted before this call (the replica the
    /// merge orchestration consumes).
    pub staged: Vec<RemoteEvent>,
}

fn sync_store_error(error: OpStoreError) -> FederationError {
    match error {
        OpStoreError::PayloadMismatch { key } => {
            FederationError::InvalidInput(format!("sync conflict: {key}"))
        }
        OpStoreError::InvalidInput(field) => {
            FederationError::InvalidInput(format!("sync store rejected {field}"))
        }
        _ => FederationError::Storage,
    }
}

/// Fetch/status service over the registry, authorizer and sync store.
///
/// Fetch only stages downloaded events and advances the cursor after
/// persisting them; it never integrates, never touches the federated
/// query index and never moves any source HEAD, so a background fetch
/// cannot invalidate the revision an earlier edit observed. Status is
/// computed from persisted facts only and works with no network.
pub struct SyncService {
    authorizer: Arc<HostedAuthorizer>,
    registry: Arc<RegistryService>,
    adapter: Arc<dyn FetchSourceAdapter>,
    store: Arc<dyn SyncStore>,
}

impl SyncService {
    /// Builds the service over the shared evaluator, registry, fetch
    /// adapter and durable sync store.
    #[must_use]
    pub fn new(
        authorizer: Arc<HostedAuthorizer>,
        registry: Arc<RegistryService>,
        adapter: Arc<dyn FetchSourceAdapter>,
        store: Arc<dyn SyncStore>,
    ) -> Self {
        Self {
            authorizer,
            registry,
            adapter,
            store,
        }
    }

    fn scope_for_source(
        &self,
        context: &VerifiedContext,
        source: &BacklogSource,
    ) -> Result<TrustedScope, FederationError> {
        let project_hrn = self
            .registry
            .find_project_hrn_for_source(context, source.source_id())
            .map_err(FederationError::from)?;
        TrustedScope::new(
            context.account().as_str(),
            project_hrn,
            source.hrn().clone(),
        )
        .map_err(FederationError::from)
    }

    /// Resolves source, scope and cursor key; on permission loss the
    /// staged views are purged before the redacted `NotFound` returns.
    async fn authorized(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
    ) -> Result<(BacklogSource, SyncCursorKey), FederationError> {
        let source = self.registry.select_source_hrn(context, source_hrn)?;
        let scope = self.scope_for_source(context, &source)?;
        let key = SyncCursorKey::new(context.account().as_str(), source.hrn().clone(), ref_name)?;
        if !self.authorizer.can_read_source(context, &scope) {
            self.store
                .purge_source(key.account(), key.source_key().as_str())
                .await
                .map_err(sync_store_error)?;
            return Err(FederationError::NotFound);
        }
        Ok((source, key))
    }

    /// Downloads novelties after the persisted cursor into the staged
    /// replica without integrating them or moving any HEAD.
    pub async fn fetch(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<FetchReport, FederationError> {
        let (source, key) = self.authorized(context, source_hrn, ref_name).await?;
        let cursor = self
            .store
            .load_cursor(&key)
            .await
            .map_err(sync_store_error)?;
        let cursor_before = cursor.as_ref().map_or(0, |cursor| cursor.sequence());
        let page = self
            .adapter
            .fetch_events(&source, ref_name, cursor_before)
            .map_err(FederationError::Provider)?;
        match decide_fetch(cursor.as_ref(), &page)? {
            FetchDecision::UpToDate {
                duplicates_skipped, ..
            } => {
                // An up-to-date page carries no fresh events, so it
                // cannot fill a previously observed gap: the rebuild
                // flag is preserved until a rebuild actually clears it.
                let preserve_rebuild = cursor.as_ref().is_some_and(|c| c.needs_rebuild());
                let recorded = self
                    .store
                    .record_observation(
                        &key,
                        page.revision(),
                        page.content_digest(),
                        now_unix,
                        page.complete(),
                        preserve_rebuild,
                    )
                    .await
                    .map_err(sync_store_error)?;
                Ok(self.report(
                    &key,
                    true,
                    0,
                    0,
                    duplicates_skipped,
                    cursor_before,
                    recorded.sequence(),
                    Some(page.revision().clone()),
                    if page.complete() && !recorded.needs_rebuild() {
                        CoverageStatus::Complete
                    } else {
                        CoverageStatus::Partial
                    },
                    recorded.needs_rebuild(),
                ))
            }
            FetchDecision::Apply {
                events,
                duplicates_skipped,
            } => {
                let tombstones_applied = events
                    .iter()
                    .filter(|event| event.kind().is_tombstone())
                    .count();
                let applied = events.len();
                let outcome = self
                    .store
                    .persist_fetch(
                        &key,
                        &events,
                        page.revision(),
                        page.content_digest(),
                        now_unix,
                        page.complete(),
                        false,
                    )
                    .await
                    .map_err(sync_store_error)?;
                Ok(self.report(
                    &key,
                    false,
                    applied,
                    tombstones_applied,
                    duplicates_skipped + outcome.duplicates,
                    cursor_before,
                    outcome.cursor.sequence(),
                    Some(page.revision().clone()),
                    if page.complete() {
                        CoverageStatus::Complete
                    } else {
                        CoverageStatus::Partial
                    },
                    false,
                ))
            }
            FetchDecision::Gap {
                prefix,
                duplicates_skipped,
                ..
            } => {
                let tombstones_applied = prefix
                    .iter()
                    .filter(|event| event.kind().is_tombstone())
                    .count();
                let applied = prefix.len();
                let cursor_after = if prefix.is_empty() {
                    self.store
                        .record_observation(
                            &key,
                            page.revision(),
                            page.content_digest(),
                            now_unix,
                            page.complete(),
                            true,
                        )
                        .await
                        .map_err(sync_store_error)?
                        .sequence()
                } else {
                    self.store
                        .persist_fetch(
                            &key,
                            &prefix,
                            page.revision(),
                            page.content_digest(),
                            now_unix,
                            page.complete(),
                            true,
                        )
                        .await
                        .map_err(sync_store_error)?
                        .cursor
                        .sequence()
                };
                Ok(self.report(
                    &key,
                    false,
                    applied,
                    tombstones_applied,
                    duplicates_skipped,
                    cursor_before,
                    cursor_after,
                    Some(page.revision().clone()),
                    CoverageStatus::Partial,
                    true,
                ))
            }
        }
    }

    /// Authorized rebuild of the staged replica from a full remote
    /// snapshot (after a cursor gap or a stale observation). Replaces
    /// only staged rows; local work and every HEAD stay untouched.
    /// Refused (with purge) when the principal can no longer read.
    pub async fn rebuild(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<FetchReport, FederationError> {
        let (source, key) = self.authorized(context, source_hrn, ref_name).await?;
        let cursor_before = self
            .store
            .load_cursor(&key)
            .await
            .map_err(sync_store_error)?
            .map_or(0, |cursor| cursor.sequence());
        let page = self
            .adapter
            .fetch_events(&source, ref_name, 0)
            .map_err(FederationError::Provider)?;
        page.validate()?;
        let tombstones_applied = page
            .events()
            .iter()
            .filter(|event| event.kind().is_tombstone())
            .count();
        let applied = page.events().len();
        let cursor = self
            .store
            .rebuild_staged(
                &key,
                page.events(),
                page.revision(),
                page.content_digest(),
                now_unix,
                page.complete(),
            )
            .await
            .map_err(sync_store_error)?;
        Ok(self.report(
            &key,
            false,
            applied,
            tombstones_applied,
            0,
            cursor_before,
            cursor.sequence(),
            Some(page.revision().clone()),
            if page.complete() && !cursor.needs_rebuild() {
                CoverageStatus::Complete
            } else {
                CoverageStatus::Partial
            },
            // The persisted cursor is authoritative for the report.
            cursor.needs_rebuild(),
        ))
    }

    /// Mode-gated download advance (HDB-77 / DIST-SYN5).
    ///
    /// The mode and trigger come from `policy`; the source policy
    /// is always re-derived from the registered source, never
    /// trusted from the caller. Offline runs and manual runs
    /// without an explicit order never call the adapter and
    /// return the already-staged replica as provisional.
    /// Dry runs may call the adapter to preview the page but
    /// persist nothing: no staged rows, no cursor movement.
    /// Every other run delegates to [`SyncService::fetch`], which
    /// only stages events and never integrates or moves a HEAD.
    /// Permission loss purges the staged replica first, exactly
    /// as in `fetch` and `status`.
    pub async fn sync_fetch(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
        policy: &SyncPolicy,
    ) -> Result<SyncFetchAdvance, FederationError> {
        let (source, key) = self.authorized(context, source_hrn, ref_name).await?;
        let mode = policy.mode();
        let dry_run = policy.dry_run();
        let skipped_reason = if matches!(mode, SyncMode::Offline) {
            Some("offline")
        } else if matches!(mode, SyncMode::Manual)
            && matches!(policy.invocation(), SyncInvocation::BackgroundEvent)
        {
            Some("manual-requires-explicit-order")
        } else if !source.capabilities().can_read() {
            Some("source-not-readable")
        } else {
            None
        };
        if let Some(reason) = skipped_reason {
            let staged = self
                .store
                .staged_events(&key)
                .await
                .map_err(sync_store_error)?;
            return Ok(SyncFetchAdvance {
                mode,
                network_opened: false,
                dry_run,
                provisional: true,
                skipped_reason: Some(reason),
                report: None,
                staged,
            });
        }
        if dry_run {
            let cursor = self
                .store
                .load_cursor(&key)
                .await
                .map_err(sync_store_error)?;
            let cursor_before = cursor.as_ref().map_or(0, |cursor| cursor.sequence());
            let page = self
                .adapter
                .fetch_events(&source, ref_name, cursor_before)
                .map_err(FederationError::Provider)?;
            let (already_up_to_date, applied, tombstones, duplicates, needs_rebuild) =
                match decide_fetch(cursor.as_ref(), &page)? {
                    FetchDecision::UpToDate {
                        duplicates_skipped, ..
                    } => (
                        true,
                        0,
                        0,
                        duplicates_skipped,
                        cursor.as_ref().is_some_and(|c| c.needs_rebuild()),
                    ),
                    FetchDecision::Apply {
                        events,
                        duplicates_skipped,
                    } => {
                        let tombstones = events
                            .iter()
                            .filter(|event| event.kind().is_tombstone())
                            .count();
                        (false, events.len(), tombstones, duplicates_skipped, false)
                    }
                    FetchDecision::Gap {
                        prefix,
                        duplicates_skipped,
                        ..
                    } => {
                        let tombstones = prefix
                            .iter()
                            .filter(|event| event.kind().is_tombstone())
                            .count();
                        (false, prefix.len(), tombstones, duplicates_skipped, true)
                    }
                };
            let staged = self
                .store
                .staged_events(&key)
                .await
                .map_err(sync_store_error)?;
            return Ok(SyncFetchAdvance {
                mode,
                network_opened: true,
                dry_run: true,
                provisional: false,
                skipped_reason: None,
                report: Some(self.report(
                    &key,
                    already_up_to_date,
                    applied,
                    tombstones,
                    duplicates,
                    cursor_before,
                    cursor_before,
                    Some(page.revision().clone()),
                    if needs_rebuild || !page.complete() {
                        CoverageStatus::Partial
                    } else {
                        CoverageStatus::Complete
                    },
                    needs_rebuild,
                )),
                staged,
            });
        }
        let report = self.fetch(context, source_hrn, ref_name, now_unix).await?;
        let staged = self
            .store
            .staged_events(&key)
            .await
            .map_err(sync_store_error)?;
        Ok(SyncFetchAdvance {
            mode,
            network_opened: true,
            dry_run: false,
            provisional: false,
            skipped_reason: None,
            report: Some(report),
            staged,
        })
    }

    /// Serializes a mode-gated sync advance to the wire JSON shape.
    pub async fn sync_fetch_json(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
        policy: &SyncPolicy,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(sync_fetch_advance_json(
            &self
                .sync_fetch(context, source_hrn, ref_name, now_unix, policy)
                .await?,
        ))
    }

    /// Offline status from persisted facts only: local base label and
    /// pending-local count are caller-supplied local facts (for
    /// example the journal head and unresolved count); no adapter is
    /// called, so this works with no network. Permission loss purges
    /// staged views and reports `PermissionDenied` with no remote data.
    #[allow(clippy::too_many_arguments)]
    pub async fn status(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        base_label: Option<String>,
        pending_local: usize,
        now_unix: i64,
        max_age_seconds: u64,
    ) -> Result<SyncStatusView, FederationError> {
        let key = SyncCursorKey::new(context.account().as_str(), source_hrn.clone(), ref_name)?;
        let source = match self.registry.select_source_hrn(context, source_hrn) {
            Ok(source) => source,
            Err(_) => {
                // A failed purge must surface instead of reporting a
                // denied view while the staged rows still exist.
                self.store
                    .purge_source(key.account(), key.source_key().as_str())
                    .await
                    .map_err(sync_store_error)?;
                return Ok(build_status_view(
                    key,
                    None,
                    0,
                    0,
                    base_label,
                    pending_local,
                    false,
                    now_unix,
                    max_age_seconds,
                ));
            }
        };
        let scope = self.scope_for_source(context, &source)?;
        if !self.authorizer.can_read_source(context, &scope) {
            self.store
                .purge_source(key.account(), key.source_key().as_str())
                .await
                .map_err(sync_store_error)?;
            return Ok(build_status_view(
                key,
                None,
                0,
                0,
                base_label,
                pending_local,
                false,
                now_unix,
                max_age_seconds,
            ));
        }
        let cursor = self
            .store
            .load_cursor(&key)
            .await
            .map_err(sync_store_error)?;
        let (staged_upserts, staged_tombstones) = match &cursor {
            Some(_) => self
                .store
                .staged_counts(&key)
                .await
                .map_err(sync_store_error)?,
            None => (0, 0),
        };
        Ok(build_status_view(
            key,
            cursor.as_ref(),
            staged_upserts,
            staged_tombstones,
            base_label,
            pending_local,
            true,
            now_unix,
            max_age_seconds,
        ))
    }

    fn report(
        &self,
        key: &SyncCursorKey,
        already_up_to_date: bool,
        applied: usize,
        tombstones_applied: usize,
        duplicates_skipped: usize,
        cursor_before: u64,
        cursor_after: u64,
        revision: Option<SourceRevision>,
        coverage: CoverageStatus,
        needs_rebuild: bool,
    ) -> FetchReport {
        FetchReport {
            source_hrn: key.source_hrn().clone(),
            ref_name: key.ref_name().to_string(),
            already_up_to_date,
            applied,
            tombstones_applied,
            duplicates_skipped,
            cursor_before,
            cursor_after,
            revision,
            coverage,
            needs_rebuild,
        }
    }

    /// Fetches and serializes the report to the wire JSON shape.
    pub async fn fetch_json(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(fetch_report_json(
            &self.fetch(context, source_hrn, ref_name, now_unix).await?,
        ))
    }

    /// Rebuilds and serializes the report.
    pub async fn rebuild_json(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(fetch_report_json(
            &self
                .rebuild(context, source_hrn, ref_name, now_unix)
                .await?,
        ))
    }

    /// Serializes an offline status view.
    #[allow(clippy::too_many_arguments)]
    pub async fn status_json(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        base_label: Option<String>,
        pending_local: usize,
        now_unix: i64,
        max_age_seconds: u64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(sync_status_json(
            &self
                .status(
                    context,
                    source_hrn,
                    ref_name,
                    base_label,
                    pending_local,
                    now_unix,
                    max_age_seconds,
                )
                .await?,
        ))
    }
}

fn fetch_report_json(report: &FetchReport) -> serde_json::Value {
    serde_json::json!({
        "sourceHrn": report.source_hrn.canonical(),
        "refName": report.ref_name,
        "alreadyUpToDate": report.already_up_to_date,
        "applied": report.applied,
        "tombstonesApplied": report.tombstones_applied,
        "duplicatesSkipped": report.duplicates_skipped,
        "cursorBefore": report.cursor_before,
        "cursorAfter": report.cursor_after,
        "revision": report.revision.as_ref().map(revision_json),
        "coverage": report.coverage.as_str(),
        "needsRebuild": report.needs_rebuild,
    })
}

fn sync_fetch_advance_json(advance: &SyncFetchAdvance) -> serde_json::Value {
    serde_json::json!({
        "mode": advance.mode.as_str(),
        "networkOpened": advance.network_opened,
        "dryRun": advance.dry_run,
        "provisional": advance.provisional,
        "skippedReason": advance.skipped_reason,
        "stagedCount": advance.staged.len(),
        "report": advance.report.as_ref().map(fetch_report_json),
    })
}

fn sync_status_json(view: &SyncStatusView) -> serde_json::Value {
    serde_json::json!({
        "account": view.key().account(),
        "sourceHrn": view.key().source_key(),
        "refName": view.key().ref_name(),
        "baseLabel": view.base_label(),
        "remoteObserved": view.remote_observed().map(revision_json),
        "cursorSequence": view.cursor_sequence(),
        "observedAt": view.observed_at_unix(),
        "ageSeconds": view.age_seconds(),
        "stale": view.stale(),
        "pendingLocal": view.pending_local(),
        "stagedUpserts": view.staged_upserts(),
        "stagedTombstones": view.staged_tombstones(),
        "coverage": view.coverage().as_str(),
        "state": view.state().as_str(),
    })
}

fn revision_json(revision: &SourceRevision) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("kind".to_string(), revision.kind().as_str().into());
    map.insert("value".to_string(), revision.value().into());
    if let Some(provider) = revision.provider() {
        map.insert("provider".to_string(), provider.into());
    }
    if let Some(git_ref) = revision.git_ref() {
        map.insert("gitRef".to_string(), git_ref.into());
    }
    serde_json::Value::Object(map)
}

fn navigation_json(entry: &NavigationEntry) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("kind".to_string(), entry.kind().as_str().into());
    map.insert("hrn".to_string(), entry.hrn().canonical().into());
    map.insert("name".to_string(), entry.name().into());
    map.insert("editable".to_string(), entry.editable().into());
    if let Some(location) = entry.location() {
        map.insert("location".to_string(), location.as_str().into());
    }
    if let Some(source_id) = entry.source_id() {
        map.insert("sourceId".to_string(), source_id.as_str().into());
    }
    serde_json::Value::Object(map)
}

fn provider_json(provider: &FederatedProvider, now_unix: i64) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    if let Some(source_id) = &provider.source_id {
        map.insert("sourceId".to_string(), source_id.clone().into());
    } else {
        map.insert("sourceId".to_string(), serde_json::Value::Null);
    }
    if let Some(hrn) = &provider.source_hrn {
        map.insert("sourceHrn".to_string(), hrn.canonical().into());
    } else {
        map.insert("sourceHrn".to_string(), serde_json::Value::Null);
    }
    map.insert("status".to_string(), provider.status.as_str().into());
    map.insert(
        "revision".to_string(),
        provider
            .revision
            .as_ref()
            .map(revision_json)
            .unwrap_or(serde_json::Value::Null),
    );
    map.insert(
        "freshness".to_string(),
        provider
            .freshness
            .map(|freshness| {
                serde_json::json!({
                    "observedAt": freshness.observed_at_unix(),
                    "ageSeconds": freshness.age_seconds(now_unix),
                })
            })
            .unwrap_or(serde_json::Value::Null),
    );
    map.insert(
        "indexState".to_string(),
        provider.index_state.as_str().into(),
    );
    map.insert("withheldItems".to_string(), provider.withheld_items.into());
    if !provider.status.is_ok() {
        map.insert("error".to_string(), provider.status.as_str().into());
    }
    serde_json::Value::Object(map)
}

fn item_json(item: &FederatedItem, now_unix: i64) -> serde_json::Value {
    let references: Vec<serde_json::Value> = item
        .external_references
        .iter()
        .map(|reference| {
            serde_json::json!({
                "ownerProduct": reference.owner_product(),
                "contract": reference.contract(),
                "reference": reference.reference(),
            })
        })
        .collect();
    serde_json::json!({
        "globalId": item.global_id.canonical(),
        "visibleId": item.visible_id,
        "sourceId": item.source_id,
        "sourceHrn": item.source_hrn.canonical(),
        "title": item.title,
        "status": item.status,
        "revision": revision_json(&item.revision),
        "fileRevision": item.file_revision,
        "ageSeconds": SourceFreshness::new(item.observed_at_unix).age_seconds(now_unix),
        "externalReferences": references,
    })
}

/// Wire JSON for a federated query result.
pub fn query_result_json(result: &FederatedQueryResult, now_unix: i64) -> serde_json::Value {
    serde_json::json!({
        "account": result.account,
        "projectHrn": result.project_hrn.as_ref().map(|hrn| hrn.canonical()),
        "atomicSnapshot": result.atomic_snapshot,
        "coverage": {
            "status": result.coverage_status.as_str(),
            "partial": result.coverage_status != CoverageStatus::Complete,
            "complete": result.coverage_status == CoverageStatus::Complete,
            "failedSources": result.failed_sources,
            "withheldSources": result.withheld_sources,
        },
        "providers": result.providers.iter().map(|p| provider_json(p, now_unix)).collect::<Vec<_>>(),
        "navigation": result.navigation.iter().map(navigation_json).collect::<Vec<_>>(),
        "items": result.items.iter().map(|item| item_json(item, now_unix)).collect::<Vec<_>>(),
    })
}

/// Wire JSON for a routed mutation result.
pub fn mutation_json(mutation: &FederatedMutation) -> serde_json::Value {
    serde_json::json!({
        "globalId": mutation.global_id.canonical(),
        "visibleId": mutation.global_id.visible_id(),
        "sourceId": mutation.source_id,
        "sourceHrn": mutation.source_hrn.canonical(),
        "revision": revision_json(&mutation.revision),
        "fileRevision": mutation.file_revision,
        "commit": mutation.commit,
    })
}

/// Parses a wire revision object returned by a query.
pub fn parse_revision_json(value: &serde_json::Value) -> Result<SourceRevision, FederationError> {
    let kind = value
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .and_then(hodei_boards_core::RevisionKind::parse)
        .ok_or_else(|| FederationError::InvalidInput("revision kind".to_string()))?;
    let raw = value
        .get("value")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| FederationError::InvalidInput("revision value".to_string()))?;
    SourceRevision::from_parts(
        kind,
        raw,
        value.get("provider").and_then(serde_json::Value::as_str),
        value.get("gitRef").and_then(serde_json::Value::as_str),
    )
    .map_err(FederationError::from)
}

/// Parses a wire edit payload into a typed request for the owner source.
pub fn parse_edit_request(
    source_hrn: Hrn,
    item_id: String,
    body: &serde_json::Value,
) -> Result<FederatedEditRequest, FederationError> {
    let expected = body
        .get("expectedRevision")
        .ok_or_else(|| FederationError::InvalidInput("expectedRevision".to_string()))?;
    let expected_revision = parse_revision_json(expected)?;
    let title = body
        .get("title")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let status = body
        .get("status")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    if title.is_none() && status.is_none() {
        return Err(FederationError::InvalidInput(
            "edit requires title or status".to_string(),
        ));
    }
    let expected_file_revision = body
        .get("expectedFileRevision")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    Ok(FederatedEditRequest {
        source_hrn,
        item_id,
        title,
        status,
        expected_revision,
        expected_file_revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_json_roundtrips_git_and_provider_kinds() {
        let git = SourceRevision::git_sha("0123456789abcdef", "HEAD").expect("git");
        let provider = SourceRevision::provider_generation("jira", "gen-7").expect("provider");
        assert_eq!(
            parse_revision_json(&revision_json(&git)).expect("parse git"),
            git
        );
        assert_eq!(
            parse_revision_json(&revision_json(&provider)).expect("parse provider"),
            provider
        );
    }

    #[test]
    fn unknown_index_entries_are_invalidated() {
        assert!(matches!(
            index_decision(
                None,
                &SourceRevision::git_sha("0123456789abcdef", "HEAD").unwrap(),
                None
            ),
            IndexDecision::Invalidated
        ));
    }
}
