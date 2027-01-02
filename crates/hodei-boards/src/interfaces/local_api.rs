//! Local HTTP and WebSocket API served for the original Backlog.md client.
//!
//! The server exposes the project operation routes observed in the pinned
//! oracle and routes every effect through the shared domain core: task,
//! draft, document, decision and milestone writes use the same locks and the
//! same atomic-write protocol as the CLI, so the HTTP surface cannot drift
//! from the local corpus.
//!
//! The surface is a single-user local API. It carries no tenant identity and
//! no credentials: the trust boundary is the Host and Origin guard, which
//! only accepts names that resolve to this machine.

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::interfaces::editor;
use crate::milestone_presentation::present_rename_outcome;
use axum::body::Bytes;
use axum::extract::{
    Extension, FromRequestParts, OriginalUri, Path as AxPath, Query, RawQuery, Request, State,
    WebSocketUpgrade,
};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::Event as SseEvent;
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{get, post};
use axum::Router;
use hodei_authz::VerifiedContext;
use hodei_boards_backlog::config::ConfigNumber;
use hodei_boards_backlog::decisions::{
    DecisionCreateInput, DecisionError, DecisionStore, DecisionUpdateInput,
};
use hodei_boards_backlog::doctor::{
    DoctorError, DoctorHandlers, DuplicateRepairChange, RepairPlan,
};
use hodei_boards_backlog::documents::{
    get_document_sub_path_from_relative_path, is_document_file_selector,
    normalize_document_sub_path, Document, DocumentCreateInput, DocumentError, DocumentKind,
    DocumentStore, DocumentUpdateInput, DOCUMENT_TYPE_VALUES,
};
use hodei_boards_backlog::lifecycle::{self, LifecycleError};
use hodei_boards_backlog::locks::{create_lock_path, sha256_hex};
use hodei_boards_backlog::milestones::{
    self, DueDateChange, MilestoneError, RenameMilestoneOptions, TaskHandling,
};
use hodei_boards_backlog::mutate::{
    AnswerQuestionInput, CreateTaskInput, EditTaskInput, MutationError, Patch, QuestionInput,
    LOCAL_TASK_LOOKUP_HINT,
};
use hodei_boards_backlog::project::{ConfigLocation, InitOptions, ProjectContext};
use hodei_boards_backlog::search::{
    self, SearchCorpus, SearchEntity, SearchTypes, TaskFilterOptions,
};
use hodei_boards_backlog::task::{
    self, is_terminal_status, load_archived_tasks, task_readiness, Task,
};
use serde_json::{json, Map, Value};
use tokio::sync::broadcast;

mod board_cards;
pub(crate) mod board_index;
mod board_summary;
mod read_coalescer;
mod routes_tasks;
mod task_read;
mod wake;
pub(crate) mod webmcp;

pub use read_coalescer::ReadCoalescerMetrics;

/// Event emitted when the task corpus changed.
pub const EVENT_TASKS_UPDATED: &str = "tasks-updated";
/// Event emitted when a milestone changed.
pub const EVENT_MILESTONES_UPDATED: &str = "milestones-updated";
/// Event emitted when the project configuration changed.
pub const EVENT_CONFIG_UPDATED: &str = "config-updated";

/// Port used when neither the command line nor the configuration names one.
pub const DEFAULT_PORT: u16 = 6420;
/// Hostname used when neither the command line nor the configuration names one.
pub const DEFAULT_HOSTNAME: &str = "127.0.0.1";

/// Interval between two polls of the project records.
const WATCH_INTERVAL: Duration = Duration::from_millis(120);

/// Names accepted by the Host guard.
///
/// The oracle trusts the selected host, the address it resolves to and the
/// loopback names. The port is never compared, so a forwarded port keeps
/// working.
#[derive(Debug, Clone)]
pub struct HostPolicy {
    hostname: String,
    address: IpAddr,
    allowed: BTreeSet<String>,
    wildcard: bool,
}

impl HostPolicy {
    /// Builds the policy of a listener bound to `address` for `hostname`.
    #[must_use]
    pub fn new(hostname: &str, address: IpAddr) -> Self {
        let mut allowed = BTreeSet::new();
        allowed.insert(hostname.to_ascii_lowercase());
        allowed.insert(address.to_string());
        allowed.insert("localhost".to_string());
        allowed.insert("127.0.0.1".to_string());
        allowed.insert("::1".to_string());
        let wildcard = address.is_unspecified();
        Self {
            hostname: hostname.to_ascii_lowercase(),
            address,
            allowed,
            wildcard,
        }
    }

    /// Hostname the server was configured with.
    #[must_use]
    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    /// Address the listener is bound to.
    #[must_use]
    pub fn address(&self) -> IpAddr {
        self.address
    }

    /// Reports whether the request authority may reach this server.
    #[must_use]
    pub fn accepts(&self, host: Option<&str>, origin: Option<&str>) -> bool {
        let Some(host) = host else {
            return false;
        };
        if host.is_empty()
            || host
                .chars()
                .any(|ch| ch.is_whitespace() || "/?#@\\".contains(ch))
        {
            return false;
        }
        let authority = format!("http://{host}");
        let Some(request_hostname) = authority_hostname(&authority) else {
            return false;
        };
        let trusted = self.allowed.contains(&request_hostname)
            || (self.wildcard && request_hostname.parse::<IpAddr>().is_ok());
        if !trusted {
            return false;
        }
        match origin {
            Some(origin) => origin == authority,
            None => true,
        }
    }
}

fn authority_hostname(authority: &str) -> Option<String> {
    let rest = authority.strip_prefix("http://")?;
    let host = rest.split('/').next()?;
    if let Some(stripped) = host.strip_prefix('[') {
        return stripped
            .split(']')
            .next()
            .map(|value| value.to_ascii_lowercase());
    }
    let hostname = host.split(':').next()?;
    if hostname.is_empty() {
        return None;
    }
    Some(hostname.to_ascii_lowercase())
}

/// State shared by the local API handlers.
#[derive(Clone)]
pub struct LocalApiState {
    project: Arc<RwLock<ProjectContext>>,
    events: broadcast::Sender<String>,
    policy: HostPolicy,
    connections: Arc<AtomicUsize>,
    watcher_signal: Arc<(Mutex<bool>, Condvar)>,
    /// Set by `request_watcher_stop` (HDB-307): the watcher thread
    /// exits at its next wake instead of polling forever.
    watcher_stop: Arc<AtomicBool>,
    /// Whether the served project has configuration on disk.
    initialized: Arc<AtomicBool>,
    /// Cached task metadata and service readiness of the oracle's content store.
    task_metadata: Arc<Mutex<TaskMetadataState>>,
    /// Browser loading state broadcast to project WebSocket clients.
    ws_state: Arc<Mutex<WsState>>,
    /// Workspace manifest selecting this state as a workspace project.
    workspace_file: Option<PathBuf>,
    /// Workspace key of this state, used to wrap WebSocket messages.
    project_id: Option<String>,
    /// HST-03 hosted gate. `None` in the local single-user profile,
    /// where behavior is byte-identical to the oracle surface.
    hosted: Option<Arc<crate::hosted::HostedGate>>,
    /// HDB-414 client-activity clock (millis since the Unix epoch),
    /// set only by the `open` command: long-lived wake streams
    /// refresh it on every poll so an open stream counts as a
    /// present client for the idle shutdown. `None` in every other
    /// serving mode, where no idle shutdown exists.
    activity_clock: Option<Arc<AtomicU64>>,
    /// HDB-39 shell state: current tenant/project/source scope,
    /// derived-view caches and focus. Switching scope or principal
    /// purges every derived entry so no previous-scope data can be
    /// served by the work routes afterwards.
    shell: Arc<Mutex<hodei_boards_core::ShellState>>,
    /// HDB-233 in-flight GET request coalescer scoped by `(scope, session,
    /// revision, target)`.
    read_coalescer: read_coalescer::ReadCoalescer,
    /// HDB-288 WebMCP tool sessions and consent permits. Bound to a
    /// generation plus the served scope; a project/scope change or a
    /// session close invalidates every prior tool authorization.
    webmcp: Arc<webmcp::WebMcpSessions>,
    /// HDB-329 server-process reference executor for the Studio
    /// execution center. In-process simulation only: receipts are
    /// durable in the journal, harness effects are per-process.
    reference_executor: Arc<tokio::sync::Mutex<hodei_boards_core::ReferenceExecutor>>,
    /// HDB-350 bounded pool for synchronous list reads behind the
    /// async route; cloned states share the same budget.
    list_read_pool: Arc<routes_tasks::BoundedBlockingPool>,
    /// HDB-370 shared incremental board index (derived, rebuildable
    /// projection with budgets and metrics); cloned states share
    /// the one snapshot per served project.
    board_index: Arc<board_index::BoardIndex>,
}

/// Cached metadata of the oracle content store.
///
/// The store loads active tasks with their mtime once; local rewrites drop the
/// metadata of the tasks they touched, and a refresh of the local corpus drops
/// it from every active task. The map is shared behind an `Arc` so the
/// snapshots handed to readers copy no entries, and `revision` is the
/// monotonic publication counter a load captures before doing I/O outside
/// the lock: a load that finishes after the revision moved is stale and is
/// discarded instead of replacing the newer publication.
#[derive(Default)]
struct TaskMetadataState {
    store_ready: bool,
    services_ready: bool,
    last_modified: Arc<HashMap<String, String>>,
    revision: u64,
}

/// Loading state shared by the project WebSocket connections.
#[derive(Default)]
struct WsState {
    ready: bool,
    loading_started: bool,
}

impl std::fmt::Debug for LocalApiState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalApiState")
            .field("hostname", &self.policy.hostname())
            .field("address", &self.policy.address())
            .finish()
    }
}

impl LocalApiState {
    /// Builds the state of one local project served on `address`.
    #[must_use]
    pub fn new(project: ProjectContext, hostname: &str, address: IpAddr) -> Self {
        let (events, _) = broadcast::channel(256);
        let shell = Arc::new(Mutex::new(hodei_boards_core::ShellState::new(
            crate::work_experience::local_scope(&project),
            "",
        )));
        Self {
            project: Arc::new(RwLock::new(project)),
            events,
            policy: HostPolicy::new(hostname, address),
            connections: Arc::new(AtomicUsize::new(0)),
            watcher_signal: Arc::new((Mutex::new(false), Condvar::new())),
            watcher_stop: Arc::new(AtomicBool::new(false)),
            initialized: Arc::new(AtomicBool::new(true)),
            task_metadata: Arc::new(Mutex::new(TaskMetadataState::default())),
            ws_state: Arc::new(Mutex::new(WsState::default())),
            workspace_file: None,
            project_id: None,
            hosted: None,
            activity_clock: None,
            shell,
            read_coalescer: read_coalescer::ReadCoalescer::new(),
            webmcp: Arc::new(webmcp::WebMcpSessions::new()),
            reference_executor: Arc::new(tokio::sync::Mutex::new(
                hodei_boards_core::ReferenceExecutor::new(),
            )),
            list_read_pool: Arc::new(routes_tasks::BoundedBlockingPool::new(
                routes_tasks::LIST_READ_CONCURRENCY,
            )),
            board_index: Arc::new(board_index::BoardIndex::new()),
        }
    }

    /// Builds the state of a project root that awaits `POST /api/init`.
    ///
    /// The `browser` command serves this state in a directory
    /// without a project, so the pinned client can show its
    /// initialization wizard and create the project through
    /// `POST /api/init` without the CLI. Until that handler runs,
    /// only the shell, the bundle assets, `/api/status`,
    /// `/api/version` and `/api/init` are meaningful.
    #[must_use]
    pub fn uninitialized(root: PathBuf, hostname: &str, address: IpAddr) -> Self {
        let project = ProjectContext {
            backlog_path: root.join("backlog"),
            backlog_dir_name: "backlog".to_string(),
            config_path: root.join("backlog").join("config.yml"),
            config_source: ConfigLocation::Folder,
            config: hodei_boards_backlog::config::BacklogConfig::default(),
            config_written: false,
            checkout: None,
            root,
        };
        let (events, _) = broadcast::channel(256);
        let shell = Arc::new(Mutex::new(hodei_boards_core::ShellState::new(
            crate::work_experience::local_scope(&project),
            "",
        )));
        Self {
            project: Arc::new(RwLock::new(project)),
            events,
            policy: HostPolicy::new(hostname, address),
            connections: Arc::new(AtomicUsize::new(0)),
            watcher_signal: Arc::new((Mutex::new(false), Condvar::new())),
            watcher_stop: Arc::new(AtomicBool::new(false)),
            initialized: Arc::new(AtomicBool::new(false)),
            task_metadata: Arc::new(Mutex::new(TaskMetadataState::default())),
            ws_state: Arc::new(Mutex::new(WsState::default())),
            workspace_file: None,
            project_id: None,
            hosted: None,
            activity_clock: None,
            shell,
            read_coalescer: read_coalescer::ReadCoalescer::new(),
            webmcp: Arc::new(webmcp::WebMcpSessions::new()),
            reference_executor: Arc::new(tokio::sync::Mutex::new(
                hodei_boards_core::ReferenceExecutor::new(),
            )),
            list_read_pool: Arc::new(routes_tasks::BoundedBlockingPool::new(
                routes_tasks::LIST_READ_CONCURRENCY,
            )),
            board_index: Arc::new(board_index::BoardIndex::new()),
        }
    }

    /// Reports whether the project has been initialized.
    fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::SeqCst)
    }

    /// Re-probes the disk for a project created outside the server
    /// (HDB-65) and adopts it when one now lives exactly at the
    /// served root, so a server started uninitialized wakes up
    /// without a restart. The adopted context is the same open the
    /// startup path performs, so the board reads the real project,
    /// not just the flag. Hosted states never adopt: only the local
    /// uninitialized state has a root awaiting creation. Returns
    /// whether the project is initialized after the probe.
    fn refresh_external_initialization(&self) -> bool {
        if self.is_initialized() {
            return true;
        }
        if self.hosted.is_some() {
            return false;
        }
        let root = self.project.read().expect("project lock").root.clone();
        let opened = match hodei_boards_backlog::project::ProjectContext::open(&root) {
            Ok(opened) => opened,
            Err(_) => return false,
        };
        let same_root = match (
            std::fs::canonicalize(&opened.root),
            std::fs::canonicalize(&root),
        ) {
            (Ok(left), Ok(right)) => left == right,
            _ => opened.root == root,
        };
        if !same_root {
            return false;
        }
        let scope = crate::work_experience::local_scope(&opened);
        let mut project = self.project.write().expect("project lock");
        if self.is_initialized() {
            return true;
        }
        *project = opened;
        self.initialized.store(true, Ordering::SeqCst);
        let mut metadata = self.task_metadata.lock().expect("task metadata lock");
        let revision = metadata.revision.wrapping_add(1);
        *metadata = TaskMetadataState {
            revision,
            ..TaskMetadataState::default()
        };
        *self.shell.lock().expect("shell lock") = hodei_boards_core::ShellState::new(scope, "");
        self.invalidate_webmcp_sessions();
        self.invalidate_read_flights();
        true
    }

    /// Loads the last-modified stamp of every active task through `loader`.
    ///
    /// This is the common load of the store, service, search and detail
    /// reads. Callers run it without holding the metadata lock, so a slow
    /// reader (many files, a slow filesystem, missing files) never retains
    /// the lock during I/O.
    fn load_last_modified<L: Fn(&Path) -> Option<String>>(
        tasks: &[Task],
        loader: &L,
    ) -> HashMap<String, String> {
        let mut loaded = HashMap::new();
        for task in tasks {
            if task.archived {
                continue;
            }
            if let Some(path) = task.file_path.as_ref() {
                if let Some(modified) = loader(path) {
                    loaded.insert(task.id.clone(), modified);
                }
            }
        }
        loaded
    }

    /// Ensures the content store is loaded and returns its shared snapshot.
    ///
    /// The load happens outside the lock. The revision captured before the
    /// load is checked again at publication: when another load, a refresh
    /// clear or a reset already published a newer revision, the finished
    /// load is stale, is discarded silently, and the current snapshot is
    /// returned instead. After a reset the loop reloads against the new
    /// revision.
    fn ensure_store_loaded<L: Fn(&Path) -> Option<String>>(
        &self,
        tasks: &[Task],
        loader: &L,
    ) -> Arc<HashMap<String, String>> {
        loop {
            let base_revision = {
                let metadata = self.task_metadata.lock().expect("task metadata lock");
                if metadata.store_ready {
                    return Arc::clone(&metadata.last_modified);
                }
                metadata.revision
            };
            let loaded = Arc::new(Self::load_last_modified(tasks, loader));
            let mut metadata = self.task_metadata.lock().expect("task metadata lock");
            if metadata.revision == base_revision && !metadata.store_ready {
                metadata.store_ready = true;
                metadata.last_modified = loaded;
                metadata.revision = metadata.revision.wrapping_add(1);
                return Arc::clone(&metadata.last_modified);
            }
        }
    }

    /// Loads the content store once with every active task carrying metadata.
    fn ensure_store_metadata(&self, tasks: &[Task]) -> Arc<HashMap<String, String>> {
        self.ensure_store_metadata_with(tasks, file_modified_iso)
    }

    fn ensure_store_metadata_with<L: Fn(&Path) -> Option<String>>(
        &self,
        tasks: &[Task],
        loader: L,
    ) -> Arc<HashMap<String, String>> {
        self.ensure_store_loaded(tasks, &loader)
    }

    /// Runs one service-backed read: it reports whether the services were
    /// already ready before the read, refreshing the local corpus when they
    /// were, and returns the metadata snapshot used to render the response.
    fn service_read_metadata(&self, tasks: &[Task]) -> Arc<HashMap<String, String>> {
        self.service_read_metadata_with(tasks, file_modified_iso)
    }

    fn service_read_metadata_with<L: Fn(&Path) -> Option<String>>(
        &self,
        tasks: &[Task],
        loader: L,
    ) -> Arc<HashMap<String, String>> {
        self.ensure_store_loaded(tasks, &loader);
        let mut metadata = self.task_metadata.lock().expect("task metadata lock");
        let was_ready = metadata.services_ready;
        if !metadata.services_ready {
            metadata.services_ready = true;
            metadata.revision = metadata.revision.wrapping_add(1);
        }
        if was_ready {
            metadata.last_modified = Arc::new(HashMap::new());
            metadata.revision = metadata.revision.wrapping_add(1);
        }
        Arc::clone(&metadata.last_modified)
    }

    /// Reports the cached metadata of one task and refreshes the local corpus
    /// after the detail read, the way the oracle's detail loader does.
    ///
    /// The oracle detail loader captures whether its content store was
    /// already initialized before the read: only that first load returns
    /// tasks carrying `lastModified`, and every later read refreshes the
    /// corpus from plain task records. A mutation load initializes the
    /// store without initializing the services, so the inclusion condition
    /// is the store state captured before this read, not the services flag:
    /// a failed update from cold leaves the former ready and the latter
    /// clear, and the next detail read must still drop the cached metadata.
    fn detail_read_metadata(&self, tasks: &[Task], task_id: &str) -> Option<String> {
        self.detail_read_metadata_with(tasks, task_id, file_modified_iso)
    }

    fn detail_read_metadata_with<L: Fn(&Path) -> Option<String>>(
        &self,
        tasks: &[Task],
        task_id: &str,
        loader: L,
    ) -> Option<String> {
        let store_was_ready = {
            let metadata = self.task_metadata.lock().expect("task metadata lock");
            metadata.store_ready
        };
        self.ensure_store_loaded(tasks, &loader);
        let mut metadata = self.task_metadata.lock().expect("task metadata lock");
        let included = if store_was_ready {
            None
        } else {
            metadata.last_modified.get(task_id).cloned()
        };
        metadata.services_ready = true;
        metadata.last_modified = Arc::new(HashMap::new());
        metadata.revision = metadata.revision.wrapping_add(1);
        included
    }

    /// Marks the services ready and clears metadata for the searches that
    /// refresh the local corpus.
    fn search_read_metadata(&self, tasks: &[Task], includes_task: bool) {
        self.search_read_metadata_with(tasks, includes_task, file_modified_iso);
    }

    fn search_read_metadata_with<L: Fn(&Path) -> Option<String>>(
        &self,
        tasks: &[Task],
        includes_task: bool,
        loader: L,
    ) {
        self.ensure_store_loaded(tasks, &loader);
        let mut metadata = self.task_metadata.lock().expect("task metadata lock");
        let was_ready = metadata.services_ready;
        if !metadata.services_ready {
            metadata.services_ready = true;
            metadata.revision = metadata.revision.wrapping_add(1);
        }
        if was_ready && includes_task {
            metadata.last_modified = Arc::new(HashMap::new());
            metadata.revision = metadata.revision.wrapping_add(1);
        }
    }

    /// Loads the store before a mutation and returns the cached metadata of
    /// the task before the write.
    fn mutation_metadata(&self, tasks: &[Task], task_id: &str) -> Option<String> {
        let snapshot = self.ensure_store_metadata(tasks);
        snapshot.get(task_id).cloned()
    }

    /// Drops metadata from the tasks a local rewrite replaced.
    fn forget_last_modified(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let mut metadata = self.task_metadata.lock().expect("task metadata lock");
        if !metadata.store_ready {
            return;
        }
        let before = metadata.last_modified.len();
        Arc::make_mut(&mut metadata.last_modified)
            .retain(|entry, _| !ids.iter().any(|id| entry.eq_ignore_ascii_case(id)));
        if metadata.last_modified.len() != before {
            metadata.revision = metadata.revision.wrapping_add(1);
        }
    }

    /// Number of WebSocket connections currently attached.
    #[must_use]
    pub fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Emits one event to every attached client.
    pub fn emit(&self, event: &str) {
        let _ = self.events.send(event.to_string());
    }

    /// Bumps the read-coalescing revision and clears in-flight read flights
    /// so subsequent reads never join pre-invalidation work.
    pub fn invalidate_read_flights(&self) {
        self.read_coalescer.invalidate();
    }

    /// Invalidates every WebMCP tool session and consent permit
    /// (HDB-288, AC2): called when the served project or scope
    /// changes, so a tool call presenting a pre-change authorization
    /// fails closed server-side.
    pub fn invalidate_webmcp_sessions(&self) {
        self.webmcp.invalidate_all();
    }

    /// Snapshot of the read coalescer's runtime counters.
    #[must_use]
    pub fn read_coalescer_metrics(&self) -> ReadCoalescerMetrics {
        self.read_coalescer.metrics()
    }

    /// Computes the logical scope key isolating in-flight reads across
    /// projects, roots, initialization states, and hosted scopes.
    fn read_scope_key(&self) -> String {
        let project_root = self
            .project
            .read()
            .expect("project lock")
            .root
            .to_string_lossy()
            .into_owned();
        let initialized = self.is_initialized();
        let project_id = self.project_id.as_deref().unwrap_or("");
        let hosted_scope = self
            .hosted
            .as_ref()
            .map(|gate| gate.scope().source_hrn().to_string())
            .unwrap_or_default();
        let material = format!("{project_id}\0{project_root}\0{initialized}\0{hosted_scope}");
        sha256_hex(material.as_bytes())
    }

    /// Enables the HST-03 hosted gate on this state: the compat API
    /// then authenticates bearer credentials and filters every record
    /// surface through the shared hosted evaluator before serializing.
    /// Without a gate the local profile is unchanged.
    #[must_use]
    pub fn with_hosted_gate(mut self, gate: Arc<crate::hosted::HostedGate>) -> Self {
        self.hosted = Some(gate);
        self
    }

    /// Binds the HDB-414 idle-activity clock: long-lived wake
    /// streams refresh it while open, so the `open` idle shutdown
    /// measures a synthetic client itself as present. Without a
    /// clock the streams touch nothing, as before.
    #[must_use]
    pub fn with_activity_clock(mut self, clock: Arc<AtomicU64>) -> Self {
        self.activity_clock = Some(clock);
        self
    }

    /// Records client presence on the activity clock, when one is
    /// bound. Called by wake-stream polls so an open SSE/WS stream
    /// holds the instance against the idle shutdown.
    pub(crate) fn touch_activity_clock(&self) {
        if let Some(clock) = &self.activity_clock {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis() as u64);
            clock.store(now, Ordering::SeqCst);
        }
    }

    fn hosted_context(context: &Option<Extension<VerifiedContext>>) -> Option<&VerifiedContext> {
        context.as_ref().map(|extension| &extension.0)
    }

    fn hosted_visible_tasks(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        tasks: Vec<Task>,
    ) -> Vec<Task> {
        match (&self.hosted, Self::hosted_context(context)) {
            (Some(gate), Some(ctx)) => gate
                .visible_tasks(ctx, &tasks)
                .into_iter()
                // A task file that is itself a symlink never
                // surfaces in the gated profile (HDB-33 fix wave):
                // its content is decided by its canonical owner,
                // not by the alias the corpus loader followed. The
                // directory-level escape is refused earlier by the
                // guard; this filter covers the planted single
                // file. Ungated local loads are untouched.
                .filter(|task| {
                    task.file_path
                        .as_ref()
                        .is_none_or(|path| !path_is_symlink(path))
                })
                .collect(),
            (Some(_), None) => Vec::new(),
            (None, _) => tasks,
        }
    }

    /// Caller-visible task-id set for gated reference validation in
    /// create/edit: the shared mutation core treats ids outside this
    /// set as nonexistent (the HDB-27 existence oracle closure).
    /// `None` without a gate keeps the local profile unchanged.
    fn hosted_visible_task_id_set(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        tasks: &[Task],
    ) -> Option<BTreeSet<String>> {
        if self.hosted.is_none() {
            return None;
        }
        Some(
            self.hosted_visible_tasks(context, tasks.to_vec())
                .iter()
                .map(|task| task.id.clone())
                .collect(),
        )
    }

    fn hosted_visible_documents(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        project: &ProjectContext,
        documents: Vec<Document>,
    ) -> Vec<Document> {
        let visible = match (&self.hosted, Self::hosted_context(context)) {
            (Some(gate), Some(ctx)) => gate.visible_documents(ctx, &documents),
            (Some(_), None) => Vec::new(),
            (None, _) => documents,
        };
        if !self.hosted_is_gated() {
            return visible;
        }
        // Shared read seam (third HDB-33 fix wave): every gated
        // loader that feeds search, lists, overview and scrub sets
        // drops records whose canonical file or containing
        // directory escapes the canonical project root, exactly
        // like list/detail already did for a planted file symlink.
        // A record under a symlinked subdirectory of `docs/` is
        // dropped with it; it is never named in any surface.
        let store = DocumentStore::from_project(project);
        visible
            .into_iter()
            .filter(|document| document_file_confined_to_root(project, &store, document))
            .collect()
    }

    fn hosted_visible_decisions(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        project: &ProjectContext,
        decisions: Vec<hodei_boards_backlog::decisions::Decision>,
    ) -> Vec<hodei_boards_backlog::decisions::Decision> {
        let visible = match (&self.hosted, Self::hosted_context(context)) {
            (Some(gate), Some(ctx)) => gate.visible_decisions(ctx, &decisions),
            (Some(_), None) => Vec::new(),
            (None, _) => decisions,
        };
        if !self.hosted_is_gated() {
            return visible;
        }
        let store = DecisionStore::from_project(project);
        visible
            .into_iter()
            .filter(|decision| decision_file_confined_to_root(project, &store, decision))
            .collect()
    }

    fn hosted_can_read_document(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        document: &Document,
    ) -> bool {
        match (&self.hosted, Self::hosted_context(context)) {
            (Some(gate), Some(ctx)) => {
                gate.authorizer()
                    .can_read_document(ctx, gate.scope(), document)
            }
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    fn hosted_can_read_decision(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        decision: &hodei_boards_backlog::decisions::Decision,
    ) -> bool {
        match (&self.hosted, Self::hosted_context(context)) {
            (Some(gate), Some(ctx)) => {
                gate.authorizer()
                    .can_read_decision(ctx, gate.scope(), decision)
            }
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    /// Per-record write decision for one document. Without a gate
    /// every write is allowed (local profile); with a gate but no
    /// verified context the answer is fail-closed `false`.
    fn hosted_can_write_document(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        document: &Document,
    ) -> bool {
        match (&self.hosted, Self::hosted_context(context)) {
            (Some(gate), Some(ctx)) => gate.can_write_document(ctx, document),
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    /// Per-record write decision for one decision record.
    fn hosted_can_write_decision(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        decision: &hodei_boards_backlog::decisions::Decision,
    ) -> bool {
        match (&self.hosted, Self::hosted_context(context)) {
            (Some(gate), Some(ctx)) => gate.can_write_decision(ctx, decision),
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    /// Visible documents (active and archived) of one project for
    /// the `documentation` scrub; unchanged without a gate.
    fn hosted_visible_documents_in(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        project: &ProjectContext,
    ) -> Vec<Document> {
        let store = DocumentStore::from_project(project);
        let mut documents = store.list_documents().unwrap_or_default();
        documents.extend(store.list_archived_documents().unwrap_or_default());
        // The shared visible loader already applies the canonical
        // confinement filter in the gated profile (third fix
        // wave), so the scrub set matches search and lists.
        self.hosted_visible_documents(context, project, documents)
    }

    /// Hosted gate attached to this state, when composed gated.
    #[must_use]
    pub fn hosted_gate(&self) -> Option<&Arc<crate::hosted::HostedGate>> {
        self.hosted.as_ref()
    }

    /// Whether this state serves the gated (hosted) profile.
    fn hosted_is_gated(&self) -> bool {
        self.hosted.is_some()
    }

    /// Records one hosted outcome (denial, quota, traversal,
    /// callback refusal, cancellation) when the gate carries an
    /// audit sink. No credentials or payloads are recorded.
    fn hosted_audit(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        action: &str,
        outcome: &str,
    ) {
        if let Some(gate) = &self.hosted {
            gate.audit_event(
                context.as_ref().map(|extension| &extension.0),
                action,
                outcome,
            );
        }
    }

    /// Whether the documents directory of this project stays
    /// inside the canonical project root in the gated profile
    /// (HDB-33). Always true without a gate (local parity).
    fn hosted_docs_dir_confined(&self, project: &ProjectContext, store: &DocumentStore) -> bool {
        !self.hosted_is_gated()
            || crate::hosted_isolation::dir_within_root(&project.root, &store.docs_dir())
    }

    /// Whether a document write destination directory (`docs/`
    /// plus one already-normalized sub-path) stays inside the
    /// canonical project root in the gated profile. An existing
    /// directory must canonicalize inside the root, resolving a
    /// planted subdirectory symlink; a missing one passes only
    /// when it can be created there. The record file the store
    /// derives inside that directory is new or exclusively
    /// checked by the store itself, so confining the destination
    /// directory confines the final write (third fix wave).
    /// Always true without a gate (local parity).
    fn hosted_document_dest_dir_confined(
        &self,
        project: &ProjectContext,
        store: &DocumentStore,
        sub_path: &str,
    ) -> bool {
        !self.hosted_is_gated()
            || crate::hosted_isolation::dir_confined_or_creatable(
                &project.root,
                &store.docs_dir().join(sub_path),
            )
    }

    /// Whether one store directory stays inside the canonical
    /// project root in the gated profile (HDB-33 fix wave). An
    /// existing directory must canonicalize inside the root; a
    /// missing one passes only when it can be created there. Always
    /// true without a gate, so legitimate local symlinks keep
    /// working exactly as before.
    fn hosted_dir_confined(&self, project: &ProjectContext, dir: &Path) -> bool {
        !self.hosted_is_gated()
            || crate::hosted_isolation::dir_confined_or_creatable(&project.root, dir)
    }

    /// Whether every store directory stays inside the canonical
    /// project root, without the gate check: active and archived
    /// tasks (including the legacy `completed/` load directory),
    /// drafts (active and archived), milestones (active and
    /// archived), the lock store (`.locks`, its create-lock
    /// directory and the claim records that live directly under
    /// `.locks`), and the document/decision stores (active and
    /// archived `docs/` and `decisions/`). The evidence store
    /// (`.evidence`) has its own gated read/write confinement and
    /// is fenced on the project-file route. One escaped directory
    /// poisons the whole gated corpus (fail-closed).
    fn store_dirs_confined(&self, project: &ProjectContext) -> bool {
        let mut dirs = record_store_dirs(project);
        // Hodei change proposals (HDB-34) live in a sidecar under the backlog root.
        dirs.push(project.backlog_path.join(".proposals"));
        // Git-mode create lock (third fix wave): with
        // `filesystem_only: false` the project create lock lives
        // at `<git-common-dir>/backlog.md/locks/create`, outside
        // the `.locks` family above. A planted symlink at
        // `.git/backlog.md` (or at `.git` itself) would let lock
        // acquisition create directories outside the root, so
        // the derived directory joins the guard family and an
        // escape refuses every gated route before any handler
        // can acquire it. In filesystem-only mode this is the
        // same `.locks/create` path already listed.
        dirs.push(create_lock_path(project));
        dirs.iter()
            .all(|dir| crate::hosted_isolation::dir_confined_or_creatable(&project.root, dir))
    }

    /// Gated variant of [`Self::store_dirs_confined`]: always true
    /// without a gate, so legitimate local symlinks keep working
    /// exactly as before. The guard answers the uniform 404 before
    /// any handler loads, writes or locks through an escaped
    /// directory (second HDB-33 fix wave: `docs/` and `decisions/`
    /// join the task family here, contrasted against the canonical
    /// project root rather than against themselves).
    fn hosted_task_store_confined(&self, project: &ProjectContext) -> bool {
        if !self.hosted_is_gated() {
            return true;
        }
        self.store_dirs_confined(project)
    }

    /// Whether one write destination passes the canonical
    /// confinement of the gated profile: the resolved destination
    /// must stay inside the canonical project root and a final
    /// component that is a symlink is refused outright, exactly
    /// like the documents write seam. Always true without a gate.
    fn hosted_write_confined(&self, project: &ProjectContext, destination: &Path) -> bool {
        !self.hosted_is_gated()
            || crate::hosted_isolation::confine_write(&project.root, destination).is_some()
    }

    /// Per-record write decision for one task id. Without a gate
    /// every write is allowed (local profile); with a gate but no
    /// verified context the answer is fail-closed `false`.
    fn hosted_can_write_task(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        task_id: &str,
    ) -> bool {
        match (&self.hosted, Self::hosted_context(context)) {
            (Some(gate), Some(ctx)) => gate.can_write_task(ctx, task_id),
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    /// Scrubs withheld-task references from one serialized task
    /// value in the gated profile (reopening criteria 4-5). A no-op
    /// without a gate, so local output stays byte-identical.
    /// `visible_tasks` must be the already-filtered visible corpus;
    /// `visible_documents` washes `documentation` entries the same way.
    fn hosted_scrub_task_value(
        &self,
        value: &mut Value,
        visible_tasks: &[Task],
        visible_documents: &[Document],
        prefix: &str,
    ) {
        if self.hosted.is_none() {
            return;
        }
        let visible_ids: Vec<String> = visible_tasks.iter().map(|task| task.id.clone()).collect();
        crate::hosted::scrub_task_references(value, &visible_ids, visible_documents, prefix);
    }

    /// Splits requested ids into the write-authorized resolved ids
    /// (request order, deduplicated) and an anonymous withheld
    /// count. Batch compat writes in the gated profile mutate and
    /// return only the authorized side (partial coverage, criterion
    /// 3); resolution always goes through loaded tasks so case or
    /// padding variants decide on the record's own id.
    fn hosted_partition_write(
        &self,
        context: &Option<Extension<VerifiedContext>>,
        project: &ProjectContext,
        tasks: &[Task],
        requested: &[String],
        prefix: &str,
    ) -> (Vec<String>, usize) {
        let mut allowed: Vec<String> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        let mut total = 0usize;
        for raw in requested {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = task::canonical_task_id(trimmed, prefix);
            if seen.iter().any(|existing| existing == &key) {
                continue;
            }
            seen.push(key);
            total += 1;
            let Some(resolved) = tasks
                .iter()
                .find(|task| task::task_ids_equal(&task.id, trimmed, prefix))
            else {
                continue;
            };
            // Per-file confinement (second HDB-33 fix wave): a
            // task whose own file is a planted symlink (or whose
            // destination otherwise escapes the canonical root)
            // is not writable in the batch partition even when
            // the principal holds WriteWorkItem for its id. It
            // counts as anonymous withheld coverage and is never
            // handed to the board mutation or named back.
            let file_confined = resolved
                .file_path
                .as_ref()
                .is_some_and(|path| self.hosted_write_confined(project, path));
            if self.hosted_can_write_task(context, &resolved.id)
                && file_confined
                && !allowed.iter().any(|id| id == &resolved.id)
            {
                allowed.push(resolved.id.clone());
            }
        }
        let withheld = total.saturating_sub(allowed.len());
        (allowed, withheld)
    }

    /// Marks this state as the workspace project `project_id` of `workspace_file`.
    pub fn mark_workspace_project(&mut self, project_id: String, workspace_file: PathBuf) {
        self.project_id = Some(project_id);
        self.workspace_file = Some(workspace_file);
    }

    /// Whether this state serves one project of a workspace.
    fn is_workspace_project(&self) -> bool {
        self.workspace_file.is_some()
    }

    /// Wakes the watcher so it diffs the records right after a local write.
    ///
    /// Handlers do not emit their own events: the watcher is the only emitter,
    /// so a local mutation and the file-system poll that follows it produce a
    /// single event instead of two.
    pub fn request_watch(&self) {
        let (lock, condvar) = &*self.watcher_signal;
        if let Ok(mut pending) = lock.lock() {
            *pending = true;
            condvar.notify_all();
        }
    }

    /// Asks the watcher thread to exit at its next wake (HDB-307).
    /// Owners keep the [`spawn_watcher`] handle and join it after
    /// calling this, so shutdown is awaited, never abandoned.
    pub fn request_watcher_stop(&self) {
        self.watcher_stop.store(true, Ordering::SeqCst);
        let (_, condvar) = &*self.watcher_signal;
        condvar.notify_all();
    }
}

/// State of the multiproyecto workspace server.
///
/// Each project keeps its own `LocalApiState`, so a request to one
/// checkout can never be served by another project's context; the
/// workspace records store is a further state bound to the records
/// folder beside the manifest.
#[derive(Clone)]
pub struct WorkspaceApiState {
    file: PathBuf,
    root: PathBuf,
    records_directory: String,
    projects: Vec<hodei_boards_backlog::workspace::WorkspaceProject>,
    states: HashMap<String, LocalApiState>,
    records_state: LocalApiState,
    policy: HostPolicy,
    /// Explicit hosted gate for the workspace's own routes. When
    /// unset, composition falls back to a gate already attached to
    /// the records state or to a project state (reopening
    /// criterion 6): a workspace composed gated through any of its
    /// states gates its own routes instead of serving them open.
    hosted: Option<Arc<crate::hosted::HostedGate>>,
}

impl WorkspaceApiState {
    /// Builds the workspace state from its manifest, project states and
    /// records state.
    #[must_use]
    pub fn new(
        file: PathBuf,
        records_directory: String,
        projects: Vec<hodei_boards_backlog::workspace::WorkspaceProject>,
        states: HashMap<String, LocalApiState>,
        records_state: LocalApiState,
        hostname: &str,
        address: IpAddr,
    ) -> Self {
        let root = file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            file,
            root,
            records_directory,
            projects,
            states,
            records_state,
            policy: HostPolicy::new(hostname, address),
            hosted: None,
        }
    }

    /// Enables the HST-03 hosted gate for the workspace's own
    /// routes (`/workspace/api/*`, `/api/workspace`). Project
    /// states keep their own gates; states composed without one
    /// inherit this gate at router composition time.
    #[must_use]
    pub fn with_hosted_gate(mut self, gate: Arc<crate::hosted::HostedGate>) -> Self {
        self.hosted = Some(gate);
        self
    }

    /// Gate effective for the workspace's own routes: the explicit
    /// gate when set, otherwise the records state's gate, otherwise
    /// the first project state's gate (by project id order).
    #[must_use]
    pub fn hosted_gate_effective(&self) -> Option<Arc<crate::hosted::HostedGate>> {
        if let Some(gate) = &self.hosted {
            return Some(Arc::clone(gate));
        }
        if let Some(gate) = self.records_state.hosted_gate() {
            return Some(Arc::clone(gate));
        }
        let mut ids: Vec<&String> = self.states.keys().collect();
        ids.sort();
        for id in ids {
            if let Some(gate) = self.states[id].hosted_gate() {
                return Some(Arc::clone(gate));
            }
        }
        None
    }

    /// Project states by key, for watcher startup.
    #[must_use]
    pub fn project_states(&self) -> Vec<(String, LocalApiState)> {
        self.states
            .iter()
            .map(|(id, state)| (id.clone(), state.clone()))
            .collect()
    }
}

/// Builds the records sub-router bound to the workspace records store.
fn workspace_records_router(state: LocalApiState) -> Router {
    Router::new()
        .route("/api/docs", get(list_documents).post(create_document))
        .route("/api/docs/archived", get(list_archived_documents))
        .route("/api/doc/{id}", get(get_document))
        .route("/api/docs/{id}", get(get_document).put(put_document))
        .route("/api/docs/{id}/archive", post(archive_document))
        .route("/api/docs/{id}/restore", post(restore_document))
        .route(
            "/api/docs/{id}/delete",
            axum::routing::delete(delete_document),
        )
        .route(
            "/api/docs/{id}/open-in-editor",
            post(open_document_in_editor),
        )
        .route(
            "/api/document-files",
            get(get_document_file).put(put_document_files),
        )
        .route(
            "/api/document-files/open-in-editor",
            post(open_document_files_in_editor),
        )
        .route("/api/decisions", get(list_decisions).post(create_decision))
        .route("/api/decisions/archived", get(list_archived_decisions))
        .route("/api/decision/{id}", get(get_decision))
        .route("/api/decisions/{id}", get(get_decision).put(put_decision))
        .route("/api/decisions/{id}/archive", post(archive_decision))
        .route("/api/decisions/{id}/restore", post(restore_decision))
        .route(
            "/api/decisions/{id}/delete",
            axum::routing::delete(delete_decision),
        )
        .route(
            "/api/decisions/{id}/open-in-editor",
            post(open_decision_in_editor),
        )
        .route("/api/decision-statuses", get(get_decision_statuses))
        .with_state(state)
}

/// Builds the router of a multiproyecto workspace server.
#[must_use]
pub fn workspace_router(state: WorkspaceApiState) -> Router {
    // Composition closure (criterion 6): when any state of the
    // workspace is gated, every state without a gate inherits the
    // effective one, so no nested project or records route can be
    // composed open beside gated siblings. Without any gate the
    // workspace is the local profile and nothing changes.
    let mut state = state;
    if let Some(gate) = state.hosted_gate_effective() {
        if state.records_state.hosted.is_none() {
            state.records_state.hosted = Some(Arc::clone(&gate));
        }
        for project_state in state.states.values_mut() {
            if project_state.hosted.is_none() {
                project_state.hosted = Some(Arc::clone(&gate));
            }
        }
    }
    let mut app = Router::new()
        .route("/", get(spa_fallback))
        .route(
            crate::interfaces::web_assets::APP_JS_PATH,
            get(crate::interfaces::web_assets::app_js),
        )
        .route(
            crate::interfaces::web_assets::WEBMCP_SHIM_PATH,
            get(crate::interfaces::web_assets::webmcp_shim),
        )
        .route(
            crate::interfaces::web_assets::SERVICE_WORKER_PATH,
            get(crate::interfaces::web_assets::service_worker),
        )
        .route(
            crate::interfaces::web_assets::SITE_MANIFEST_PATH,
            get(crate::interfaces::web_assets::site_manifest),
        )
        .route(
            crate::interfaces::web_assets::NOTICE_PATH,
            get(crate::interfaces::web_assets::legal_notice),
        )
        .route(
            crate::interfaces::web_assets::GEIST_OFL_PATH,
            get(crate::interfaces::web_assets::geist_ofl),
        )
        .route(
            crate::interfaces::web_assets::APP_CSS_PATH,
            get(crate::interfaces::web_assets::app_css),
        )
        .route(
            crate::interfaces::web_assets::FAVICON_PATH,
            get(crate::interfaces::web_assets::favicon),
        )
        .route("/api/version", get(get_version))
        .route(
            "/api/workspace",
            get(get_workspace_listing).with_state(state.clone()),
        )
        .route(
            "/api/workspace/projects",
            post(post_workspace_project).with_state(state.clone()),
        )
        .route(
            "/workspace/api/record-events",
            get(workspace_record_events).with_state(state.clone()),
        )
        .route(
            "/workspace/api/record-index",
            get(workspace_record_index).with_state(state.clone()),
        )
        .nest(
            "/workspace",
            workspace_records_router(state.records_state.clone()),
        )
        .route("/workspace/documentation", get(spa_fallback))
        .route("/workspace/documentation/{*rest}", get(spa_fallback))
        .route("/workspace/decisions", get(spa_fallback))
        .route("/workspace/decisions/{*rest}", get(spa_fallback));
    for (id, project_state) in &state.states {
        app = app.nest(&format!("/projects/{id}"), router(project_state.clone()));
    }
    app.fallback(workspace_fallback)
        .layer(Extension(state.clone()))
        .layer(middleware::from_fn_with_state(state, guard_workspace_host))
}

/// Rejects requests whose authority does not belong to this machine.
/// In a gated composition (or with `HODEI_BOARDS_HOSTED_MODE` set)
/// the workspace's own record routes also require the same
/// authentication and per-record decisions as the project router
/// (reopening criterion 6); nested project routes keep their own
/// guard inside `router`.
async fn guard_workspace_host(
    State(state): State<WorkspaceApiState>,
    headers: HeaderMap,
    mut request: axum::extract::Request,
    next: Next,
) -> Response {
    // Same HTTP/2 :authority fallback as `guard_host` (HDB-281).
    let host_owned;
    let host = match headers.get(header::HOST).and_then(|value| value.to_str().ok()) {
        Some(host) => Some(host),
        None => {
            host_owned = request
                .uri()
                .authority()
                .map(|authority| authority.as_str().to_string());
            host_owned.as_deref()
        }
    };
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    if !state.policy.accepts(host, origin) {
        return (
            StatusCode::FORBIDDEN,
            [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
            "Forbidden",
        )
            .into_response();
    }
    let gate = state.hosted_gate_effective();
    let path = request.uri().path().to_string();
    let records_route = path.starts_with("/workspace/api/");
    let listing_route = path == "/api/workspace"
        || path == "/api/version"
        || (path == "/api/workspace/projects" && request.method() == Method::POST);
    let project_route = path.starts_with("/projects/");
    if gate.is_none()
        && crate::hosted::hosted_mode_requested()
        && (records_route || listing_route || project_route)
    {
        // Hosted mode without any authorizer composed fails closed
        // instead of serving records open (criterion 6).
        return hosted_rejection(StatusCode::FORBIDDEN, "Forbidden");
    }
    let mut _request_permit: Option<crate::hosted_isolation::RequestPermit> = None;
    if let Some(gate) = &gate {
        let target: Option<(&'static str, hodei_hrn::Hrn)> = if records_route {
            let stripped = format!("/api{}", &path["/workspace".len()..]);
            hosted_route_target(gate.scope(), request.method(), &stripped, false)
        } else if listing_route {
            // The alta (POST /api/workspace/projects) writes the
            // manifest, so it needs the write action, not the read one.
            let action = if path == "/api/workspace/projects" {
                crate::authz::ACTION_WRITE_SOURCE
            } else {
                crate::authz::ACTION_READ_SOURCE
            };
            Some((action, gate.scope().source_hrn().clone()))
        } else {
            None
        };
        if let Some((action, hrn)) = target {
            let token = headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .filter(|value| !value.trim().is_empty());
            let Some(token) = token else {
                gate.audit_event(None, "hosted.request", "unauthenticated");
                return hosted_rejection(StatusCode::UNAUTHORIZED, "unauthorized");
            };
            let context = match gate.authenticate(token.trim()).await {
                Ok(context) => context,
                Err(_) => {
                    gate.audit_event(None, "hosted.request", "unauthenticated");
                    return hosted_rejection(StatusCode::UNAUTHORIZED, "unauthorized");
                }
            };
            if !gate.account_matches(&context) {
                gate.audit_event(Some(&context), "hosted.request", "tenant_mismatch");
                return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
            }
            if !gate.can(&context, action, &hrn) {
                gate.audit_event(Some(&context), "hosted.request", "denied");
                return hosted_rejection(StatusCode::FORBIDDEN, "Forbidden");
            }
            // Store confinement for the workspace records routes
            // (second HDB-33 fix wave): the records handlers share
            // the project handlers but sit outside the nested
            // project guard, so an escaped `docs/`/`decisions/`
            // (or task-family) directory under the records root
            // is refused here with the same uniform 404 before
            // any handler loads or writes through it. Nested
            // project routes keep their own guard inside `router`.
            if records_route {
                let confined = {
                    let records_project = state.records_state.project.read().expect("project lock");
                    state.records_state.store_dirs_confined(&records_project)
                };
                if !confined {
                    gate.audit_event(Some(&context), "hosted.request", "traversal_denied");
                    return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
                }
            }
            // Payload quota counts the actual body bytes here too
            // (fix wave, P2): declared oversize refuses from the
            // header, everything else is read under the bound.
            let declared_len = headers
                .get(header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok());
            let max_payload = gate.limits().max_payload_bytes;
            let payload_len = if declared_len.is_some_and(|len| len > max_payload) {
                declared_len
            } else {
                match read_bounded_body(&mut request, max_payload).await {
                    Ok(actual) => Some(actual),
                    Err(error) => {
                        gate.audit_event(Some(&context), "hosted.request", error.audit_outcome());
                        let status = StatusCode::from_u16(error.http_status())
                            .unwrap_or(StatusCode::TOO_MANY_REQUESTS);
                        return hosted_rejection(status, &error.to_string());
                    }
                }
            };
            match gate.try_acquire_request(&context, payload_len) {
                Ok(permit) => _request_permit = Some(permit),
                Err(error) => {
                    gate.audit_event(Some(&context), "hosted.request", error.audit_outcome());
                    let status = StatusCode::from_u16(error.http_status())
                        .unwrap_or(StatusCode::TOO_MANY_REQUESTS);
                    return hosted_rejection(status, &error.to_string());
                }
            }
            request.extensions_mut().insert(context);
        }
    }
    if request.method() == axum::http::Method::HEAD {
        let mut response = Response::new(axum::body::Body::empty());
        *response.status_mut() = StatusCode::NOT_FOUND;
        let headers = response.headers_mut();
        headers.insert(
            header::CACHE_CONTROL,
            "no-store, max-age=0, must-revalidate"
                .parse()
                .expect("header"),
        );
        headers.insert(header::PRAGMA, "no-cache".parse().expect("header"));
        headers.insert(header::EXPIRES, "0".parse().expect("header"));
        if gate.is_some() {
            add_hosted_security_headers(&mut response);
        }
        return response;
    }
    let mut response = next.run(request).await;
    if gate.is_some() {
        add_hosted_security_headers(&mut response);
    }
    response
}

/// Answers workspace addresses that no project route owns.
///
/// Unknown project ids and the workspace's own `/api/*` keep their
/// JSON answers; any other unknown page address serves the shell
/// (HDB-65) so the client shows its not-found view there too, and
/// unknown files keep the plain-text 404.
async fn workspace_fallback(
    method: Method,
    Extension(state): Extension<WorkspaceApiState>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path();
    if let Some(rest) = path.strip_prefix("/projects/") {
        let id = rest.split('/').next().unwrap_or_default();
        let message = state
            .projects
            .iter()
            .find(|project| project.id == id)
            .and_then(|project| project.error.clone())
            .unwrap_or_else(|| format!("Unknown workspace project: {id}"));
        return json_response(StatusCode::NOT_FOUND, json!({"error": message}));
    }
    if path == "/api" || path.starts_with("/api/") {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "A workspace project is required for this address."}),
        );
    }
    // HDB-437: serve non-entry split chunks at the workspace root.
    if method == Method::GET {
        if let Some(response) = crate::interfaces::web_assets::served_chunk_response(path) {
            return response;
        }
    }
    if method == Method::GET && !has_file_extension(path) {
        return spa_fallback().await;
    }
    not_found_response()
}

/// Lists the workspace projects with their configured names.
///
/// The manifest is re-read on every request (HDB-313): a project
/// registered through the alta endpoint appears without restarting,
/// and a root that became inaccessible since startup reports its
/// error while the healthy projects stay listed. Each readable
/// entry also carries its task prefix, per-status counts and Git
/// branch (`served` marks the projects already mounted at startup;
/// a freshly registered one needs a restart before its pages open).
async fn get_workspace_listing(State(state): State<WorkspaceApiState>) -> Response {
    let disk_projects =
        match hodei_boards_backlog::workspace::read_workspace_projects(&state.file) {
            Ok(projects) => projects,
            Err(_) => state.projects.clone(),
        };
    let projects: Vec<Value> = disk_projects
        .iter()
        .map(|project| {
            let mut entry = Map::new();
            entry.insert("id".to_string(), json!(project.id));
            entry.insert(
                "path".to_string(),
                json!(project.path.display().to_string()),
            );
            entry.insert(
                "served".to_string(),
                json!(state.states.contains_key(&project.id)),
            );
            if let Some(name) = &project.name {
                entry.insert("name".to_string(), json!(name));
            }
            if let Some(error) = &project.error {
                entry.insert("error".to_string(), json!(error));
            }
            let summary =
                hodei_boards_backlog::workspace::read_workspace_project_summary(project);
            if let Some(error) = &summary.error {
                entry.insert("error".to_string(), json!(error));
            } else {
                entry.insert("projectName".to_string(), json!(summary.name));
                if let Some(prefix) = &summary.task_prefix {
                    entry.insert("taskPrefix".to_string(), json!(prefix));
                }
                if let Some(counts) = &summary.status_counts {
                    let counts_json: Vec<Value> = counts
                        .iter()
                        .map(|(status, count)| json!([status, count]))
                        .collect();
                    entry.insert("statusCounts".to_string(), json!(counts_json));
                }
                match hodei_boards_backlog::workspace::current_git_branch(&project.path) {
                    Some(branch) => {
                        entry.insert("branch".to_string(), json!(branch));
                    }
                    None => {
                        entry.insert("branch".to_string(), Value::Null);
                    }
                }
            }
            Value::Object(entry)
        })
        .collect();
    json_response(
        StatusCode::OK,
        json!({"mode": "workspace", "projects": projects}),
    )
}

/// Writes the workspace manifest back with one more project (HDB-313).
///
/// The rewrite is built from the parsed entries (absolute paths, so
/// the meaning survives the round trip) plus the new one, and lands
/// through a same-directory temporary file renamed over the manifest,
/// so a crash mid-write never leaves a truncated manifest behind.
fn rewrite_workspace_manifest(
    file: &Path,
    projects: &[hodei_boards_backlog::workspace::WorkspaceProject],
    records_directory: &str,
) -> Result<(), String> {
    fn yaml_scalar(value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }
    let mut text = String::from("projects:\n");
    for project in projects {
        text.push_str(&format!(
            "  {}: {{path: {}, name: {}}}\n",
            project.id,
            yaml_scalar(&project.path.display().to_string()),
            yaml_scalar(project.name.as_deref().unwrap_or(&project.id)),
        ));
    }
    if records_directory != "backlog" {
        text.push_str(&format!(
            "backlog_directory: {}\n",
            yaml_scalar(records_directory)
        ));
    }
    let tmp = file.with_extension("yml.tmp");
    std::fs::write(&tmp, text).map_err(|error| error.to_string())?;
    std::fs::rename(&tmp, file).map_err(|error| error.to_string())?;
    Ok(())
}

/// Registers one authorized root as a workspace project (HDB-313).
///
/// Only a canonical path strictly inside the workspace root (the
/// folder holding the manifest) may be registered: anything outside
/// that authorized scope is refused with 403 and never written, so
/// its tasks can appear on no board or search. A path already in the
/// manifest, or an id/prefix another project already owns, is a 409
/// and writes nothing. On success the manifest gains the entry at
/// once (the listing re-reads it), while the new project's pages
/// mount at the next server start, which the response states plainly.
async fn post_workspace_project(
    State(state): State<WorkspaceApiState>,
    body: Bytes,
) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({"error": "Request body must be JSON.", "code": "PROJECT_INVALID"}),
            );
        }
    };
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let Some(path_text) = text("path").or_else(|| text("root")) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "path is required.", "code": "PROJECT_INVALID"}),
        );
    };
    let root = match std::fs::canonicalize(&state.root) {
        Ok(root) => root,
        Err(error) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": error.to_string(), "code": "PROJECT_INVALID"}),
            );
        }
    };
    let candidate = match std::fs::canonicalize(&path_text) {
        Ok(path) => path,
        Err(_) => {
            return json_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "error": format!("No project directory at {path_text}."),
                    "code": "PROJECT_NOT_FOUND",
                }),
            );
        }
    };
    if candidate == root || !candidate.starts_with(&root) {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({
                "error": "Project path is outside the authorized workspace root.",
                "code": "PROJECT_OUT_OF_SCOPE",
            }),
        );
    }
    let context =
        match hodei_boards_backlog::workspace::open_project_readonly(&candidate) {
            Ok(context) => context,
            Err(message) => {
                return json_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({"error": message, "code": "PROJECT_NOT_BACKLOG"}),
                );
            }
        };
    let parsed = match hodei_boards_backlog::workspace::read_workspace_file(&state.file) {
        Ok(parsed) => parsed,
        Err(message) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": message, "code": "PROJECT_INVALID"}),
            );
        }
    };
    if parsed.projects.iter().any(|project| {
        std::fs::canonicalize(&project.path).ok().as_ref() == Some(&candidate)
            || project.path == candidate
    }) {
        return json_response(
            StatusCode::CONFLICT,
            json!({
                "error": "That project root is already registered in this workspace.",
                "code": "PROJECT_DUPLICATE_PATH",
            }),
        );
    }
    let prefix = text("prefix")
        .unwrap_or_else(|| context.config.task_prefix.clone().unwrap_or_default())
        .to_uppercase();
    if !prefix.is_empty()
        && (prefix.len() < 2
            || prefix.len() > 10
            || !prefix.chars().all(|ch| ch.is_ascii_uppercase()))
    {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({
                "error": "Prefijo único must be 2 to 10 uppercase letters.",
                "code": "PROJECT_INVALID",
            }),
        );
    }
    let id = if prefix.is_empty() {
        candidate
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    } else {
        prefix.to_lowercase()
    };
    let valid_id = !id.is_empty()
        && id.chars().next().is_some_and(|ch| ch.is_ascii_alphanumeric())
        && id.chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    if !valid_id {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({
                "error": format!("Cannot derive a workspace project key from '{id}'."),
                "code": "PROJECT_INVALID",
            }),
        );
    }
    if parsed.projects.iter().any(|project| project.id == id) {
        return json_response(
            StatusCode::CONFLICT,
            json!({
                "error": format!("Workspace project key '{id}' is already registered."),
                "code": "PROJECT_DUPLICATE_ID",
            }),
        );
    }
    if !prefix.is_empty() {
        for project in &parsed.projects {
            if let Ok(existing) =
                hodei_boards_backlog::workspace::open_project_readonly(&project.path)
            {
                if existing.config.task_prefix.as_deref() == Some(prefix.as_str()) {
                    return json_response(
                        StatusCode::CONFLICT,
                        json!({
                            "error": format!(
                                "Task prefix '{prefix}' already belongs to project '{}'.",
                                project.id
                            ),
                            "code": "PROJECT_DUPLICATE_PREFIX",
                        }),
                    );
                }
            }
        }
    }
    let name = text("name")
        .unwrap_or_else(|| context.config.project_name.trim().to_string());
    let name = if name.is_empty() {
        context.config.project_name.clone()
    } else {
        name
    };
    let mut projects = parsed.projects.clone();
    projects.push(hodei_boards_backlog::workspace::WorkspaceProject {
        id: id.clone(),
        path: candidate.clone(),
        name: Some(name.clone()),
        error: None,
    });
    if let Err(message) =
        rewrite_workspace_manifest(&state.file, &projects, &parsed.records_directory)
    {
        return json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": message, "code": "PROJECT_INVALID"}),
        );
    }
    json_response(
        StatusCode::CREATED,
        json!({
            "id": id,
            "path": candidate.display().to_string(),
            "name": name,
            "taskPrefix": prefix,
            "restartRequired": true,
        }),
    )
}

/// Renders one workspace decision with its provenance fields.
fn decision_workspace_json(decision: &hodei_boards_backlog::decisions::Decision) -> Value {
    let mut body = decision_full_json(decision);
    if let Value::Object(map) = &mut body {
        if let Some(source_project) = &decision.source_project {
            map.insert("sourceProject".to_string(), json!(source_project));
        }
        if let Some(source_decision) = &decision.source_decision_id {
            map.insert("sourceDecisionId".to_string(), json!(source_decision));
        }
        if let Some(promotion_id) = &decision.promotion_id {
            map.insert("promotionId".to_string(), json!(promotion_id));
        }
        if let Some(origin) = &decision.source_question {
            map.insert(
                "sourceQuestion".to_string(),
                json!({"taskId": origin.task_id, "index": origin.index}),
            );
        }
    }
    body
}

/// Indexes the workspace-owned documents and decisions.
/// In a gated composition only records the verified principal may
/// read reach the index (raw content included); without a gate the
/// local profile lists every record verbatim.
async fn workspace_record_index(
    State(state): State<WorkspaceApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let project = state
        .records_state
        .project
        .read()
        .expect("project lock")
        .clone();
    let documents = DocumentStore::from_project(&project);
    let all_docs = documents.list_documents().unwrap_or_default();
    let visible_docs = match state.hosted_gate_effective() {
        Some(gate) => match context.as_ref().map(|extension| &extension.0) {
            Some(ctx) => crate::hosted::visible_documents(
                gate.authorizer().as_ref(),
                ctx,
                gate.scope(),
                &all_docs,
            ),
            None => Vec::new(),
        },
        None => all_docs,
    };
    // Shared read seam (third fix wave): in a gated composition
    // the index drops records whose canonical file escapes the
    // records root, through the same criterion as search and
    // lists, so raw content never surfaces from a planted link.
    let visible_docs: Vec<Document> = if state.hosted_gate_effective().is_some() {
        visible_docs
            .into_iter()
            .filter(|document| document_file_confined_to_root(&project, &documents, document))
            .collect()
    } else {
        visible_docs
    };
    let docs: Vec<Value> = visible_docs
        .iter()
        .map(|document| {
            json!({
                "path": document.path,
                "id": document.id,
                "title": document.title,
                "type": document.doc_type,
                "createdDate": document.created_date,
                "rawContent": document.raw_content,
            })
        })
        .collect();
    let decisions_store = DecisionStore::from_project(&project);
    let all_decisions = decisions_store.list_decisions().unwrap_or_default();
    let visible_decisions = match state.hosted_gate_effective() {
        Some(gate) => match context.as_ref().map(|extension| &extension.0) {
            Some(ctx) => crate::hosted::visible_decisions(
                gate.authorizer().as_ref(),
                ctx,
                gate.scope(),
                &all_decisions,
            ),
            None => Vec::new(),
        },
        None => all_decisions,
    };
    let visible_decisions: Vec<hodei_boards_backlog::decisions::Decision> = if state
        .hosted_gate_effective()
        .is_some()
    {
        visible_decisions
            .into_iter()
            .filter(|decision| decision_file_confined_to_root(&project, &decisions_store, decision))
            .collect()
    } else {
        visible_decisions
    };
    let decisions: Vec<Value> = visible_decisions
        .iter()
        .map(decision_workspace_json)
        .collect();
    let statuses = hodei_boards_backlog::config::decision_status_values(&project.config);
    json_response(
        StatusCode::OK,
        json!({"docs": docs, "decisions": decisions, "statuses": statuses}),
    )
}

/// Polling state of one workspace record-events stream.
///
/// The stream announces itself with a comment, then reports each
/// records change as one `changed` event after a short debounce. There
/// is no cursor and no replay: a reconnecting consumer starts from the
/// current records. A changed manifest rebinds the watcher to the new
/// records folder without an event; a manifest that no longer resolves
/// closes the stream, releasing the watcher with it.
struct RecordEventStream {
    state: WorkspaceApiState,
    backlog_path: PathBuf,
    manifest: Vec<u8>,
    signature: Vec<FileSignature>,
    started: bool,
    polls: u64,
}

fn records_signature_at(
    backlog_path: &Path,
    previous: &[FileSignature],
) -> Vec<FileSignature> {
    // HDB-307 AC4: reuse digests for files whose (mtime, len)
    // signature is unchanged since the previous poll.
    let previous_by_path: std::collections::HashMap<&str, &FileSignature> = previous
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let mut signature = Vec::new();
    for directory in ["docs", "decisions", "archive/docs", "archive/decisions"] {
        signature.extend(collect_signatures(
            &backlog_path.join(directory),
            &previous_by_path,
        ));
    }
    signature
}

impl RecordEventStream {
    fn new(state: WorkspaceApiState) -> Self {
        let backlog_path = state.root.join(&state.records_directory);
        let signature = records_signature_at(&backlog_path, &[]);
        let manifest = std::fs::read(&state.file).unwrap_or_default();
        Self {
            state,
            backlog_path,
            manifest,
            signature,
            started: false,
            polls: 0,
        }
    }

    async fn next_event(&mut self) -> Option<SseEvent> {
        if !self.started {
            self.started = true;
            return Some(SseEvent::default().comment("connected"));
        }
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            self.polls += 1;
            if self.polls % 2 == 0 {
                let current = std::fs::read(&self.state.file).unwrap_or_default();
                if current != self.manifest {
                    self.manifest = current;
                    match hodei_boards_backlog::workspace::workspace_record_location(
                        &self.state.file,
                    ) {
                        Ok(location) => {
                            self.backlog_path = location.root.join(&location.records_directory);
                            self.signature =
                                records_signature_at(&self.backlog_path, &self.signature);
                        }
                        Err(_) => return None,
                    }
                }
            }
            let signature = records_signature_at(&self.backlog_path, &self.signature);
            if signature != self.signature {
                self.signature = signature;
                tokio::time::sleep(Duration::from_millis(75)).await;
                return Some(SseEvent::default().data("changed"));
            }
        }
    }
}

/// Streams workspace record changes as server-sent events.
async fn workspace_record_events(State(state): State<WorkspaceApiState>) -> Response {
    let stream =
        futures_util::stream::unfold(RecordEventStream::new(state), |mut stream| async move {
            stream
                .next_event()
                .await
                .map(|event| (Ok::<_, std::convert::Infallible>(event), stream))
        });
    let mut response = Sse::new(stream).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-cache".parse().expect("header"));
    response
}

/// Builds the router of the local API.
///
/// The Host and Origin guard runs before every handler, so an untrusted
/// authority never reaches the domain core.
#[must_use]
pub fn router(state: LocalApiState) -> Router {
    let guarded = Router::new()
        .route("/api/version", get(get_version))
        .route("/api/capabilities", get(get_capabilities))
        .route("/api/capabilities/discover", get(get_capabilities_discover))
        .route("/api/capabilities/describe", get(get_capabilities_describe))
        .route(
            "/api/code-mode/environment",
            get(get_code_mode_environment),
        )
        .route("/api/webmcp/tools", get(webmcp::get_webmcp_tools))
        .route("/api/webmcp/session", post(webmcp::post_webmcp_session))
        .route(
            "/api/webmcp/session/revoke",
            post(webmcp::post_webmcp_session_revoke),
        )
        .route("/api/webmcp/consent", post(webmcp::post_webmcp_consent))
        .route("/api/webmcp/execute", post(webmcp::post_webmcp_execute))
        .route("/api/workspace", get(get_workspace))
        .route("/api/statuses", get(get_statuses))
        .route("/api/status", get(get_status))
        .route("/api/wake", get(wake::get_wake))
        .route("/api/wake/events", get(wake::get_wake_events))
        .route("/api/wake/ws", get(wake::get_wake_ws))
        .route("/api/init", post(init_project))
        .route("/api/open", post(open_project))
        .route("/api/config", get(get_config).put(put_config))
        .route(
            "/api/tasks",
            get(routes_tasks::list_tasks).post(create_task),
        )
        .route("/api/board/summary", get(board_summary::get_board_summary))
        .route("/api/board/cards", get(board_cards::get_board_cards))
        .route("/api/history/tasks", get(board_cards::get_history_tasks))
        .route(
            "/api/tasks/archived",
            get(routes_tasks::list_archived_tasks),
        )
        .route("/api/task/{id}", get(routes_tasks::get_task))
        .route("/api/tasks/{id}", get(routes_tasks::get_task).put(put_task))
        .route("/api/tasks/{id}/eligibility", get(get_task_eligibility))
        .route(
            "/api/tasks/{id}/semantic-explanation",
            get(get_task_semantic_explanation),
        )
        .route("/api/tasks/{id}/claim", post(post_task_claim))
        .route("/api/tasks/{id}/renew", post(post_task_claim_renew))
        .route("/api/tasks/{id}/release", post(post_task_claim_release))
        .route(
            "/api/tasks/{id}/evidence",
            get(get_task_evidence).post(post_task_evidence),
        )
        .route(
            "/api/tasks/{id}/evidence/accept",
            post(post_task_evidence_accept),
        )
        .route(
            "/api/tasks/{id}/evidence/export",
            get(get_task_evidence_export),
        )
        .route("/api/tasks/{id}/review", get(get_task_review))
        .route(
            "/api/tasks/{id}/review/open",
            post(post_task_review_open),
        )
        .route(
            "/api/tasks/{id}/review/verdict",
            post(post_task_review_verdict),
        )
        .route("/api/tasks/{id}/runs", get(get_task_run_receipts))
        .route(
            "/api/tasks/{id}/context",
            get(get_task_context).post(post_task_context),
        )
        .route(
            "/api/tasks/changes/preview",
            post(post_task_changes_preview),
        )
        .route("/api/tasks/changes/apply", post(post_task_changes_apply))
        .route("/api/tasks/changes/draft", post(post_task_changes_draft))
        .route("/api/tasks/changes/redo", post(post_task_changes_redo))
        .route("/api/tasks/changes/withdraw", post(post_task_changes_withdraw))
        .route("/api/tasks/changes", get(get_tasks_changes_list))
        .route(
            "/api/tasks/changes/{token}/review",
            get(get_task_change_review),
        )
        .route(
            "/api/tasks/changes/{token}/take-review",
            post(post_task_change_take_review),
        )
        .route("/api/tasks/changes/{token}", get(get_task_change))
        .route("/api/executions", get(get_executions_list))
        .route("/api/executions/issue", post(post_execution_issue))
        .route("/api/executions/deliver", post(post_execution_deliver))
        .route(
            "/api/executions/reconcile",
            post(post_execution_reconcile),
        )
        .route(
            "/api/executions/{request_id}",
            get(get_execution_read),
        )
        .route("/api/work/my-work", get(get_work_my_work))
        .route("/api/work/next", get(get_work_next))
        .route("/api/work/statistics", get(get_work_statistics))
        .route(
            "/api/work/statistics/collection",
            get(get_work_statistics_collection),
        )
        .route("/api/work/shell", get(get_work_shell))
        .route("/api/work/scope", post(post_work_scope))
        .route("/api/work/sources", get(get_work_sources))
        .route(
            "/api/work/saved-queries",
            get(get_work_saved_queries).post(post_work_saved_query),
        )
        .route(
            "/api/work/saved-queries/{id}/execute",
            get(get_work_saved_query_execute),
        )
        .route(
            "/api/work/saved-queries/{id}",
            axum::routing::delete(delete_work_saved_query),
        )
        .route("/api/work/projects", get(get_work_projects))
        .route("/api/work/projects/detail", get(get_work_project_detail))
        .route(
            "/api/work/projects/refresh",
            post(post_work_project_refresh),
        )
        .route("/api/work/portfolio", get(get_work_portfolio))
        .route("/api/work/portfolio/edit", post(post_work_portfolio_edit))
        .route("/api/work/open", get(get_work_open))
        .route("/api/work/backlog", get(get_work_backlog))
        .route("/api/work/iteration", get(get_work_iteration))
        .route(
            "/api/work/team-plan/preview",
            post(post_work_team_plan_preview),
        )
        .route("/api/work/team-plan/apply", post(post_work_team_plan_apply))
        .route("/api/work/hierarchy/{id}", get(get_work_hierarchy))
        .route("/api/work/tasks/{id}/panels", get(get_work_panels))
        .route("/api/work/tasks/{id}/dossier", get(get_work_dossier))
        .route("/api/work/library", get(get_work_library))
        .route(
            "/api/work/library/import",
            post(post_work_library_import),
        )
        .route("/api/sync/lanes", get(get_sync_lanes))
        .route(
            "/api/sync/worktree/start",
            post(post_sync_worktree_start),
        )
        .route(
            "/api/sync/worktree/cleanup",
            post(post_sync_worktree_cleanup),
        )
        .route(
            "/api/sync/worktree/inspect",
            get(get_sync_worktree_inspect),
        )
        .route(
            "/api/work/tasks/{id}/references",
            get(get_work_task_references),
        )
        .route(
            "/api/work/tasks/{id}/attachments/{name}",
            get(get_work_task_attachment),
        )
        .route("/hodei/projects", get(hodei_projects_page))
        .route("/hodei/projects.js", get(hodei_projects_script))
        .route("/hodei/changes.js", get(hodei_changes_script))
        .route("/hodei/changes/{token}", get(hodei_change_page))
        .route("/api/tasks/{id}/archive", post(archive_task))
        .route("/api/tasks/{id}/restore", post(restore_task))
        .route("/api/tasks/{id}/delete", axum::routing::delete(delete_task))
        .route("/api/tasks/{id}/demote", post(demote_task))
        .route("/api/lifecycle/impact", get(get_lifecycle_impact))
        .route("/api/lifecycle/delete", post(post_lifecycle_delete_confirmed))
        .route("/api/tasks/{id}/promote-answer", post(promote_answer))
        .route("/api/tasks/reorder", post(reorder_tasks))
        .route("/api/tasks/move", post(move_tasks))
        .route("/api/tasks/cleanup", get(get_cleanup_preview))
        .route("/api/tasks/cleanup/execute", post(execute_cleanup))
        .route("/api/tasks/diagnostics", get(get_doctor_diagnostics))
        .route(
            "/api/tasks/duplicates",
            get(get_duplicate_tasks).post(repair_duplicate_tasks),
        )
        .route("/api/drafts", get(routes_tasks::list_drafts))
        .route("/api/drafts/{id}/promote", post(promote_draft))
        .route(
            "/api/milestones",
            get(list_milestones).post(create_milestone),
        )
        .route("/api/milestones/archived", get(list_archived_milestones))
        .route(
            "/api/milestones/{id}",
            get(get_milestone)
                .put(put_milestone)
                .delete(delete_milestone),
        )
        .route("/api/milestones/{id}/archive", post(archive_milestone))
        .route("/api/milestones/{id}/restore", post(restore_milestone))
        .route("/api/decision-statuses", get(get_decision_statuses))
        .route("/api/docs", get(list_documents).post(create_document))
        .route("/api/docs/archived", get(list_archived_documents))
        .route("/api/doc/{id}", get(get_document))
        .route("/api/docs/{id}", get(get_document).put(put_document))
        .route("/api/docs/{id}/archive", post(archive_document))
        .route("/api/docs/{id}/restore", post(restore_document))
        .route(
            "/api/docs/{id}/delete",
            axum::routing::delete(delete_document),
        )
        .route(
            "/api/docs/{id}/open-in-editor",
            post(open_document_in_editor),
        )
        .route(
            "/api/document-files",
            get(get_document_file).put(put_document_files),
        )
        .route(
            "/api/document-files/open-in-editor",
            post(open_document_files_in_editor),
        )
        .route("/api/decisions", get(list_decisions).post(create_decision))
        .route("/api/decisions/archived", get(list_archived_decisions))
        .route("/api/decision/{id}", get(get_decision))
        .route("/api/decisions/{id}", get(get_decision).put(put_decision))
        .route("/api/decisions/{id}/archive", post(archive_decision))
        .route("/api/decisions/{id}/restore", post(restore_decision))
        .route(
            "/api/decisions/{id}/delete",
            axum::routing::delete(delete_decision),
        )
        .route(
            "/api/decisions/{id}/open-in-editor",
            post(open_decision_in_editor),
        )
        .route("/api/overview", get(get_project_overview))
        .route(
            "/api/decisions/{id}/move-to-workspace",
            post(move_decision_to_workspace),
        )
        .route("/api/statistics", get(get_statistics))
        .route("/api/search", get(search))
        .route("/api/project-file", get(read_project_file))
        .route(
            "/api/project-file/open-in-editor",
            post(open_project_file_in_editor),
        )
        .route("/ws", get(websocket))
        .route("/", get(root_or_websocket))
        .route("/tasks", get(spa_fallback))
        .route("/tasks/{*rest}", get(spa_fallback))
        .route("/board", get(spa_fallback))
        .route("/board/{*rest}", get(spa_fallback))
        .route("/milestones", get(spa_fallback))
        .route("/drafts", get(spa_fallback))
        .route("/documentation", get(spa_fallback))
        .route("/documentation/{*rest}", get(spa_fallback))
        .route("/decisions", get(spa_fallback))
        .route("/decisions/{*rest}", get(spa_fallback))
        .route("/statistics", get(spa_fallback))
        .route("/settings", get(spa_fallback))
        .route("/archived", get(spa_fallback))
        .route("/my-work", get(spa_fallback))
        .route(
            crate::interfaces::web_assets::APP_JS_PATH,
            get(crate::interfaces::web_assets::app_js),
        )
        .route(
            crate::interfaces::web_assets::WEBMCP_SHIM_PATH,
            get(crate::interfaces::web_assets::webmcp_shim),
        )
        .route(
            crate::interfaces::web_assets::SERVICE_WORKER_PATH,
            get(crate::interfaces::web_assets::service_worker),
        )
        .route(
            crate::interfaces::web_assets::SITE_MANIFEST_PATH,
            get(crate::interfaces::web_assets::site_manifest),
        )
        .route(
            crate::interfaces::web_assets::NOTICE_PATH,
            get(crate::interfaces::web_assets::legal_notice),
        )
        .route(
            crate::interfaces::web_assets::GEIST_OFL_PATH,
            get(crate::interfaces::web_assets::geist_ofl),
        )
        .route(
            crate::interfaces::web_assets::APP_CSS_PATH,
            get(crate::interfaces::web_assets::app_css),
        )
        .route(
            crate::interfaces::web_assets::FAVICON_PATH,
            get(crate::interfaces::web_assets::favicon),
        )
        .route("/assets/{*path}", get(get_asset))
        .method_not_allowed_fallback(method_not_found)
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            idempotency_guard,
        ))
        .layer(middleware::from_fn_with_state(state.clone(), guard_host));

    // Ops endpoints live outside the host guard: they carry no records
    // and no secrets, and orchestrator probes cannot always present a
    // local Host authority. Readiness still fails closed on the store.
    let ops = Router::new()
        .route("/healthz", get(get_healthz))
        .route("/readyz", get(get_readyz))
        .route("/metrics", get(get_metrics))
        .route("/api/metrics", get(get_metrics));
    guarded.merge(ops).with_state(state)
}

/// Rejects requests whose authority does not belong to this machine.
/// Maps one compat-API route to its hosted decision target.
///
/// Returns `None` for the public SPA shell (index page and bundle
/// assets carry no records). Project attachments under `/assets/`
/// and every `/api/` route are gated: single-record routes decide on
/// that record's HRN inside the trusted scope, collection and batch
/// routes decide on the trusted source. Per-record filtering of
/// lists still happens in the handlers before serialization.
fn hosted_route_target(
    scope: &crate::hosted::TrustedScope,
    method: &axum::http::Method,
    path: &str,
    asks_websocket: bool,
) -> Option<(&'static str, hodei_hrn::Hrn)> {
    use crate::hosted::{
        scoped_hrn, ACTION_READ_DECISION, ACTION_READ_DOCUMENT, ACTION_WRITE_DECISION,
        ACTION_WRITE_DOCUMENT, ENTITY_DECISION, ENTITY_DOCUMENT, ENTITY_TASK,
    };
    let read = matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD);
    let source = scope.source_hrn().clone();
    // HDB-288 WebMCP bridge: one web principal, no second channel.
    // Every bridge route rides the source read decision at the
    // guard, exactly like a GUI read; the execute handler re-checks
    // the source write decision (and, for an existing record, the
    // per-record write gate) before any mutating tool runs, so a
    // read-only principal can search but can never mutate through
    // the bridge.
    if path.starts_with("/api/webmcp/") {
        return Some((crate::authz::ACTION_READ_SOURCE, source));
    }
    if asks_websocket || path == "/ws" {
        return Some((crate::authz::ACTION_READ_SOURCE, source));
    }
    if path.starts_with("/assets/") {
        return Some((
            if read {
                crate::authz::ACTION_READ_SOURCE
            } else {
                crate::authz::ACTION_WRITE_SOURCE
            },
            source,
        ));
    }
    if !path.starts_with("/api/") {
        return None;
    }
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let collection = |read: bool| {
        if read {
            crate::authz::ACTION_READ_SOURCE
        } else {
            crate::authz::ACTION_WRITE_SOURCE
        }
    };
    match segments.get(1).copied() {
        Some("tasks") | Some("task") => {
            let literal = matches!(
                segments.get(2).copied(),
                Some(
                    "reorder" | "move" | "cleanup" | "diagnostics" | "duplicates" | "changes"
                        | "archived"
                )
            );
            match (literal, segments.get(2).copied()) {
                (false, Some(id)) => scoped_hrn(scope, ENTITY_TASK, id).map(|hrn| {
                    (
                        if read {
                            crate::authz::ACTION_READ
                        } else {
                            crate::authz::ACTION_WRITE
                        },
                        hrn,
                    )
                }),
                _ => Some((collection(read), source)),
            }
        }
        Some("docs") | Some("doc") => match segments.get(2).copied() {
            Some("archived") => Some((collection(read), source)),
            Some(id) => scoped_hrn(scope, ENTITY_DOCUMENT, id).map(|hrn| {
                (
                    if read {
                        ACTION_READ_DOCUMENT
                    } else {
                        ACTION_WRITE_DOCUMENT
                    },
                    hrn,
                )
            }),
            None => Some((collection(read), source)),
        },
        Some("decisions") | Some("decision") => match segments.get(2).copied() {
            Some("archived") => Some((collection(read), source)),
            Some(id) => scoped_hrn(scope, ENTITY_DECISION, id).map(|hrn| {
                (
                    if read {
                        ACTION_READ_DECISION
                    } else {
                        ACTION_WRITE_DECISION
                    },
                    hrn,
                )
            }),
            None => Some((collection(read), source)),
        },
        Some("drafts") => match segments.get(2).copied() {
            Some(id) if !read => {
                scoped_hrn(scope, ENTITY_TASK, id).map(|hrn| (crate::authz::ACTION_WRITE, hrn))
            }
            _ => Some((collection(read), source)),
        },
        _ => Some((collection(read), source)),
    }
}

/// Adds the hosted-profile browser hardening headers (HDB-33):
/// scripts only from self, no plugins/objects, no framing, no
/// sniffing. Applied only when a gate is composed, so local
/// responses stay byte-identical to the oracle surface.
fn add_hosted_security_headers(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data:; font-src 'self' data:; connect-src 'self' ws: wss:; \
         worker-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"
            .parse()
            .expect("csp header"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        "nosniff".parse().expect("nosniff header"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        "no-referrer".parse().expect("referrer header"),
    );
}

/// Builds the plain-text body of a hosted guard rejection. The
/// rejection carries the same browser hardening headers as every
/// other hosted response (HDB-33 fix wave, P3): a bare text/plain
/// refusal must not become a headerless downgrade surface.
fn hosted_rejection(status: StatusCode, message: &str) -> Response {
    let mut response = (
        status,
        [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
        message.to_string(),
    )
        .into_response();
    add_hosted_security_headers(&mut response);
    response
}

/// Reads the actual request body under the hosted payload bound
/// (HDB-33 fix wave, P2) and puts the buffered bytes back for the
/// handler. The count is over the real frames, so a chunked body
/// without Content-Length — or a header that understates the
/// upload — is charged by what arrives, never by what was
/// declared. Collection stops at the bound: an oversized or
/// aborted upload fails closed with
/// [`crate::hosted_isolation::QuotaError::PayloadTooLarge`]
/// before the handler runs, so nothing is ever written from it.
/// Memory stays bounded by the configured limit plus one frame.
async fn read_bounded_body(
    request: &mut axum::extract::Request,
    max_payload_bytes: u64,
) -> Result<u64, crate::hosted_isolation::QuotaError> {
    let limit = usize::try_from(max_payload_bytes).unwrap_or(usize::MAX);
    let body = std::mem::take(request.body_mut());
    match axum::body::to_bytes(body, limit).await {
        Ok(bytes) => {
            let len = bytes.len() as u64;
            *request.body_mut() = axum::body::Body::from(bytes);
            Ok(len)
        }
        Err(_) => Err(crate::hosted_isolation::QuotaError::PayloadTooLarge),
    }
}

/// Uniform retry keys for HTTP mutations carrying an
/// `Idempotency-Key` header: the first successful JSON mutation
/// records its status, content type and body in the project
/// ledger, a matching retry replays them without re-running the
/// handler, and the same key with different content is a typed
/// `IDEMPOTENCY_CONFLICT` that applies nothing. Requests without
/// the header, safe methods and non-JSON bodies pass through
/// untouched (the body is only buffered for keyed mutations).
async fn idempotency_guard(
    State(state): State<LocalApiState>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let key = request
        .headers()
        .get("Idempotency-Key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let mutating = matches!(
        method,
        axum::http::Method::POST
            | axum::http::Method::PUT
            | axum::http::Method::PATCH
            | axum::http::Method::DELETE
    );
    // The WebMCP bridge keeps its own consent digest and create
    // intent; a ledger key there would fingerprint the single-use
    // permit instead of the mutation, so it passes through.
    let Some(key) = key.filter(|_| {
        mutating && path.starts_with("/api/") && !path.starts_with("/api/webmcp/")
    }) else {
        return next.run(request).await;
    };
    let scope_actor = request
        .extensions()
        .get::<VerifiedContext>()
        .map(|context| {
            crate::idempotency::normalize_actor(context.principal().subject().as_str())
        })
        .unwrap_or_default();
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, 32 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({
                    "error": "Request body could not be read for the idempotency check.",
                    "code": "IDEMPOTENCY_BODY_UNREADABLE",
                    "nextAction": "Resend the mutation without the Idempotency-Key header, or with a smaller JSON body."
                }),
            );
        }
    };
    let parsed_body: Option<Value> = if bytes.is_empty() {
        Some(Value::Null)
    } else {
        serde_json::from_slice(&bytes).ok()
    };
    let rebuild = |parts: axum::http::request::Parts, bytes: Bytes| {
        let mut rebuilt = axum::extract::Request::new(axum::body::Body::from(bytes));
        *rebuilt.method_mut() = parts.method;
        *rebuilt.uri_mut() = parts.uri;
        *rebuilt.headers_mut() = parts.headers;
        *rebuilt.extensions_mut() = parts.extensions;
        rebuilt
    };
    let Some(parsed_body) = parsed_body else {
        return next.run(rebuild(parts, bytes)).await;
    };
    let operation = format!("api:{method}:{path}");
    // The query string is content: two calls to one route with
    // different queries are different mutations even under one
    // key, so it joins the fingerprint (the operation identity
    // stays the route, matching how handlers read the query).
    let fingerprint = crate::idempotency::fingerprint(&json!({
        "method": method.as_str(),
        "path": path,
        "query": parts.uri.query().unwrap_or_default(),
        "body": parsed_body,
    }));
    let ledger = {
        let project = state.project.read().expect("project lock");
        crate::idempotency::Ledger::for_backlog(&project.backlog_path)
    };
    // Serialize lookup+dispatch+store under the ledger lock so
    // concurrent requests with the same scoped key cannot both
    // pass the lookup and apply their effects twice. Acquiring
    // spins on a file lock, so it runs on the blocking pool:
    // holding it across the handler await must never park an
    // executor thread (which would deadlock a current-thread
    // runtime against the suspended first request).
    let hold_ledger = ledger.clone();
    let hold = match tokio::task::spawn_blocking(move || hold_ledger.acquire_hold()).await {
        Ok(Ok(hold)) => hold,
        Ok(Err(error)) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": format!("idempotency ledger: {error}"), "code": "IDEMPOTENCY_LEDGER_ERROR"}),
            );
        }
        Err(_) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": "idempotency ledger: lock acquisition task failed", "code": "IDEMPOTENCY_LEDGER_ERROR"}),
            );
        }
    };
    match ledger.lookup(&operation, &scope_actor, &key) {
        Ok(Some(found)) if found.fingerprint == fingerprint => {
            let status = StatusCode::from_u16(
                found
                    .result
                    .get("status")
                    .and_then(Value::as_u64)
                    .unwrap_or(200) as u16,
            )
            .unwrap_or(StatusCode::OK);
            let content_type = found
                .result
                .get("contentType")
                .and_then(Value::as_str)
                .unwrap_or("application/json;charset=utf-8")
                .to_string();
            let replay_body = found
                .result
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            return Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .body(axum::body::Body::from(replay_body))
                .unwrap_or_else(|_| {
                    json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": "replay failed"}))
                });
        }
        Ok(Some(_)) => {
            return json_response(
                StatusCode::CONFLICT,
                json!({
                    "error": format!("The Idempotency-Key '{key}' was already used with different content for {operation}."),
                    "code": crate::idempotency::CONFLICT_CODE,
                    "nextAction": crate::idempotency::CONFLICT_NEXT_ACTION,
                }),
            );
        }
        Ok(None) => {}
        Err(error) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": format!("idempotency ledger: {error}"), "code": "IDEMPOTENCY_LEDGER_ERROR"}),
            );
        }
    }
    let response = next.run(rebuild(parts, bytes)).await;
    let status = response.status();
    if !status.is_success() {
        return response;
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024 * 1024).await else {
        return json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "response could not be recorded for idempotent replay", "code": "IDEMPOTENCY_RECEIPT_FAILED"}),
        );
    };
    let record = crate::idempotency::Record {
        operation,
        scope_actor,
        key,
        fingerprint,
        result: json!({
            "status": status.as_u16(),
            "contentType": content_type,
            "body": String::from_utf8_lossy(&bytes).into_owned(),
        }),
    };
    let mut rebuilt_response = Response::builder()
        .status(status)
        .body(axum::body::Body::from(bytes))
        .unwrap_or_else(|_| {
            json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": "response failed"}))
        });
    if let Some(content_type) = parts.headers.get(header::CONTENT_TYPE) {
        rebuilt_response.headers_mut().insert(header::CONTENT_TYPE, content_type.clone());
    }
    if let Err(error) = ledger.store_locked(&record, &hold) {
        eprintln!(
            "warning: mutation succeeded but its idempotency receipt could not be recorded ({error})"
        );
        rebuilt_response.headers_mut().insert(
            "x-idempotency-receipt",
            header::HeaderValue::from_static("error"),
        );
    }
    rebuilt_response
}

async fn guard_host(
    State(state): State<LocalApiState>,
    headers: HeaderMap,
    mut request: axum::extract::Request,
    next: Next,
) -> Response {
    // HTTP/2 carries the authority as :authority (the request URI
    // authority) without a Host header; both name the same target
    // authority the allowlist checks (HDB-281 team TLS listener).
    let host_owned;
    let host = match headers.get(header::HOST).and_then(|value| value.to_str().ok()) {
        Some(host) => Some(host),
        None => {
            host_owned = request
                .uri()
                .authority()
                .map(|authority| authority.as_str().to_string());
            host_owned.as_deref()
        }
    };
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    if !state.policy.accepts(host, origin) {
        if state.hosted.is_some() {
            return hosted_rejection(StatusCode::FORBIDDEN, "Forbidden");
        }
        return (
            StatusCode::FORBIDDEN,
            [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
            "Forbidden",
        )
            .into_response();
    }
    // Held across the handler future: dropping (completion or
    // cancellation) releases the tenant concurrency slot.
    let mut _request_permit: Option<crate::hosted_isolation::RequestPermit> = None;
    if let Some(gate) = &state.hosted {
        let asks_websocket = headers
            .get(header::UPGRADE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
        let target = hosted_route_target(
            gate.scope(),
            request.method(),
            request.uri().path(),
            asks_websocket,
        );
        if target.is_some() {
            let token = headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .filter(|value| !value.trim().is_empty());
            let Some(token) = token else {
                gate.audit_event(None, "hosted.request", "unauthenticated");
                return hosted_rejection(StatusCode::UNAUTHORIZED, "unauthorized");
            };
            let context = match gate.authenticate(token.trim()).await {
                Ok(context) => context,
                Err(_) => {
                    gate.audit_event(None, "hosted.request", "unauthenticated");
                    return hosted_rejection(StatusCode::UNAUTHORIZED, "unauthorized");
                }
            };
            if !gate.account_matches(&context) {
                gate.audit_event(Some(&context), "hosted.request", "tenant_mismatch");
                return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
            }
            let Some((action, hrn)) = target else {
                return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
            };
            if !gate.can(&context, action, &hrn) {
                gate.audit_event(Some(&context), "hosted.request", "denied");
                return hosted_rejection(StatusCode::FORBIDDEN, "Forbidden");
            }
            // Task-store confinement (HDB-33 fix wave, P1): when a
            // store directory of the task family canonicalizes
            // outside the project root, every gated route answers
            // the same uniform 404 before any handler can load,
            // write or lock through the planted symlink. Local
            // profiles never reach this branch.
            let store_confined = {
                let project = state.project.read().expect("project lock");
                state.hosted_task_store_confined(&project)
            };
            if !store_confined {
                gate.audit_event(Some(&context), "hosted.request", "traversal_denied");
                return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
            }
            // Per-tenant quota (HDB-33): payload, rate and
            // concurrency are charged to the verified account
            // before the handler runs; rejection is clean and has
            // no partial effect on the corpus. The payload charge
            // counts the actual body bytes (fix wave, P2): a
            // declared oversize is refused from the header alone,
            // anything else is read under the bound first, so a
            // chunked or understated upload cannot slip past.
            let declared_len = headers
                .get(header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok());
            let max_payload = gate.limits().max_payload_bytes;
            let payload_len = if declared_len.is_some_and(|len| len > max_payload) {
                declared_len
            } else {
                match read_bounded_body(&mut request, max_payload).await {
                    Ok(actual) => Some(actual),
                    Err(error) => {
                        gate.audit_event(Some(&context), "hosted.request", error.audit_outcome());
                        let status = StatusCode::from_u16(error.http_status())
                            .unwrap_or(StatusCode::TOO_MANY_REQUESTS);
                        return hosted_rejection(status, &error.to_string());
                    }
                }
            };
            match gate.try_acquire_request(&context, payload_len) {
                Ok(permit) => _request_permit = Some(permit),
                Err(error) => {
                    gate.audit_event(Some(&context), "hosted.request", error.audit_outcome());
                    let status = StatusCode::from_u16(error.http_status())
                        .unwrap_or(StatusCode::TOO_MANY_REQUESTS);
                    return hosted_rejection(status, &error.to_string());
                }
            }
            request.extensions_mut().insert(context);
        }
    }
    if request.method() == axum::http::Method::HEAD {
        let mut response = Response::new(axum::body::Body::empty());
        *response.status_mut() = StatusCode::NOT_FOUND;
        let headers = response.headers_mut();
        headers.insert(
            header::CACHE_CONTROL,
            "no-store, max-age=0, must-revalidate"
                .parse()
                .expect("header"),
        );
        headers.insert(header::PRAGMA, "no-cache".parse().expect("header"));
        headers.insert(header::EXPIRES, "0".parse().expect("header"));
        if state.hosted.is_some() {
            add_hosted_security_headers(&mut response);
        }
        return response;
    }
    let request_path = request.uri().path().to_string();
    let request_method = request.method().clone();
    let is_mutation = matches!(
        request_method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) && is_api_path(effective_page_path(&request_path));
    if is_mutation {
        state.invalidate_read_flights();
        let mut response = next.run(request).await;
        state.invalidate_read_flights();
        if state.hosted.is_some() {
            add_hosted_security_headers(&mut response);
        }
        return response;
    }

    let asks_websocket = headers
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let can_coalesce = request_method == Method::GET
        && !asks_websocket
        && read_coalescer::is_coalescible_read_path(effective_page_path(&request_path));
    if can_coalesce {
        let query = request
            .uri()
            .query()
            .map(|q| format!("?{q}"))
            .unwrap_or_default();
        let flight_key = read_coalescer::ReadFlightKey {
            scope: state.read_scope_key(),
            session: read_coalescer::session_isolation_key(
                &headers,
                request.extensions().get::<VerifiedContext>(),
            ),
            revision: state.read_coalescer.revision(),
            target: format!("GET {request_path}{query}"),
        };
        let mut response = match state.read_coalescer.acquire(flight_key) {
            read_coalescer::FlightLease::Leader(guard) => {
                let raw = next.run(request).await;
                match read_coalescer::buffer_response(raw).await {
                    Ok(snapshot) => {
                        guard.complete(snapshot.clone());
                        snapshot.into_response()
                    }
                    Err(err_response) => {
                        drop(guard);
                        err_response
                    }
                }
            }
            read_coalescer::FlightLease::Follower(rx) => {
                match read_coalescer::ReadCoalescer::wait(rx).await {
                    read_coalescer::FollowerResult::Response(snapshot) => snapshot.into_response(),
                    read_coalescer::FollowerResult::Aborted => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
                        "Concurrent read aborted; retry",
                    )
                        .into_response(),
                }
            }
        };
        if state.hosted.is_some() {
            add_hosted_security_headers(&mut response);
        }
        return response;
    }

    let mut response = next.run(request).await;
    if state.hosted.is_some() {
        add_hosted_security_headers(&mut response);
    }
    response
}

/// Returns the path a nested project router actually sees: under
/// `/projects/{id}` the project owns everything after the id, so
/// `/projects/alpha/api/nope` is that project's `/api/nope`
/// (HDB-65). Single-project paths pass through unchanged.
fn effective_page_path(path: &str) -> &str {
    if let Some(rest) = path.strip_prefix("/projects/") {
        if let Some(index) = rest.find('/') {
            return &path["/projects/".len() + index..];
        }
    }
    path
}

/// Reports whether the effective path names an API route.
fn is_api_path(effective_path: &str) -> bool {
    effective_path == "/api" || effective_path.starts_with("/api/")
}

/// Reports whether the last segment of the effective path carries a
/// file extension, so unknown assets keep their plain 404 while
/// page-like addresses (HDB-65) can serve the shell.
fn has_file_extension(effective_path: &str) -> bool {
    effective_path
        .rsplit('/')
        .next()
        .is_some_and(|segment| segment.contains('.'))
}

/// Answers an unknown route (HDB-65): an unknown `/api/*` address
/// keeps a JSON 404, an unknown file keeps the plain-text 404, and
/// any other unknown page address serves the shell with 200 so the
/// client can show its not-found view with a way back to Tasks
/// instead of the bare `Not Found` dead end. Non-GET methods keep
/// the plain 404.
async fn not_found(method: Method, OriginalUri(uri): OriginalUri) -> Response {
    let effective = effective_page_path(uri.path());
    // HDB-437: non-entry split chunks have no explicit route; the
    // project-mounted segment is already stripped in `effective`.
    if method == Method::GET {
        if let Some(response) = crate::interfaces::web_assets::served_chunk_response(effective) {
            return response;
        }
    }
    if is_api_path(effective) {
        return error_response(StatusCode::NOT_FOUND, "Not Found");
    }
    if method == Method::GET && !has_file_extension(effective) {
        return spa_fallback().await;
    }
    not_found_response()
}

/// Answers a known route with an unsupported method like the oracle router.
async fn method_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
        "Not Found",
    )
        .into_response()
}

/// Builds the text/plain 404 answer without crossing an await point.
fn not_found_response() -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CONTENT_TYPE, "text/plain;charset=utf-8".to_string()),
            (
                header::CACHE_CONTROL,
                "no-store, max-age=0, must-revalidate".to_string(),
            ),
            (header::PRAGMA, "no-cache".to_string()),
            (header::EXPIRES, "0".to_string()),
        ],
        "Not Found",
    )
        .into_response()
}

/// Serves the single-page application shell.
async fn spa_fallback() -> Response {
    crate::interfaces::web_assets::index_response()
}

/// Reports the version of the local API.
async fn get_version() -> Response {
    json_response(
        StatusCode::OK,
        json!({ "version": crate::build_info::VERSION }),
    )
}

/// Declares the serving profile and capabilities of this binary. The
/// hosted HTTP router has no standalone server entry in this binary
/// and the hosted PostgreSQL journal remains behind its Cargo feature,
/// so both report false for the process that answers here.
async fn get_capabilities() -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "version": crate::build_info::VERSION,
            "revision": crate::build_info::GIT_REVISION,
            "profile": crate::build_info::BUILD_PROFILE,
            "servingProfile": "local",
            "capabilities": {
                "browserApi": true,
                "embeddedClient": true,
                "mcpStdio": true,
                "hostedHttpServer": false,
                "hostedPostgresServer": false,
                "operator": false
            },
            "requires": { "artifacts": false, "factory": false, "graph": false },
            "persistence": {
                "localProfile": "sqlite-journal",
                "hostedProfile": "postgres-behind-hosted-postgres-feature"
            }
        }),
    )
}

/// Builds a discovery request from query parameters for the local
/// API (HDB-89). This server is the local profile, so the profile is
/// always local here; invalid enum or version values answer 400
/// instead of being silently ignored.
fn capability_request(
    pairs: &[(String, String)],
) -> Result<crate::capabilities::DiscoveryRequest, Response> {
    let mut request =
        crate::capabilities::DiscoveryRequest::new(crate::capabilities::Profile::Local);
    request.actor = query_first(pairs, "actor").filter(|value| !value.trim().is_empty());
    if let Some(raw) = query_first(pairs, "permission") {
        let permission = crate::capabilities::Permission::parse(&raw).ok_or_else(|| {
            error_response(StatusCode::BAD_REQUEST, "permission must be read or write")
        })?;
        request.presented = Some(permission);
    }
    if let Some(raw) = query_first(pairs, "surface") {
        request.surface = Some(crate::capabilities::Surface::parse(&raw).ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                "surface must be cli, mcp or webmcp",
            )
        })?);
    }
    if let Some(raw) = query_first(pairs, "version") {
        request.version = raw.trim().parse::<u32>().map_err(|_| {
            error_response(
                StatusCode::BAD_REQUEST,
                "version must be a non-negative integer",
            )
        })?;
    }
    Ok(request)
}

/// Lists the capabilities available to the requesting actor on this
/// local profile (HDB-89): the same versioned discovery document the
/// CLI and MCP surfaces return.
async fn get_capabilities_discover(RawQuery(raw_query): RawQuery) -> Response {
    let pairs = query_pairs(raw_query.as_deref());
    match capability_request(&pairs) {
        Ok(request) => json_response(StatusCode::OK, crate::capabilities::discover(&request)),
        Err(response) => response,
    }
}

/// Describes one capability for the requesting actor (HDB-89):
/// 200 when available, 404 when absent (unknown id, not on that
/// surface, unsupported version) and 403 when denied. Absent and
/// denied stay distinct so a browser client never has to guess
/// whether the tool exists.
async fn get_capabilities_describe(RawQuery(raw_query): RawQuery) -> Response {
    let pairs = query_pairs(raw_query.as_deref());
    let Some(id) = query_first(&pairs, "id").filter(|value| !value.trim().is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "id query parameter is required");
    };
    let request = match capability_request(&pairs) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let description = crate::capabilities::describe(&id, &request);
    let status = match description.status {
        crate::capabilities::DescribeStatus::Available => StatusCode::OK,
        crate::capabilities::DescribeStatus::Absent => StatusCode::NOT_FOUND,
        crate::capabilities::DescribeStatus::Denied => StatusCode::FORBIDDEN,
    };
    json_response(status, description.document)
}

/// Probes the Code Mode executor environment without running any
/// recipe (HDB-331 / R9-19): the same `check_environment` gate the
/// team worker applies before admitting a run. The JSON console
/// exposes Code Mode only when this report is `ready`; otherwise
/// it declares the executor unavailable with its stable reasons
/// and never substitutes a local in-process execution.
fn code_mode_environment_document(executor: &crate::code_mode::PodmanExecutor) -> Value {
    let mut document = executor.check_environment().to_json();
    if let Value::Object(map) = &mut document {
        map.insert("executor".to_string(), json!("podman"));
    }
    document
}

/// Reports the Code Mode executor environment of this process
/// (HDB-331 / R9-19). Read-only probe: presence and version of the
/// `podman` binary, rootless mode and the pinned image digest —
/// no recipe runs here and nothing is pulled.
async fn get_code_mode_environment() -> Response {
    json_response(
        StatusCode::OK,
        code_mode_environment_document(&crate::code_mode::PodmanExecutor::detect()),
    )
}

/// Process start instant backing the ops uptime gauge.
static PROCESS_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn process_start() -> std::time::Instant {
    *PROCESS_START.get_or_init(std::time::Instant::now)
}

fn store_probe(state: &LocalApiState) -> bool {
    let project = state.project.read().expect("project lock");
    crate::task_execution::probe_local_store(&project).is_ok()
}

/// Liveness: the process is serving. It never claims the authority
/// (project plus operational store) has been recovered.
async fn get_healthz() -> Response {
    json_response(StatusCode::OK, json!({ "status": "ok" }))
}

/// Readiness: 200 only when the project is initialized and the local
/// operational store opens. A corrupt or unreadable store answers 503
/// with a value-free reason instead of a false ready.
async fn get_readyz(State(state): State<LocalApiState>) -> Response {
    let initialized = state.is_initialized();
    let store_ok = store_probe(&state);
    let ready = initialized && store_ok;
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    json_response(
        status,
        json!({
            "ready": ready,
            "initialized": initialized,
            "store": if store_ok { "ok" } else { "unavailable" },
            "version": crate::build_info::VERSION,
            "revision": crate::build_info::GIT_REVISION,
        }),
    )
}

/// Board series of the metrics exposition (HDB-370): latency
/// p50/p95 per board endpoint, corpus size, index generation and
/// hit/rebuild/cache counters, process RSS and the declared
/// corpus budget — numbers only, no task content. An unbuilt
/// index reports a zero corpus at generation 0.
fn board_metrics_text(state: &LocalApiState) -> String {
    let index = &state.board_index;
    let (corpus_entries, generation) = index.with_read(|data| (data.corpus_entries(), data.generation()));
    index
        .metrics()
        .render_board_metrics(corpus_entries, generation, index.budgets())
}

/// Prometheus text exposition: build identity, readiness gauges
/// and the HDB-370 board series, with no secrets and no
/// high-cardinality labels. Served at `/metrics` and
/// `/api/metrics`.
async fn get_metrics(State(state): State<LocalApiState>) -> Response {
    let initialized = state.is_initialized();
    let ready = initialized && store_probe(&state);
    let mut body = format!(
        "# HELP hodei_boards_up Whether the process is serving requests.\n\
         # TYPE hodei_boards_up gauge\n\
         hodei_boards_up 1\n\
         # HELP hodei_boards_ready Whether the authority is recovered (initialized project and openable operational store).\n\
         # TYPE hodei_boards_ready gauge\n\
         hodei_boards_ready {}\n\
         # HELP hodei_boards_initialized Whether the served project is initialized.\n\
         # TYPE hodei_boards_initialized gauge\n\
         hodei_boards_initialized {}\n\
         # HELP hodei_boards_uptime_seconds Seconds since the ops endpoints were first served.\n\
         # TYPE hodei_boards_uptime_seconds gauge\n\
         hodei_boards_uptime_seconds {}\n\
         # HELP hodei_boards_version_info Build identity of the serving binary.\n\
         # TYPE hodei_boards_version_info gauge\n\
         hodei_boards_version_info{{version=\"{}\",revision=\"{}\",profile=\"{}\"}} 1\n",
        ready as u8,
        initialized as u8,
        process_start().elapsed().as_secs_f64(),
        crate::build_info::VERSION,
        crate::build_info::GIT_REVISION,
        crate::build_info::BUILD_PROFILE,
    );
    body.push_str(&board_metrics_text(&state));
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

/// Reports the configured board statuses.
async fn get_statuses(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    json_response(StatusCode::OK, json!(project.config.statuses))
}

/// Names the source of the backlog directory the way the oracle does.
fn backlog_directory_source(directory: &str) -> &'static str {
    match directory {
        "backlog" => "backlog",
        ".backlog" => ".backlog",
        _ => "custom",
    }
}

/// Reports the configured decision statuses.
async fn get_decision_statuses(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let statuses = project.config.decision_statuses.clone().unwrap_or_else(|| {
        hodei_boards_backlog::config::DEFAULT_DECISION_STATUSES
            .iter()
            .map(|value| (*value).to_string())
            .collect()
    });
    json_response(StatusCode::OK, json!(statuses))
}

/// Hosted variant of the workspace project overview: counts and
/// records are computed only from the visible subset, so withheld
/// tasks move no count and appear in no record list (AC1/AC2). The
/// git branch is not exposed in hosted mode.
async fn hosted_project_overview(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    with_records: bool,
    with_draft_count: bool,
) -> Response {
    let project = state.project.read().expect("project lock");
    let tasks = state.hosted_visible_tasks(context, task::load_tasks(&project).unwrap_or_default());
    let archived =
        state.hosted_visible_tasks(context, load_archived_tasks(&project).unwrap_or_default());
    let drafts = state.hosted_visible_tasks(context, lifecycle::list_drafts(&project));
    let open_tasks = tasks
        .iter()
        .filter(|task| !task::is_terminal_status(&task.status, &project.config))
        .count();
    if !with_records {
        let mut body = Map::new();
        body.insert(
            "projectName".to_string(),
            json!(project.config.project_name),
        );
        body.insert("openTasks".to_string(), json!(open_tasks));
        if with_draft_count {
            body.insert("draftCount".to_string(), json!(drafts.len()));
        }
        return json_response(StatusCode::OK, Value::Object(body));
    }
    let mut corpus = tasks.clone();
    corpus.extend(archived);
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let visible_documents = state.hosted_visible_documents_in(context, &project);
    let task_values: Vec<Value> = tasks
        .iter()
        .map(|item| {
            let mut body = task_detail_json(item, &corpus, &project.config, None, None);
            let readiness = task_readiness(item, &corpus, &project.config);
            if let Value::Object(map) = &mut body {
                map.insert("isReady".to_string(), json!(readiness.is_ready));
                map.insert("isBlocked".to_string(), json!(readiness.is_blocked));
            }
            state.hosted_scrub_task_value(&mut body, &corpus, &visible_documents, &prefix);
            body
        })
        .collect();
    let mut status_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for item in &tasks {
        *status_counts.entry(item.status.clone()).or_default() += 1;
    }
    let counts_json: Vec<Value> = status_counts
        .into_iter()
        .map(|(status, count)| json!([status, count]))
        .collect();
    let overview_decision_store = DecisionStore::from_project(&project);
    let decisions: Vec<Value> = state
        .hosted_visible_decisions(
            context,
            &project,
            overview_decision_store.list_decisions().unwrap_or_default(),
        )
        .into_iter()
        .map(|decision| decision_full_json(&decision))
        .collect();
    let mut draft_corpus = corpus.clone();
    draft_corpus.extend(drafts.iter().cloned());
    let draft_values: Vec<Value> = drafts
        .iter()
        .map(|task| {
            let mut value = task_json(task);
            state.hosted_scrub_task_value(&mut value, &draft_corpus, &visible_documents, &prefix);
            value
        })
        .collect();
    json_response(
        StatusCode::OK,
        json!({
            "config": config_json(&project),
            "openTasks": open_tasks,
            "statusCounts": counts_json,
            "tasks": task_values,
            "branch": Value::Null,
            "decisions": decisions,
            "drafts": draft_values,
        }),
    )
}

/// Serves one workspace project's overview: counts, or with `records=true`
/// the full project data the workspace overview page renders.
///
/// The route only exists inside a workspace; the single-project router
/// answers it as not found, like the oracle.
async fn get_project_overview(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    if !state.is_workspace_project() {
        return not_found_response();
    }
    let root = state.project.read().expect("project lock").root.clone();
    let with_records =
        first_query_param(raw_query.as_deref(), "records").is_some_and(|v| v == "true");
    let with_draft_count =
        first_query_param(raw_query.as_deref(), "draftCount").is_some_and(|v| v == "true");
    if state.hosted.is_some() {
        return hosted_project_overview(&state, &context, with_records, with_draft_count).await;
    }
    let (context, counts, open_tasks) =
        match hodei_boards_backlog::workspace::read_project_counts(&root) {
            Ok(read) => read,
            Err(message) => {
                return json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": message}))
            }
        };
    if !with_records {
        let mut body = Map::new();
        body.insert(
            "projectName".to_string(),
            json!(context.config.project_name),
        );
        body.insert("openTasks".to_string(), json!(open_tasks));
        if with_draft_count {
            body.insert(
                "draftCount".to_string(),
                json!(lifecycle::list_drafts(&context).len()),
            );
        }
        return json_response(StatusCode::OK, Value::Object(body));
    }
    let tasks = task::load_tasks(&context).unwrap_or_default();
    let archived = load_archived_tasks(&context).unwrap_or_default();
    let mut corpus = tasks.clone();
    corpus.extend(archived);
    let task_values: Vec<Value> = tasks
        .iter()
        .map(|item| {
            let mut body = task_detail_json(item, &corpus, &context.config, None, None);
            let readiness = task_readiness(item, &corpus, &context.config);
            if let Value::Object(map) = &mut body {
                map.insert("isReady".to_string(), json!(readiness.is_ready));
                map.insert("isBlocked".to_string(), json!(readiness.is_blocked));
            }
            body
        })
        .collect();
    let counts_json: Vec<Value> = counts
        .iter()
        .map(|(status, count)| json!([status, count]))
        .collect();
    let branch = if context.config.filesystem_only == Some(true) {
        Value::Null
    } else {
        match hodei_boards_backlog::workspace::current_git_branch(&root) {
            Some(branch) => json!(branch),
            None => Value::Null,
        }
    };
    let store = DecisionStore::from_project(&context);
    let decisions: Vec<Value> = store
        .list_decisions()
        .unwrap_or_default()
        .iter()
        .map(decision_full_json)
        .collect();
    let drafts: Vec<Value> = lifecycle::list_drafts(&context)
        .iter()
        .map(task_json)
        .collect();
    json_response(
        StatusCode::OK,
        json!({
            "config": config_json(&context),
            "openTasks": open_tasks,
            "statusCounts": counts_json,
            "tasks": task_values,
            "branch": branch,
            "decisions": decisions,
            "drafts": drafts,
        }),
    )
}

/// Moves one project decision into the workspace, keeping its provenance.
async fn move_decision_to_workspace(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let Some(workspace_file) = state.workspace_file.clone() else {
        return not_found_response();
    };
    let project_id = state.project_id.clone().unwrap_or_default();
    let expected = state.project.read().expect("project lock").root.clone();
    // Cross-project confinement audit (second HDB-33 fix wave):
    // the move reads/removes the source decision in THIS project
    // and publishes into the workspace records store, a
    // different root. In the gated profile both ends must stay
    // confined — the source file in the project root and the
    // destination decisions directory in the workspace root —
    // or the whole move is refused with the uniform not-found
    // before the core touches either store. Local unchanged.
    if state.hosted_is_gated() {
        let source_confined = {
            let project = state.project.read().expect("project lock");
            let store = DecisionStore::from_project(&project);
            match store.get_decision(&id) {
                Ok(Some(decision)) => {
                    state.hosted_write_confined(&project, &store.file_path(&decision))
                }
                _ => true,
            }
        };
        let dest_confined =
            match hodei_boards_backlog::workspace::workspace_record_location(&workspace_file) {
                Ok(location) => {
                    let dest_dir = location
                        .root
                        .join(&location.records_directory)
                        .join("decisions");
                    crate::hosted_isolation::dir_confined_or_creatable(&location.root, &dest_dir)
                }
                Err(_) => true,
            };
        if !source_confined || !dest_confined {
            state.hosted_audit(&context, "decision.move_to_workspace", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Not Found");
        }
    }
    match hodei_boards_backlog::workspace::promote_workspace_decision(
        &workspace_file,
        &project_id,
        &id,
        Some(&expected),
    ) {
        Ok(decision) => {
            state.request_watch();
            json_response(StatusCode::OK, decision_workspace_json(&decision))
        }
        Err(hodei_boards_backlog::workspace::PromotionError::Refused(message)) => {
            json_response(StatusCode::CONFLICT, json!({"error": message}))
        }
        Err(hodei_boards_backlog::workspace::PromotionError::Failed(message)) => {
            json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": message}))
        }
    }
}

/// Answers the pinned client's project-open call.
///
/// Opening a project page only acknowledges the already-open
/// project: the single-project and workspace surfaces serve its
/// records either way, and the client aborts the navigation on any
/// non-2xx answer. The empty object keeps the call idempotent.
async fn open_project() -> Response {
    json_response(StatusCode::OK, json!({}))
}

/// Reports the workspace mode of the local server.
///
/// The local server serves one project and opens no workspace manifest, so
/// the oracle's single-project shape is the one returned here.
async fn get_workspace() -> Response {
    json_response(StatusCode::OK, json!({ "mode": "single" }))
}

/// Reports the state of the project served by this server.
///
/// An uninitialized state re-probes the disk first (HDB-65), so a
/// project created outside the server is adopted here instead of
/// staying frozen at the startup snapshot until a restart.
async fn get_status(State(state): State<LocalApiState>) -> Response {
    state.refresh_external_initialization();
    let project = state.project.read().expect("project lock");
    if !state.is_initialized() {
        return json_response(
            StatusCode::OK,
            json!({
                "initialized": false,
                "projectPath": project.root.display().to_string(),
                "backlogDirectory": null,
                "backlogDirectorySource": null,
                "configLocation": null,
                "rootConfigPath": null,
            }),
        );
    }
    json_response(
        StatusCode::OK,
        json!({
            "initialized": true,
            "projectPath": project.root.display().to_string(),
            "backlogDirectory": project.backlog_dir_name,
            "backlogDirectorySource": backlog_directory_source(&project.backlog_dir_name),
            "configLocation": match project.config_source {
                hodei_boards_backlog::project::ConfigLocation::Root => "root",
                hodei_boards_backlog::project::ConfigLocation::Folder => "folder",
            },
            "rootConfigPath": project
                .root
                .join("backlog.config.yml")
                .display()
                .to_string(),
        }),
    )
}

/// Bounded read-only Git query inside the served checkout (HDB-316):
/// the lane facts the Studio sync surface shows. No network, no writes;
/// any failure reads as absent, never as confirmed.
fn sync_git_text(root: &std::path::Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Reports the Git lane of the served checkout for the Studio sync
/// surface (HDB-316 / R9-23): branch, HEAD revision, dirtiness scoped
/// to the project root and upstream divergence when one is configured.
/// The Boards lane is derived by the client from local draft state and
/// server readback (see `sync_presentation`); this route only speaks
/// for Git and never claims a publication.
async fn get_sync_lanes(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(&context, "sync.lanes", "traversal_denied");
        return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
    }
    let project = state.project.read().expect("project lock");
    let root = project.root.clone();
    let project_name = project.config.project_name.clone();
    drop(project);
    let is_git_repo = sync_git_text(&root, &["rev-parse", "--git-dir"]).is_some();
    let branch = hodei_boards_backlog::workspace::current_git_branch(&root);
    let head = sync_git_text(&root, &["rev-parse", "HEAD"]);
    let dirty = is_git_repo
        && sync_git_text(&root, &["status", "--porcelain", "--", "."])
            .is_some_and(|text| !text.is_empty());
    let upstream = sync_git_text(&root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]);
    let ahead = upstream.as_ref().and_then(|_| {
        sync_git_text(&root, &["rev-list", "--count", "@{u}..HEAD"])
            .and_then(|text| text.parse::<i64>().ok())
    });
    let behind = upstream.as_ref().and_then(|_| {
        sync_git_text(&root, &["rev-list", "--count", "HEAD..@{u}"])
            .and_then(|text| text.parse::<i64>().ok())
    });
    json_response(
        StatusCode::OK,
        json!({
            "projectPath": root.display().to_string(),
            "projectName": project_name,
            "isGitRepo": is_git_repo,
            "branch": branch,
            "head": head,
            "dirty": dirty,
            "upstream": upstream,
            "ahead": ahead,
            "behind": behind,
        }),
    )
}

fn sync_worktree_fields(payload: &Value) -> Result<(String, String, String), Response> {
    let object = payload
        .as_object()
        .ok_or_else(|| error_response(StatusCode::BAD_REQUEST, "Invalid sync worktree request"))?;
    let field = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToString::to_string)
            .ok_or_else(|| {
                error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Missing '{key}' in sync worktree request"),
                )
            })
    };
    Ok((field("taskId")?, field("sessionId")?, field("actor")?))
}

/// Prepares (or resumes) the task worktree of the served checkout
/// through the same HDB-86 start the CLI runs: the manifest is
/// durable before the first tree is created and a contended
/// reservation creates nothing (HDB-316 / R9-23).
async fn post_sync_worktree_start(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(&context, "sync.worktree_start", "traversal_denied");
        return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
    }
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let (task_id, session_id, actor) = match sync_worktree_fields(&payload) {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    let project = state.project.read().expect("project lock");
    let request = hodei_boards_backlog::workspace::TaskWorktreeStartRequest {
        task_id,
        session_id,
        actor,
        repos: vec![hodei_boards_backlog::workspace::TaskWorktreeRepoRequest {
            source: project.root.clone(),
            branch: None,
        }],
        worktrees_dir: None,
        branch: None,
        ttl_secs: 3600,
        now_unix: hodei_boards_backlog::claims::now_unix(),
    };
    match hodei_boards_backlog::workspace::start_task_worktrees(&project, &request) {
        Ok(report) => json_response(
            StatusCode::OK,
            hodei_boards_backlog::workspace::task_worktree_start_json(&report),
        ),
        Err(hodei_boards_backlog::TaskWorktreeError::PartialFailure(report)) => json_response(
            StatusCode::CONFLICT,
            hodei_boards_backlog::workspace::task_worktree_start_json(&report),
        ),
        Err(error) => error_response(StatusCode::CONFLICT, &error.to_string()),
    }
}

/// Confirmed cleanup of the session's worktrees (HDB-316): only
/// registered, clean, identity-matching trees are removed, without
/// `--force`; anything else is preserved and reported, never deleted.
async fn post_sync_worktree_cleanup(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(&context, "sync.worktree_cleanup", "traversal_denied");
        return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
    }
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let (task_id, session_id, actor) = match sync_worktree_fields(&payload) {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    let project = state.project.read().expect("project lock");
    let request = hodei_boards_backlog::workspace::TaskWorktreeCleanupRequest {
        task_id,
        session_id,
        actor,
        confirm: true,
        now_unix: hodei_boards_backlog::claims::now_unix(),
    };
    match hodei_boards_backlog::workspace::cleanup_task_worktrees(&project, &request) {
        Ok(report) => json_response(
            StatusCode::OK,
            hodei_boards_backlog::workspace::task_worktree_cleanup_json(&report),
        ),
        Err(error) => error_response(StatusCode::CONFLICT, &error.to_string()),
    }
}

/// Verifies a prepared session without changing anything (HDB-316):
/// registration, identity, dirtiness and the live reservation.
async fn get_sync_worktree_inspect(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(&context, "sync.worktree_inspect", "traversal_denied");
        return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
    }
    let task_id = params.get("taskId").map(|text| text.trim().to_string());
    let session_id = params.get("sessionId").map(|text| text.trim().to_string());
    let (Some(task_id), Some(session_id)) = (task_id, session_id) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Missing 'taskId' or 'sessionId' query parameter",
        );
    };
    if task_id.is_empty() || session_id.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Missing 'taskId' or 'sessionId' query parameter",
        );
    }
    let project = state.project.read().expect("project lock");
    match hodei_boards_backlog::workspace::inspect_task_worktrees(
        &project,
        &task_id,
        Some(&session_id),
        hodei_boards_backlog::claims::now_unix(),
    ) {
        Ok(report) => json_response(
            StatusCode::OK,
            hodei_boards_backlog::workspace::task_worktree_inspect_json(&report),
        ),
        Err(error) => error_response(StatusCode::NOT_FOUND, &error.to_string()),
    }
}

/// Parses the loose boolean accepted by the init payload: booleans and the
/// strings `"true"`/`"false"` count; anything else is absent.
fn parse_optional_bool(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Validates the init task prefix the way the oracle accepts it verbatim.
fn task_prefix_error(prefix: &str) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    if !prefix.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return Some("Task prefix must contain only letters (a-z, A-Z).".to_string());
    }
    let lowered = prefix.trim().to_ascii_lowercase();
    if matches!(lowered.as_str(), "draft" | "doc" | "decision") {
        return Some(format!(
            "Task prefix \"{prefix}\" is reserved for drafts, docs, or decisions. Choose a different prefix."
        ));
    }
    None
}

/// Decodes one URL path like `decodeURIComponent`.
fn percent_decode(input: &str) -> Result<String, ()> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(());
            }
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).map_err(|_| ())?;
            let value = u8::from_str_radix(hex, 16).map_err(|_| ())?;
            output.push(value);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).map_err(|_| ())
}

/// Reports the server error shape used for malformed init payloads.
fn server_error(message: &str) -> Response {
    json_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({ "error": message }),
    )
}

/// Initializes a project, or refuses when the served project already is.
async fn init_project(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    if body.is_empty() {
        return server_error("Unexpected end of JSON input");
    }
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return server_error("Failed to parse JSON"),
    };
    let object = match &payload {
        Value::Object(map) => Some(map),
        Value::Null => return server_error("null is not an object (evaluating 'X.projectName')"),
        _ => None,
    };
    let field = |key: &str| object.and_then(|map| map.get(key));
    let project_name = field("projectName")
        .and_then(Value::as_str)
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    let backlog_directory = field("backlogDirectory")
        .and_then(Value::as_str)
        .map(|value| value.trim().to_string());
    let backlog_directory_source = match field("backlogDirectorySource").and_then(Value::as_str) {
        Some("backlog") => Some("backlog"),
        Some(".backlog") => Some(".backlog"),
        Some("custom") => Some("custom"),
        _ => None,
    };
    let config_location = match field("configLocation").and_then(Value::as_str) {
        Some("folder") => Some(ConfigLocation::Folder),
        Some("root") => Some(ConfigLocation::Root),
        _ => None,
    };
    let integration_mode = field("integrationMode")
        .and_then(Value::as_str)
        .unwrap_or("none")
        .to_string();
    let mcp_clients: Vec<String> = field("mcpClients")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let filesystem_only = parse_optional_bool(field("filesystemOnly")).unwrap_or(false);
    let mut advanced = field("advancedConfig")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    // The browser cannot choose a command for the server to run.
    advanced.remove("defaultEditor");

    if project_name.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Project name is required");
    }
    let task_prefix = advanced
        .get("taskPrefix")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(message) = task_prefix_error(task_prefix) {
        return error_response(StatusCode::BAD_REQUEST, &message);
    }
    // An externally created project adopted here (HDB-65) refuses
    // the wizard submit instead of initializing over it.
    state.refresh_external_initialization();
    if state.is_initialized() {
        return error_response(StatusCode::BAD_REQUEST, "Project is already initialized");
    }

    let normalized_directory = backlog_directory
        .as_deref()
        .and_then(hodei_boards_backlog::project::normalize_project_backlog_directory);
    let inferred_source = match normalized_directory.as_deref() {
        Some(".backlog") => Some(".backlog"),
        Some("backlog") => Some("backlog"),
        Some(_) => Some("custom"),
        None => None,
    };
    if let (Some(provided), Some(inferred)) = (backlog_directory_source, inferred_source) {
        if provided != inferred {
            return server_error(
                "Backlog directory source and backlog directory value must agree.",
            );
        }
    }
    let effective_source = backlog_directory_source.or(inferred_source);
    if effective_source == Some("custom") && normalized_directory.is_none() {
        return server_error("Backlog directory must be a valid project-relative path.");
    }
    let effective_location = config_location.unwrap_or_else(|| {
        if effective_source == Some("custom") {
            ConfigLocation::Root
        } else {
            ConfigLocation::Folder
        }
    });
    if effective_source == Some("custom") && effective_location != ConfigLocation::Root {
        return server_error("Custom backlog directories require root config discovery.");
    }
    let selected_directory = match normalized_directory {
        Some(value) => Some(value),
        None if effective_source == Some(".backlog") => Some(".backlog".to_string()),
        None => Some("backlog".to_string()),
    };
    let options = InitOptions {
        project_name: project_name.clone(),
        backlog_directory: selected_directory,
        config_location: Some(effective_location),
        task_prefix: if task_prefix.is_empty() {
            None
        } else {
            Some(task_prefix.to_string())
        },
        no_git: filesystem_only,
        include_remote: advanced.get("remoteOperations").and_then(Value::as_bool),
        check_branches: advanced.get("checkActiveBranches").and_then(Value::as_bool),
        branch_days: advanced
            .get("activeBranchDays")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok()),
        bypass_git_hooks: advanced.get("bypassGitHooks").and_then(Value::as_bool),
        zero_padded_ids: advanced
            .get("zeroPaddedIds")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0),
        default_editor: None,
        web_port: advanced
            .get("defaultPort")
            .and_then(Value::as_u64)
            .and_then(|value| u16::try_from(value).ok()),
        auto_open_browser: advanced.get("autoOpenBrowser").and_then(Value::as_bool),
        auto_commit: advanced.get("autoCommit").and_then(Value::as_bool),
        definition_of_done: advanced
            .get("definitionOfDone")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            }),
    };

    let mut project = state.project.write().expect("project lock");
    let root = project.root.clone();
    // Destination confinement (second HDB-33 fix wave): this is a
    // served gated route, so before anything is created the
    // backlog destination directory and the config file it will
    // hold must canonicalize (or be creatable) inside the served
    // project root. A pre-planted symlink at `backlog/` (or at
    // the config target) pointing outside refuses the whole init
    // with the uniform 404 and creates nothing outside. The
    // directory name itself was already normalized to a
    // project-relative path above. Local profile is unchanged.
    if state.hosted_is_gated() {
        let backlog_dest = root.join(options.backlog_directory.as_deref().unwrap_or("backlog"));
        let config_dest = match effective_location {
            ConfigLocation::Folder => backlog_dest.join("config.yml"),
            ConfigLocation::Root => root.join("backlog.config.yml"),
        };
        let dest_confined =
            crate::hosted_isolation::dir_confined_or_creatable(&root, &backlog_dest)
                && state.hosted_write_confined(&project, &config_dest);
        if !dest_confined {
            state.hosted_audit(&context, "project.init", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Not Found");
        }
    }
    if let Err(error) = hodei_boards_backlog::project::initialize_project(&root, &options) {
        return server_error(&error.to_string());
    }
    match ProjectContext::open(&root) {
        Ok(opened) => {
            *project = opened;
            state.initialized.store(true, Ordering::SeqCst);
            state.invalidate_webmcp_sessions();
        }
        Err(error) => return server_error(&error.to_string()),
    }
    drop(project);

    let mut mcp_results = Map::new();
    if integration_mode == "mcp" {
        for client in &mcp_clients {
            if client == "guide" {
                mcp_results.insert(
                    "guide".to_string(),
                    json!("Setup guide: https://github.com/MrLesk/Backlog.md#-mcp-integration-model-context-protocol"),
                );
            }
        }
    }
    let mut response = Map::new();
    response.insert("success".to_string(), json!(true));
    response.insert("projectName".to_string(), json!(project_name));
    if !mcp_results.is_empty() {
        response.insert("mcpResults".to_string(), Value::Object(mcp_results));
    }
    json_response(StatusCode::OK, Value::Object(response))
}

/// Content type served for one asset or attachment path, keyed by its extension.
///
/// Untrusted HTML-family extensions are mapped to `text/plain; charset=utf-8` so
/// browsers never interpret uploaded or linked markup as active HTML.
fn asset_content_type(file_path: &Path) -> &'static str {
    let text = file_path.to_string_lossy();
    let last_slash = text.rfind('/').map_or(0, |index| index + 1);
    let after_slash = &text[last_slash..];
    let extension = after_slash
        .rfind('.')
        .filter(|dot| *dot + 1 < after_slash.len())
        .map(|dot| after_slash[dot + 1..].to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "css" => "text/css",
        "js" => "application/javascript",
        "html" | "htm" | "xhtml" | "shtml" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn is_active_markup_extension(file_path: &Path) -> bool {
    let text = file_path.to_string_lossy();
    let last_slash = text.rfind('/').map_or(0, |index| index + 1);
    let after_slash = &text[last_slash..];
    let extension = after_slash
        .rfind('.')
        .filter(|dot| *dot + 1 < after_slash.len())
        .map(|dot| after_slash[dot + 1..].to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        extension.as_str(),
        "html" | "htm" | "xhtml" | "shtml" | "svg"
    )
}

fn apply_untrusted_file_headers(response: &mut Response, force_attachment: bool) {
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        "nosniff".parse().expect("nosniff header"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "sandbox; default-src 'none'"
            .parse()
            .expect("sandbox csp header"),
    );
    if force_attachment {
        headers.insert(
            header::CONTENT_DISPOSITION,
            "attachment".parse().expect("content disposition header"),
        );
    }
}

/// Resolves the dot segments of a URL path like the oracle's URL parser.
///
/// A literal "." or ".." segment (also in its percent-encoded dot forms) is
/// folded into the pathname before percent-decoding, so "/assets/sub/../x"
/// names "/assets/x" exactly as the upstream URL parser sees it. Encoded
/// slashes stay inside their segment and keep their traversal meaning.
fn normalize_url_dot_segments(path: &str) -> String {
    let trailing_slash = path.ends_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        let lowered = segment.to_ascii_lowercase();
        match lowered.as_str() {
            "" | "." | "%2e" => {}
            ".." | ".%2e" | "%2e." | "%2e%2e" => {
                segments.pop();
            }
            _ => segments.push(segment),
        }
    }
    let mut normalized = format!("/{}", segments.join("/"));
    if trailing_slash && normalized != "/" {
        normalized.push('/');
    }
    normalized
}

/// Serves one file from the project's `assets` folder under `/assets/*`.
async fn get_asset(State(state): State<LocalApiState>, OriginalUri(uri): OriginalUri) -> Response {
    let normalized_path = normalize_url_dot_segments(uri.path());
    let decoded = match percent_decode(&normalized_path) {
        Ok(value) => value,
        Err(()) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
                "Internal Server Error",
            )
                .into_response()
        }
    };
    const PREFIX: &str = "/assets/";
    let Some(relative) = decoded.strip_prefix(PREFIX) else {
        return not_found_response();
    };
    if relative.contains("..") || relative.contains('\\') || relative.contains('\0') {
        return not_found_response();
    }
    let project = state.project.read().expect("project lock");
    let assets_root = project.backlog_path.join("assets");
    let file_path = assets_root.join(relative);
    if !file_path.starts_with(&assets_root) {
        return not_found_response();
    }
    let metadata = match std::fs::metadata(&file_path) {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return not_found_response(),
    };
    let _ = metadata;
    // Confine by canonical path in every profile so a symlink inside the
    // assets folder cannot escape to external files or withheld records.
    let canonical = match std::fs::canonicalize(&file_path) {
        Ok(canonical) => canonical,
        Err(_) => return not_found_response(),
    };
    let canonical_assets = match std::fs::canonicalize(&assets_root) {
        Ok(canonical) => canonical,
        Err(_) => return not_found_response(),
    };
    if !canonical.starts_with(&canonical_assets) {
        return not_found_response();
    }
    if state.hosted_is_gated() {
        let canonical_root = canonical_project_root(&project);
        if !canonical_inside_any_within_root(
            &canonical,
            std::slice::from_ref(&assets_root),
            &canonical_root,
        ) {
            return not_found_response();
        }
    }
    let serve_path = canonical;
    let bytes = match std::fs::read(&serve_path) {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
                "Internal Server Error",
            )
                .into_response()
        }
    };
    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, asset_content_type(&file_path))],
        bytes,
    )
        .into_response();
    apply_untrusted_file_headers(&mut response, is_active_markup_extension(&file_path));
    response
}

/// Reports the project configuration.
async fn get_config(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    json_response(StatusCode::OK, config_json(&project))
}

/// Updates the project configuration with the supplied fields.
async fn put_config(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(object) = payload.as_object() else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid configuration");
    };
    let mut project = state.project.write().expect("project lock");
    // Single-file project write confinement (second HDB-33 fix
    // wave): in the gated profile the config file itself and its
    // containing directory must canonicalize inside the project
    // root, and a final component that is a symlink is refused
    // outright (`confine_write`, the same seam task/document
    // writes use). Denial is the uniform hosted 404 with nothing
    // written. Local profile never reaches this branch.
    if state.hosted_is_gated() && !state.hosted_write_confined(&project, &project.config_path) {
        state.hosted_audit(&context, "config.write", "traversal_denied");
        return hosted_rejection(StatusCode::NOT_FOUND, "Not Found");
    }
    if let Some(response) = apply_config(&mut project, object) {
        return response;
    }
    if let Err(error) = project.save_config() {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to update configuration: {error}"),
        );
    }
    state.request_watch();
    json_response(StatusCode::OK, config_json(&project))
}

fn config_json(project: &ProjectContext) -> Value {
    let config = &project.config;
    let mut map = Map::new();
    map.insert("projectName".to_string(), json!(config.project_name));
    if let Some(value) = &config.default_assignee {
        map.insert("defaultAssignee".to_string(), json!(value));
    }
    if let Some(value) = &config.default_reporter {
        map.insert("defaultReporter".to_string(), json!(value));
    }
    map.insert("statuses".to_string(), json!(config.statuses));
    if let Some(value) = &config.decision_statuses {
        map.insert("decisionStatuses".to_string(), json!(value));
    }
    map.insert("labels".to_string(), json!(config.labels));
    if let Some(value) = &config.task_types {
        map.insert("types".to_string(), json!(value));
    }
    if let Some(value) = &config.priorities {
        map.insert("priorities".to_string(), json!(value));
    }
    if let Some(value) = &config.projects {
        map.insert("projects".to_string(), json!(value));
    }
    if let Some(value) = &config.definition_of_done {
        map.insert("definitionOfDone".to_string(), json!(value));
    }
    if let Some(value) = &config.default_status {
        map.insert("defaultStatus".to_string(), json!(value));
    }
    map.insert("dateFormat".to_string(), json!(config.date_format));
    if let Some(value) = &config.max_column_width {
        map.insert("maxColumnWidth".to_string(), config_number(value));
    }
    if let Some(value) = &config.default_editor {
        map.insert("defaultEditor".to_string(), json!(value));
    }
    if let Some(value) = config.auto_open_browser {
        map.insert("autoOpenBrowser".to_string(), json!(value));
    }
    if let Some(value) = config.hide_empty_columns {
        map.insert("hideEmptyColumns".to_string(), json!(value));
    }
    if let Some(value) = &config.default_port {
        map.insert("defaultPort".to_string(), config_number(value));
    }
    if let Some(value) = &config.browser_hostname {
        map.insert("browserHostname".to_string(), json!(value));
    }
    if let Some(value) = config.remote_operations {
        map.insert("remoteOperations".to_string(), json!(value));
    }
    if let Some(value) = config.auto_commit {
        map.insert("autoCommit".to_string(), json!(value));
    }
    if let Some(value) = config.filesystem_only {
        map.insert("filesystemOnly".to_string(), json!(value));
    }
    if let Some(value) = &config.zero_padded_ids {
        map.insert("zeroPaddedIds".to_string(), config_number(value));
    }
    if let Some(value) = config.bypass_git_hooks {
        map.insert("bypassGitHooks".to_string(), json!(value));
    }
    if let Some(value) = config.check_active_branches {
        map.insert("checkActiveBranches".to_string(), json!(value));
    }
    if let Some(value) = &config.active_branch_days {
        map.insert("activeBranchDays".to_string(), config_number(value));
    }
    if let Some(value) = &config.on_status_change {
        map.insert("onStatusChange".to_string(), json!(value));
    }
    if let Some(prefix) = &config.task_prefix {
        map.insert("prefixes".to_string(), json!({ "task": prefix }));
    }
    if let Some(value) = &config.backlog_directory {
        map.insert("backlogDirectory".to_string(), json!(value));
    }
    Value::Object(map)
}

fn apply_config(project: &mut ProjectContext, payload: &Map<String, Value>) -> Option<Response> {
    let config = &mut project.config;
    let invalid = |field: &str| {
        Some(error_response(
            StatusCode::BAD_REQUEST,
            &format!("Invalid {field}"),
        ))
    };
    let text_field = |value: &Value, allow_empty: bool| -> Option<String> {
        let text = value.as_str()?;
        let illegal = text
            .chars()
            .any(|ch| matches!(ch, '\r' | '\n' | '\u{2028}' | '\u{2029}'));
        if (!allow_empty && text.trim().is_empty()) || illegal {
            return None;
        }
        Some(text.to_string())
    };
    if let Some(value) = payload.get("projectName") {
        match text_field(value, false) {
            Some(text) => config.project_name = text,
            None => return invalid("projectName"),
        }
    }
    if let Some(value) = payload.get("dateFormat") {
        match text_field(value, true) {
            Some(text) => config.date_format = text,
            None => return invalid("dateFormat"),
        }
    }
    if let Some(value) = payload.get("defaultStatus") {
        match text_field(value, true) {
            Some(text) => config.default_status = Some(text),
            None => return invalid("defaultStatus"),
        }
    }
    if let Some(value) = payload.get("definitionOfDone") {
        match string_list(value) {
            Some(list) => config.definition_of_done = Some(list),
            None => return invalid("definitionOfDone"),
        }
    }
    if let Some(value) = payload.get("defaultPort") {
        match value.as_i64() {
            Some(number) if (1..=65535).contains(&number) => {
                config.default_port = Some(ConfigNumber::Int(number));
            }
            _ => return invalid("defaultPort"),
        }
    }
    if let Some(value) = payload.get("maxColumnWidth") {
        match value.as_i64() {
            Some(number) if number > 0 => {
                config.max_column_width = Some(ConfigNumber::Int(number));
            }
            _ => return invalid("maxColumnWidth"),
        }
    }
    if let Some(value) = payload.get("zeroPaddedIds") {
        match value.as_i64() {
            Some(number) if number >= 0 => {
                config.zero_padded_ids = Some(ConfigNumber::Int(number));
            }
            _ => return invalid("zeroPaddedIds"),
        }
    }
    for (key, slot) in [
        ("autoCommit", 0usize),
        ("remoteOperations", 1),
        ("autoOpenBrowser", 2),
        ("hideEmptyColumns", 3),
    ] {
        let Some(value) = payload.get(key) else {
            continue;
        };
        let Some(flag) = value.as_bool() else {
            return invalid(key);
        };
        match slot {
            0 => config.auto_commit = Some(flag),
            1 => config.remote_operations = Some(flag),
            2 => config.auto_open_browser = Some(flag),
            _ => config.hide_empty_columns = Some(flag),
        }
    }
    None
}

fn config_number(value: &ConfigNumber) -> Value {
    match value {
        ConfigNumber::Int(number) => json!(number),
        ConfigNumber::NotANumber => Value::Null,
    }
}

fn string_list(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array()?;
    let mut list = Vec::with_capacity(items.len());
    for item in items {
        list.push(item.as_str()?.to_string());
    }
    Some(list)
}

/// Coerces each array element with JavaScript String() semantics, as the
/// oracle core does for task list fields: numbers, booleans, null, objects
/// and nested arrays all become their String() form before core validation.
fn coerced_string_list(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array()?;
    Some(items.iter().map(js_string_value).collect())
}

/// Error the oracle returns when a create-task list field is a truthy
/// non-array scalar: its list normalizer calls `.map` on the raw value.
const NON_ARRAY_LIST_MESSAGE: &str =
    "J.map is not a function. (In 'J.map(($)=>String($).trim())', 'J.map' is undefined)";

/// Decodes a create-task list field like the oracle core: an array coerces
/// per element with String(), a null or otherwise falsy scalar means no
/// values, and any other scalar is rejected with the oracle's own error.
fn create_list_field(value: Option<&Value>) -> Result<Vec<String>, Response> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(_)) => Ok(coerced_string_list(value.unwrap()).unwrap_or_default()),
        Some(Value::Null | Value::Bool(false)) => Ok(Vec::new()),
        Some(Value::Number(number)) if number.as_f64().is_some_and(|n| n == 0.0) => Ok(Vec::new()),
        Some(Value::String(text)) if text.is_empty() => Ok(Vec::new()),
        Some(_) => Err(error_response(
            StatusCode::BAD_REQUEST,
            NON_ARRAY_LIST_MESSAGE,
        )),
    }
}

/// Formats a reorder id like the oracle core: `String(id || "")`, so falsy
/// elements (null, false, 0, "") become empty and drop out of the ordering.
fn js_reorder_id(value: &Value) -> String {
    match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::Number(number) if number.as_f64().is_some_and(|n| n == 0.0) => String::new(),
        Value::String(text) if text.is_empty() => String::new(),
        other => js_string_value(other),
    }
}

/// Decodes the query string preserving repeated parameters like URLSearchParams.
fn query_pairs(raw_query: Option<&str>) -> Vec<(String, String)> {
    raw_query
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (
                decode_query_component(name).unwrap_or_default(),
                decode_query_component(value).unwrap_or_default(),
            )
        })
        .collect()
}

/// Returns the first value of a query parameter, like URLSearchParams.get.
fn query_first(pairs: &[(String, String)], key: &str) -> Option<String> {
    pairs
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
}

/// Returns every value of a query parameter, like URLSearchParams.getAll.
fn query_all(pairs: &[(String, String)], key: &str) -> Vec<String> {
    pairs
        .iter()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
        .collect()
}

/// Joins every occurrence of the named parameters and splits on commas.
fn collect_delimited_query(pairs: &[(String, String)], names: &[&str]) -> Vec<String> {
    let mut values = Vec::new();
    for name in names {
        for raw in query_all(pairs, name) {
            for entry in raw.split(',') {
                let trimmed = entry.trim();
                if !trimmed.is_empty() {
                    values.push(trimmed.to_string());
                }
            }
        }
    }
    values
}

fn normalize_status_key(value: &str) -> String {
    value
        .trim()
        .to_lowercase()
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect()
}

fn configured_statuses(project: &ProjectContext) -> Vec<String> {
    if project.config.statuses.is_empty() {
        hodei_boards_backlog::config::DEFAULT_STATUSES
            .iter()
            .map(|value| (*value).to_string())
            .collect()
    } else {
        project.config.statuses.clone()
    }
}

fn canonical_status_filters(
    inputs: &[String],
    statuses: &[String],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut canonical_by_key: Vec<(String, String)> = Vec::new();
    for status in statuses {
        let key = normalize_status_key(status);
        if !canonical_by_key
            .iter()
            .any(|(existing, _)| *existing == key)
        {
            canonical_by_key.push((key, status.clone()));
        }
    }
    let mut values = Vec::new();
    let mut invalid = Vec::new();
    for input in inputs {
        let raw = input.trim();
        if raw.is_empty() {
            continue;
        }
        let key = normalize_status_key(raw);
        match canonical_by_key
            .iter()
            .find(|(existing, _)| *existing == key)
        {
            Some((_, canonical)) => {
                if !values.contains(canonical) {
                    values.push(canonical.clone());
                }
            }
            None => invalid.push(raw.to_string()),
        }
    }
    (
        values,
        invalid,
        canonical_by_key
            .into_iter()
            .map(|(_, status)| status)
            .collect(),
    )
}

fn ensure_prefix_like(id: &str) -> String {
    if id.contains('-')
        && id.split('-').next().is_some_and(|prefix| {
            !prefix.is_empty() && prefix.chars().all(|ch| ch.is_ascii_alphabetic())
        })
    {
        id.to_string()
    } else {
        format!("task-{id}")
    }
}

/// Creates one task through the shared write protocol.
async fn create_task(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_or_internal_error(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(object) = payload.as_object() else {
        return error_response(StatusCode::BAD_REQUEST, "Title is required");
    };
    if object.get("title").is_none_or(|value| {
        !value.is_string() || value.as_str().unwrap_or_default().trim().is_empty()
    }) {
        return error_response(StatusCode::BAD_REQUEST, "Title is required");
    }
    let title = object
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if let Some(due) = object.get("dueDate") {
        if !due.is_string() {
            return error_response(StatusCode::BAD_REQUEST, "Due date must be a string.");
        }
    }
    // Create intent (HDB-346): the sender mints one key per attempt
    // and reuses it only to retry that attempt after a lost
    // response; the server persists its scoped digest with the
    // created task so the retry replays instead of duplicating.
    let create_intent_key = match object.get("createIntentKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Create intent key must be a string.",
            )
        }
    };
    let acceptance_items = object
        .get("acceptanceCriteriaItems")
        .map(acceptance_criteria_items_from_value)
        .unwrap_or_default();
    let definition_of_done_add: Vec<String> = object
        .get("definitionOfDoneAdd")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| js_optional_string(Some(item)).trim().to_string())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let assignee = match object.get("assignee") {
        None => None,
        Some(_) => match create_list_field(object.get("assignee")) {
            Ok(values) => Some(values),
            Err(response) => return response,
        },
    };
    let labels = match create_list_field(object.get("labels")) {
        Ok(values) => values,
        Err(response) => return response,
    };
    let references = match create_list_field(object.get("references")) {
        Ok(values) => values,
        Err(response) => return response,
    };
    let modified_files = match create_list_field(object.get("modifiedFiles")) {
        Ok(values) => values,
        Err(response) => return response,
    };
    // The oracle core reads dependencies through a delimited-list parser that
    // also accepts a single scalar value, coercing it with String().
    let dependencies: Vec<String> = match object.get("dependencies") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => match value.as_array() {
            Some(items) => items.iter().map(js_string_value).collect(),
            None => vec![js_string_value(value)],
        },
    };
    let documentation = match create_list_field(object.get("documentation")) {
        Ok(values) => values,
        Err(response) => return response,
    };
    let input = CreateTaskInput {
        title,
        description: object
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
        status: object
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string),
        assignee,
        labels,
        priority: object
            .get("priority")
            .and_then(Value::as_str)
            .map(str::to_string),
        task_type: object
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string),
        project: object
            .get("project")
            .and_then(Value::as_str)
            .map(str::to_string),
        due_date: object
            .get("dueDate")
            .and_then(Value::as_str)
            .map(str::to_string),
        milestone: object
            .get("milestone")
            .and_then(Value::as_str)
            .map(str::to_string),
        parent: object
            .get("parentTaskId")
            .and_then(Value::as_str)
            .map(str::to_string),
        dependencies,
        references,
        documentation,
        modified_files,
        ordinal: None,
        acceptance_criteria: Vec::new(),
        acceptance_criteria_items: acceptance_items,
        definition_of_done_add,
        disable_definition_of_done_defaults: js_truthy(
            object.get("disableDefinitionOfDoneDefaults"),
        ),
        implementation_plan: object
            .get("implementationPlan")
            .and_then(Value::as_str)
            .map(str::to_string),
        implementation_notes: object
            .get("implementationNotes")
            .and_then(Value::as_str)
            .map(str::to_string),
        final_summary: object
            .get("finalSummary")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    // Gated store confinement (HDB-33 fix wave): the create core
    // writes a new file into the tasks directory under the create
    // lock, so an escaped tasks/lock directory — or a planted
    // symlink file inside the tasks directory that a new record
    // could land on — refuses before any byte is created.
    if state.hosted_is_gated() {
        let project = state.project.read().expect("project lock");
        let planted_file_link = std::fs::read_dir(project.tasks_dir())
            .map(|entries| entries.flatten().any(|entry| entry.path().is_symlink()))
            .unwrap_or(false);
        if !state.hosted_task_store_confined(&project) || planted_file_link {
            state.hosted_audit(&context, "task.create", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
    }
    // Creating a task waits on the project create lock (up to 30 s of
    // contention). The wait runs on the blocking pool so a contended create
    // never stalls unrelated requests served by the async runtime.
    // With a gate, parent/dependency validation sees only the
    // caller-visible corpus (withheld = nonexistent, no oracle).
    let visible_ids = if state.hosted_is_gated() {
        let project = state.project.read().expect("project lock");
        state.hosted_visible_task_id_set(&context, &task::load_tasks(&project).unwrap_or_default())
    } else {
        None
    };
    // Workspace siblings join dependency validation only (HDB-318).
    let extra_tasks = if input.dependencies.is_empty() {
        Vec::new()
    } else {
        let own_root = state
            .project
            .read()
            .expect("project lock")
            .root
            .clone();
        workspace_sibling_tasks(&state, &own_root)
    };
    let intent = create_intent_key.map(|key| {
        let actor = LocalApiState::hosted_context(&context)
            .map(|ctx| ctx.principal().subject().as_str().to_string())
            .filter(|subject| !subject.trim().is_empty())
            .unwrap_or_else(|| "local-single-user".to_string());
        hodei_boards_backlog::mutate::CreateTaskIntent::new(
            key,
            actor,
            hodei_boards_backlog::mutate::TASK_CREATE_INTENT_OPERATION,
        )
    });
    let project = Arc::clone(&state.project);
    let outcome = tokio::task::spawn_blocking(move || {
        let guard = project.read().expect("project lock");
        hodei_boards_backlog::mutate::create_task_with_intent(
            &guard,
            input,
            visible_ids.as_ref(),
            &extra_tasks,
            intent.as_ref(),
        )
    })
    .await;
    match outcome {
        Ok(Ok(created)) => {
            state.request_watch();
            let mut value = task_json_with(&created.task, TaskJsonOptions::mutation());
            if state.hosted_is_gated() {
                let project = state.project.read().expect("project lock");
                let visible_tasks = state
                    .hosted_visible_tasks(&context, task::load_tasks(&project).unwrap_or_default());
                let visible_documents = state.hosted_visible_documents_in(&context, &project);
                let prefix = project
                    .config
                    .task_prefix
                    .clone()
                    .unwrap_or_else(|| "task".to_string());
                state.hosted_scrub_task_value(
                    &mut value,
                    &visible_tasks,
                    &visible_documents,
                    &prefix,
                );
            }
            let mut response = json_response(StatusCode::CREATED, value);
            if created.intent_replayed {
                response.headers_mut().insert(
                    axum::http::HeaderName::from_static("x-hodei-intent-replayed"),
                    "true".parse().expect("header value"),
                );
            }
            response
        }
        Ok(Err(error)) => mutation_response(&error),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("the task create stopped unexpectedly: {error}"),
        ),
    }
}

/// Maps a hosted claim failure to an HTTP response without leaking
/// policy content or withheld-record existence.
fn hosted_claim_error_response(error: crate::hosted_claims::HostedClaimError) -> Response {
    use crate::hosted_claims::HostedClaimError;
    use hodei_boards_core::ClaimError;
    match error {
        HostedClaimError::NotFound | HostedClaimError::NotAuthorized => {
            error_response(StatusCode::NOT_FOUND, "Task not found")
        }
        HostedClaimError::Claim(
            ClaimError::Contended { .. }
            | ClaimError::Quarantined { .. }
            | ClaimError::StaleGeneration { .. }
            | ClaimError::ProviderMismatch { .. },
        ) => error_response(StatusCode::CONFLICT, &error.to_string()),
        HostedClaimError::Claim(claim_error) => {
            error_response(StatusCode::BAD_REQUEST, &claim_error.to_string())
        }
        HostedClaimError::Storage => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "hosted claim provider is not composed for this scope",
        ),
        HostedClaimError::Hosted(hosted) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &hosted.to_string())
        }
    }
}

/// Loads the project clone and visible active corpus for claim routes.
/// Withheld tasks are absent from the gated corpus, so eligibility
/// and claims on them answer exactly like a missing task.
fn claim_route_load(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    id: &str,
) -> Result<
    (
        hodei_boards_backlog::project::ProjectContext,
        Vec<Task>,
        Task,
    ),
    Response,
> {
    let project = state.project.read().expect("project lock").clone();
    // Gated store confinement (HDB-33 fix wave): a task-store or
    // lock directory escaping the project root answers exactly
    // like a missing task, before any corpus or claim record is
    // read through the planted symlink.
    if !state.hosted_task_store_confined(&project) {
        state.hosted_audit(context, "task.claim", "traversal_denied");
        return Err(error_response(
            StatusCode::NOT_FOUND,
            &format!("Task {id} not found"),
        ));
    }
    let tasks = task::load_tasks(&project)
        .map_err(|error| error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()))?;
    let visible = state.hosted_visible_tasks(context, tasks);
    let task = crate::task_claims::find_task_in(&visible, id, &project)
        .ok_or_else(|| error_response(StatusCode::NOT_FOUND, &format!("Task {id} not found")))?;
    Ok((project, visible, task))
}

fn claim_body_fields(body: &Bytes) -> Result<Value, Response> {
    if body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(body)
        .map_err(|error| error_response(StatusCode::BAD_REQUEST, &error.to_string()))
}

/// Eligibility explanation (HDB-29) through the shared use case:
/// local profile answers from the file provider; the hosted gate
/// answers from the filtered corpus and the journal-backed service
/// when composed (`unknown` claim dimension otherwise).
async fn get_task_eligibility(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let (project, visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    let now = crate::task_claims::claim_now();
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        };
        let report = match gate.claims() {
            Some(claims) => {
                claims
                    .explain_eligibility(
                        ctx,
                        gate.scope(),
                        &task,
                        &visible,
                        &project.config,
                        now,
                        hodei_boards_backlog::claims::task_revision(&task),
                    )
                    .await
            }
            None => {
                let authorization = if gate.can_write_task(ctx, &task.id) {
                    hodei_boards_backlog::claims::AuthorizationVerdict::Allowed
                } else {
                    hodei_boards_backlog::claims::AuthorizationVerdict::Denied
                };
                crate::hosted_claims::HostedClaimService::explain_without_service(
                    ctx,
                    &task,
                    &visible,
                    &project.config,
                    authorization,
                    now,
                    hodei_boards_backlog::claims::task_revision(&task),
                )
            }
        };
        return match report {
            Ok(report) => json_response(
                StatusCode::OK,
                hodei_boards_backlog::claims::eligibility_json(&report),
            ),
            Err(error) => hosted_claim_error_response(error),
        };
    }
    match crate::task_claims::explain_task(
        &project,
        &task,
        &visible,
        params.get("actor").map(String::as_str),
        now,
    ) {
        Ok(report) => json_response(
            StatusCode::OK,
            hodei_boards_backlog::claims::eligibility_json(&report),
        ),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Bounded semantic explanation (HDB-37 / SEM-01) through the
/// shared use case: same DTO as MCP and CLI for the same focus,
/// revisions, budget and authorized context. Local profile
/// delegates to `explain_task_semantic`; the hosted gate composes
/// its shared eligibility report (or the fail-closed unknown
/// dimension when no claim service is composed) with the confined
/// evidence read, over the already visibility-filtered corpus.
/// Query parameters: `actor`, `maxDepth`, `maxNodes`, `maxTimeMs`,
/// `pageSize`, `pageOffset`.
async fn get_task_semantic_explanation(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let (project, visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    let mut budget_values: Vec<Option<i64>> = Vec::with_capacity(5);
    for name in [
        "maxDepth",
        "maxNodes",
        "maxTimeMs",
        "pageSize",
        "pageOffset",
    ] {
        let parsed = match params.get(name) {
            Some(raw) => match raw.parse::<i64>() {
                Ok(value) if value >= 0 => Some(value),
                _ => return error_response(StatusCode::BAD_REQUEST, &format!("invalid {name}")),
            },
            None => None,
        };
        budget_values.push(parsed);
    }
    let budget = crate::semantic_query::SemanticBudgetRequest::from_i64s(
        budget_values[0],
        budget_values[1],
        budget_values[2],
        budget_values[3],
        budget_values[4],
    );
    let now = crate::task_claims::claim_now();
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        };
        let revision = hodei_boards_backlog::claims::task_revision(&task);
        let eligibility = match gate.claims() {
            Some(claims) => match claims
                .explain_eligibility(
                    ctx,
                    gate.scope(),
                    &task,
                    &visible,
                    &project.config,
                    now,
                    revision.clone(),
                )
                .await
            {
                Ok(report) => Ok(report),
                Err(crate::hosted_claims::HostedClaimError::Storage) => {
                    Err("claim-store-unavailable".to_string())
                }
                Err(error) => return hosted_claim_error_response(error),
            },
            None => {
                let authorization = if gate.can_write_task(ctx, &task.id) {
                    hodei_boards_backlog::claims::AuthorizationVerdict::Allowed
                } else {
                    hodei_boards_backlog::claims::AuthorizationVerdict::Denied
                };
                match crate::hosted_claims::HostedClaimService::explain_without_service(
                    ctx,
                    &task,
                    &visible,
                    &project.config,
                    authorization,
                    now,
                    revision.clone(),
                ) {
                    Ok(report) => Ok(report),
                    Err(_) => Err("claim-store-unavailable".to_string()),
                }
            }
        };
        // Same confinement gate as the evidence read: an escaped
        // evidence directory or record file answers the uniform
        // not-found, with audit and never a server path.
        if state.hosted_is_gated()
            && !state.hosted_dir_confined(&project, &project.backlog_path.join(".evidence"))
        {
            state.hosted_audit(&context, "task.semantic.read", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
        let store = hodei_boards_backlog::evidence::FileEvidenceStore::for_project(&project);
        if state.hosted_is_gated() {
            let record_path = store.record_path(&task.id);
            if std::fs::symlink_metadata(&record_path).is_ok()
                && !crate::hosted_isolation::file_confined_to_root(
                    &project.root,
                    &record_path,
                    &[store.evidence_dir_path()],
                )
            {
                state.hosted_audit(&context, "task.semantic.read", "traversal_denied");
                return error_response(StatusCode::NOT_FOUND, "Task not found");
            }
        }
        let evidence = match store.load(&task.id) {
            Ok(records) => Ok(crate::semantic_query::EvidenceBundle {
                report: crate::task_evidence::view_with_records(&task, &records, &project.root),
                artifact_root: project.root.clone(),
            }),
            Err(_) => Err("evidence-store-unavailable".to_string()),
        };
        let explanation = crate::semantic_query::build_semantic_explanation(
            crate::semantic_query::SemanticParts {
                task: &task,
                visible_tasks: &visible,
                config: &project.config,
                task_revision: revision,
                eligibility,
                evidence,
                eligibility_source: "hosted-claims".to_string(),
                evidence_source: "hosted-evidence-store".to_string(),
                budget,
            },
        );
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&explanation).unwrap_or(Value::Null),
        );
    }
    let explanation = crate::semantic_query::explain_task_semantic(
        &project,
        &task,
        &visible,
        params.get("actor").map(String::as_str),
        budget,
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(&explanation).unwrap_or(Value::Null),
    )
}

/// Claim acquisition (HDB-29). Local: declared `--actor`-equivalent
/// body actor under the file provider. Hosted: the verified context
/// under the journal-backed service; without one, fail-closed 503.
async fn post_task_claim(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    let body_value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let ttl = body_value
        .get("leaseTtlSeconds")
        .and_then(Value::as_i64)
        .unwrap_or(crate::task_claims::DEFAULT_CLAIM_TTL_SECS);
    let now = crate::task_claims::claim_now();
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        };
        let Some(claims) = gate.claims() else {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "hosted claim provider is not composed for this scope",
            );
        };
        return match claims
            .claim(
                ctx,
                gate.scope(),
                &task.id,
                ttl,
                now,
                hodei_boards_backlog::claims::task_revision(&task),
                None,
            )
            .await
        {
            Ok(record) => json_response(
                StatusCode::OK,
                hodei_boards_backlog::claims::claim_record_json(
                    &record,
                    hodei_boards_backlog::claims::CLAIM_SCOPE_SHARED_SERVICE,
                ),
            ),
            Err(error) => hosted_claim_error_response(error),
        };
    }
    let actor = body_value
        .get("actor")
        .and_then(Value::as_str)
        .unwrap_or("");
    if actor.trim().is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    }
    match crate::task_claims::claim_task(&project, &task, actor, ttl, now) {
        Ok(record) => json_response(
            StatusCode::OK,
            hodei_boards_backlog::claims::claim_record_json(
                &record,
                hodei_boards_backlog::claims::claim_scope_visibility_for_project(&project),
            ),
        ),
        Err(error) => local_claim_error_response(&error),
    }
}

fn local_claim_error_response(error: &hodei_boards_backlog::claims::ClaimStoreError) -> Response {
    use hodei_boards_backlog::claims::ClaimStoreError;
    use hodei_boards_core::ClaimError;
    match error {
        ClaimStoreError::Claim(
            ClaimError::Contended { .. }
            | ClaimError::Quarantined { .. }
            | ClaimError::StaleGeneration { .. }
            | ClaimError::ProviderMismatch { .. },
        ) => error_response(StatusCode::CONFLICT, &error.to_string()),
        ClaimStoreError::Claim(_) => error_response(StatusCode::BAD_REQUEST, &error.to_string()),
        ClaimStoreError::CheckoutChanged { .. } => {
            error_response(StatusCode::CONFLICT, &error.to_string())
        }
        ClaimStoreError::LockTimeout { .. } => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, &error.to_string())
        }
        ClaimStoreError::Io { .. } => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string())
        }
    }
}

/// Claim renewal (HDB-29) through the shared use cases.
async fn post_task_claim_renew(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    claim_renew_release(state, context, id, body, true).await
}

/// Claim release (HDB-29) through the shared use cases.
async fn post_task_claim_release(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    claim_renew_release(state, context, id, body, false).await
}

async fn claim_renew_release(
    state: LocalApiState,
    context: Option<Extension<VerifiedContext>>,
    id: String,
    body: Bytes,
    renew: bool,
) -> Response {
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    let body_value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(generation) = body_value.get("generation").and_then(Value::as_u64) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "generation is required and must be a non-negative integer",
        );
    };
    let ttl = body_value
        .get("leaseTtlSeconds")
        .and_then(Value::as_i64)
        .unwrap_or(crate::task_claims::DEFAULT_CLAIM_TTL_SECS);
    let now = crate::task_claims::claim_now();
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        };
        let Some(claims) = gate.claims() else {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "hosted claim provider is not composed for this scope",
            );
        };
        let principal = match crate::hosted_claims::claim_principal(ctx) {
            Ok(principal) => principal,
            Err(error) => return hosted_claim_error_response(error),
        };
        let token = hodei_boards_core::ClaimToken::new(
            task.id.clone(),
            hodei_boards_core::PROVIDER_HOSTED_SQL,
            &principal,
            generation,
        );
        let result = if renew {
            claims
                .renew(ctx, gate.scope(), &task.id, &token, ttl, now)
                .await
        } else {
            claims.release(ctx, gate.scope(), &task.id, &token).await
        };
        return match result {
            Ok(record) => json_response(
                StatusCode::OK,
                hodei_boards_backlog::claims::claim_record_json(
                    &record,
                    hodei_boards_backlog::claims::CLAIM_SCOPE_SHARED_SERVICE,
                ),
            ),
            Err(error) => hosted_claim_error_response(error),
        };
    }
    let actor = body_value
        .get("actor")
        .and_then(Value::as_str)
        .unwrap_or("");
    if actor.trim().is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    }
    // Present the wire generation as a typed reservation bound to
    // this project and the resolved corpus task (HDB-122); the
    // store revalidates holder/generation/lease at use.
    let presented_generation = match crate::task_claims::ClaimGeneration::new(generation) {
        Some(generation) => generation,
        None => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "generation must be a held generation (a positive integer)",
            )
        }
    };
    let reservation =
        match crate::task_claims::present_reservation(&project, &task, actor, presented_generation)
        {
            Ok(reservation) => reservation,
            Err(error) => return local_claim_error_response(&error),
        };
    let result = if renew {
        crate::task_claims::renew_task(&project, &reservation, ttl, now)
    } else {
        crate::task_claims::release_task(&project, &reservation)
    };
    match result {
        Ok(record) => json_response(
            StatusCode::OK,
            hodei_boards_backlog::claims::claim_record_json(
                &record,
                hodei_boards_backlog::claims::claim_scope_visibility_for_project(&project),
            ),
        ),
        Err(error) => local_claim_error_response(&error),
    }
}

/// Updates one task through the shared write protocol.

/// Criterion evidence view (HDB-31). The task is resolved inside
/// the caller's visible corpus first (`claim_route_load`): in the
/// hosted gate a task outside the caller's visibility answers the
/// same generic not-found as a missing one, and its evidence file
/// is never read. Records come from that one task's own store file,
/// so no other task's evidence can leak into the view.
async fn get_task_evidence(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    // The evidence store directory itself must stay inside the
    // project root in the gated profile; an escaped `.evidence`
    // answers like a missing task instead of a storage error
    // that names the outside path.
    if state.hosted_is_gated()
        && !state.hosted_dir_confined(&project, &project.backlog_path.join(".evidence"))
    {
        state.hosted_audit(&context, "task.evidence.read", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let store = hodei_boards_backlog::evidence::FileEvidenceStore::for_project(&project);
    // Fourth fix wave (P3): in the gated profile an existing
    // record file that fails the shared canonical criterion
    // (symlink final, or canonical file/containing directory
    // outside the canonical root / `.evidence/`) answers the
    // same uniform 404 as an escaped `.evidence` directory,
    // with audit and never a server path. A missing record
    // file is not an escape: it loads as no evidence below.
    if state.hosted_is_gated() {
        let record_path = store.record_path(&task.id);
        if std::fs::symlink_metadata(&record_path).is_ok()
            && !crate::hosted_isolation::file_confined_to_root(
                &project.root,
                &record_path,
                &[store.evidence_dir_path()],
            )
        {
            state.hosted_audit(&context, "task.evidence.read", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
    }
    let records = match store.load(&task.id) {
        Ok(records) => records,
        Err(error) => {
            if state.hosted_is_gated() {
                // Uniform gated error: store errors embed absolute
                // server paths and must never surface hosted-side.
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "evidence store unavailable",
                );
            }
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
        }
    };
    let current_code_revision = params
        .get("currentCodeRevision")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let require_freshness = params
        .get("requireFreshness")
        .is_some_and(|value| matches!(value.as_str(), "true" | "1" | "yes"));
    let report = if current_code_revision.is_some() || require_freshness {
        crate::task_evidence::view_with_records_and_freshness(
            &task,
            &records,
            &project.root,
            current_code_revision,
            require_freshness,
        )
    } else {
        crate::task_evidence::view_with_records(&task, &records, &project.root)
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(&report).unwrap_or(Value::Null),
    )
}

/// Run receipts read (R12-RUN): the same evidence-plane record
/// fields the evidence endpoint exposes, filtered to observed
/// supports carrying a receipt identity. Visibility and confinement
/// mirror `get_task_evidence`.
async fn get_task_run_receipts(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    if state.hosted_is_gated()
        && !state.hosted_dir_confined(&project, &project.backlog_path.join(".evidence"))
    {
        state.hosted_audit(&context, "task.runs.read", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let store = hodei_boards_backlog::evidence::FileEvidenceStore::for_project(&project);
    // Same record-file defense as `get_task_evidence`: in the gated
    // profile an existing record file that fails the shared canonical
    // criterion (symlink final, or canonical file or containing
    // directory outside the canonical root / `.evidence/`) answers
    // the same uniform 404 as an escaped `.evidence` directory, with
    // audit and never a server path. A missing record file is not an
    // escape: it lists as no receipts below.
    if state.hosted_is_gated() {
        let record_path = store.record_path(&task.id);
        if std::fs::symlink_metadata(&record_path).is_ok()
            && !crate::hosted_isolation::file_confined_to_root(
                &project.root,
                &record_path,
                &[store.evidence_dir_path()],
            )
        {
            state.hosted_audit(&context, "task.runs.read", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
    }
    match crate::task_run::list_run_receipts(&project, &task) {
        Ok(receipts) => json_response(
            StatusCode::OK,
            serde_json::json!({"taskId": task.id, "receipts": receipts}),
        ),
        Err(error) => {
            if state.hosted_is_gated() {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "evidence store unavailable",
                );
            }
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string())
        }
    }
}

/// Portable evidence export read (HDB-320): the same
/// `EvidenceExport` document the CLI `task evidence export` writes,
/// over the shared `task_evidence::export` contract. Visibility and
/// confinement mirror `get_task_evidence` exactly: a withheld task,
/// an escaped `.evidence` directory or an escaping record file
/// answer the same uniform 404, and store failures answer without
/// server paths on either profile.
async fn get_task_evidence_export(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    if state.hosted_is_gated()
        && !state.hosted_dir_confined(&project, &project.backlog_path.join(".evidence"))
    {
        state.hosted_audit(&context, "task.evidence.export", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let store = hodei_boards_backlog::evidence::FileEvidenceStore::for_project(&project);
    if state.hosted_is_gated() {
        let record_path = store.record_path(&task.id);
        if std::fs::symlink_metadata(&record_path).is_ok()
            && !crate::hosted_isolation::file_confined_to_root(
                &project.root,
                &record_path,
                &[store.evidence_dir_path()],
            )
        {
            state.hosted_audit(&context, "task.evidence.export", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
    }
    let export_doc = if state.hosted.is_some() {
        match store.load(&task.id) {
            Ok(records) => hodei_boards_backlog::evidence::build_export(
                &task.id, None, &records,
            ),
            Err(_) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "evidence store unavailable",
                );
            }
        }
    } else {
        match crate::task_evidence::export(&project, &task) {
            Ok(document) => document,
            Err(_) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "evidence store unavailable",
                );
            }
        }
    };
    json_response(
        StatusCode::OK,
        serde_json::to_value(&export_doc).unwrap_or(Value::Null),
    )
}

/// Builds the authorized context input of one visible task for the
/// shared capsule use case, mirroring evidence-store gating in the
/// hosted profile (HDB-33 confinement).
fn context_authorized_input(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &hodei_boards_backlog::project::ProjectContext,
    visible: &[Task],
    task: &Task,
) -> Result<crate::task_context::AuthorizedContextInput, Response> {
    use crate::task_context::{
        config_revision, default_source_id, hosted_documentation_citations, project_identifier,
        repository_revision, task_citations, task_file_bytes, AuthorizedContextInput,
        ContextAuthorityProfile, LOCAL_ACCOUNT,
    };
    if state.hosted_is_gated()
        && !state.hosted_dir_confined(project, &project.backlog_path.join(".evidence"))
    {
        state.hosted_audit(context, "task.context.read", "traversal_denied");
        return Err(error_response(StatusCode::NOT_FOUND, "Task not found"));
    }
    let store = hodei_boards_backlog::evidence::FileEvidenceStore::for_project(project);
    if state.hosted_is_gated() {
        let record_path = store.record_path(&task.id);
        if std::fs::symlink_metadata(&record_path).is_ok()
            && !crate::hosted_isolation::file_confined_to_root(
                &project.root,
                &record_path,
                &[store.evidence_dir_path()],
            )
        {
            state.hosted_audit(context, "task.context.read", "traversal_denied");
            return Err(error_response(StatusCode::NOT_FOUND, "Task not found"));
        }
    }
    let evidence_records = store.load(&task.id).map_err(|error| {
        if state.hosted_is_gated() {
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "evidence store unavailable",
            )
        } else {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string())
        }
    })?;
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let hosted_composition = match (&state.hosted, LocalApiState::hosted_context(context)) {
        (Some(gate), Some(ctx)) => Some((gate, ctx)),
        _ => None,
    };
    if state.hosted_is_gated() && hosted_composition.is_none() {
        return Err(error_response(StatusCode::NOT_FOUND, "Task not found"));
    }
    let (profile, account, source_id, project_id, hosted, citations, git_revision, git_dirty) =
        match hosted_composition {
            Some((gate, ctx)) => {
                let diagnostic = gate.authorizer().diagnostic();
                let visible_documents = state.hosted_visible_documents_in(context, project);
                let visible_ids: Vec<String> = visible
                    .iter()
                    .map(|candidate| candidate.id.clone())
                    .collect();
                let citations =
                    hosted_documentation_citations(task, &visible_ids, &visible_documents, &prefix);
                (
                    ContextAuthorityProfile::Hosted {
                        subject: ctx.principal().subject().as_str().to_string(),
                        policy_revision: gate.revision(),
                        policy_schema: diagnostic.schema_version,
                        policy_count: diagnostic.policy_count,
                    },
                    gate.scope().account().to_string(),
                    gate.scope().source_hrn().resource_path().to_string(),
                    gate.scope()
                        .project_hrn()
                        .map(|hrn| hrn.resource_path().to_string()),
                    true,
                    citations,
                    None,
                    None,
                )
            }
            None => {
                let (git_revision, git_dirty) = repository_revision(&project.root);
                (
                    ContextAuthorityProfile::Local,
                    LOCAL_ACCOUNT.to_string(),
                    default_source_id(project),
                    project_identifier(project),
                    false,
                    task_citations(task),
                    git_revision,
                    git_dirty,
                )
            }
        };
    Ok(AuthorizedContextInput {
        account,
        source_id,
        project_id,
        profile,
        task: task.clone(),
        task_bytes: task_file_bytes(task),
        authorized_tasks: visible.to_vec(),
        evidence_records,
        config_revision: config_revision(project),
        citations,
        terminal_status: hodei_boards_backlog::task::terminal_status(&project.config)
            .map(str::to_string),
        hosted,
        git_revision,
        git_dirty,
        external_generations: Vec::new(),
    })
}

fn context_response(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &hodei_boards_backlog::project::ProjectContext,
    visible: &[Task],
    task: &Task,
    budget: u32,
    max_age: i64,
    checkpoint: Option<Value>,
) -> Response {
    let input = match context_authorized_input(state, context, project, visible, task) {
        Ok(input) => input,
        Err(response) => return response,
    };
    let checkpoint = match checkpoint {
        None | Some(Value::Null) => None,
        Some(value) => {
            match serde_json::from_value::<hodei_boards_core::ContextCheckpoint>(value) {
                Ok(checkpoint) => Some(checkpoint),
                Err(_) => {
                    return json_response(
                        StatusCode::BAD_REQUEST,
                        json!({
                            "schemaVersion": hodei_boards_core::CONTEXT_ERROR_SCHEMA_VERSION,
                            "code": "CHECKPOINT_REJECTED",
                            "message": "checkpoint document is malformed"
                        }),
                    );
                }
            }
        }
    };
    let request = crate::task_context::ContextRequestParams {
        task_id: task.id.clone(),
        budget,
        checkpoint,
        now_unix: crate::task_claims::claim_now(),
        max_checkpoint_age_secs: max_age,
    };
    match crate::task_context::build_hosted(input, &request) {
        Ok(capsule) => json_response(
            StatusCode::OK,
            serde_json::to_value(&capsule).unwrap_or(Value::Null),
        ),
        Err(error) => match crate::task_context::error_document(&error) {
            Some(document) => json_response(
                StatusCode::BAD_REQUEST,
                serde_json::to_value(&document).unwrap_or(Value::Null),
            ),
            None => {
                let status = match &error {
                    crate::task_context::TaskContextError::NotFound => StatusCode::NOT_FOUND,
                    _ => StatusCode::INTERNAL_SERVER_ERROR,
                };
                let message = if state.hosted_is_gated() {
                    "context unavailable".to_string()
                } else {
                    error.to_string()
                };
                error_response(status, &message)
            }
        },
    }
}

/// Deterministic context capsule (HDB-30) over the shared use case.
/// Human and agent surfaces serialize the same versioned DTO and the
/// same declared omissions.
async fn get_task_context(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let (project, visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    let budget = params
        .get("budget")
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(hodei_boards_core::DEFAULT_BUDGET_BYTES);
    let max_age = params
        .get("maxAgeSeconds")
        .or_else(|| params.get("maxAge"))
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(hodei_boards_core::DEFAULT_CHECKPOINT_MAX_AGE_SECS);
    context_response(
        &state, &context, &project, &visible, &task, budget, max_age, None,
    )
}

/// Deterministic context capsule (HDB-30) accepting an explicit budget,
/// checkpoint and maximum age in the request body.
async fn post_task_context(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let (project, visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    let body_value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let budget = body_value
        .get("budget")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(hodei_boards_core::DEFAULT_BUDGET_BYTES);
    let max_age = body_value
        .get("maxAgeSeconds")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .unwrap_or(hodei_boards_core::DEFAULT_CHECKPOINT_MAX_AGE_SECS);
    let checkpoint = body_value.get("checkpoint").cloned();
    context_response(
        &state, &context, &project, &visible, &task, budget, max_age, checkpoint,
    )
}

/// Work-experience routes (HDB-39 / UX-01): shell scope, My Work,
/// saved queries, authorized deep links, panels and source
/// administration. Every handler delegates to the shared
/// `work_experience` use cases over the caller's visible corpus;
/// hosted handlers wash claim holders exactly like eligibility
/// (only the principal's own holder identity is exposed).

fn work_error_response(error: crate::work_experience::WorkError) -> Response {
    match error {
        crate::work_experience::WorkError::NotFound => {
            error_response(StatusCode::NOT_FOUND, "task not found")
        }
        crate::work_experience::WorkError::Invalid(message) => {
            error_response(StatusCode::BAD_REQUEST, &message)
        }
        crate::work_experience::WorkError::Io(message) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
        }
    }
}

fn work_gate_scope(gate: &crate::hosted::HostedGate) -> hodei_boards_core::ExperienceScope {
    hodei_boards_core::ExperienceScope {
        account: gate.scope().account().to_string(),
        project_id: gate
            .scope()
            .project_hrn()
            .map(|hrn| hrn.resource_path().to_string()),
        source_id: gate.scope().source_hrn().resource_path().to_string(),
    }
}

fn work_sync_principal(state: &LocalApiState, principal: &str) {
    let mut shell = state.shell.lock().expect("shell lock");
    if shell.principal() != principal {
        shell.switch_principal(principal.to_string());
    }
}

/// Current shell scope when it no longer matches the project:
/// derived routes then answer empty/absent instead of previous
/// scope data. Hosted gates always match their trusted scope.
fn work_shell_scope_mismatch(
    state: &LocalApiState,
    project_scope: &hodei_boards_core::ExperienceScope,
) -> Option<hodei_boards_core::ExperienceScope> {
    if state.hosted.is_some() {
        return None;
    }
    let shell = state.shell.lock().expect("shell lock");
    if shell.scope() == project_scope {
        None
    } else {
        Some(shell.scope().clone())
    }
}

async fn work_claims_map(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &hodei_boards_backlog::project::ProjectContext,
    tasks: &[Task],
    principal_subject: &str,
) -> (
    std::collections::BTreeMap<String, Option<hodei_boards_core::ClaimRecord>>,
    bool,
) {
    let Some(gate) = &state.hosted else {
        return crate::work_experience::claims_map_local(project, tasks);
    };
    let Some(claims) = gate.claims() else {
        return (std::collections::BTreeMap::new(), false);
    };
    let _ = context;
    let now = crate::task_claims::claim_now();
    let mut map = std::collections::BTreeMap::new();
    for task in tasks {
        match claims.current_record(gate.scope(), &task.id, now).await {
            Ok(mut record) => {
                if let Some(record) = &mut record {
                    let mine = record
                        .holder_subject
                        .as_deref()
                        .is_some_and(|holder| holder == principal_subject);
                    if !mine {
                        record.holder_subject = None;
                        record.holder_kind = None;
                    }
                }
                map.insert(task.id.clone(), record);
            }
            Err(_) => return (std::collections::BTreeMap::new(), false),
        }
    }
    (map, true)
}

fn work_filter_from_params(
    params: &std::collections::HashMap<String, String>,
) -> hodei_boards_core::WorkFilter {
    hodei_boards_core::WorkFilter {
        statuses: params
            .get("status")
            .map(|value| {
                value
                    .split(',')
                    .map(|part| part.trim().to_string())
                    .filter(|part| !part.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
        assignee: params.get("assignee").cloned(),
        label: params.get("label").cloned(),
        milestone: params.get("milestone").cloned(),
        text: params.get("text").cloned(),
        team: params.get("team").cloned(),
        work_type: params.get("workType").cloned(),
        iteration: params.get("iteration").cloned(),
        unassigned_iteration_only: params
            .get("unassigned")
            .is_some_and(|value| value == "true" || value == "1"),
        without_assignee_only: params
            .get("withoutAssignee")
            .is_some_and(|value| value == "true" || value == "1"),
    }
}

fn work_filter_from_value(value: &Value) -> hodei_boards_core::WorkFilter {
    let strings = |key: &str| -> Vec<String> {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    hodei_boards_core::WorkFilter {
        statuses: strings("statuses"),
        assignee: text("assignee"),
        label: text("label"),
        milestone: text("milestone"),
        text: text("text"),
        team: text("team"),
        work_type: text("workType"),
        iteration: text("iteration"),
        unassigned_iteration_only: value
            .get("unassigned")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        without_assignee_only: value
            .get("withoutAssigneeOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || value
                .get("withoutAssignee")
                .and_then(Value::as_bool)
                .unwrap_or(false),
    }
}

fn work_visible_active(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &hodei_boards_backlog::project::ProjectContext,
) -> Result<Vec<Task>, Response> {
    if state.hosted.is_some() && !state.hosted_task_store_confined(project) {
        return Err(error_response(StatusCode::NOT_FOUND, "task not found"));
    }
    let tasks = task::load_tasks(project)
        .map_err(|error| error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()))?;
    Ok(state.hosted_visible_tasks(context, tasks))
}

async fn get_work_my_work(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        let visible = match work_visible_active(&state, &context, &project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        let (claims, known) =
            work_claims_map(&state, &context, &project, &visible, &principal).await;
        let report = crate::work_experience::my_work_authorized(
            &visible,
            &claims,
            known,
            &work_gate_scope(gate),
            &principal,
            &work_filter_from_params(&params),
            crate::task_claims::claim_now(),
        );
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&report).unwrap_or(Value::Null),
        );
    }
    let Some(actor) = params.get("actor").filter(|value| !value.trim().is_empty()) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    };
    let actor = actor.clone();
    work_sync_principal(&state, &actor);
    let scope = crate::work_experience::local_scope(&project);
    if let Some(shell_scope) = work_shell_scope_mismatch(&state, &scope) {
        let report = crate::work_experience::MyWorkReport {
            schema_version: hodei_boards_core::EXPERIENCE_SCHEMA_VERSION,
            scope: shell_scope,
            principal: actor,
            claims_status: "unknown".to_string(),
            items: Vec::new(),
        };
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&report).unwrap_or(Value::Null),
        );
    }
    match crate::work_experience::my_work_local(&project, &actor, &work_filter_from_params(&params))
    {
        Ok(report) => {
            let payload = serde_json::to_string(&report).unwrap_or_default();
            state
                .shell
                .lock()
                .expect("shell lock")
                .put(format!("my-work:{actor}"), payload);
            json_response(
                StatusCode::OK,
                serde_json::to_value(&report).unwrap_or(Value::Null),
            )
        }
        Err(error) => work_error_response(error),
    }
}

/// Next-work preview for the coordination panel (HDB-324 / R9-17):
/// `GET /api/work/next?actor=<name>` serves the shared next-work
/// selection (`preview_next`, the same motor behind CLI `task
/// next` without `--claim`) so the browser never ranks candidates
/// itself. Previewing never reserves (`reserved: false`). The
/// local profile takes the actor as coordination context only —
/// it grants no permission; the hosted profile ignores the
/// parameter and composes the selection for the authenticated
/// principal over its visible corpus (eligibility per task through
/// the hosted claim service, or the fail-closed without-service
/// explanation), then ranks with the same pure candidate core.
async fn get_work_next(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        let visible = match work_visible_active(&state, &context, &project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        let now = crate::task_claims::claim_now();
        let mut reports = Vec::with_capacity(visible.len());
        for task in &visible {
            let report = match gate.claims() {
                Some(claims) => {
                    claims
                        .explain_eligibility(
                            ctx,
                            gate.scope(),
                            task,
                            &visible,
                            &project.config,
                            now,
                            hodei_boards_backlog::claims::task_revision(task),
                        )
                        .await
                }
                None => {
                    let authorization = if gate.can_write_task(ctx, &task.id) {
                        hodei_boards_backlog::claims::AuthorizationVerdict::Allowed
                    } else {
                        hodei_boards_backlog::claims::AuthorizationVerdict::Denied
                    };
                    crate::hosted_claims::HostedClaimService::explain_without_service(
                        ctx,
                        task,
                        &visible,
                        &project.config,
                        authorization,
                        now,
                        hodei_boards_backlog::claims::task_revision(task),
                    )
                }
            };
            match report {
                Ok(report) => reports.push(report),
                Err(error) => return hosted_claim_error_response(error),
            }
        }
        let candidates =
            crate::task_claims::build_next_candidates(&visible, &reports, &project.config);
        let explanations = crate::task_claims::build_why_reports(candidates.clone());
        let ranked = crate::task_claims::rank_next_candidates(candidates);
        let payload = json!({
            "outcome": if ranked.is_empty() { "no-work" } else { "suggested" },
            "reserved": false,
            "suggestionDoesNotReserve": true,
            "actor": principal,
            "selected": ranked.first().map(crate::task_claims::next_candidate_json),
            "coverage": {
                "complete": true,
                "coveredTasks": visible.len(),
            },
            "rankedEligible": ranked
                .iter()
                .map(crate::task_claims::next_candidate_json)
                .collect::<Vec<_>>(),
            "explanations": explanations
                .iter()
                .map(crate::task_claims::why_report_json)
                .collect::<Vec<_>>(),
        });
        return json_response(StatusCode::OK, payload);
    }
    let Some(actor) = params.get("actor").filter(|value| !value.trim().is_empty()) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    };
    let actor = actor.clone();
    let visible = match work_visible_active(&state, &context, &project) {
        Ok(visible) => visible,
        Err(response) => return response,
    };
    match crate::task_claims::preview_next(
        &project,
        &visible,
        Some(&actor),
        crate::task_claims::claim_now(),
    ) {
        Ok(selection) => {
            let mut payload = crate::task_claims::next_selection_json(&selection);
            payload["actor"] = json!(actor);
            json_response(StatusCode::OK, payload)
        }
        Err(error) => local_claim_error_response(&error),
    }
}

/// Studio statistics summary (HDB-325 / R9-24):
/// `GET /api/work/statistics?actor=<name>` serves totals, status /
/// priority / assignee bars and the attention list computed in
/// Rust over the authorized corpus, so the browser never
/// aggregates. A scope mismatch answers declared unknown coverage
/// with null totals, never a false zero.
async fn get_work_statistics(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        let visible = match work_visible_active(&state, &context, &project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        let (claims, known) =
            work_claims_map(&state, &context, &project, &visible, &principal).await;
        let priorities: Vec<String> =
            hodei_boards_backlog::config::priority_options(&project.config)
                .into_iter()
                .map(|(label, _)| label)
                .collect();
        let summary = crate::work_experience::statistics_summary_authorized(
            &visible,
            &claims,
            known,
            &work_gate_scope(gate),
            &principal,
            &project.config.statuses,
            &priorities,
            task::terminal_status(&project.config),
            crate::task_claims::claim_now(),
        );
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&summary).unwrap_or(Value::Null),
        );
    }
    let Some(actor) = params.get("actor").filter(|value| !value.trim().is_empty()) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    };
    let actor = actor.clone();
    work_sync_principal(&state, &actor);
    let scope = crate::work_experience::local_scope(&project);
    if let Some(shell_scope) = work_shell_scope_mismatch(&state, &scope) {
        let summary =
            crate::work_experience::statistics_summary_unknown(shell_scope, &actor);
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&summary).unwrap_or(Value::Null),
        );
    }
    match crate::work_experience::statistics_summary_local(&project, &actor) {
        Ok(summary) => json_response(
            StatusCode::OK,
            serde_json::to_value(&summary).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

/// Explained collection behind one statistics indicator (HDB-325 /
/// R9-24): `GET /api/work/statistics/collection?actor=<name>` with
/// `status=`, `assignee=`, `priority=`, `attention=true` or
/// `task=` origin filters over the same authorized corpus as the
/// summary, each item carrying the served reason for belonging.
/// `status=`, `assignee=`, `priority=` and `attention=true`
/// compose conjunctively among themselves; `task=` selects the
/// dependent task plus its blockers and takes precedence over
/// the other filters, which it ignores (no caller combines them).
async fn get_work_statistics_collection(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let origin_filter = crate::work_experience::StatisticsOrigin {
        status: params.get("status").cloned(),
        assignee: params.get("assignee").cloned(),
        priority: params.get("priority").cloned(),
        attention: params
            .get("attention")
            .is_some_and(|value| value == "true" || value == "1"),
        task: params.get("task").cloned(),
    };
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        let visible = match work_visible_active(&state, &context, &project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        let (claims, known) =
            work_claims_map(&state, &context, &project, &visible, &principal).await;
        let collection = crate::work_experience::statistics_collection_authorized(
            &visible,
            &claims,
            known,
            &work_gate_scope(gate),
            &principal,
            task::terminal_status(&project.config),
            &origin_filter,
            crate::task_claims::claim_now(),
        );
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&collection).unwrap_or(Value::Null),
        );
    }
    let Some(actor) = params.get("actor").filter(|value| !value.trim().is_empty()) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    };
    let actor = actor.clone();
    work_sync_principal(&state, &actor);
    let scope = crate::work_experience::local_scope(&project);
    if let Some(shell_scope) = work_shell_scope_mismatch(&state, &scope) {
        let origin = origin_filter
            .status
            .as_deref()
            .map(|value| format!("Estado: {value}"))
            .or_else(|| {
                origin_filter
                    .assignee
                    .as_deref()
                    .map(|value| format!("Responsable: {value}"))
            })
            .or_else(|| {
                origin_filter
                    .priority
                    .as_deref()
                    .map(|value| format!("Prioridad: {value}"))
            })
            .or_else(|| {
                origin_filter
                    .task
                    .as_deref()
                    .map(|value| format!("Bloqueos de {value}"))
            })
            .unwrap_or_else(|| "Trabajo que requiere atención".to_string());
        let collection =
            crate::work_experience::statistics_collection_unknown(shell_scope, &actor, origin);
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&collection).unwrap_or(Value::Null),
        );
    }
    match crate::work_experience::statistics_collection_local(&project, &actor, &origin_filter) {
        Ok(collection) => json_response(
            StatusCode::OK,
            serde_json::to_value(&collection).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

async fn get_work_backlog(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    work_planning_response(&state, &context, &project, None, &params)
}

async fn get_work_iteration(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let Some(iteration) = params
        .get("iteration")
        .filter(|value| !value.trim().is_empty())
        .cloned()
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "iteration query parameter is required",
        );
    };
    work_planning_response(&state, &context, &project, Some(&iteration), &params)
}

fn work_planning_response(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &hodei_boards_backlog::project::ProjectContext,
    iteration: Option<&str>,
    params: &std::collections::HashMap<String, String>,
) -> Response {
    let filter = work_filter_from_params(params);
    let statuses = project.config.statuses.clone();
    let terminal = task::terminal_status(&project.config).map(str::to_string);
    if let Some(gate) = &state.hosted {
        if LocalApiState::hosted_context(context).is_none() {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        }
        let visible = match work_visible_active(state, context, project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        return match crate::work_experience::planning_view_authorized(
            &visible,
            &work_gate_scope(gate),
            &statuses,
            terminal.as_deref(),
            iteration,
            &filter,
        ) {
            Ok(view) => json_response(
                StatusCode::OK,
                serde_json::to_value(&view).unwrap_or(Value::Null),
            ),
            Err(error) => work_error_response(error),
        };
    }
    let scope = crate::work_experience::local_scope(project);
    if let Some(shell_scope) = work_shell_scope_mismatch(state, &scope) {
        // Foreign shell scope: an empty view in that scope, never
        // the opened project's tasks.
        return match crate::work_experience::planning_view_authorized(
            &[],
            &shell_scope,
            &statuses,
            terminal.as_deref(),
            iteration,
            &filter,
        ) {
            Ok(view) => json_response(
                StatusCode::OK,
                serde_json::to_value(&view).unwrap_or(Value::Null),
            ),
            Err(error) => work_error_response(error),
        };
    }
    match crate::work_experience::planning_view_local(project, iteration, &filter) {
        Ok(view) => json_response(
            StatusCode::OK,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

async fn get_work_hierarchy(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let terminal = task::terminal_status(&project.config).map(str::to_string);
    if let Some(gate) = &state.hosted {
        if LocalApiState::hosted_context(&context).is_none() {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        }
        let visible = match work_visible_active(&state, &context, &project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        return match crate::work_experience::hierarchy_authorized(
            &visible,
            &work_gate_scope(gate),
            &id,
            terminal.as_deref(),
        ) {
            Ok(view) => json_response(
                StatusCode::OK,
                serde_json::to_value(&view).unwrap_or(Value::Null),
            ),
            Err(error) => work_error_response(error),
        };
    }
    let scope = crate::work_experience::local_scope(&project);
    if work_shell_scope_mismatch(&state, &scope).is_some() {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    match crate::work_experience::hierarchy_local(&project, &id) {
        Ok(view) => json_response(
            StatusCode::OK,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

/// Team/iteration batch planning with separated milestone selection
/// (HDB-323 / R9-15): the HTTP face of `preview_team_plan_local` /
/// `apply_team_plan_local`. Preview writes nothing; apply writes
/// only eligible entries and degrades stale revisions to per-task
/// conflicts. An omitted milestone keeps its value (`Keep`).
/// The HTTP apply additionally requires `expectedRevisions` for
/// every requested task (400, no write, when one is missing): the
/// engine's internal fallback to the apply-start revision stays
/// for non-HTTP callers, but an API client must fence explicitly
/// so a concurrent edit can never slip through unfenced.
/// Local profile only: the hosted gate answers uniform absence.
async fn post_work_team_plan_preview(State(state): State<LocalApiState>, body: Bytes) -> Response {
    work_team_plan_response(&state, &body, false)
}

async fn post_work_team_plan_apply(State(state): State<LocalApiState>, body: Bytes) -> Response {
    work_team_plan_response(&state, &body, true)
}

fn work_team_plan_response(state: &LocalApiState, body: &Bytes, apply: bool) -> Response {
    if state.hosted.is_some() {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    let project = state.project.read().expect("project lock").clone();
    let scope = crate::work_experience::local_scope(&project);
    if work_shell_scope_mismatch(state, &scope).is_some() {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    let value = match claim_body_fields(body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let request: crate::work_experience::TeamPlanRequest =
        match serde_json::from_value(value) {
            Ok(request) => request,
            Err(error) => {
                return error_response(StatusCode::BAD_REQUEST, &error.to_string());
            }
        };
    if apply {
        // Fail closed before any engine call: every requested task
        // must carry an expected revision (key match is
        // case-insensitive, mirroring the engine guard). A missing
        // fence is a 400 with no write, never a silent apply over
        // the apply-start revision.
        let missing = request
            .requested_ids
            .iter()
            .find(|id| {
                !request
                    .expected_revisions
                    .keys()
                    .any(|key| key.eq_ignore_ascii_case(id.as_str()))
            });
        if let Some(id) = missing {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!(
                    "expectedRevisions required for every requested task on apply; missing: {id}"
                ),
            );
        }
    }
    let result = if apply {
        crate::work_experience::apply_team_plan_local(&project, &request)
    } else {
        crate::work_experience::preview_team_plan_local(&project, &request)
    };
    match result {
        Ok(report) => {
            if apply && report.entries.iter().any(|entry| entry.action == "applied") {
                state.request_watch();
            }
            json_response(
                StatusCode::OK,
                serde_json::to_value(&report).unwrap_or(Value::Null),
            )
        }
        Err(error) => work_error_response(error),
    }
}

/// Portfolio routes (HDB-41 / UX-03): the same pure portfolio
/// engine and adapter the CLI uses. The local profile serves the
/// opened project as its single source (multi-source portfolios
/// are a CLI/local composition over explicit roots; the hosted
/// federation edit endpoint remains the hosted write path). A
/// foreign shell scope answers an empty unknown-coverage view,
/// never the opened project's tasks.

fn portfolio_error_response(error: crate::portfolio::PortfolioError) -> Response {
    match error {
        crate::portfolio::PortfolioError::NotFound => {
            error_response(StatusCode::NOT_FOUND, "task not found")
        }
        crate::portfolio::PortfolioError::Invalid(message) => {
            error_response(StatusCode::BAD_REQUEST, &message)
        }
        crate::portfolio::PortfolioError::Conflict(message) => {
            error_response(StatusCode::CONFLICT, &message)
        }
        crate::portfolio::PortfolioError::Io(message) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
        }
    }
}

/// Parallel-projects routes (HDB-95 / DIST-UX1): My Work across
/// several projects at once, one lane per explicit root, with
/// homonym-safe destinations and independent Git/Boards states.
/// The local profile opens each requested root exactly; the
/// hosted gate serves its single trusted lane. Neither profile
/// lets a lane widen the caller's authorized slice: detail opens
/// through the core pin over the rebuilt authorized view.

#[derive(Default)]
struct WorkProjectsQuery {
    actor: Option<String>,
    project: Vec<String>,
    source: Vec<String>,
    status: Option<String>,
    assignee: Option<String>,
    label: Option<String>,
    milestone: Option<String>,
    text: Option<String>,
    team: Option<String>,
    work_type: Option<String>,
    iteration: Option<String>,
    unassigned: Option<String>,
    unassigned_assignee: Option<String>,
    unassigned_team: Option<String>,
    impediment: Option<String>,
    key: Option<String>,
    link: Option<String>,
}

fn pct_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    Err(_) => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses the raw query string by hand: repeated `project`/`source`
/// keys are the lane roots, and `serde_urlencoded` cannot collect
/// them into a `Vec` (it rejects the repeated key as a scalar).
fn parse_work_projects_query(raw: &str) -> WorkProjectsQuery {
    let mut query = WorkProjectsQuery::default();
    for pair in raw.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = match pair.split_once('=') {
            Some((name, value)) => (pct_decode(name), pct_decode(value)),
            None => (pct_decode(pair), String::new()),
        };
        match name.as_str() {
            "actor" => query.actor = Some(value),
            "project" => query.project.push(value),
            "source" => query.source.push(value),
            "status" => query.status = Some(value),
            "assignee" => query.assignee = Some(value),
            "label" => query.label = Some(value),
            "milestone" => query.milestone = Some(value),
            "text" => query.text = Some(value),
            "team" => query.team = Some(value),
            "workType" => query.work_type = Some(value),
            "iteration" => query.iteration = Some(value),
            "unassigned" => query.unassigned = Some(value),
            "unassignedAssignee" => query.unassigned_assignee = Some(value),
            "unassignedTeam" => query.unassigned_team = Some(value),
            "impediment" => query.impediment = Some(value),
            "key" => query.key = Some(value),
            "link" => query.link = Some(value),
            _ => {}
        }
    }
    query
}

impl WorkProjectsQuery {
    fn actor(&self) -> Option<&str> {
        self.actor
            .as_deref()
            .filter(|value| !value.trim().is_empty())
    }

    fn roots(&self, fallback: &Path) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = self
            .project
            .iter()
            .chain(self.source.iter())
            .map(PathBuf::from)
            .collect();
        if roots.is_empty() {
            roots.push(fallback.to_path_buf());
        }
        roots
    }

    fn filter(&self) -> hodei_boards_core::WorkFilter {
        hodei_boards_core::WorkFilter {
            statuses: self.status.as_deref().map_or_else(Vec::new, |value| {
                value
                    .split(',')
                    .map(|part| part.trim().to_string())
                    .filter(|part| !part.is_empty())
                    .collect()
            }),
            assignee: self.assignee.clone(),
            label: self.label.clone(),
            milestone: self.milestone.clone(),
            text: self.text.clone(),
            team: self.team.clone(),
            work_type: self.work_type.clone(),
            iteration: self.iteration.clone(),
            unassigned_iteration_only: self
                .unassigned
                .as_deref()
                .is_some_and(|value| value == "true" || value == "1"),
            without_assignee_only: false,
        }
    }
}

fn parallel_actor_required() -> Response {
    error_response(
        StatusCode::BAD_REQUEST,
        "actor is required; assignee, session and claim references do not substitute the acting principal",
    )
}

/// Lane token of the hosted gate's single trusted lane.
fn hosted_lane_token(gate: &crate::hosted::HostedGate) -> String {
    let cleaned: String = gate
        .scope()
        .source_hrn()
        .resource_path()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "hosted".to_string()
    } else {
        trimmed.to_string()
    }
}

/// The hosted gate's single trusted lane for the parallel view.
async fn hosted_parallel_lane(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &hodei_boards_backlog::project::ProjectContext,
    principal: &str,
) -> Result<hodei_boards_core::ProjectLaneInput, Response> {
    let gate = state.hosted.as_ref().expect("hosted lane");
    let visible = work_visible_active(state, context, project)?;
    let (claims, known) = work_claims_map(state, context, project, &visible, principal).await;
    let scope = work_gate_scope(gate);
    Ok(hodei_boards_core::ProjectLaneInput {
        lane_id: hosted_lane_token(gate),
        display_name: project.config.project_name.clone(),
        scope: scope.clone(),
        repository: Some(gate.scope().source_hrn().canonical()),
        git: hodei_boards_core::GitDeliveryView::not_recorded(
            "Git push registry is not composed on the hosted local API surface",
        ),
        boards: hodei_boards_core::BoardsDeliveryView::not_recorded(
            "Boards pending work is not composed on the hosted local API surface",
        ),
        tasks: crate::work_experience::work_inputs(&visible, &scope),
        claims,
        claims_known: known,
        task_contexts: std::collections::BTreeMap::new(),
    })
}

async fn get_work_projects(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let params = parse_work_projects_query(raw.as_deref().unwrap_or(""));
    let params = &params;
    let project = state.project.read().expect("project lock").clone();
    if state.hosted.is_some() {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        return match hosted_parallel_lane(&state, &context, &project, &principal).await {
            Ok(lane) => {
                let view = crate::work_experience::parallel_work_authorized(
                    std::slice::from_ref(&lane),
                    &principal,
                    &params.filter(),
                    crate::task_claims::claim_now(),
                );
                json_response(
                    StatusCode::OK,
                    serde_json::to_value(&view).unwrap_or(Value::Null),
                )
            }
            Err(response) => response,
        };
    }
    let Some(actor) = params.actor().map(str::to_string) else {
        return parallel_actor_required();
    };
    work_sync_principal(&state, &actor);
    let scope = crate::work_experience::local_scope(&project);
    if work_shell_scope_mismatch(&state, &scope).is_some() {
        let view = hodei_boards_core::ParallelWorkView {
            schema_version: hodei_boards_core::EXPERIENCE_SCHEMA_VERSION,
            principal: actor,
            lanes: Vec::new(),
        };
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        );
    }
    let roots = params.roots(&project.root);
    match crate::work_experience::parallel_work_local(&roots, &actor, &params.filter()) {
        Ok(view) => json_response(
            StatusCode::OK,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

async fn get_work_project_detail(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let owned_params = parse_work_projects_query(raw.as_deref().unwrap_or(""));
    let params = &owned_params;
    let project = state.project.read().expect("project lock").clone();
    let Some(key) = params
        .key
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
    else {
        return error_response(StatusCode::BAD_REQUEST, "stable key is required");
    };
    if state.hosted.is_some() {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        let lane = match hosted_parallel_lane(&state, &context, &project, &principal).await {
            Ok(lane) => lane,
            Err(response) => return response,
        };
        let pinned = match hodei_boards_core::parse_parallel_stable_key(&key) {
            Some((scope, _, _)) => scope,
            None => {
                return error_response(StatusCode::BAD_REQUEST, "stable key is malformed");
            }
        };
        let view = crate::work_experience::parallel_work_authorized(
            std::slice::from_ref(&lane),
            &principal,
            &params.filter(),
            crate::task_claims::claim_now(),
        );
        return match hodei_boards_core::open_parallel_detail(&view, &key, &pinned) {
            Ok(task) => json_response(
                StatusCode::OK,
                serde_json::to_value(task).unwrap_or(Value::Null),
            ),
            Err(hodei_boards_core::DeepLinkError::Invalid) => {
                error_response(StatusCode::BAD_REQUEST, "stable key is malformed")
            }
            Err(hodei_boards_core::DeepLinkError::NotFound) => {
                error_response(StatusCode::NOT_FOUND, "task not found")
            }
        };
    }
    let Some(actor) = params.actor().map(str::to_string) else {
        return parallel_actor_required();
    };
    work_sync_principal(&state, &actor);
    let roots = params.roots(&project.root);
    match crate::work_experience::open_parallel_detail_local(&roots, &actor, &params.filter(), &key)
    {
        Ok(task) => json_response(
            StatusCode::OK,
            serde_json::to_value(&task).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

async fn post_work_project_refresh(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| params.get(key).cloned())
    };
    if state.hosted.is_some() {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        return match hosted_parallel_lane(&state, &context, &project, &principal).await {
            Ok(lane) => {
                let view = crate::work_experience::parallel_work_authorized(
                    std::slice::from_ref(&lane),
                    &principal,
                    &hodei_boards_core::WorkFilter::default(),
                    crate::task_claims::claim_now(),
                );
                match view.lanes.into_iter().next() {
                    Some(lane) => json_response(
                        StatusCode::OK,
                        serde_json::to_value(&lane).unwrap_or(Value::Null),
                    ),
                    None => error_response(StatusCode::NOT_FOUND, "task not found"),
                }
            }
            Err(response) => response,
        };
    }
    let Some(actor) = text("actor").filter(|value| !value.trim().is_empty()) else {
        return parallel_actor_required();
    };
    work_sync_principal(&state, &actor);
    let Some(lane_id) = text("laneId").filter(|value| !value.trim().is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "laneId is required");
    };
    let root = text("project")
        .or_else(|| text("root"))
        .or_else(|| text("source"))
        .map(PathBuf::from)
        .unwrap_or_else(|| project.root.clone());
    // Sibling roots of the caller's view (`projects` array in the
    // body, or repeated `project` query keys): homonym status is a
    // whole-view property, so the refreshed lane must be recomposed
    // in view context or its `isHomonym` flag would read false.
    let mut sibling_roots: Vec<PathBuf> = value
        .get("projects")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    if sibling_roots.is_empty() {
        sibling_roots = params
            .get("project")
            .map(|value| vec![PathBuf::from(value)])
            .unwrap_or_default();
    }
    if !sibling_roots.is_empty() && !sibling_roots.iter().any(|candidate| candidate == &root) {
        sibling_roots.push(root.clone());
    }
    match crate::work_experience::refresh_parallel_lane_local(
        &root,
        &lane_id,
        &actor,
        &hodei_boards_core::WorkFilter::default(),
        &sibling_roots,
    ) {
        Ok(lane) => json_response(
            StatusCode::OK,
            serde_json::to_value(&lane).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

async fn get_work_portfolio(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let params = parse_work_projects_query(raw.as_deref().unwrap_or(""));
    let filter = params.filter();
    let now = crate::task_claims::claim_now();
    if let Some(gate) = &state.hosted {
        if LocalApiState::hosted_context(&context).is_none() {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        }
        let visible = match work_visible_active(&state, &context, &project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        let terminal = task::terminal_status(&project.config).map(str::to_string);
        let initial = task::initial_status(&project.config).map(str::to_string);
        let view = crate::portfolio::portfolio_authorized(
            &visible,
            &work_gate_scope(gate),
            &project.config.statuses,
            terminal.as_deref(),
            initial.as_deref(),
            &filter,
            now,
        );
        let mut view = view;
        let unassigned_assignee = params
            .unassigned_assignee
            .as_deref()
            .is_some_and(|value| value == "true" || value == "1");
        let unassigned_team = params
            .unassigned_team
            .as_deref()
            .is_some_and(|value| value == "true" || value == "1");
        if unassigned_assignee {
            let unassigned_ids: BTreeSet<&str> = visible
                .iter()
                .filter(|task| task.assignee.iter().all(|name| name.trim().is_empty()))
                .map(|task| task.id.as_str())
                .collect();
            view.entries
                .retain(|entry| unassigned_ids.contains(entry.task_id.as_str()));
            view.total_items = view.entries.len();
        }
        if unassigned_team {
            view.entries.retain(|entry| {
                entry
                    .team
                    .as_deref()
                    .is_none_or(|team| team.trim().is_empty())
            });
            view.total_items = view.entries.len();
        }
        if let Some(impediment) = params
            .impediment
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            view.entries.retain(|entry| entry.state == impediment);
            view.total_items = view.entries.len();
        }
        if let Some(key) = params
            .key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            view.entries.retain(|entry| entry.canonical_key == key);
            view.total_items = view.entries.len();
        }
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        );
    }
    let scope = crate::work_experience::local_scope(&project);
    if work_shell_scope_mismatch(&state, &scope).is_some() {
        let view = hodei_boards_core::build_portfolio_view(
            &[],
            &filter,
            now,
            Some(hodei_boards_core::DEFAULT_MAX_SOURCE_AGE_SECS),
        );
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        );
    }
    let roots = params.roots(&project.root);
    let mut view = crate::portfolio::portfolio_local(
        &roots,
        &filter,
        now,
        Some(hodei_boards_core::DEFAULT_MAX_SOURCE_AGE_SECS),
    );
    let unassigned_assignee = params
        .unassigned_assignee
        .as_deref()
        .is_some_and(|value| value == "true" || value == "1");
    let unassigned_team = params
        .unassigned_team
        .as_deref()
        .is_some_and(|value| value == "true" || value == "1");
    if unassigned_assignee {
        let mut unassigned_ids: BTreeSet<String> = BTreeSet::new();
        for root in &roots {
            if let Ok(root_project) = ProjectContext::open(root) {
                if let Ok(tasks) = task::load_tasks(&root_project) {
                    for task in tasks {
                        if task.assignee.iter().all(|name| name.trim().is_empty()) {
                            unassigned_ids.insert(task.id);
                        }
                    }
                }
            }
        }
        view.entries
            .retain(|entry| unassigned_ids.contains(entry.task_id.as_str()));
        view.total_items = view.entries.len();
    }
    if unassigned_team {
        view.entries.retain(|entry| {
            entry
                .team
                .as_deref()
                .is_none_or(|team| team.trim().is_empty())
        });
        view.total_items = view.entries.len();
    }
    if let Some(impediment) = params
        .impediment
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        view.entries.retain(|entry| entry.state == impediment);
        view.total_items = view.entries.len();
    }
    if let Some(key) = params
        .key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        view.entries.retain(|entry| entry.canonical_key == key);
        view.total_items = view.entries.len();
    }
    json_response(
        StatusCode::OK,
        serde_json::to_value(&view).unwrap_or(Value::Null),
    )
}

async fn post_work_portfolio_edit(State(state): State<LocalApiState>, body: Bytes) -> Response {
    if state.hosted.is_some() {
        // Hosted writes go through the federation owner endpoint;
        // this local-profile route answers uniform absence here.
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    let project = state.project.read().expect("project lock").clone();
    let scope = crate::work_experience::local_scope(&project);
    if work_shell_scope_mismatch(&state, &scope).is_some() {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let link = value
        .get("link")
        .or_else(|| value.get("canonicalKey"))
        .or_else(|| value.get("key"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let Some(link) = link.filter(|value| !value.trim().is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "link is required");
    };
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    match crate::portfolio::edit_via_portfolio_local(
        &[project.root.clone()],
        &link,
        text("title"),
        text("status"),
        text("expectedRevision"),
        crate::task_claims::claim_now(),
        Some(hodei_boards_core::DEFAULT_MAX_SOURCE_AGE_SECS),
    ) {
        Ok(report) => json_response(
            StatusCode::OK,
            serde_json::to_value(&report).unwrap_or(Value::Null),
        ),
        Err(error) => portfolio_error_response(error),
    }
}

async fn get_work_shell(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        let visible = match work_visible_active(&state, &context, &project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        let (claims, known) =
            work_claims_map(&state, &context, &project, &visible, &principal).await;
        let report = crate::work_experience::my_work_authorized(
            &visible,
            &claims,
            known,
            &work_gate_scope(gate),
            &principal,
            &hodei_boards_core::WorkFilter::default(),
            crate::task_claims::claim_now(),
        );
        let saved_queries = match crate::work_experience::list_saved_queries_local(&project) {
            Ok(queries) => queries,
            Err(error) => return work_error_response(error),
        };
        let snapshot = crate::work_experience::ShellSnapshot {
            schema_version: hodei_boards_core::EXPERIENCE_SCHEMA_VERSION,
            scope: work_gate_scope(gate),
            principal: principal.clone(),
            ui_state: if report.items.is_empty() {
                "empty"
            } else {
                "ready"
            }
            .to_string(),
            my_work_count: report.items.len(),
            claims_status: report.claims_status,
            saved_queries,
            sources: vec![work_gate_source_view(&state, &context, gate)],
            cached_views: 0,
        };
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&snapshot).unwrap_or(Value::Null),
        );
    }
    let Some(actor) = params.get("actor").filter(|value| !value.trim().is_empty()) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    };
    let actor = actor.clone();
    work_sync_principal(&state, &actor);
    let scope = crate::work_experience::local_scope(&project);
    if let Some(shell_scope) = work_shell_scope_mismatch(&state, &scope) {
        let cached = state.shell.lock().expect("shell lock").cache_len();
        let snapshot = crate::work_experience::ShellSnapshot {
            schema_version: hodei_boards_core::EXPERIENCE_SCHEMA_VERSION,
            scope: shell_scope,
            principal: actor,
            ui_state: "empty".to_string(),
            my_work_count: 0,
            claims_status: "unknown".to_string(),
            saved_queries: Vec::new(),
            sources: Vec::new(),
            cached_views: cached,
        };
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&snapshot).unwrap_or(Value::Null),
        );
    }
    match crate::work_experience::shell_local(&project, &actor) {
        Ok(mut snapshot) => {
            snapshot.cached_views = state.shell.lock().expect("shell lock").cache_len();
            json_response(
                StatusCode::OK,
                serde_json::to_value(&snapshot).unwrap_or(Value::Null),
            )
        }
        Err(error) => work_error_response(error),
    }
}

fn work_gate_source_view(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    gate: &crate::hosted::HostedGate,
) -> crate::work_experience::SourceAdminView {
    let _ = state;
    let manageable =
        LocalApiState::hosted_context(context).is_some_and(|ctx| gate.can_write_source(ctx));
    let scope = work_gate_scope(gate);
    crate::work_experience::SourceAdminView {
        source_id: scope.source_id.clone(),
        source_hrn: Some(gate.scope().source_hrn().canonical()),
        scope,
        visible: true,
        manageable,
        editable: manageable,
        sync: crate::work_experience::SourceSyncState {
            status: "unknown".to_string(),
            revision: None,
            observed_at_unix: None,
            coverage:
                "hosted gate source; federation sync is not composed on the local API surface"
                    .to_string(),
        },
    }
}

async fn get_work_sources(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    if let Some(gate) = &state.hosted {
        if LocalApiState::hosted_context(&context).is_none() {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        }
        let sources = vec![work_gate_source_view(&state, &context, gate)];
        return json_response(
            StatusCode::OK,
            json!({ "sources": serde_json::to_value(&sources).unwrap_or(Value::Null), "withheldSources": 0 }),
        );
    }
    let sources = crate::work_experience::sources_local(&project);
    json_response(
        StatusCode::OK,
        json!({ "sources": serde_json::to_value(&sources).unwrap_or(Value::Null), "withheldSources": 0 }),
    )
}

async fn post_work_scope(State(state): State<LocalApiState>, body: Bytes) -> Response {
    if state.hosted.is_some() {
        return error_response(
            StatusCode::CONFLICT,
            "hosted scope is trusted and cannot be switched",
        );
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let nested = value.get("scope").cloned().unwrap_or_else(|| value.clone());
    let account = nested.get("account").and_then(Value::as_str).unwrap_or("");
    let source_id = nested.get("sourceId").and_then(Value::as_str).unwrap_or("");
    let project_id = nested
        .get("projectId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let Some(scope) = hodei_boards_core::ExperienceScope::new(account, project_id, source_id)
    else {
        return error_response(StatusCode::BAD_REQUEST, "scope is malformed");
    };
    let (purged, principal) = {
        let mut shell = state.shell.lock().expect("shell lock");
        if let Some(actor) = value.get("actor").and_then(Value::as_str) {
            if !actor.trim().is_empty() && shell.principal() != actor {
                shell.switch_principal(actor.to_string());
            }
        }
        let purged = shell.switch_scope(scope.clone());
        (purged, shell.principal().to_string())
    };
    // HDB-288 (AC2): a scope change invalidates every WebMCP tool
    // session and consent permit issued under the previous scope.
    state.invalidate_webmcp_sessions();
    json_response(
        StatusCode::OK,
        json!({
            "scope": serde_json::to_value(&scope).unwrap_or(Value::Null),
            "purged": purged,
            "principal": principal,
            "cachedViews": 0,
        }),
    )
}

async fn get_work_saved_queries(
    State(state): State<LocalApiState>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    match crate::work_experience::list_saved_queries_local(&project) {
        Ok(queries) => {
            // Optional actor filter (HDB-312): `?actor=` lists only that
            // owner's views (normalized comparison); without it the full
            // list is returned, as before, for the My Work surface.
            let queries: Vec<_> = match params.get("actor").filter(|value| !value.trim().is_empty()) {
                Some(actor) => {
                    let wanted = hodei_boards_core::normalize_principal(actor);
                    queries
                        .into_iter()
                        .filter(|query| {
                            hodei_boards_core::normalize_principal(&query.owner) == wanted
                        })
                        .collect()
                }
                None => queries,
            };
            json_response(
                StatusCode::OK,
                json!({ "savedQueries": serde_json::to_value(&queries).unwrap_or(Value::Null) }),
            )
        }
        Err(error) => work_error_response(error),
    }
}

async fn post_work_saved_query(State(state): State<LocalApiState>, body: Bytes) -> Response {
    if state.hosted.is_some() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "hosted saved-query writes are not composed for this scope",
        );
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let id = value.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let actor = value
        .get("actor")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if id.is_empty() || actor.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "id and actor are required");
    }
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(id)
        .to_string();
    let filter = value.get("filter").cloned().unwrap_or_else(|| json!({}));
    let project = state.project.read().expect("project lock").clone();
    match crate::work_experience::save_query_local(
        &project,
        id,
        &title,
        actor,
        work_filter_from_value(&filter),
    ) {
        Ok(query) => json_response(
            StatusCode::OK,
            serde_json::to_value(&query).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

async fn get_work_saved_query_execute(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let query = match crate::work_experience::list_saved_queries_local(&project) {
        Ok(queries) => match queries.into_iter().find(|item| item.id == id) {
            Some(query) => query,
            None => return error_response(StatusCode::NOT_FOUND, "saved query not found"),
        },
        Err(error) => return work_error_response(error),
    };
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        let visible = match work_visible_active(&state, &context, &project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        let (claims, known) =
            work_claims_map(&state, &context, &project, &visible, &principal).await;
        let execution = crate::work_experience::execute_saved_query_authorized(
            &query,
            &visible,
            &claims,
            known,
            &work_gate_scope(gate),
            &principal,
            crate::task_claims::claim_now(),
        );
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&execution).unwrap_or(Value::Null),
        );
    }
    let body_actor = claim_body_fields(&body).ok().and_then(|value| {
        value
            .get("actor")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let actor = params
        .get("actor")
        .cloned()
        .or(body_actor)
        .filter(|value| !value.trim().is_empty());
    let Some(actor) = actor else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    };
    work_sync_principal(&state, &actor);
    let scope = crate::work_experience::local_scope(&project);
    if work_shell_scope_mismatch(&state, &scope).is_some() {
        let execution = crate::work_experience::SavedQueryExecution {
            query,
            scope_matches: false,
            claims_status: "unknown".to_string(),
            items: Vec::new(),
        };
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&execution).unwrap_or(Value::Null),
        );
    }
    let tasks = match work_visible_active(&state, &context, &project) {
        Ok(tasks) => tasks,
        Err(response) => return response,
    };
    let (claims, known) = crate::work_experience::claims_map_local(&project, &tasks);
    let execution = crate::work_experience::execute_saved_query_authorized(
        &query,
        &tasks,
        &claims,
        known,
        &scope,
        &actor,
        crate::task_claims::claim_now(),
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(&execution).unwrap_or(Value::Null),
    )
}

async fn delete_work_saved_query(
    State(state): State<LocalApiState>,
    AxPath(id): AxPath<String>,
) -> Response {
    if state.hosted.is_some() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "hosted saved-query writes are not composed for this scope",
        );
    }
    let project = state.project.read().expect("project lock").clone();
    match crate::work_experience::SavedQueryStore::for_project(&project).delete(&id) {
        Ok(true) => json_response(StatusCode::OK, json!({ "deleted": true, "id": id })),
        Ok(false) => error_response(StatusCode::NOT_FOUND, "saved query not found"),
        Err(error) => work_error_response(error),
    }
}

async fn get_work_open(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let params = parse_work_projects_query(raw.as_deref().unwrap_or(""));
    let project = state.project.read().expect("project lock").clone();
    let Some(link_text) = params
        .link
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "link is required");
    };
    let link_text = link_text.to_string();
    if let Some(gate) = &state.hosted {
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let principal = ctx.principal().subject().as_str().to_string();
        let link = match hodei_boards_core::DeepLink::parse(&link_text) {
            Ok(link) => link,
            Err(_) => {
                return error_response(StatusCode::BAD_REQUEST, "deep link is malformed");
            }
        };
        // A lane-carrying link pins its lane: this gate serves one
        // trusted lane, and any other token is a foreign destination.
        if link
            .lane
            .as_deref()
            .is_some_and(|lane| lane != hosted_lane_token(gate))
        {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        }
        let visible = match work_visible_active(&state, &context, &project) {
            Ok(visible) => visible,
            Err(response) => return response,
        };
        let scope = work_gate_scope(gate);
        let visible_ids: Vec<String> = visible.iter().map(|task| task.id.clone()).collect();
        let task_id = match link.authorize(&scope, &visible_ids) {
            Ok(task_id) => task_id,
            Err(_) => return error_response(StatusCode::NOT_FOUND, "task not found"),
        };
        let Some(found) = visible.iter().find(|task| task.id == task_id) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let (claims, known) = work_claims_map(
            &state,
            &context,
            &project,
            std::slice::from_ref(found),
            &principal,
        )
        .await;
        let claim = claims.get(&task_id).and_then(|record| record.as_ref());
        let inputs = crate::work_experience::work_inputs(std::slice::from_ref(found), &scope);
        let item = hodei_boards_core::project_work_item(
            &inputs[0],
            claim,
            known,
            &principal,
            crate::task_claims::claim_now(),
        );
        let opened = crate::work_experience::OpenedLink {
            link: link.clone(),
            scope: scope.clone(),
            item: crate::work_experience::work_item_out(item, found, &scope),
        };
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&opened).unwrap_or(Value::Null),
        );
    }
    let Some(actor) = params.actor().map(str::to_string) else {
        return error_response(StatusCode::BAD_REQUEST, "actor is required");
    };
    work_sync_principal(&state, &actor);
    let scope = crate::work_experience::local_scope(&project);
    if work_shell_scope_mismatch(&state, &scope).is_some() {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    // Lane-carrying links pin their lane over the composed roots
    // (repeated `project` keys, defaulting to the opened project);
    // a lane outside that context answers uniform NotFound.
    let roots = params.roots(&project.root);
    match crate::work_experience::open_deep_link_parallel_local(&roots, &link_text, &actor) {
        Ok(opened) => json_response(
            StatusCode::OK,
            serde_json::to_value(&opened).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

async fn get_work_panels(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    if let Some(gate) = &state.hosted {
        let (project, visible, task) = match claim_route_load(&state, &context, &id) {
            Ok(loaded) => loaded,
            Err(response) => {
                // Uniform absence on this route: withheld and
                // missing tasks answer byte-identical, without
                // echoing the requested id back.
                if response.status() == StatusCode::NOT_FOUND {
                    return error_response(StatusCode::NOT_FOUND, "task not found");
                }
                return response;
            }
        };
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let input = match context_authorized_input(&state, &context, &project, &visible, &task) {
            Ok(input) => input,
            Err(response) => return response,
        };
        let request = crate::task_context::ContextRequestParams::new(
            task.id.clone(),
            crate::task_claims::claim_now(),
        );
        let capsule = match crate::task_context::build_hosted(input, &request) {
            Ok(capsule) => capsule,
            Err(_) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "context unavailable");
            }
        };
        let now = crate::task_claims::claim_now();
        let revision = hodei_boards_backlog::claims::task_revision(&task);
        let eligibility = match gate.claims() {
            Some(claims) => match claims
                .explain_eligibility(
                    ctx,
                    gate.scope(),
                    &task,
                    &visible,
                    &project.config,
                    now,
                    revision.clone(),
                )
                .await
            {
                Ok(report) => Ok(report),
                Err(crate::hosted_claims::HostedClaimError::Storage) => {
                    Err("claim-store-unavailable".to_string())
                }
                Err(error) => return hosted_claim_error_response(error),
            },
            None => {
                let authorization = if gate.can_write_task(ctx, &task.id) {
                    hodei_boards_backlog::claims::AuthorizationVerdict::Allowed
                } else {
                    hodei_boards_backlog::claims::AuthorizationVerdict::Denied
                };
                match crate::hosted_claims::HostedClaimService::explain_without_service(
                    ctx,
                    &task,
                    &visible,
                    &project.config,
                    authorization,
                    now,
                    revision.clone(),
                ) {
                    Ok(report) => Ok(report),
                    Err(_) => Err("claim-store-unavailable".to_string()),
                }
            }
        };
        let store = hodei_boards_backlog::evidence::FileEvidenceStore::for_project(&project);
        if !state.hosted_dir_confined(&project, &project.backlog_path.join(".evidence")) {
            state.hosted_audit(&context, "task.panels.read", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
        let evidence = match store.load(&task.id) {
            Ok(records) => Ok(crate::semantic_query::EvidenceBundle {
                report: crate::task_evidence::view_with_records(&task, &records, &project.root),
                artifact_root: project.root.clone(),
            }),
            Err(_) => Err("evidence-store-unavailable".to_string()),
        };
        let explanation = crate::semantic_query::build_semantic_explanation(
            crate::semantic_query::SemanticParts {
                task: &task,
                visible_tasks: &visible,
                config: &project.config,
                task_revision: revision,
                eligibility,
                evidence,
                eligibility_source: "hosted-claims".to_string(),
                evidence_source: "hosted-evidence-store".to_string(),
                budget: crate::semantic_query::SemanticBudgetRequest {
                    max_depth: None,
                    max_nodes: None,
                    max_time_ms: None,
                    page_size: None,
                    page_offset: None,
                },
            },
        );
        let panels =
            crate::work_experience::build_panels(work_gate_scope(gate), capsule, explanation);
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&panels).unwrap_or(Value::Null),
        );
    }
    let scope = crate::work_experience::local_scope(&project);
    if work_shell_scope_mismatch(&state, &scope).is_some() {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    let options = crate::work_experience::PanelLoadOptions::from_query(
        params.get("include").map(String::as_str),
    );
    match crate::work_experience::panels_with_options_local(
        &project,
        &id,
        params.get("actor").map(String::as_str),
        options,
    ) {
        Ok(panels) => json_response(
            StatusCode::OK,
            serde_json::to_value(&panels).unwrap_or(Value::Null),
        ),
        Err(error) => work_error_response(error),
    }
}

/// Work dossier (HDB-42 / UX-04): the same three-plane read
/// projection the CLI serves. The local profile composes the
/// INT-01 journal projections; the hosted gate composes native,
/// capsule, evidence and the washed claim reading over the
/// visible corpus and declares executions and decisions unknown
/// (no provider composed there in this base). Uniform not-found
/// for withheld, missing and foreign-scope targets alike.
async fn get_work_dossier(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    if let Some(gate) = &state.hosted {
        let (project, visible, task) = match claim_route_load(&state, &context, &id) {
            Ok(loaded) => loaded,
            Err(response) => {
                if response.status() == StatusCode::NOT_FOUND {
                    return error_response(StatusCode::NOT_FOUND, "task not found");
                }
                return response;
            }
        };
        let _ = &visible;
        let Some(ctx) = LocalApiState::hosted_context(&context) else {
            return error_response(StatusCode::NOT_FOUND, "task not found");
        };
        let input = match context_authorized_input(&state, &context, &project, &visible, &task) {
            Ok(input) => input,
            Err(response) => return response,
        };
        let now = crate::task_claims::claim_now();
        let request = crate::task_context::ContextRequestParams::new(task.id.clone(), now);
        let capsule = match crate::task_context::build_hosted(input, &request) {
            Ok(capsule) => Some(capsule),
            Err(_) => None,
        };
        let store = hodei_boards_backlog::evidence::FileEvidenceStore::for_project(&project);
        if !state.hosted_dir_confined(&project, &project.backlog_path.join(".evidence")) {
            state.hosted_audit(&context, "task.dossier.read", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "task not found");
        }
        let (evidence, evidence_known) = match store.load(&task.id) {
            Ok(records) => (
                crate::task_evidence::view_with_records(&task, &records, &project.root),
                true,
            ),
            Err(_) => (
                hodei_boards_backlog::evidence::report_with(&task, &[], &project.root),
                false,
            ),
        };
        let principal = ctx.principal().subject().as_str().to_string();
        let (claims_map, claims_known) = work_claims_map(
            &state,
            &context,
            &project,
            std::slice::from_ref(&task),
            &principal,
        )
        .await;
        let scope = work_gate_scope(gate);
        let identity = crate::task_dossier::hosted_identity(&task, &scope);
        let view = crate::task_dossier::assemble_dossier(crate::task_dossier::DossierParts {
            task: crate::task_dossier::task_input_with_identity(&project, &task, identity),
            capsule,
            evidence,
            evidence_known,
            executions: Vec::new(),
            executions_known: false,
            missing_request_count: 0,
            claim: claims_map.get(&task.id).cloned().flatten(),
            claim_known: claims_known,
            questions: crate::task_dossier::question_inputs(&task, &[]),
            decisions: Vec::new(),
            decisions_known: false,
            external_findings: Vec::new(),
            external_findings_known: false,
            cost_access: hodei_boards_core::CostAccessInput {
                executions: hodei_boards_core::CostSourceAccess::NotVisible,
                evidence: hodei_boards_core::CostSourceAccess::Visible,
                claim: hodei_boards_core::CostSourceAccess::Visible,
            },
            may_request: false,
            adapter_offers_delivery: false,
            now_unix: now,
        });
        return json_response(
            StatusCode::OK,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        );
    }
    let scope = crate::work_experience::local_scope(&project);
    if work_shell_scope_mismatch(&state, &scope).is_some() {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    if params.get("view").map(String::as_str) == Some("tabs") {
        let options = crate::task_dossier::DossierTabLoadOptions::from_query(
            params.get("tab").map(String::as_str),
            params.get("include").map(String::as_str),
        );
        return match crate::task_dossier::dossier_tabs_local(
            &project,
            &id,
            params.get("actor").map(String::as_str),
            options,
        ) {
            Ok(view) => json_response(
                StatusCode::OK,
                serde_json::to_value(&view).unwrap_or(Value::Null),
            ),
            Err(crate::task_dossier::DossierError::NotFound) => {
                error_response(StatusCode::NOT_FOUND, "task not found")
            }
            Err(crate::task_dossier::DossierError::Io(message)) => {
                error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
            }
            Err(crate::task_dossier::DossierError::CheckpointRejected(rejection)) => {
                error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("CHECKPOINT_REJECTED: {}", rejection.reason),
                )
            }
        };
    }
    let request_ids: Vec<String> = params
        .get("request")
        .map(|raw| {
            raw.split(',')
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let now = crate::task_claims::claim_now();
    match crate::task_dossier::dossier_local_async(&project, &id, &request_ids, now).await {
        Ok(view) => json_response(
            StatusCode::OK,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        ),
        Err(crate::task_dossier::DossierError::NotFound) => {
            error_response(StatusCode::NOT_FOUND, "task not found")
        }
        Err(crate::task_dossier::DossierError::Io(message)) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
        }
        Err(crate::task_dossier::DossierError::CheckpointRejected(rejection)) => {
            // Unreachable on this route (it supplies no checkpoint),
            // answered honestly instead of masking the variant.
            error_response(
                StatusCode::BAD_REQUEST,
                &format!("CHECKPOINT_REJECTED: {}", rejection.reason),
            )
        }
    }
}

/// Metadata-only library view (HDB-257 / S25): documents, decisions, and
/// classified task references without reading file contents.
///
/// In the hosted profile every collection is filtered through the caller's
/// authorized visibility rules.
async fn get_work_library(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let doc_store = DocumentStore::from_project(&project);
    let docs = doc_store
        .list_documents()
        .map(|items| state.hosted_visible_documents(&context, &project, items))
        .unwrap_or_default();
    let documents_json: Vec<Value> = docs.iter().map(document_list_json).collect();

    let dec_store = DecisionStore::from_project(&project);
    let decisions = dec_store
        .list_decisions()
        .map(|items| state.hosted_visible_decisions(&context, &project, items))
        .unwrap_or_default();
    let decisions_json: Vec<Value> = decisions.iter().map(decision_list_json).collect();

    let tasks = task::load_tasks(&project).unwrap_or_default();
    let visible_tasks = state.hosted_visible_tasks(&context, tasks);
    let mut task_references: Vec<Value> = Vec::new();
    for task in &visible_tasks {
        let refs_meta = crate::task_dossier::list_task_references_metadata(&project, task);
        let attachments = crate::task_dossier::list_task_attachments_metadata(&project, &task.id)
            .unwrap_or_default();
        if refs_meta.is_empty() && attachments.is_empty() {
            continue;
        }
        task_references.push(json!({
            "taskId": task.id,
            "title": task.title,
            "references": refs_meta,
            "attachments": attachments,
        }));
    }

    json_response(
        StatusCode::OK,
        json!({
            "schemaVersion": hodei_boards_core::EXPERIENCE_SCHEMA_VERSION,
            "documents": documents_json,
            "decisions": decisions_json,
            "taskReferences": task_references,
        }),
    )
}

/// Maximum byte length of one imported Markdown body (HDB-321): the
/// 256 KiB ceiling the Studio library import announces.
const LIBRARY_IMPORT_MAX_CONTENT_BYTES: usize = 262_144;

/// Imports one Markdown document through the document store
/// (HDB-321 / R9-12): the write half of the cross-project library,
/// over the same store and serialization as document creation, with
/// no parallel store or format of its own.
///
/// Every rule is checked before the store writes anything, so a
/// refusal — empty or oversize body, invalid type, or a repeated
/// managed title without an explicit destination — leaves the
/// project tree untouched. A repeated title (trimmed,
/// case-insensitive) requires `destination`: `"create"` for a new
/// document, or `"replace"` with `replaceId` naming the existing
/// document, whose current file revision fences the update inside
/// the store. Success answers like document creation, plus the
/// destination taken. In the gated profile a duplicate the
/// principal may not write answers the uniform 404 before any
/// 409 identity is revealed (HDB-321).
async fn post_work_library_import(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request payload"),
    };
    let title = match payload.get("title").and_then(Value::as_str) {
        Some(value) => value.to_string(),
        None => match payload.get("filename").and_then(Value::as_str) {
            Some(filename) => filename
                .trim_end_matches(".md")
                .trim_end_matches(".MD")
                .to_string(),
            None => String::new(),
        },
    };
    if title.trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Document title is required");
    }
    let content = match payload.get("content") {
        None | Some(Value::Null) => {
            return error_response(StatusCode::BAD_REQUEST, "Document content is required")
        }
        Some(Value::String(value)) => value.clone(),
        Some(_) => {
            return error_response(StatusCode::BAD_REQUEST, "Document content must be a string.")
        }
    };
    if content.len() > LIBRARY_IMPORT_MAX_CONTENT_BYTES {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Document content exceeds the 256 KiB import limit.",
        );
    }
    if content.trim().is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Document content cannot be empty.",
        );
    }
    let doc_type = match parse_document_type_field(payload.get("type")) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let destination = match payload.get("destination") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) if value == "create" || value == "replace" => {
            Some(value.clone())
        }
        Some(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Import destination must be \"create\" or \"replace\".",
            )
        }
    };
    let replace_id = match payload.get("replaceId") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Import replaceId must be a string.",
            )
        }
    };
    if destination.as_deref() == Some("replace") && replace_id.is_none() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Replacing a document requires replaceId.",
        );
    }
    let project = state.project.read().expect("project lock").clone();
    let store = DocumentStore::from_project(&project);
    if !state.hosted_docs_dir_confined(&project, &store) {
        state.hosted_audit(&context, "library.import", "traversal_denied");
        return error_response(StatusCode::FORBIDDEN, "Document storage is unavailable");
    }
    let documents = match store.list_documents() {
        Ok(documents) => documents,
        Err(error) => return error.http_response(),
    };
    let wanted = title.trim().to_lowercase();
    let duplicate = documents.iter().find(|document| {
        document.kind == DocumentKind::Managed
            && document.title.trim().to_lowercase() == wanted
    });
    let duplicate_conflict = |message: &str, existing: &Document| {
        json_response(
            StatusCode::CONFLICT,
            json!({
                "error": message,
                "existingId": existing.id,
                "existingTitle": existing.title,
                "existingPath": existing.path,
            }),
        )
    };
    // The duplicate identity is only revealed to a principal the
    // gated profile lets write that record (HDB-321 correction):
    // without the per-record write gate the answer is the same
    // uniform 404 as `put_document`, never a 409 oracle of
    // existence or title. Locally the gate is always open, so the
    // local contract below is unchanged.
    let duplicate_write_allowed = |existing: &Document| {
        !state.hosted_is_gated()
            || (state.hosted_can_write_document(&context, existing)
                && hosted_canonical_document_allows(&state, &context, &project, existing, true))
    };
    if destination.as_deref() == Some("replace") {
        let Some(existing) = duplicate else {
            // Gated replace of a missing title answers the same
            // uniform 404 as a withheld one, so the status alone
            // cannot oracle existence either.
            if state.hosted_is_gated() {
                return error_response(StatusCode::NOT_FOUND, "Document not found");
            }
            return error_response(
                StatusCode::CONFLICT,
                "There is no existing document with this title to replace; nothing was imported.",
            );
        };
        if !duplicate_write_allowed(existing) {
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
        if replace_id.as_deref() != Some(existing.id.as_str()) {
            return duplicate_conflict(
                "replaceId does not match the existing document with this title; nothing was imported.",
                existing,
            );
        }
        let expected_revision = std::fs::read(store.file_path(existing))
            .ok()
            .map(|bytes| sha256_hex(&bytes));
        let input = DocumentUpdateInput {
            id: existing.id.clone(),
            selector_kind: Some(
                hodei_boards_backlog::documents::DocumentSelectorKind::Managed,
            ),
            title: None,
            content: Some(content),
            doc_type,
            path: None,
            tags: None,
            expected_revision,
        };
        return match store.update_document(input) {
            Ok(document) => {
                state.request_watch();
                let mut response = Map::new();
                response.insert("success".to_string(), json!(true));
                response.insert("destination".to_string(), json!("replace"));
                if let Value::Object(fields) = managed_document_json(&document) {
                    for (key, value) in fields {
                        response.insert(key, value);
                    }
                }
                json_response(StatusCode::OK, Value::Object(response))
            }
            Err(error) => error.http_response(),
        };
    }
    if let Some(existing) = duplicate {
        if destination.is_none() {
            if !duplicate_write_allowed(existing) {
                return error_response(StatusCode::NOT_FOUND, "Document not found");
            }
            return duplicate_conflict(
                "A document with this title already exists in this project. Choose an explicit destination to import.",
                existing,
            );
        }
    }
    let input = DocumentCreateInput {
        title,
        content: Some(content),
        doc_type,
        path: None,
        tags: None,
    };
    match store.create_document(input) {
        Ok(document) => {
            state.request_watch();
            let mut response = Map::new();
            response.insert("success".to_string(), json!(true));
            response.insert("destination".to_string(), json!("create"));
            if let Value::Object(fields) = managed_document_json(&document) {
                for (key, value) in fields {
                    response.insert(key, value);
                }
            }
            json_response(StatusCode::CREATED, Value::Object(response))
        }
        Err(error) => error.http_response(),
    }
}

/// Metadata-only references and custody attachments for one task (HDB-257 / S25).
///
/// Never reads file bytes. In the hosted profile, withheld and missing tasks
/// return the same uniform 404.
async fn get_work_task_references(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let (project, _visible, task) = if state.hosted.is_some() {
        match claim_route_load(&state, &context, &id) {
            Ok(loaded) => loaded,
            Err(response) => {
                if response.status() == StatusCode::NOT_FOUND {
                    return not_found_response();
                }
                return response;
            }
        }
    } else {
        let project = state.project.read().expect("project lock").clone();
        let all = match task::load_all_tasks(&project) {
            Ok(all) => all,
            Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        };
        let Some(task) = task::resolve_task_for_view(&project, &all, &id)
            .ok()
            .flatten()
        else {
            return not_found_response();
        };
        (project, all, task)
    };
    let references = crate::task_dossier::list_task_references_metadata(&project, &task);
    let attachments = crate::task_dossier::list_task_attachments_metadata(&project, &task.id)
        .unwrap_or_default();
    json_response(
        StatusCode::OK,
        json!({
            "schemaVersion": hodei_boards_core::EXPERIENCE_SCHEMA_VERSION,
            "taskId": task.id,
            "references": references,
            "attachments": attachments,
        }),
    )
}

/// Serves one authorized custody attachment from `backlog/attachments/<id>/<name>`.
///
/// Enforces task read authorization on open (in the hosted profile), canonical
/// directory confinement (no traversal or escaping symlinks), and safe response
/// headers so untrusted HTML/SVG is never interpreted.
async fn get_work_task_attachment(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath((id, name)): AxPath<(String, String)>,
) -> Response {
    let decoded_name = match percent_decode(&name) {
        Ok(value) => value,
        Err(()) => return not_found_response(),
    };
    if decoded_name.is_empty()
        || decoded_name.contains('/')
        || decoded_name.contains('\\')
        || decoded_name.contains('\0')
        || decoded_name.contains("..")
    {
        return not_found_response();
    }
    let (project, _visible, task) = if state.hosted.is_some() {
        match claim_route_load(&state, &context, &id) {
            Ok(loaded) => loaded,
            Err(response) => {
                if response.status() == StatusCode::NOT_FOUND {
                    return not_found_response();
                }
                return response;
            }
        }
    } else {
        let project = state.project.read().expect("project lock").clone();
        let all = match task::load_all_tasks(&project) {
            Ok(all) => all,
            Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        };
        let Some(task) = task::resolve_task_for_view(&project, &all, &id)
            .ok()
            .flatten()
        else {
            return not_found_response();
        };
        (project, all, task)
    };
    let att_root = project.backlog_path.join("attachments").join(&task.id);
    let file_path = att_root.join(&decoded_name);
    let canonical_root = canonical_project_root(&project);
    let Ok(canonical_att_root) = std::fs::canonicalize(&att_root) else {
        return not_found_response();
    };
    let Ok(canonical_file) = std::fs::canonicalize(&file_path) else {
        return not_found_response();
    };
    if !canonical_file.starts_with(&canonical_att_root)
        || !canonical_file.starts_with(&canonical_root)
    {
        if state.hosted_is_gated() {
            state.hosted_audit(&context, "task.attachment.read", "traversal_denied");
        }
        return not_found_response();
    }
    let Ok(metadata) = std::fs::metadata(&canonical_file) else {
        return not_found_response();
    };
    if !metadata.is_file() {
        return not_found_response();
    }
    let bytes = match std::fs::read(&canonical_file) {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
                "Internal Server Error",
            )
                .into_response()
        }
    };
    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, asset_content_type(&file_path))],
        bytes,
    )
        .into_response();
    apply_untrusted_file_headers(&mut response, is_active_markup_extension(&file_path));
    response
}

/// Declared support evidence write (HDB-31), local profile only:
/// the hosted gate composes no evidence provider, so writes there
/// fail closed instead of silently landing in the compat files.
/// Recording never changes the task status on any profile.
async fn post_task_evidence(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    use hodei_boards_core::{ExecutionResult, KnowledgeClass};
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    if state.hosted.is_some() {
        // Fail closed (HDB-33): evidence writes — and any future
        // `--run` execution — never run supplied commands in the
        // hosted profile; the refusal is audited without payload.
        state.hosted_audit(&context, "task.evidence.write", "callback_denied");
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "hosted evidence provider is not composed for this scope",
        );
    }
    let body_value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected_task_revision = body_value
        .get("expectedTaskRevision")
        .and_then(Value::as_str);
    if crate::task_evidence::check_expected_task_revision(&task, expected_task_revision).is_err() {
        return error_response(
            StatusCode::CONFLICT,
            "stale task revision: reload task before recording evidence",
        );
    }
    let selector = if let Some(hash) = body_value.get("criterionHash").and_then(Value::as_str) {
        if !hodei_boards_core::is_sha256_hex(hash) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "criterionHash must be 64 lowercase hex chars",
            );
        }
        crate::task_evidence::CriterionSelector::Hash(hash.to_string())
    } else if let Some(index) = body_value.get("criterionIndex").and_then(Value::as_u64) {
        crate::task_evidence::CriterionSelector::Index(index as u32)
    } else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "criterionIndex or criterionHash is required",
        );
    };
    let Some(result) = body_value
        .get("result")
        .and_then(Value::as_str)
        .and_then(ExecutionResult::parse)
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "result must be pass|fail|not-run|blocked",
        );
    };
    let knowledge = match body_value.get("knowledgeClass").and_then(Value::as_str) {
        Some(raw) => match KnowledgeClass::parse(raw) {
            Some(KnowledgeClass::Observed) | None => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "knowledgeClass observed is reserved for executed evidence",
                )
            }
            Some(class) => class,
        },
        None => KnowledgeClass::Declared,
    };
    let artifacts: Vec<String> = body_value
        .get("artifacts")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let input = crate::task_evidence::AddSupportInput {
        criterion: selector,
        producer: body_value
            .get("producer")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        method: body_value
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        knowledge_class: knowledge,
        result: Some(result),
        run_command: None,
        code_revision: body_value
            .get("codeRevision")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        artifacts,
        note: body_value
            .get("note")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        recorded_at: crate::task_claims::claim_now(),
    };
    match crate::task_evidence::add_support(&project, &task, input) {
        Ok(record) => json_response(
            StatusCode::OK,
            serde_json::to_value(&record).unwrap_or(Value::Null),
        ),
        Err(error) => error_response(StatusCode::BAD_REQUEST, &error.to_string()),
    }
}

/// Explicit criterion acceptance write (HDB-31 / HDB-256), local
/// profile only: the hosted gate composes no evidence provider, so
/// writes there fail closed. Binds the acceptance to the explicit
/// local actor, criterion identity and observed task revision; when
/// `expectedTaskRevision` is supplied and no longer matches, it
/// refuses with HTTP 409 without recording. Never changes task
/// status on any profile.
async fn post_task_evidence_accept(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    if state.hosted.is_some() {
        state.hosted_audit(&context, "task.evidence.accept", "callback_denied");
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "hosted evidence provider is not composed for this scope",
        );
    }
    let body_value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected_task_revision = body_value
        .get("expectedTaskRevision")
        .and_then(Value::as_str);
    if crate::task_evidence::check_expected_task_revision(&task, expected_task_revision).is_err() {
        return error_response(
            StatusCode::CONFLICT,
            "stale task revision: reload task before accepting evidence",
        );
    }
    let selector = if let Some(hash) = body_value.get("criterionHash").and_then(Value::as_str) {
        if !hodei_boards_core::is_sha256_hex(hash) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "criterionHash must be 64 lowercase hex chars",
            );
        }
        crate::task_evidence::CriterionSelector::Hash(hash.to_string())
    } else if let Some(index) = body_value.get("criterionIndex").and_then(Value::as_u64) {
        crate::task_evidence::CriterionSelector::Index(index as u32)
    } else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "criterionIndex or criterionHash is required",
        );
    };
    let Some(accept_by) = body_value
        .get("acceptBy")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "acceptBy is required; assignee, session and claim references do not substitute the acceptor",
        );
    };
    let method = body_value
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("acceptance");
    let supports: Vec<String> = body_value
        .get("supports")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    match crate::task_evidence::accept(
        &project,
        &task,
        &selector,
        accept_by,
        method,
        body_value
            .get("scope")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        body_value
            .get("policy")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        body_value
            .get("targetStatus")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        supports,
        body_value
            .get("receipt")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        body_value
            .get("note")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        crate::task_claims::claim_now(),
    ) {
        Ok(record) => json_response(
            StatusCode::OK,
            serde_json::to_value(&record).unwrap_or(Value::Null),
        ),
        Err(error) => error_response(StatusCode::BAD_REQUEST, &error.to_string()),
    }
}

/// Maps a review failure onto the shared REVIEW_* codes with
/// the HTTP status of its class. Store details (server paths)
/// never surface in this profile's error body.
fn review_error_response(error: &crate::task_review::ReviewServiceError) -> Response {
    use crate::task_review::ReviewServiceError;
    use hodei_boards_core::ReviewError;
    let (status, message) = match error {
        ReviewServiceError::TaskNotFound => {
            (StatusCode::NOT_FOUND, format!("{}: {error}", error.code()))
        }
        ReviewServiceError::InvalidActor => {
            (StatusCode::BAD_REQUEST, format!("{}: {error}", error.code()))
        }
        ReviewServiceError::Core(
            ReviewError::InvalidActor
            | ReviewError::InvalidReason
            | ReviewError::InvalidVerdict,
        ) => (StatusCode::BAD_REQUEST, format!("{}: {error}", error.code())),
        ReviewServiceError::Core(
            ReviewError::DuplicateOpen
            | ReviewError::NoOpenReview
            | ReviewError::StaleAnchor
            | ReviewError::DuplicateVerdict,
        ) => (StatusCode::CONFLICT, format!("{}: {error}", error.code())),
        ReviewServiceError::Core(ReviewError::InvalidRecord(_)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "REVIEW_INVALID_RECORD: stored review record is invalid".to_string(),
        ),
        ReviewServiceError::Store(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "REVIEW_STORE_UNAVAILABLE: review store unavailable".to_string(),
        ),
    };
    error_response(status, &message)
}

/// Anchored review is a local-profile loop: hosted scopes
/// refuse before any record is read or written, like evidence
/// acceptance.
fn review_hosted_refusal(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    action: &'static str,
) -> Option<Response> {
    if state.hosted.is_some() {
        state.hosted_audit(context, action, "callback_denied");
        return Some(error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "REVIEW_HOSTED_NOT_COMPOSED: hosted review provider is not composed for this scope",
        ));
    }
    None
}

/// Review consultation (HDB-375): stored rounds and verdicts
/// with freshness derived against the current anchor, through
/// the same use case as CLI and MCP.
async fn get_task_review(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    if let Some(refusal) = review_hosted_refusal(&state, &context, "task.review.read") {
        return refusal;
    }
    match crate::task_review::show_review(&project, &task) {
        Ok(show) => json_response(
            StatusCode::OK,
            serde_json::to_value(&show).unwrap_or(Value::Null),
        ),
        Err(error) => review_error_response(&error),
    }
}

/// Opens an anchored review round (HDB-375) through the shared
/// use case; the sealed package answers in the body.
async fn post_task_review_open(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    if let Some(refusal) = review_hosted_refusal(&state, &context, "task.review.open") {
        return refusal;
    }
    let body_value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let actor = body_value
        .get("actor")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match crate::task_review::open_review_async(
        &project,
        &task,
        actor,
        crate::task_claims::claim_now(),
    )
    .await
    {
        Ok(outcome) => json_response(
            StatusCode::CREATED,
            serde_json::to_value(&outcome).unwrap_or(Value::Null),
        ),
        Err(error) => review_error_response(&error),
    }
}

/// Records an anchored review verdict (HDB-375) through the
/// shared use case; a stale anchor answers 409, never a dictum
/// over history.
async fn post_task_review_verdict(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let (project, _visible, task) = match claim_route_load(&state, &context, &id) {
        Ok(loaded) => loaded,
        Err(response) => return response,
    };
    if let Some(refusal) = review_hosted_refusal(&state, &context, "task.review.verdict") {
        return refusal;
    }
    let body_value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match crate::task_review::record_verdict(
        &project,
        &task,
        body_value.get("actor").and_then(Value::as_str).unwrap_or_default(),
        body_value
            .get("verdict")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        body_value
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        crate::task_claims::claim_now(),
    ) {
        Ok(view) => json_response(
            StatusCode::CREATED,
            serde_json::to_value(&view).unwrap_or(Value::Null),
        ),
        Err(error) => review_error_response(&error),
    }
}

/// Claim backend used by change-proposal handlers: the compatible file
/// provider locally and preloaded hosted journal records when gated.
enum ChangesClaimBackend {
    File(crate::task_changes::FileClaimSource),
    Preloaded(crate::task_changes::PreloadedClaims),
}

impl crate::task_changes::ClaimSource for ChangesClaimBackend {
    fn current_claim(
        &self,
        task_id: &str,
    ) -> Result<Option<hodei_boards_core::ClaimRecord>, String> {
        match self {
            Self::File(source) => crate::task_changes::ClaimSource::current_claim(source, task_id),
            Self::Preloaded(source) => {
                crate::task_changes::ClaimSource::current_claim(source, task_id)
            }
        }
    }
}

fn changes_local_actor(value: &Value) -> Result<String, Response> {
    value
        .get("actor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|actor| !actor.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                "--actor is required; assignee, session and claim references do not substitute the acting principal",
            )
        })
}

fn hosted_changes_binding(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
) -> Result<hodei_boards_core::ProposalBinding, Response> {
    let ctx = LocalApiState::hosted_context(context)
        .ok_or_else(|| error_response(StatusCode::FORBIDDEN, "verified context required"))?;
    let gate = state
        .hosted
        .as_ref()
        .ok_or_else(|| error_response(StatusCode::FORBIDDEN, "hosted context required"))?;
    Ok(hodei_boards_core::ProposalBinding {
        tenant: ctx.account().as_str().to_string(),
        actor: ctx.principal().subject().as_str().to_string(),
        scope: gate.scope().source_hrn().canonical(),
    })
}

async fn preload_changes_claims(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &ProjectContext,
    task_ids: &[String],
    now: i64,
    require_write: bool,
) -> Result<ChangesClaimBackend, Response> {
    if state.hosted.is_none() {
        return Ok(ChangesClaimBackend::File(
            crate::task_changes::FileClaimSource::for_project(project),
        ));
    }
    let ctx = LocalApiState::hosted_context(context)
        .ok_or_else(|| error_response(StatusCode::FORBIDDEN, "verified context required"))?;
    let gate = state.hosted.as_ref().expect("checked");
    let service = gate.claims().ok_or_else(|| {
        error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "hosted claim provider is not composed for this scope",
        )
    })?;
    let scope = gate.scope().clone();
    let mut claims = crate::task_changes::PreloadedClaims::new();
    for id in task_ids {
        let allowed = if require_write {
            gate.can_write_task(ctx, id)
        } else {
            gate.can_read_task(ctx, id)
        };
        if !allowed {
            return Err(error_response(StatusCode::NOT_FOUND, "Task not found"));
        }
        let record = service
            .current_record(&scope, id, now)
            .await
            .map_err(hosted_claim_error_response)?;
        claims.insert(id, record);
    }
    Ok(ChangesClaimBackend::Preloaded(claims))
}

fn change_error_response(error: &crate::task_changes::ChangeError, gated: bool) -> Response {
    use crate::task_changes::ChangeError;
    use hodei_boards_core::ProposalError;
    let code = error.code();
    let status = match error {
        ChangeError::Invalid(_) => StatusCode::BAD_REQUEST,
        ChangeError::NotFound(_) => StatusCode::NOT_FOUND,
        ChangeError::Proposal(ProposalError::TokenNotTransferable) => StatusCode::FORBIDDEN,
        ChangeError::Proposal(
            ProposalError::InvalidToken
            | ProposalError::InvalidField(_)
            | ProposalError::ReceiptMissingEvidence,
        ) => StatusCode::BAD_REQUEST,
        ChangeError::Proposal(ProposalError::ClaimChanged) => StatusCode::CONFLICT,
        ChangeError::Mutation(MutationError::TaskChanged { .. }) => StatusCode::CONFLICT,
        ChangeError::Mutation(MutationError::IntentConflict { .. }) => StatusCode::CONFLICT,
        ChangeError::Mutation(MutationError::IntentIncomplete { .. }) => StatusCode::CONFLICT,
        ChangeError::Mutation(MutationError::NotFound { .. } | MutationError::InvalidId { .. }) => {
            StatusCode::NOT_FOUND
        }
        ChangeError::Mutation(
            MutationError::Validation(_) | MutationError::FrontmatterReference { .. },
        ) => StatusCode::BAD_REQUEST,
        ChangeError::Mutation(MutationError::Ambiguous { .. } | MutationError::Lock(_)) => {
            StatusCode::CONFLICT
        }
        ChangeError::Mutation(MutationError::Parse(_) | MutationError::Io { .. }) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
        ChangeError::Store(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    let message = if gated
        && matches!(
            error,
            ChangeError::Store(_)
                | ChangeError::Mutation(MutationError::Io { .. } | MutationError::Parse(_))
        ) {
        "proposal storage unavailable".to_string()
    } else {
        error.to_string()
    };
    json_response(status, json!({ "error": message, "code": code }))
}

fn changes_store_ids(project: &ProjectContext, token: &str) -> Vec<String> {
    let store = hodei_boards_backlog::proposals::FileProposalStore::for_project(project);
    store
        .load_preview(token)
        .ok()
        .flatten()
        .map(|preview| preview.items.into_iter().map(|item| item.task_id).collect())
        .unwrap_or_default()
}

/// Deterministic preview of change proposals (HDB-34 / AG-04). Uses the
/// exact same validation and visible scope as apply and reserves
/// nothing: no task lock, no claim and no task-file write.
async fn post_task_changes_preview(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let gated = state.hosted_is_gated();
    if gated
        && (!state.hosted_task_store_confined(&project)
            || !state.hosted_dir_confined(&project, &project.backlog_path.join(".proposals")))
    {
        state.hosted_audit(&context, "task.changes.preview", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let mut requests: Vec<crate::task_changes::PreviewItemRequest> =
        match serde_json::from_value(value.get("items").cloned().unwrap_or(Value::Null)) {
            Ok(items) => items,
            Err(error) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("items must be an array of taskId and edit: {error}"),
                )
            }
        };
    if requests.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "at least one change target is required",
        );
    }
    let now = crate::task_claims::claim_now();
    let (binding, visible_ids) = if gated {
        let binding = match hosted_changes_binding(&state, &context) {
            Ok(binding) => binding,
            Err(response) => return response,
        };
        let tasks = task::load_tasks(&project).unwrap_or_default();
        let visible = state.hosted_visible_tasks(&context, tasks.clone());
        let prefix = project
            .config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string());
        for request in &mut requests {
            let Some(found) = visible
                .iter()
                .find(|task| task::task_ids_equal(&request.task_id, &task.id, &prefix))
            else {
                return error_response(StatusCode::NOT_FOUND, "Task not found");
            };
            request.task_id = found.id.clone();
        }
        let visible_ids = state.hosted_visible_task_id_set(&context, &tasks);
        (binding, visible_ids)
    } else {
        let actor = match changes_local_actor(&value) {
            Ok(actor) => actor,
            Err(response) => return response,
        };
        (crate::task_changes::local_binding(&project, &actor), None)
    };
    let ids: Vec<String> = requests
        .iter()
        .map(|request| request.task_id.clone())
        .collect();
    let claims = match preload_changes_claims(&state, &context, &project, &ids, now, true).await {
        Ok(claims) => claims,
        Err(response) => return response,
    };
    match crate::task_changes::preview_changes(
        &project,
        &binding,
        &requests,
        &claims,
        now,
        visible_ids.as_ref(),
    ) {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => change_error_response(&error, gated),
    }
}

/// Applies a previewed batch with per-item receipts and recoverable
/// conflicts (HDB-34 / AG-04).
async fn post_task_changes_apply(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let gated = state.hosted_is_gated();
    if gated
        && (!state.hosted_task_store_confined(&project)
            || !state.hosted_dir_confined(&project, &project.backlog_path.join(".proposals")))
    {
        state.hosted_audit(&context, "task.changes.apply", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(token) = value
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToString::to_string)
    else {
        return error_response(StatusCode::BAD_REQUEST, "token is required");
    };
    let batch_id = value
        .get("batchId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let ids = changes_store_ids(&project, &token);
    if gated {
        let tasks = task::load_tasks(&project).unwrap_or_default();
        for id in &ids {
            if let Some(task) = tasks
                .iter()
                .find(|task| task::task_ids_equal(id, &task.id, "task"))
            {
                if task
                    .file_path
                    .as_ref()
                    .is_some_and(|path| !state.hosted_write_confined(&project, path))
                {
                    state.hosted_audit(&context, "task.changes.apply", "traversal_denied");
                    return error_response(StatusCode::NOT_FOUND, "Task not found");
                }
            }
        }
    }
    let now = crate::task_claims::claim_now();
    let (binding, visible_ids) = if gated {
        let binding = match hosted_changes_binding(&state, &context) {
            Ok(binding) => binding,
            Err(response) => return response,
        };
        let tasks = task::load_tasks(&project).unwrap_or_default();
        let visible_ids = state.hosted_visible_task_id_set(&context, &tasks);
        (binding, visible_ids)
    } else {
        let actor = match changes_local_actor(&value) {
            Ok(actor) => actor,
            Err(response) => return response,
        };
        (crate::task_changes::local_binding(&project, &actor), None)
    };
    let claims = match preload_changes_claims(&state, &context, &project, &ids, now, true).await {
        Ok(claims) => claims,
        Err(response) => return response,
    };
    match crate::task_changes::apply_change(
        &project,
        &token,
        &binding,
        batch_id.as_deref(),
        &claims,
        now,
        visible_ids.as_ref(),
    ) {
        Ok(value) => {
            state.request_watch();
            json_response(StatusCode::OK, value)
        }
        Err(error) => change_error_response(&error, gated),
    }
}

/// Re-reads a preview and reports conflicts with original, proposed and
/// current content (HDB-34 / AG-04).
async fn get_task_change(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(token): AxPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let gated = state.hosted_is_gated();
    if gated
        && (!state.hosted_task_store_confined(&project)
            || !state.hosted_dir_confined(&project, &project.backlog_path.join(".proposals")))
    {
        state.hosted_audit(&context, "task.changes.read", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let now = crate::task_claims::claim_now();
    let ids = changes_store_ids(&project, &token);
    let (binding, visible_ids) = if gated {
        let binding = match hosted_changes_binding(&state, &context) {
            Ok(binding) => binding,
            Err(response) => return response,
        };
        let tasks = task::load_tasks(&project).unwrap_or_default();
        let visible_ids = state.hosted_visible_task_id_set(&context, &tasks);
        (binding, visible_ids)
    } else {
        let Some(actor) = query
            .get("actor")
            .map(|value| value.trim().to_string())
            .filter(|actor| !actor.is_empty())
        else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "--actor is required; assignee, session and claim references do not substitute the acting principal",
            );
        };
        (crate::task_changes::local_binding(&project, &actor), None)
    };
    let claims = match preload_changes_claims(&state, &context, &project, &ids, now, false).await {
        Ok(claims) => claims,
        Err(response) => return response,
    };
    match crate::task_changes::view_change(
        &project,
        &token,
        &binding,
        &claims,
        now,
        visible_ids.as_ref(),
    ) {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => change_error_response(&error, gated),
    }
}

/// Preserves a local proposed candidate without touching the task.
async fn post_task_changes_draft(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let gated = state.hosted_is_gated();
    if gated
        && (!state.hosted_task_store_confined(&project)
            || !state.hosted_dir_confined(&project, &project.backlog_path.join(".proposals")))
    {
        state.hosted_audit(&context, "task.changes.draft", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(token) = value
        .get("token")
        .and_then(Value::as_str)
        .map(ToString::to_string)
    else {
        return error_response(StatusCode::BAD_REQUEST, "token is required");
    };
    let Some(task_id) = value
        .get("taskId")
        .and_then(Value::as_str)
        .map(ToString::to_string)
    else {
        return error_response(StatusCode::BAD_REQUEST, "taskId is required");
    };
    let proposed = value.get("proposedContent").and_then(Value::as_str);
    let reason = value.get("reason").and_then(Value::as_str);
    let now = crate::task_claims::claim_now();
    let (binding, visible_ids) = if gated {
        let binding = match hosted_changes_binding(&state, &context) {
            Ok(binding) => binding,
            Err(response) => return response,
        };
        let ctx = match LocalApiState::hosted_context(&context) {
            Some(ctx) => ctx,
            None => return error_response(StatusCode::FORBIDDEN, "verified context required"),
        };
        let gate = state.hosted.as_ref().expect("gated");
        if !gate.can_write_task(ctx, &task_id) {
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
        let tasks = task::load_tasks(&project).unwrap_or_default();
        let visible_ids = state.hosted_visible_task_id_set(&context, &tasks);
        (binding, visible_ids)
    } else {
        let actor = match changes_local_actor(&value) {
            Ok(actor) => actor,
            Err(response) => return response,
        };
        (crate::task_changes::local_binding(&project, &actor), None)
    };
    match crate::task_changes::preserve_draft(
        &project,
        &token,
        &binding,
        &task_id,
        proposed,
        reason,
        now,
        visible_ids.as_ref(),
    ) {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => change_error_response(&error, gated),
    }
}

/// Rebuilds a proposal against current state after a conflict.
async fn post_task_changes_redo(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let gated = state.hosted_is_gated();
    if gated
        && (!state.hosted_task_store_confined(&project)
            || !state.hosted_dir_confined(&project, &project.backlog_path.join(".proposals")))
    {
        state.hosted_audit(&context, "task.changes.redo", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(token) = value
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToString::to_string)
    else {
        return error_response(StatusCode::BAD_REQUEST, "token is required");
    };
    let now = crate::task_claims::claim_now();
    let ids = changes_store_ids(&project, &token);
    let (binding, visible_ids) = if gated {
        let binding = match hosted_changes_binding(&state, &context) {
            Ok(binding) => binding,
            Err(response) => return response,
        };
        let tasks = task::load_tasks(&project).unwrap_or_default();
        let visible_ids = state.hosted_visible_task_id_set(&context, &tasks);
        (binding, visible_ids)
    } else {
        let actor = match changes_local_actor(&value) {
            Ok(actor) => actor,
            Err(response) => return response,
        };
        (crate::task_changes::local_binding(&project, &actor), None)
    };
    let claims = match preload_changes_claims(&state, &context, &project, &ids, now, true).await {
        Ok(claims) => claims,
        Err(response) => return response,
    };
    match crate::task_changes::redo_change(
        &project,
        &token,
        &binding,
        &claims,
        now,
        visible_ids.as_ref(),
    ) {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => change_error_response(&error, gated),
    }
}

/// Bandeja list handler (HDB-328): every proposal of the scope
/// with its derived state. Any actor of the scope may list.
async fn get_tasks_changes_list(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let gated = state.hosted_is_gated();
    if gated
        && (!state.hosted_task_store_confined(&project)
            || !state.hosted_dir_confined(&project, &project.backlog_path.join(".proposals")))
    {
        state.hosted_audit(&context, "task.changes.list", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let (binding, visible_ids) = if gated {
        let binding = match hosted_changes_binding(&state, &context) {
            Ok(binding) => binding,
            Err(response) => return response,
        };
        let tasks = task::load_tasks(&project).unwrap_or_default();
        let visible_ids = state.hosted_visible_task_id_set(&context, &tasks);
        (binding, visible_ids)
    } else {
        let Some(actor) = query
            .get("actor")
            .map(|value| value.trim().to_string())
            .filter(|actor| !actor.is_empty())
        else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "--actor is required; assignee, session and claim references do not substitute the acting principal",
            );
        };
        (crate::task_changes::local_binding(&project, &actor), None)
    };
    match crate::task_changes::list_changes(&project, &binding, visible_ids.as_ref()) {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => change_error_response(&error, gated),
    }
}

/// Bandeja review read (HDB-328). In the local profile any actor
/// of the scope may read the comparison (integrity revalidated
/// against the recorded binding); in the hosted profile the
/// strict HDB-34 binding applies.
async fn get_task_change_review(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(token): AxPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let gated = state.hosted_is_gated();
    if gated
        && (!state.hosted_task_store_confined(&project)
            || !state.hosted_dir_confined(&project, &project.backlog_path.join(".proposals")))
    {
        state.hosted_audit(&context, "task.changes.review", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let now = crate::task_claims::claim_now();
    let ids = changes_store_ids(&project, &token);
    let (binding, visible_ids) = if gated {
        let binding = match hosted_changes_binding(&state, &context) {
            Ok(binding) => binding,
            Err(response) => return response,
        };
        let tasks = task::load_tasks(&project).unwrap_or_default();
        let visible_ids = state.hosted_visible_task_id_set(&context, &tasks);
        (binding, visible_ids)
    } else {
        let Some(actor) = query
            .get("actor")
            .map(|value| value.trim().to_string())
            .filter(|actor| !actor.is_empty())
        else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "--actor is required; assignee, session and claim references do not substitute the acting principal",
            );
        };
        (crate::task_changes::local_binding(&project, &actor), None)
    };
    let claims = match preload_changes_claims(&state, &context, &project, &ids, now, false).await {
        Ok(claims) => claims,
        Err(response) => return response,
    };
    match crate::task_changes::review_change(
        &project,
        &token,
        &binding,
        &claims,
        now,
        visible_ids.as_ref(),
        !gated,
    ) {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => change_error_response(&error, gated),
    }
}

/// Withdraws a proposal without applying it (HDB-328). The
/// presenter must be the recorded binding actor; the withdrawn
/// proposal stays readable in the bandeja and can never apply.
async fn post_task_changes_withdraw(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let gated = state.hosted_is_gated();
    if gated
        && (!state.hosted_task_store_confined(&project)
            || !state.hosted_dir_confined(&project, &project.backlog_path.join(".proposals")))
    {
        state.hosted_audit(&context, "task.changes.withdraw", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(token) = value
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToString::to_string)
    else {
        return error_response(StatusCode::BAD_REQUEST, "token is required");
    };
    let now = crate::task_claims::claim_now();
    let visible_ids = if gated {
        let binding = match hosted_changes_binding(&state, &context) {
            Ok(binding) => binding,
            Err(response) => return response,
        };
        let tasks = task::load_tasks(&project).unwrap_or_default();
        let visible_ids = state.hosted_visible_task_id_set(&context, &tasks);
        return match crate::task_changes::withdraw_change(
            &project,
            &token,
            &binding,
            now,
            visible_ids.as_ref(),
        ) {
            Ok(value) => json_response(StatusCode::OK, value),
            Err(error) => change_error_response(&error, gated),
        };
    } else {
        None
    };
    let actor = match changes_local_actor(&value) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let binding = crate::task_changes::local_binding(&project, &actor);
    match crate::task_changes::withdraw_change(&project, &token, &binding, now, visible_ids.as_ref())
    {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => change_error_response(&error, gated),
    }
}

/// Takes a proposal into review by another actor (HDB-328, local
/// profile only): re-binds the preview to the presented actor
/// under a new token so the reviewer can then apply or withdraw
/// it under the strict binding, preserving the original proposer
/// in the stored preview (HDB-328 corrector). Hosted callers keep
/// the strict HDB-34 non-transferable check, with no change.
async fn post_task_change_take_review(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(token): AxPath<String>,
    body: Bytes,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let gated = state.hosted_is_gated();
    if gated
        && (!state.hosted_task_store_confined(&project)
            || !state.hosted_dir_confined(&project, &project.backlog_path.join(".proposals")))
    {
        state.hosted_audit(&context, "task.changes.take_review", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let (binding, visible_ids) = if gated {
        let binding = match hosted_changes_binding(&state, &context) {
            Ok(binding) => binding,
            Err(response) => return response,
        };
        let tasks = task::load_tasks(&project).unwrap_or_default();
        let visible_ids = state.hosted_visible_task_id_set(&context, &tasks);
        (binding, visible_ids)
    } else {
        let actor = match changes_local_actor(&value) {
            Ok(actor) => actor,
            Err(response) => return response,
        };
        (crate::task_changes::local_binding(&project, &actor), None)
    };
    match crate::task_changes::take_review(
        &project,
        &token,
        &binding,
        crate::task_claims::claim_now(),
        visible_ids.as_ref(),
        !gated,
    ) {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => change_error_response(&error, gated),
    }
}

/// Serves the Hodei-authored parallel-projects page (HDB-95).
async fn hodei_projects_page() -> Response {
    crate::interfaces::projects_ui::page_response()
}

/// Serves the external self-hosted parallel-projects script.
async fn hodei_projects_script() -> Response {
    crate::interfaces::projects_ui::script_response()
}

/// Serves the Hodei-authored conflict review page.
async fn hodei_change_page() -> Response {
    crate::interfaces::change_ui::page_response()
}

/// Maps an execution-center failure to its HTTP response. In
/// the gated hosted profile the center is local-only, so every
/// failure collapses to the uniform not-found with an audit
/// entry; locally the service error keeps its own status.
fn execution_error_response(error: &crate::task_executions::ExecutionCenterError) -> Response {
    use crate::task_execution::ExecutionServiceError;
    use crate::task_executions::ExecutionCenterError;
    let status = match error {
        ExecutionCenterError::Service(ExecutionServiceError::NotFound)
        | ExecutionCenterError::Service(ExecutionServiceError::NoRequestToRead)
        | ExecutionCenterError::TaskNotFound(_)
        | ExecutionCenterError::RequestNotFound(_) => StatusCode::NOT_FOUND,
        ExecutionCenterError::Service(ExecutionServiceError::PayloadMismatch { .. })
        | ExecutionCenterError::Service(ExecutionServiceError::DeliveriesExhausted)
        | ExecutionCenterError::RequestNotBoundToTask { .. } => StatusCode::CONFLICT,
        ExecutionCenterError::Service(ExecutionServiceError::Contract(_))
        | ExecutionCenterError::Service(ExecutionServiceError::DeadlineExceeded)
        | ExecutionCenterError::Service(ExecutionServiceError::ReceiptRejected { .. }) => {
            StatusCode::BAD_REQUEST
        }
        ExecutionCenterError::Service(ExecutionServiceError::Storage(_))
        | ExecutionCenterError::TasksUnavailable(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    error_response(status, &error.to_string())
}

fn execution_body_string(value: &Value, field: &str) -> Result<String, Response> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| error_response(StatusCode::BAD_REQUEST, &format!("{field} is required")))
}

/// Lists issued execution requests (HDB-329, local profile).
/// The hosted gate does not expose the local journal center:
/// it answers the uniform not-found.
async fn get_executions_list(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(&context, "execution.list", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let project = state.project.read().expect("project lock").clone();
    let now = crate::task_claims::claim_now();
    let harness = state.reference_executor.lock().await;
    match crate::task_executions::list_executions(&project, &harness, now).await {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => execution_error_response(&error),
    }
}

/// Reads one issued request and its projection (HDB-329).
async fn get_execution_read(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(request_id): AxPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(&context, "execution.read", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let Some(task_id) = query.get("taskId").map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "taskId is required");
    };
    let project = state.project.read().expect("project lock").clone();
    let now = crate::task_claims::claim_now();
    let harness = state.reference_executor.lock().await;
    match crate::task_executions::read_execution(&project, &task_id, &request_id, &harness, now).await {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => execution_error_response(&error),
    }
}

/// Issues the deterministic request for one criterion (HDB-329).
async fn post_execution_issue(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(&context, "execution.issue", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let task_id = match execution_body_string(&value, "taskId") {
        Ok(text) => text,
        Err(response) => return response,
    };
    let actor = match execution_body_string(&value, "actor") {
        Ok(text) => text,
        Err(response) => return response,
    };
    let criterion_index = value.get("criterionIndex").and_then(Value::as_u64).unwrap_or(1);
    let criterion_index = u32::try_from(criterion_index).unwrap_or(u32::MAX);
    let project = state.project.read().expect("project lock").clone();
    let now = crate::task_claims::claim_now();
    let harness = state.reference_executor.lock().await;
    match crate::task_executions::issue_execution(
        &project,
        &task_id,
        criterion_index,
        &actor,
        &harness,
        now,
    )
    .await
    {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => execution_error_response(&error),
    }
}

/// Delivers one issued request to the reference executor,
/// optionally losing the consumer response (HDB-329).
async fn post_execution_deliver(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(&context, "execution.deliver", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let task_id = match execution_body_string(&value, "taskId") {
        Ok(text) => text,
        Err(response) => return response,
    };
    let request_id = match execution_body_string(&value, "requestId") {
        Ok(text) => text,
        Err(response) => return response,
    };
    let lose_response = value.get("loseResponse").and_then(Value::as_bool).unwrap_or(false);
    let project = state.project.read().expect("project lock").clone();
    let now = crate::task_claims::claim_now();
    let mut harness = state.reference_executor.lock().await;
    match crate::task_executions::deliver_execution(
        &project,
        &task_id,
        &request_id,
        &mut harness,
        lose_response,
        now,
    )
    .await
    {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => execution_error_response(&error),
    }
}

/// Reconciles a lost response before any re-emission (HDB-329).
async fn post_execution_reconcile(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(&context, "execution.reconcile", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let value = match claim_body_fields(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let task_id = match execution_body_string(&value, "taskId") {
        Ok(text) => text,
        Err(response) => return response,
    };
    let request_id = match execution_body_string(&value, "requestId") {
        Ok(text) => text,
        Err(response) => return response,
    };
    let project = state.project.read().expect("project lock").clone();
    let now = crate::task_claims::claim_now();
    let mut harness = state.reference_executor.lock().await;
    match crate::task_executions::reconcile_execution(
        &project,
        &task_id,
        &request_id,
        &mut harness,
        now,
    )
    .await
    {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => execution_error_response(&error),
    }
}

/// Serves the external self-hosted review script.
async fn hodei_changes_script() -> Response {
    crate::interfaces::change_ui::script_response()
}

/// Tasks of the sibling projects in this state's workspace
/// manifest, for cross-project dependency validation (HDB-318).
/// The local profile only: a hosted gate keeps validation inside
/// the caller's visible corpus, so no sibling task may resolve a
/// dependency there. Unreadable siblings contribute nothing; a
/// dependency naming them then fails exactly like a missing one.
fn workspace_sibling_tasks(
    state: &LocalApiState,
    own_root: &std::path::Path,
) -> Vec<hodei_boards_backlog::task::Task> {
    if state.hosted_is_gated() {
        return Vec::new();
    }
    let Some(workspace_file) = state.workspace_file.clone() else {
        return Vec::new();
    };
    let Ok(projects) =
        hodei_boards_backlog::workspace::read_workspace_projects(&workspace_file)
    else {
        return Vec::new();
    };
    let own = own_root
        .canonicalize()
        .unwrap_or_else(|_| own_root.to_path_buf());
    let mut tasks = Vec::new();
    for project in projects {
        if project.error.is_some() {
            continue;
        }
        let root = project
            .path
            .canonicalize()
            .unwrap_or_else(|_| project.path.clone());
        if root == own {
            continue;
        }
        if let Ok(context) = hodei_boards_backlog::project::ProjectContext::open(&project.path) {
            if let Ok(mut loaded) = task::load_tasks(&context) {
                tasks.append(&mut loaded);
            }
        }
    }
    tasks
}

async fn put_task(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_or_internal_error(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let empty_map = Map::new();
    let object: &Map<String, Value> = match &payload {
        Value::Object(map) => map,
        Value::Array(_) => &empty_map,
        _ => return internal_server_error(),
    };
    let due_date = match object.get("dueDate") {
        None => Patch::Keep,
        Some(Value::Null) => Patch::Clear,
        Some(Value::String(value)) => match task::normalize_due_date(value) {
            Ok(normalized) => Patch::Set(normalized),
            Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
        },
        Some(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Due date must be a string or null.",
            )
        }
    };
    if let Some(revision) = object.get("expectedRevision") {
        if !revision.as_str().is_some_and(|value| !value.is_empty()) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "expectedRevision must be a non-empty string.",
            );
        }
    }
    let parse_dod_field = |field: &str| -> Result<Vec<i64>, Response> {
        match object.get(field) {
            None => Ok(Vec::new()),
            Some(value) => match finite_number_array(value) {
                Some(values) => Ok(values),
                None => Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("{field} must be an array of finite numbers."),
                )),
            },
        }
    };
    let remove_definition_of_done = match parse_dod_field("definitionOfDoneRemove") {
        Ok(values) => values,
        Err(response) => return response,
    };
    let check_definition_of_done = match parse_dod_field("definitionOfDoneCheck") {
        Ok(values) => values,
        Err(response) => return response,
    };
    let uncheck_definition_of_done = match parse_dod_field("definitionOfDoneUncheck") {
        Ok(values) => values,
        Err(response) => return response,
    };
    let acceptance_criteria_items_set = object
        .get("acceptanceCriteriaItems")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let text = js_optional_string(item.get("text"));
                    if text.is_empty() {
                        None
                    } else {
                        Some((text, js_truthy(item.get("checked"))))
                    }
                })
                .collect::<Vec<_>>()
        });
    let definition_of_done_add: Vec<String> = object
        .get("definitionOfDoneAdd")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| js_optional_string(Some(item)).trim().to_string())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let comments_append: Vec<String> = object
        .get("commentsAppend")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| js_optional_string(Some(item)).trim().to_string())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let comment_author = object
        .get("commentAuthor")
        .and_then(Value::as_str)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let ask_question = if object.contains_key("askQuestion") {
        let entry = object.get("askQuestion");
        match question_author(entry) {
            Ok(author) => Some(QuestionInput {
                body: entry
                    .and_then(|value| value.get("body"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                author,
            }),
            Err(response) => return response,
        }
    } else {
        None
    };
    let answer_question = if object.contains_key("answerQuestion") {
        let entry = object.get("answerQuestion");
        match question_author(entry) {
            Ok(author) => Some(AnswerQuestionInput {
                index: entry
                    .and_then(|value| value.get("index"))
                    .and_then(Value::as_f64)
                    .map(|value| value.max(0.0) as u32)
                    .unwrap_or(0),
                body: entry
                    .and_then(|value| value.get("body"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                author,
            }),
            Err(response) => return response,
        }
    } else {
        None
    };
    let input = EditTaskInput {
        title: object
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        description: object
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
        status: object
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string),
        assignee: object.get("assignee").and_then(coerced_string_list),
        labels: object.get("labels").and_then(coerced_string_list),
        priority: object
            .get("priority")
            .and_then(Value::as_str)
            .map(str::to_string),
        task_type: object
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_string),
        project: match object.get("project") {
            Some(Value::String(value)) => Some(value.clone()),
            Some(Value::Null) => Some(String::new()),
            _ => None,
        },
        milestone: match object.get("milestone") {
            Some(Value::String(value)) => Patch::Set(value.clone()),
            Some(Value::Null) => Patch::Clear,
            _ => Patch::Keep,
        },
        dependencies: object.get("dependencies").and_then(coerced_string_list),
        documentation: object.get("documentation").and_then(coerced_string_list),
        references: object.get("references").and_then(coerced_string_list),
        modified_files: object.get("modifiedFiles").and_then(coerced_string_list),
        implementation_plan: object
            .get("implementationPlan")
            .and_then(Value::as_str)
            .map(str::to_string),
        implementation_notes: object
            .get("implementationNotes")
            .and_then(Value::as_str)
            .map(str::to_string),
        final_summary: object
            .get("finalSummary")
            .and_then(Value::as_str)
            .map(str::to_string),
        due_date,
        acceptance_criteria_items_set,
        add_definition_of_done: definition_of_done_add,
        remove_definition_of_done,
        check_definition_of_done,
        uncheck_definition_of_done,
        comments_append,
        comment_author,
        ask_question,
        answer_question,
        expected_revision: object
            .get("expectedRevision")
            .and_then(Value::as_str)
            .map(str::to_string),
        ..EditTaskInput::default()
    };
    let project = state.project.read().expect("project lock");
    // Gated store confinement (HDB-33 fix wave): refuse before
    // the mutation core loads or writes through an escaped store
    // directory; the uniform answer matches a missing task.
    if !state.hosted_task_store_confined(&project) {
        state.hosted_audit(&context, "task.write", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let loaded = task::load_tasks(&project).ok().unwrap_or_default();
    // With a gate, dependency validation sees only visible tasks:
    // a withheld dependency fails exactly like a missing one.
    let visible_ids = state.hosted_visible_task_id_set(&context, &loaded);
    let previous_task = loaded
        .iter()
        .find(|task| task::task_ids_equal(&task.id, &id, "task"));
    // Per-file write confinement (HDB-33 fix wave): a planted
    // symlink at the target task (or draft) file itself refuses
    // the edit before the core writes, leaving the link and its
    // outside target untouched — the same seam documents use.
    if state.hosted_is_gated() {
        let target_path = previous_task
            .and_then(|task| task.file_path.as_ref())
            .cloned()
            .or_else(|| {
                lifecycle::list_drafts(&project)
                    .into_iter()
                    .find(|draft| task::task_ids_equal(&draft.id, &id, "draft"))
                    .and_then(|draft| draft.file_path)
            });
        if target_path
            .as_ref()
            .is_some_and(|path| !state.hosted_write_confined(&project, path))
        {
            state.hosted_audit(&context, "task.write", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
    }
    let previous = previous_task.map(|task| task.raw_content.clone());
    let previous_digest = previous_task
        .and_then(|task| task.file_path.as_ref())
        .and_then(|path| std::fs::read(path).ok())
        .map(|bytes| sha256_hex(&bytes));
    let canonical_id = previous_task.map(|task| task.id.clone());
    let had_metadata = match &canonical_id {
        Some(canonical) => state.mutation_metadata(&loaded, canonical),
        None => {
            // The oracle mutation loader initializes its content store
            // before resolving the target, so a missing or archived task
            // still leaves the store ready for the next detail read. A
            // draft target resolves against the working copy instead and
            // leaves the store untouched.
            let is_draft = lifecycle::list_drafts(&project)
                .iter()
                .any(|draft| task::task_ids_equal(&draft.id, &id, "draft"));
            if !is_draft {
                state.ensure_store_metadata(&loaded);
            }
            None
        }
    };
    // Cross-project dependencies validate against the union of the
    // workspace's projects (HDB-318); the sibling corpus loads only
    // when this payload actually carries dependency changes.
    let extra_tasks = if input.dependencies.is_some()
        || !input.add_dependencies.is_empty()
        || !input.remove_dependencies.is_empty()
    {
        workspace_sibling_tasks(&state, &project.root.clone())
    } else {
        Vec::new()
    };
    match hodei_boards_backlog::mutate::edit_task_with_extra_corpus(
        &project,
        &id,
        input,
        visible_ids.as_ref(),
        extra_tasks,
    ) {
        Ok(updated) => {
            let current_digest = std::fs::read(&updated.file_path)
                .ok()
                .map(|bytes| sha256_hex(&bytes));
            let changed = previous_digest != current_digest;
            if changed {
                state.forget_last_modified(std::slice::from_ref(&updated.task.id));
            }
            state.request_watch();
            let options = TaskJsonOptions {
                last_modified: false,
                source: Some("local"),
            };
            let mut body = task_json_with_override(&updated.task, options, had_metadata.as_deref());
            if let Value::Object(map) = &mut body {
                if let Some(raw_content) = &previous {
                    map.insert("rawContent".to_string(), json!(raw_content));
                    map.insert("source".to_string(), json!("local"));
                }
            }
            if state.hosted_is_gated() {
                let visible_tasks = state
                    .hosted_visible_tasks(&context, task::load_tasks(&project).unwrap_or_default());
                let visible_documents = state.hosted_visible_documents_in(&context, &project);
                let prefix = project
                    .config
                    .task_prefix
                    .clone()
                    .unwrap_or_else(|| "task".to_string());
                state.hosted_scrub_task_value(
                    &mut body,
                    &visible_tasks,
                    &visible_documents,
                    &prefix,
                );
            }
            json_response(StatusCode::OK, body)
        }
        Err(MutationError::NotFound { .. }) | Err(MutationError::InvalidId { .. }) => {
            error_response(StatusCode::BAD_REQUEST, &format!("Task not found: {id}"))
        }
        Err(error) => mutation_response(&error),
    }
}

/// Maps one task lifecycle failure to the oracle response, shared by
/// the archive, restore and delete routes (same guards, HDB-60).
fn lifecycle_task_error_response(error: LifecycleError, id: &str) -> Response {
    match error {
        LifecycleError::TaskNotFound { .. } => {
            error_response(StatusCode::NOT_FOUND, &format!("Task {id} not found."))
        }
        error @ (LifecycleError::Lock(_)
        | LifecycleError::AmbiguousDraft { .. }
        | LifecycleError::ConfirmationRequired { .. }) => {
            error_response(StatusCode::CONFLICT, &error.to_string())
        }
        error @ LifecycleError::Mutation(
            MutationError::Lock(_) | MutationError::Ambiguous { .. },
        ) => error_response(StatusCode::CONFLICT, &error.to_string()),
        error @ (LifecycleError::ArchivedReadOnly { .. }
        | LifecycleError::NotArchived { .. }
        | LifecycleError::HasSubtasks { .. }
        | LifecycleError::FileExists { .. }
        | LifecycleError::Validation(_)
        | LifecycleError::DraftUnreadable { .. }
        | LifecycleError::DraftIdentity { .. }
        | LifecycleError::Mutation(_)) => error_response(
            StatusCode::BAD_REQUEST,
            &format_error_for_web(&error.to_string()),
        ),
        error => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Serializes a `LifecycleImpact` report for the GUI/HTTP API.
fn lifecycle_impact_json(impact: &lifecycle::LifecycleImpact) -> Value {
    json!({
        "kind": impact.kind.as_str(),
        "id": impact.id,
        "title": impact.title,
        "action": impact.action.as_str(),
        "archived": impact.archived,
        "reversible": impact.reversible,
        "scope": impact.scope,
        "sourcePath": impact.source_path,
        "destinationPath": impact.destination_path,
        "idPolicy": impact.id_policy.as_str(),
        "linkPolicy": impact.link_policy.as_str(),
        "affectedLinks": impact.affected_links,
        "subtasks": impact.subtasks,
        "reservation": impact.reservation.as_ref().map(|r| json!({
            "scope": r.scope,
            "status": r.status,
            "holder": r.holder,
            "generation": r.generation,
            "leaseExpiresAt": r.lease_expires_at,
        })),
        "blockingReasons": impact.blocking_reasons,
        "restoreVsDeleteNote": impact.restore_vs_delete_note,
        "policySummary": impact.policy_summary,
    })
}

/// Returns the real lifecycle impact, link policy and reservation state before acting.
async fn get_lifecycle_impact(
    State(state): State<LocalApiState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(kind_raw) = query.get("kind").map(String::as_str) else {
        return error_response(StatusCode::BAD_REQUEST, "Missing required query param: kind");
    };
    let Some(id) = query.get("id").map(String::as_str) else {
        return error_response(StatusCode::BAD_REQUEST, "Missing required query param: id");
    };
    let action_raw = query
        .get("action")
        .map(String::as_str)
        .unwrap_or("delete");
    let kind: lifecycle::LifecycleKind = match kind_raw.parse() {
        Ok(kind) => kind,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
    };
    let action: lifecycle::LifecycleAction = match action_raw.parse() {
        Ok(action) => action,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
    };
    let project = state.project.read().expect("project lock");
    match lifecycle::inspect_lifecycle(&project, kind, id, action) {
        Ok(impact) => json_response(StatusCode::OK, lifecycle_impact_json(&impact)),
        Err(LifecycleError::TaskNotFound { .. } | LifecycleError::DraftNotFound { .. }) => {
            error_response(StatusCode::NOT_FOUND, &format!("{kind} {id} not found."))
        }
        Err(error) => error_response(StatusCode::BAD_REQUEST, &error.to_string()),
    }
}

/// Permanently deletes a record only after confirming target ID and irreversible effect.
async fn post_lifecycle_delete_confirmed(
    State(state): State<LocalApiState>,
    body: axum::body::Bytes,
) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return error_response(StatusCode::BAD_REQUEST, &format!("Invalid JSON: {error}"));
        }
    };
    let Some(kind_raw) = payload.get("kind").and_then(Value::as_str) else {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: kind");
    };
    let Some(id) = payload.get("id").and_then(Value::as_str) else {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: id");
    };
    let kind: lifecycle::LifecycleKind = match kind_raw.parse() {
        Ok(kind) => kind,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
    };
    let confirmation = lifecycle::DeleteConfirmation {
        target_id: payload
            .get("confirmTargetId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        confirm_effect: payload
            .get("confirmEffect")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let project = state.project.read().expect("project lock");
    let impact = match lifecycle::inspect_lifecycle(&project, kind, id, lifecycle::LifecycleAction::Delete) {
        Ok(impact) => impact,
        Err(LifecycleError::TaskNotFound { .. } | LifecycleError::DraftNotFound { .. }) => {
            return error_response(StatusCode::NOT_FOUND, &format!("{kind} {id} not found."));
        }
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error.to_string()),
    };
    let error_with_impact = |error: LifecycleError| -> Response {
        match error {
            LifecycleError::ConfirmationRequired { .. } => json_response(
                StatusCode::CONFLICT,
                json!({
                    "success": false,
                    "error": error.to_string(),
                    "impact": lifecycle_impact_json(&impact),
                }),
            ),
            other => lifecycle_task_error_response(other, id),
        }
    };
    match kind {
        lifecycle::LifecycleKind::Task => match lifecycle::delete_task_confirmed(&project, id, &confirmation) {
            Ok(outcome) => {
                let mut changed = outcome.cleaned_task_ids.clone();
                changed.push(outcome.task_id.clone());
                state.forget_last_modified(&changed);
                state.request_watch();
                json_response(
                    StatusCode::OK,
                    json!({
                        "success": true,
                        "id": outcome.task_id,
                        "cleanedTaskIds": outcome.cleaned_task_ids,
                        "impact": lifecycle_impact_json(&impact),
                    }),
                )
            }
            Err(error) => error_with_impact(error),
        },
        lifecycle::LifecycleKind::Doc => match lifecycle::delete_document_confirmed(&project, id, &confirmation) {
            Ok(Some(change)) => {
                state.request_watch();
                json_response(
                    StatusCode::OK,
                    json!({
                        "success": true,
                        "id": change.id,
                        "listedAsDocumentingBy": change.listed_as_documenting_by,
                        "impact": lifecycle_impact_json(&impact),
                    }),
                )
            }
            Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Document not found: {id}")),
            Err(error) => error_with_impact(error),
        },
        lifecycle::LifecycleKind::Decision => match lifecycle::delete_decision_confirmed(&project, id, &confirmation) {
            Ok(Some(change)) => {
                state.request_watch();
                json_response(
                    StatusCode::OK,
                    json!({
                        "success": true,
                        "id": change.id,
                        "listedAsDocumentingBy": change.listed_as_documenting_by,
                        "impact": lifecycle_impact_json(&impact),
                    }),
                )
            }
            Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Decision not found: {id}")),
            Err(error) => error_with_impact(error),
        },
        lifecycle::LifecycleKind::Milestone => {
            let handling = match payload.get("taskHandling").and_then(Value::as_str) {
                Some("keep") => milestones::TaskHandling::Keep,
                Some("reassign") => milestones::TaskHandling::Reassign,
                _ => milestones::TaskHandling::Clear,
            };
            let reassign_to = payload.get("reassignTo").and_then(Value::as_str);
            match lifecycle::remove_milestone_confirmed(&project, id, handling, reassign_to, &confirmation) {
                Ok(outcome) => {
                    state.forget_last_modified(&outcome.updated_task_ids);
                    state.request_watch();
                    json_response(
                        StatusCode::OK,
                        json!({
                            "success": true,
                            "id": outcome.id,
                            "message": remove_milestone_message(&outcome),
                            "impact": lifecycle_impact_json(&impact),
                        }),
                    )
                }
                Err(error) => error_with_impact(error),
            }
        }
        lifecycle::LifecycleKind::Draft => json_response(
            StatusCode::BAD_REQUEST,
            json!({
                "success": false,
                "error": "Drafts do not support direct permanent deletion; promote or archive instead.",
                "impact": lifecycle_impact_json(&impact),
            }),
        ),
    }
}

/// Archives one task.
async fn archive_task(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let tasks = task::load_tasks(&project).unwrap_or_default();
    state.ensure_store_metadata(&tasks);
    // Per-file write confinement (fix wave): a planted symlink at
    // the task file refuses the move before anything is displaced,
    // with the same uniform not-found as a missing task.
    if state.hosted_is_gated() {
        let confined = tasks
            .iter()
            .find(|task| task::task_ids_equal(&task.id, &id, "task"))
            .is_none_or(|task| {
                task.file_path
                    .as_ref()
                    .is_some_and(|path| state.hosted_write_confined(&project, path))
            });
        if !confined {
            state.hosted_audit(&context, "task.archive", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, &format!("Task {id} not found."));
        }
    }
    match lifecycle::archive_task(&project, &id) {
        Ok(_) => {
            state.forget_last_modified(std::slice::from_ref(&id));
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Err(error) => lifecycle_task_error_response(error, &id),
    }
}

/// Restores one archived task to the board folder.
async fn restore_task(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    // Per-file write confinement, mirroring archive: both the
    // archived source and the board-folder destination must stay
    // inside the project before anything moves.
    if state.hosted_is_gated() {
        let archived = load_archived_tasks(&project).unwrap_or_default();
        let confined = archived
            .iter()
            .find(|task| task::task_ids_equal(&task.id, &id, "task"))
            .is_none_or(|task| {
                let source_confined = task
                    .file_path
                    .as_ref()
                    .is_some_and(|path| state.hosted_write_confined(&project, path));
                let destination_confined = task
                    .file_path
                    .as_ref()
                    .and_then(|path| path.file_name())
                    .is_some_and(|name| {
                        state.hosted_write_confined(&project, &project.tasks_dir().join(name))
                    });
                source_confined && destination_confined
            });
        if !confined {
            state.hosted_audit(&context, "task.restore", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, &format!("Task {id} not found."));
        }
    }
    match lifecycle::restore_task(&project, &id) {
        Ok(_) => {
            state.forget_last_modified(std::slice::from_ref(&id));
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Err(error) => lifecycle_task_error_response(error, &id),
    }
}

/// Permanently deletes one archived task.
async fn delete_task(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    // Per-file write confinement, mirroring archive: the archived
    // source file must stay inside the project before removal.
    if state.hosted_is_gated() {
        let archived = load_archived_tasks(&project).unwrap_or_default();
        let confined = archived
            .iter()
            .find(|task| task::task_ids_equal(&task.id, &id, "task"))
            .is_none_or(|task| {
                task.file_path
                    .as_ref()
                    .is_some_and(|path| state.hosted_write_confined(&project, path))
            });
        if !confined {
            state.hosted_audit(&context, "task.delete", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, &format!("Task {id} not found."));
        }
    }
    match lifecycle::delete_task(&project, &id) {
        Ok(_) => {
            state.forget_last_modified(std::slice::from_ref(&id));
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Err(error) => lifecycle_task_error_response(error, &id),
    }
}

/// Moves one task back to the drafts.
async fn demote_task(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let tasks = task::load_tasks(&project).unwrap_or_default();
    state.ensure_store_metadata(&tasks);
    // Per-file write confinement (fix wave): a planted symlink at
    // the task file refuses the demotion before any byte moves.
    if state.hosted_is_gated() {
        let confined = tasks
            .iter()
            .find(|task| task::task_ids_equal(&task.id, &id, "task"))
            .is_none_or(|task| {
                task.file_path
                    .as_ref()
                    .is_some_and(|path| state.hosted_write_confined(&project, path))
            });
        if !confined {
            state.hosted_audit(&context, "task.demote", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, &format!("Task {id} not found."));
        }
    }
    // Gated profile: demotion also cleans references to the vacated
    // id in other records. Snapshot the withheld candidates first
    // (files naming the vacated task without a write decision) so
    // their bytes can be restored after the cleanup, exactly like
    // the move rollback; they are neither mutated nor named.
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut withheld_snapshot: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut withheld_count = 0usize;
    if state.hosted_is_gated() {
        let mut candidates: Vec<Task> = task::load_tasks(&project).unwrap_or_default();
        candidates.extend(load_archived_tasks(&project).unwrap_or_default());
        candidates.extend(lifecycle::list_drafts(&project));
        for candidate in &candidates {
            if task::task_ids_equal(&candidate.id, &id, &prefix) {
                continue;
            }
            let names_vacated = candidate
                .dependencies
                .iter()
                .any(|dependency| task::task_ids_equal(dependency, &id, &prefix))
                || candidate
                    .references
                    .iter()
                    .any(|reference| task::task_ids_equal(reference.trim(), &id, &prefix));
            if names_vacated && !state.hosted_can_write_task(&context, &candidate.id) {
                withheld_count += 1;
                if let Some(path) = &candidate.file_path {
                    if let Ok(bytes) = std::fs::read(path) {
                        withheld_snapshot.push((path.clone(), bytes));
                    }
                }
            }
        }
    }
    match lifecycle::demote_task(&project, &id) {
        Ok(outcome) => {
            for (path, bytes) in &withheld_snapshot {
                let _ = std::fs::write(path, bytes);
            }
            let cleaned_task_ids: Vec<String> = if state.hosted_is_gated() {
                outcome
                    .cleaned_task_ids
                    .iter()
                    .filter(|cleaned| state.hosted_can_write_task(&context, cleaned))
                    .cloned()
                    .collect()
            } else {
                outcome.cleaned_task_ids.clone()
            };
            let mut changed = cleaned_task_ids.clone();
            changed.push(id.clone());
            state.forget_last_modified(&changed);
            state.request_watch();
            let mut body = json!({
                "success": true,
                "cleanedTaskIds": cleaned_task_ids,
            });
            if state.hosted_is_gated() {
                if let Value::Object(map) = &mut body {
                    map.insert(
                        "coverage".to_string(),
                        hosted_batch_coverage(withheld_count),
                    );
                }
            }
            json_response(StatusCode::OK, body)
        }
        Err(LifecycleError::TaskNotFound { .. }) => {
            error_response(StatusCode::NOT_FOUND, &format!("Task {id} not found."))
        }
        Err(error @ (LifecycleError::Lock(_) | LifecycleError::AmbiguousDraft { .. })) => {
            error_response(StatusCode::CONFLICT, &error.to_string())
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Promotes one draft to a task.
async fn promote_draft(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    // Per-file confinement (fix wave): promotion copies the draft
    // content into the task store, so a planted symlink at the
    // draft file must refuse here instead of importing outside
    // bytes as a trusted task. Same uniform not-found as a
    // missing draft.
    if state.hosted_is_gated() {
        let confined = lifecycle::list_drafts(&project)
            .iter()
            .find(|draft| {
                task::task_ids_equal(&draft.id, &id, "draft") || draft.id.eq_ignore_ascii_case(&id)
            })
            .is_none_or(|draft| {
                draft
                    .file_path
                    .as_ref()
                    .is_some_and(|path| state.hosted_write_confined(&project, path))
            });
        if !confined {
            state.hosted_audit(&context, "draft.promote", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Draft not found");
        }
    }
    match lifecycle::promote_draft(&project, &id) {
        Ok(_) => {
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Err(LifecycleError::DraftNotFound { .. }) => {
            error_response(StatusCode::NOT_FOUND, "Draft not found")
        }
        Err(error @ (LifecycleError::Lock(_) | LifecycleError::AmbiguousDraft { .. })) => {
            error_response(StatusCode::CONFLICT, &error.to_string())
        }
        Err(
            error @ LifecycleError::Mutation(
                MutationError::Lock(_) | MutationError::Ambiguous { .. },
            ),
        ) => error_response(StatusCode::CONFLICT, &error.to_string()),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "Failed to promote draft"),
    }
}

/// Reports the corpus statistics of the project with navigable portfolio
/// breakdowns, explicit coverage and review timestamp (HDB-251 / S21).
async fn get_statistics(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let now_secs = crate::task_claims::claim_now();
    let reviewed_at = crate::portfolio::format_unix_rfc3339(now_secs);
    let params = parse_work_projects_query(raw.as_deref().unwrap_or(""));
    let project = state.project.read().expect("project lock").clone();

    if state.hosted.is_some() && LocalApiState::hosted_context(&context).is_none() {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }

    if state.hosted.is_none() {
        let local_scope = crate::work_experience::local_scope(&project);
        if work_shell_scope_mismatch(&state, &local_scope).is_some() {
            return json_response(
                StatusCode::OK,
                json!({
                    "schemaVersion": crate::portfolio::STATISTICS_SCHEMA_VERSION,
                    "coverageStatus": "unknown",
                    "partial": true,
                    "failedSources": 0,
                    "withheldSources": 1,
                    "reviewedAtUnix": now_secs,
                    "reviewedAt": reviewed_at,
                    "retryable": false,
                    "aggregateRequests": 1,
                    "baseQuery": "/api/work/portfolio",
                    "statusCounts": {},
                    "priorityCounts": {},
                    "noPriorityCount": Value::Null,
                    "totalTasks": Value::Null,
                    "completedTasks": Value::Null,
                    "completionPercentage": Value::Null,
                    "draftCount": Value::Null,
                    "statusBreakdown": [],
                    "assigneeBreakdown": [],
                    "teamBreakdown": [],
                    "impedimentBreakdown": [],
                    "impediments": [],
                    "sources": [],
                    "recentActivity": { "created": [], "updated": [] },
                    "projectHealth": {
                        "averageTaskAge": Value::Null,
                        "staleTasks": [],
                        "blockedTasks": [],
                    },
                }),
            );
        }
    }

    let filter = params.filter();
    let has_extra_sources = !params.project.is_empty() || !params.source.is_empty();

    if !project.tasks_dir().is_dir() && !has_extra_sources {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "error": "statistics source unavailable",
                "schemaVersion": crate::portfolio::STATISTICS_SCHEMA_VERSION,
                "coverageStatus": "unknown",
                "partial": true,
                "failedSources": 1,
                "withheldSources": 0,
                "reviewedAtUnix": now_secs,
                "reviewedAt": reviewed_at,
                "retryable": true,
                "aggregateRequests": 1,
                "baseQuery": "/api/work/portfolio",
                "totalTasks": Value::Null,
            }),
        );
    }

    let mut active_tasks = match task::load_tasks(&project) {
        Ok(tasks) => tasks,
        Err(_) if !has_extra_sources => {
            return json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({
                    "error": "statistics source unavailable",
                    "schemaVersion": crate::portfolio::STATISTICS_SCHEMA_VERSION,
                    "coverageStatus": "unknown",
                    "partial": true,
                    "failedSources": 1,
                    "withheldSources": 0,
                    "reviewedAtUnix": now_secs,
                    "reviewedAt": reviewed_at,
                    "retryable": true,
                    "aggregateRequests": 1,
                    "baseQuery": "/api/work/portfolio",
                    "totalTasks": Value::Null,
                }),
            );
        }
        Err(_) => Vec::new(),
    };
    let mut extra_failed_sources = 0usize;
    let archived_tasks = match load_archived_tasks(&project) {
        Ok(tasks) => tasks,
        Err(_) => {
            extra_failed_sources += 1;
            Vec::new()
        }
    };
    active_tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    let visible_active = state.hosted_visible_tasks(&context, active_tasks);
    let mut tasks = visible_active.clone();
    tasks.extend(state.hosted_visible_tasks(&context, archived_tasks));
    tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));

    let terminal = task::terminal_status(&project.config).map(str::to_string);
    let initial = task::initial_status(&project.config).map(str::to_string);
    let portfolio_view = if let Some(gate) = &state.hosted {
        crate::portfolio::portfolio_authorized(
            &visible_active,
            &work_gate_scope(gate),
            &project.config.statuses,
            terminal.as_deref(),
            initial.as_deref(),
            &filter,
            now_secs,
        )
    } else if has_extra_sources {
        let roots = params.roots(&project.root);
        crate::portfolio::portfolio_local(
            &roots,
            &filter,
            now_secs,
            Some(hodei_boards_core::DEFAULT_MAX_SOURCE_AGE_SECS),
        )
    } else {
        crate::portfolio::portfolio_authorized(
            &visible_active,
            &crate::work_experience::local_scope(&project),
            &project.config.statuses,
            terminal.as_deref(),
            initial.as_deref(),
            &filter,
            now_secs,
        )
    };
    let base_query = "/api/work/portfolio";
    let portfolio_stats = crate::portfolio::build_portfolio_statistics(
        &portfolio_view,
        &project.config.statuses,
        &tasks,
        base_query,
        now_secs,
        extra_failed_sources,
    );

    let metadata = state.service_read_metadata(&tasks);
    let drafts = state.hosted_visible_tasks(&context, lifecycle::list_drafts(&project));
    let statuses = project.config.statuses.clone();
    let priorities: Vec<String> = hodei_boards_backlog::config::priority_options(&project.config)
        .into_iter()
        .map(|(_, value)| value.to_string())
        .collect();
    let mut status_counts: Map<String, Value> = Map::new();
    for status in &statuses {
        status_counts.insert(status.clone(), json!(0));
    }
    let mut priority_counts: Map<String, Value> = Map::new();
    for priority in &priorities {
        priority_counts.insert(priority.clone(), json!(0));
    }
    let now_ms = current_unix_millis();
    let week_ms: i64 = 7 * 24 * 60 * 60 * 1000;
    let month_ms: i64 = 30 * 24 * 60 * 60 * 1000;
    let mut no_priority = 0usize;
    let mut completed = 0usize;
    let mut total_age = 0i64;
    let mut age_count = 0i64;
    let mut recent_created: Vec<(&Task, i64)> = Vec::new();
    let mut recent_updated: Vec<(&Task, i64)> = Vec::new();
    let mut stale: Vec<&Task> = Vec::new();
    let mut blocked: Vec<&Task> = Vec::new();
    for task in &tasks {
        let done = is_terminal_status(&task.status, &project.config);
        if task.status.is_empty() || (task.archived && !done) {
            continue;
        }
        let canonical = statuses
            .iter()
            .find(|status| status.trim().eq_ignore_ascii_case(task.status.trim()))
            .cloned()
            .unwrap_or_else(|| task.status.clone());
        let entry = status_counts.entry(canonical).or_insert(json!(0));
        let count = entry.as_u64().unwrap_or_default();
        *entry = json!(count + 1);
        if done {
            completed += 1;
        }
        match task.priority.as_deref().map(normalize_priority) {
            Some(priority) if !priority.is_empty() => {
                let entry = priority_counts.entry(priority).or_insert(json!(0));
                let count = entry.as_u64().unwrap_or_default();
                *entry = json!(count + 1);
            }
            _ => no_priority += 1,
        }
        if !task.created_date.is_empty() {
            if let Some(created_ms) = parse_utc_millis(&task.created_date) {
                if created_ms >= now_ms - week_ms {
                    recent_created.push((task, created_ms));
                }
                let age_days = if done {
                    match task.updated_date.as_deref().and_then(parse_utc_millis) {
                        Some(updated_ms) => {
                            (updated_ms - created_ms).div_euclid(24 * 60 * 60 * 1000)
                        }
                        None => (now_ms - created_ms).div_euclid(24 * 60 * 60 * 1000),
                    }
                } else {
                    (now_ms - created_ms).div_euclid(24 * 60 * 60 * 1000)
                };
                total_age += age_days;
                age_count += 1;
            }
        }
        if let Some(updated_ms) = task.updated_date.as_deref().and_then(parse_utc_millis) {
            if updated_ms >= now_ms - week_ms {
                recent_updated.push((task, updated_ms));
            }
        }
        if !done {
            let last = task
                .updated_date
                .as_deref()
                .or(Some(task.created_date.as_str()))
                .and_then(parse_utc_millis);
            if last.is_some_and(|value| value < now_ms - month_ms) {
                stale.push(task);
            }
            if !task.dependencies.is_empty() {
                let has_blocking = task.dependencies.iter().any(|dependency| {
                    tasks.iter().any(|candidate| {
                        hodei_boards_backlog::task::task_ids_equal(
                            dependency,
                            &candidate.id,
                            project.config.task_prefix.as_deref().unwrap_or("task"),
                        ) && !is_terminal_status(&candidate.status, &project.config)
                    })
                });
                if has_blocking {
                    blocked.push(task);
                }
            }
        }
    }
    recent_created.sort_by(|left, right| right.1.cmp(&left.1));
    recent_updated.sort_by(|left, right| right.1.cmp(&left.1));
    let average_age = if age_count > 0 {
        ((total_age as f64 / age_count as f64).round()) as i64
    } else {
        0
    };
    let total: u64 = status_counts
        .values()
        .map(|value| value.as_u64().unwrap_or_default())
        .sum();
    let completion = if total == 0 {
        0
    } else {
        ((completed as f64 / total as f64) * 100.0).round() as i64
    };
    let health_options_for = |task: &Task| {
        (
            TaskJsonOptions {
                last_modified: false,
                source: Some("local"),
            },
            metadata.get(&task.id).cloned(),
        )
    };
    let scrub_prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let visible_documents = state.hosted_visible_documents_in(&context, &project);
    let scrub_updated = |task: &Task| {
        let mut value = task_json_with(task, TaskJsonOptions::updated());
        state.hosted_scrub_task_value(&mut value, &tasks, &visible_documents, &scrub_prefix);
        value
    };
    let scrub_health = |task: &Task| {
        let (options, modified) = health_options_for(task);
        let mut value = task_json_with_override(task, options, modified.as_deref());
        state.hosted_scrub_task_value(&mut value, &tasks, &visible_documents, &scrub_prefix);
        value
    };
    json_response(
        StatusCode::OK,
        json!({
            "schemaVersion": portfolio_stats.schema_version,
            "coverageStatus": portfolio_stats.coverage_status,
            "partial": portfolio_stats.partial,
            "failedSources": portfolio_stats.failed_sources,
            "withheldSources": portfolio_stats.withheld_sources,
            "reviewedAtUnix": portfolio_stats.reviewed_at_unix,
            "reviewedAt": portfolio_stats.reviewed_at,
            "retryable": portfolio_stats.retryable,
            "aggregateRequests": portfolio_stats.aggregate_requests,
            "baseQuery": portfolio_stats.base_query,
            "statusBreakdown": portfolio_stats.status_breakdown,
            "assigneeBreakdown": portfolio_stats.assignee_breakdown,
            "teamBreakdown": portfolio_stats.team_breakdown,
            "impedimentBreakdown": portfolio_stats.impediment_breakdown,
            "impediments": portfolio_stats.impediments,
            "sources": portfolio_stats.sources,
            "statusCounts": status_counts,
            "priorityCounts": priority_counts,
            "noPriorityCount": no_priority,
            "totalTasks": total,
            "completedTasks": completed,
            "completionPercentage": completion,
            "draftCount": drafts.len(),
            "recentActivity": {
                "created": recent_created
                    .iter()
                    .take(5)
                    .map(|(task, _)| scrub_updated(task))
                    .collect::<Vec<_>>(),
                "updated": recent_updated
                    .iter()
                    .take(5)
                    .map(|(task, _)| scrub_updated(task))
                    .collect::<Vec<_>>(),
            },
            "projectHealth": {
                "averageTaskAge": average_age,
                "staleTasks": stale
                    .iter()
                    .take(5)
                    .map(|task| scrub_health(task))
                    .collect::<Vec<_>>(),
                "blockedTasks": blocked
                    .iter()
                    .take(5)
                    .map(|task| scrub_health(task))
                    .collect::<Vec<_>>(),
            },
        }),
    )
}

/// Searches the corpus of the project.
async fn search(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let pairs = query_pairs(raw_query.as_deref());
    let project = state.project.read().expect("project lock");
    let mut tasks = task::load_tasks(&project).unwrap_or_default();
    tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    let tasks = state.hosted_visible_tasks(&context, tasks);
    let store = DocumentStore::from_project(&project);
    let documents = state.hosted_visible_documents(
        &context,
        &project,
        store.list_documents().unwrap_or_default(),
    );
    let scrub_documents = state.hosted_visible_documents_in(&context, &project);
    let decisions = state.hosted_visible_decisions(
        &context,
        &project,
        DecisionStore::from_project(&project)
            .list_decisions()
            .unwrap_or_default(),
    );
    // Indexing quota (HDB-33): the visible corpus scanned by this
    // search is charged to the verified tenant before ranking; an
    // exhausted budget rejects cleanly with no partial result.
    if state.hosted_is_gated() {
        let files = tasks.len() + documents.len() + decisions.len();
        let bytes: u64 = tasks
            .iter()
            .map(|task| task.raw_content.len() as u64)
            .chain(documents.iter().map(|doc| doc.raw_content.len() as u64))
            .chain(decisions.iter().map(|doc| doc.raw_content.len() as u64))
            .sum();
        if let (Some(gate), Some(ctx)) = (
            state.hosted.as_ref(),
            context.as_ref().map(|extension| &extension.0),
        ) {
            if let Err(error) = gate.charge_indexing(ctx, files, bytes) {
                gate.audit_event(Some(ctx), "hosted.search", error.audit_outcome());
                return error_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Indexing quota exceeded for this tenant",
                );
            }
        }
    }
    let term = query_first(&pairs, "query").unwrap_or_default();
    let include_readiness =
        query_first(&pairs, "includeReadiness").is_some_and(|value| value == "true");
    let mut limit: Option<usize> = None;
    if let Some(raw) = query_first(&pairs, "limit").filter(|value| !value.is_empty()) {
        match js_parse_int_prefix(&raw) {
            Some(value) if value > 0 => limit = Some(value as usize),
            _ => {
                return error_response(StatusCode::BAD_REQUEST, "limit must be a positive integer")
            }
        }
    }
    let raw_types: Vec<String> = query_all(&pairs, "type")
        .into_iter()
        .chain(query_all(&pairs, "types"))
        .collect();
    let mut types = SearchTypes {
        task: false,
        document: false,
        decision: false,
    };
    let includes_task;
    if !raw_types.is_empty() {
        let mut valid = Vec::new();
        for value in &raw_types {
            match value.to_lowercase().as_str() {
                "task" => {
                    types.task = true;
                    valid.push("task");
                }
                "document" => {
                    types.document = true;
                    valid.push("document");
                }
                "decision" => {
                    types.decision = true;
                    valid.push("decision");
                }
                _ => {}
            }
        }
        if valid.is_empty() {
            return error_response(
                StatusCode::BAD_REQUEST,
                "type must be task, document, or decision",
            );
        }
        includes_task = valid.contains(&"task");
    } else {
        includes_task = true;
    }
    let status_params = query_all(&pairs, "status");
    let exclude_params = collect_delimited_query(
        &pairs,
        &[
            "excludeStatus",
            "exclude-status",
            "excludeStatuses",
            "exclude-statuses",
        ],
    );
    let statuses = configured_statuses(&project);
    let exclude_status = if exclude_params.is_empty() {
        Vec::new()
    } else {
        let (values, invalid, valid) = canonical_status_filters(&exclude_params, &statuses);
        if !invalid.is_empty() {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!(
                    "Invalid excludeStatus filter: {}. Valid statuses are: {}",
                    invalid.join(", "),
                    valid.join(", ")
                ),
            );
        }
        values
    };
    let priority_options = hodei_boards_backlog::config::priority_options(&project.config);
    let valid_priority_labels = priority_options
        .iter()
        .map(|(label, _)| label.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let priority_params = query_all(&pairs, "priority");
    let mut priorities = Vec::new();
    for raw in &priority_params {
        let normalized = normalize_priority(raw);
        match priority_options
            .iter()
            .find(|(_, value)| *value == normalized)
        {
            Some((_, value)) => priorities.push(value.clone()),
            None => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Unsupported priority '{raw}'. Use {valid_priority_labels}."),
                )
            }
        }
    }
    let project_params = query_all(&pairs, "project");
    let mut projects = Vec::new();
    if !project_params.is_empty() {
        let configured = hodei_boards_backlog::config::project_values(&project.config);
        if configured.is_empty() {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!(
                    "No projects are configured. Add a 'projects:' list to {}.",
                    project.config_path.display()
                ),
            );
        }
        for raw in &project_params {
            let normalized = raw.trim().to_lowercase();
            match configured
                .iter()
                .find(|candidate| candidate.trim().to_lowercase() == normalized)
            {
                Some(canonical) => {
                    if !projects.contains(canonical) {
                        projects.push(canonical.clone());
                    }
                }
                None => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!(
                            "Unsupported project '{raw}'. Use {}.",
                            configured.join(", ")
                        ),
                    )
                }
            }
        }
    }
    let mut assignee_params = query_all(&pairs, "assignee");
    assignee_params.extend(query_all(&pairs, "assignees"));
    if let Some(csv) = query_first(&pairs, "assignees") {
        if !csv.is_empty() {
            assignee_params.extend(csv.split(',').map(str::to_string));
        }
    }
    let assignees: Vec<String> = assignee_params
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    let mut label_params = query_all(&pairs, "label");
    label_params.extend(query_all(&pairs, "labels"));
    if let Some(csv) = query_first(&pairs, "labels") {
        if !csv.is_empty() {
            label_params.extend(csv.split(',').map(str::to_string));
        }
    }
    let labels: Vec<String> = label_params
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    let mut modified_params = query_all(&pairs, "modifiedFile");
    modified_params.extend(query_all(&pairs, "modifiedFiles"));
    if let Some(csv) = query_first(&pairs, "modifiedFiles") {
        if !csv.is_empty() {
            modified_params.extend(csv.split(',').map(str::to_string));
        }
    }
    let modified_files: Vec<String> = modified_params
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    let mut filters = TaskFilterOptions::default();
    filters.status = status_params;
    filters.exclude_status = exclude_status;
    filters.priority = priorities;
    filters.project = projects;
    filters.assignee = assignees;
    filters.labels = labels;
    filters.modified_files = modified_files;
    state.search_read_metadata(&tasks, includes_task);
    let corpus = SearchCorpus {
        tasks: &tasks,
        documents: &documents,
        decisions: &decisions,
    };
    let results = search::search(&corpus, &term, types, &filters, limit);
    // The double scores are written with the number format of JSON.stringify
    // (decimal inside [1e-6, 1e21), exponent outside) so the body matches the
    // oracle byte for byte; serde_json would print small values in exponent form.
    const SCORE_PLACEHOLDER: &str = "\"score\":\"__hdb16_raw_score__\"";
    // Readiness resolves against the visible active plus archived
    // corpus, like the detail read; without the flag no readiness
    // fields are attached. The claim dimension (HDB-336) is always
    // attached below, so search task values are no longer identical
    // to the oracle surface: they carry the same additive claim
    // fields as the list read.
    let readiness_corpus = if include_readiness {
        let archived =
            state.hosted_visible_tasks(&context, load_archived_tasks(&project).unwrap_or_default());
        let mut corpus = tasks.clone();
        corpus.extend(archived);
        corpus
    } else {
        Vec::new()
    };
    // Claim dimension (HDB-336): the web board and list tiles read
    // their tasks from this search payload, so their task values
    // carry the same claim fields as the list read, from the same
    // eligibility source. One summary per visible active task.
    // One readiness index for the whole search response
    // (HDB-349), built only when readiness fields are attached.
    let readiness_index = if include_readiness {
        Some(task::ReadinessIndex::new(
            &readiness_corpus,
            &project.config,
        ))
    } else {
        None
    };
    let claim_summaries = task_read::list_claim_summaries(&state, &project, &tasks);
    let mut body = Vec::with_capacity(results.len());
    for result in &results {
        let marker = match result.score {
            Some(_) => json!("__hdb16_raw_score__"),
            None => Value::Null,
        };
        let entity = match result.entity {
            SearchEntity::Task(task) => {
                let mut task_value = task_json_with(task, TaskJsonOptions::list());
                if let Some(index) = &readiness_index {
                    attach_task_readiness_with_index(
                        &mut task_value,
                        task,
                        index,
                        &project.config,
                    );
                }
                if let Some(summary) = claim_summaries.get(&task.id) {
                    attach_task_claim(&mut task_value, summary);
                }
                let prefix = project
                    .config
                    .task_prefix
                    .clone()
                    .unwrap_or_else(|| "task".to_string());
                let scrub_corpus = if include_readiness {
                    &readiness_corpus
                } else {
                    &tasks
                };
                state.hosted_scrub_task_value(
                    &mut task_value,
                    scrub_corpus,
                    &scrub_documents,
                    &prefix,
                );
                json!({
                    "type": "task",
                    "score": marker,
                    "task": task_value,
                })
            }
            SearchEntity::Document(document) => json!({
                "type": "document",
                "score": marker,
                "document": document_read_json(document),
            }),
            SearchEntity::Decision(decision) => json!({
                "type": "decision",
                "score": marker,
                "decision": decision_full_json(decision),
            }),
        };
        let mut entry = entity;
        if let Some(matches) = &result.matches {
            if let Value::Object(map) = &mut entry {
                map.insert(
                    "matches".to_string(),
                    Value::Array(
                        matches
                            .iter()
                            .map(|found| {
                                json!({
                                    "key": found.key,
                                    "indices": found.indices,
                                    "value": found.value,
                                })
                            })
                            .collect(),
                    ),
                );
            }
        }
        let mut rendered = entry.to_string();
        if let Some(score) = result.score {
            rendered = rendered.replacen(
                SCORE_PLACEHOLDER,
                &format!("\"score\":{}", json_number(score)),
                1,
            );
        }
        body.push(rendered);
    }
    let payload = format!("[{}]", body.join(","));
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json;charset=utf-8")],
        payload,
    )
        .into_response()
}

/// Formats a finite number as JSON.stringify does: decimal inside
/// [1e-6, 1e21) and exponent notation outside, with the sign of the exponent.
fn json_number(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let magnitude = value.abs();
    if (1e-6..1e21).contains(&magnitude) {
        return format!("{value}");
    }
    let scientific = format!("{value:e}");
    match scientific.split_once('e') {
        Some((mantissa, exponent)) if !exponent.starts_with('-') && !exponent.starts_with('+') => {
            format!("{mantissa}e+{exponent}")
        }
        _ => scientific,
    }
}

/// Decodes one query component the way `URLSearchParams` does.
fn decode_query_component(input: &str) -> Option<String> {
    percent_decode(&input.replace('+', " ")).ok()
}

/// Returns the first value of a query parameter, like `URLSearchParams.get`.
fn first_query_param(raw: Option<&str>, key: &str) -> Option<String> {
    for pair in raw.unwrap_or_default().split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode_query_component(name).as_deref() == Some(key) {
            return Some(decode_query_component(value).unwrap_or_default());
        }
    }
    None
}

/// Canonical project root (symlinks resolved) for owner matching.
fn canonical_project_root(project: &ProjectContext) -> PathBuf {
    std::fs::canonicalize(&project.root).unwrap_or_else(|_| project.root.clone())
}

/// Forward-slash string form of a path relative to a canonical root.
fn canonical_relative_string(canonical_root: &Path, absolute: &Path) -> Option<String> {
    let canonical = std::fs::canonicalize(absolute).ok()?;
    let relative = canonical.strip_prefix(canonical_root).ok()?;
    Some(
        relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// Resolves a user-supplied project path to its canonical file and
/// canonical project-relative form. Symlinks are followed by the
/// real canonicalization, so an alias inside the checkout resolves
/// to the record it actually points at. `None` when the path is
/// empty/invalid, does not exist, is not a regular file, or escapes
/// the canonical project root.
fn canonical_project_file(project: &ProjectContext, path: &str) -> Option<(PathBuf, String)> {
    if path.is_empty() || path.contains('\0') {
        return None;
    }
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        project.root.join(path)
    };
    let canonical = std::fs::canonicalize(&candidate).ok()?;
    if !canonical.is_file() {
        return None;
    }
    let root = canonical_project_root(project);
    let relative = canonical.strip_prefix(&root).ok()?;
    let relative = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    Some((canonical, relative))
}

/// Whether a canonical file lives inside one of the canonical
/// allowed directories (used to confine path-based reads/writes
/// to the directories their route is allowed to serve), with the
/// containing directory's
/// own canonical form must also stay inside the canonical project
/// root (second HDB-33 fix wave). Without the root contrast a
/// store directory replaced by a symlink to the outside would
/// canonicalize to the outside directory and every file under it
/// would trivially pass the store-only check.
fn canonical_inside_any_within_root(
    canonical_file: &Path,
    allowed_dirs: &[PathBuf],
    canonical_root: &Path,
) -> bool {
    allowed_dirs.iter().any(|dir| {
        std::fs::canonicalize(dir).is_ok_and(|canonical_dir| {
            canonical_dir.starts_with(canonical_root) && canonical_file.starts_with(&canonical_dir)
        })
    })
}

/// Whether a record file path is itself a symbolic link (an alias
/// reaches the canonical owner through it, never owns it).
fn path_is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

/// Whether a document record may surface in the gated profile:
/// its own file must not be a symlink, its canonical file and
/// canonical containing directory must stay inside the canonical
/// project root, and the canonical file must live under the
/// canonical active or archived docs directory. This is the one
/// read criterion shared by lists, detail-adjacent loaders,
/// search, overview scrub sets and the workspace record index
/// (third fix wave); a record reached through a symlinked
/// subdirectory of `docs/` fails the containing-directory test
/// even though its final component is a regular file.
fn document_file_confined_to_root(
    project: &ProjectContext,
    store: &DocumentStore,
    document: &Document,
) -> bool {
    // Shared canonical criterion (fourth fix wave): one
    // implementation in hosted_isolation serves this loader and
    // the hosted corpus loader alike.
    crate::hosted_isolation::file_confined_to_root(
        &project.root,
        &store.file_path(document),
        &[store.docs_dir(), store.archive_docs_dir()],
    )
}

/// Decision counterpart of [`document_file_confined_to_root`].
fn decision_file_confined_to_root(
    project: &ProjectContext,
    store: &DecisionStore,
    decision: &hodei_boards_backlog::decisions::Decision,
) -> bool {
    crate::hosted_isolation::file_confined_to_root(
        &project.root,
        &store.file_path(decision),
        &[store.decisions_dir(), store.archive_decisions_dir()],
    )
}

/// Canonical owner document of a file: the listed document whose
/// own file canonicalizes to the same path, preferring the real
/// file over a symlink alias that resolves to it.
fn canonical_document_owner(project: &ProjectContext, canonical_file: &Path) -> Option<Document> {
    let store = DocumentStore::from_project(project);
    let mut documents = store.list_documents().unwrap_or_default();
    documents.extend(store.list_archived_documents().unwrap_or_default());
    let matches: Vec<Document> = documents
        .into_iter()
        .filter(|document| {
            std::fs::canonicalize(store.file_path(document))
                .is_ok_and(|candidate| candidate == canonical_file)
        })
        .collect();
    matches
        .iter()
        .find(|document| !path_is_symlink(&store.file_path(document)))
        .cloned()
        .or_else(|| matches.into_iter().next())
}

/// Canonical owner decision of a file, mirroring
/// [`canonical_document_owner`].
fn canonical_decision_owner(
    project: &ProjectContext,
    canonical_file: &Path,
) -> Option<hodei_boards_backlog::decisions::Decision> {
    let store = DecisionStore::from_project(project);
    let mut decisions = store.list_decisions().unwrap_or_default();
    decisions.extend(store.list_archived_decisions().unwrap_or_default());
    let matches: Vec<hodei_boards_backlog::decisions::Decision> = decisions
        .into_iter()
        .filter(|decision| {
            std::fs::canonicalize(store.file_path(decision))
                .is_ok_and(|candidate| candidate == canonical_file)
        })
        .collect();
    matches
        .iter()
        .find(|decision| !path_is_symlink(&store.file_path(decision)))
        .cloned()
        .or_else(|| matches.into_iter().next())
}

/// Backlog directories whose files belong to a record store
/// (tasks active, archived and legacy `completed/`; drafts active
/// and archived; milestones active and archived; documents and
/// decisions active and archived; claim locks). Shared by the
/// hosted store guard and the project-file gate so both apply the
/// same fence: an escaped directory refuses every gated `/api`
/// route, and a file under a record-owned directory fails closed
/// unless its canonical owner is found and authorized. The
/// `.evidence` store is added by the project-file fence only; its
/// gated read/write confinement lives in its own handlers.
fn record_store_dirs(project: &ProjectContext) -> Vec<PathBuf> {
    let backlog = &project.backlog_path;
    let document_store = DocumentStore::from_project(project);
    let decision_store = DecisionStore::from_project(project);
    vec![
        project.tasks_dir(),
        project.archived_tasks_dir(),
        backlog.join("completed"),
        project.drafts_dir(),
        project.archived_drafts_dir(),
        backlog.join("milestones"),
        backlog.join("archive").join("milestones"),
        document_store.docs_dir(),
        document_store.archive_docs_dir(),
        decision_store.decisions_dir(),
        decision_store.archive_decisions_dir(),
        backlog.join(".locks"),
        backlog.join(".locks").join("create"),
    ]
}

/// Whether the gated principal may read the record that owns a
/// project file (reopening criterion 2, hardened by canonical
/// resolution). The user path is canonicalized first (following
/// symlinks) and the owning task, document or decision is matched
/// by canonical relative path before any content is read, so an
/// alias pointing at a withheld record decides on that record —
/// never on the alias. Files under a record directory without an
/// owner fail closed, and other files keep the source-level
/// decision the middleware already made.
fn hosted_project_file_allows(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &ProjectContext,
    path: &str,
) -> bool {
    let Some((_, relative)) = canonical_project_file(project, path) else {
        return false;
    };
    let root = canonical_project_root(project);
    let mut owned_tasks = task::load_tasks(project).unwrap_or_default();
    owned_tasks.extend(load_archived_tasks(project).unwrap_or_default());
    owned_tasks.extend(lifecycle::list_drafts(project));
    for owned in &owned_tasks {
        if let Some(file_path) = &owned.file_path {
            if canonical_relative_string(&root, file_path).as_deref() == Some(relative.as_str()) {
                let Some(gate) = &state.hosted else {
                    return true;
                };
                let Some(ctx) = LocalApiState::hosted_context(context) else {
                    return false;
                };
                return gate
                    .authorizer()
                    .can_read_task(ctx, gate.scope(), &owned.id);
            }
        }
    }
    let document_store = DocumentStore::from_project(project);
    let mut owned_documents = document_store.list_documents().unwrap_or_default();
    owned_documents.extend(document_store.list_archived_documents().unwrap_or_default());
    for document in &owned_documents {
        let absolute = document_store.file_path(document);
        if canonical_relative_string(&root, &absolute).as_deref() == Some(relative.as_str()) {
            return state.hosted_can_read_document(context, document);
        }
    }
    let decision_store = DecisionStore::from_project(project);
    let mut owned_decisions = decision_store.list_decisions().unwrap_or_default();
    owned_decisions.extend(decision_store.list_archived_decisions().unwrap_or_default());
    for decision in &owned_decisions {
        let absolute = decision_store.file_path(decision);
        if canonical_relative_string(&root, &absolute).as_deref() == Some(relative.as_str()) {
            return state.hosted_can_read_decision(context, decision);
        }
    }
    // Any remaining file under a record-owned directory has no
    // authorized owner (evidence, locks, milestones, legacy
    // completed tasks, ...) and fails closed at the same shared
    // directory family the store guard uses, plus the evidence
    // store whose handlers own its read/write confinement.
    let mut project_file_dirs = record_store_dirs(project);
    project_file_dirs.push(project.backlog_path.join(".evidence"));
    for dir in project_file_dirs {
        if let Some(prefix) = canonical_relative_string(&root, &dir) {
            if relative == prefix || relative.starts_with(&format!("{prefix}/")) {
                return false;
            }
        }
    }
    true
}

/// Whether a requested project-file path resolves outside the
/// canonical project root while existing on disk (including via a
/// planted symlink). Used only to label the hosted audit outcome;
/// the HTTP answer stays the uniform not-found either way.
fn hosted_path_escapes(project: &ProjectContext, path: &str) -> bool {
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        project.root.join(path)
    };
    std::fs::symlink_metadata(&candidate).is_ok()
        && crate::hosted_isolation::confine_existing(&project.root, &candidate).is_none()
}

/// Reads one file of the project, inside the project boundary.
async fn read_project_file(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let project = state.project.read().expect("project lock");
    let path = first_query_param(raw_query.as_deref(), "path").unwrap_or_default();
    if state.hosted_is_gated() && !hosted_project_file_allows(&state, &context, &project, &path) {
        let outcome = if hosted_path_escapes(&project, &path) {
            "traversal_denied"
        } else {
            "denied"
        };
        state.hosted_audit(&context, "project_file.read", outcome);
        return not_found_response();
    }
    match read_project_text(&project, &path) {
        Ok(content) => json_response(StatusCode::OK, json!({ "path": path, "content": content })),
        Err(error)
            if state.hosted_is_gated()
                && matches!(error.status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN) =>
        {
            if error.status == StatusCode::FORBIDDEN {
                state.hosted_audit(&context, "project_file.read", "traversal_denied");
            }
            not_found_response()
        }
        Err(error) => error_response(error.status, &error.message),
    }
}

/// Answers a successful open-in-editor request.
fn editor_started_response() -> Response {
    json_response(StatusCode::OK, json!({ "success": true }))
}

/// Opens `file_path` with the resolved editor and reports unsupported
/// editors with the oracle's status and project-relative path.
///
/// In the gated (hosted) profile this refuses before resolving or
/// spawning anything (HDB-33 / HST-05): the editor program comes
/// from project configuration (`defaultEditor`) or the server
/// environment, and executing it for a tenant request would run
/// untrusted configuration inside the hosted server. The local
/// profile keeps the observed launch behaviour.
fn open_in_editor_response(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &ProjectContext,
    file_path: &Path,
    project_path: &str,
) -> Response {
    if state.hosted_is_gated() {
        state.hosted_audit(context, "editor.open", "callback_denied");
        return error_response(
            StatusCode::FORBIDDEN,
            "The hosted profile does not launch editors",
        );
    }
    match editor::start_editor_without_terminal(file_path, &project.config, &project.root) {
        Ok(()) => editor_started_response(),
        Err(reason) => json_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({ "error": reason, "path": project_path }),
        ),
    }
}

/// Reports a project-file resolution failure with the requested path.
fn project_file_error_with_path(error: &ProjectFileError, path: &str) -> Response {
    json_response(
        error.status,
        json!({ "error": error.message, "path": path }),
    )
}

/// Resolves a project-relative file confined to the canonical project root.
///
/// The resolution mirrors the oracle: the candidate path is canonicalized
/// (which follows symbolic links and normalizes ".."), the canonical project
/// root must contain it, and the target must be a regular file.
fn resolve_project_file_path(
    project: &ProjectContext,
    path: &str,
) -> Result<(PathBuf, std::fs::Metadata), ProjectFileError> {
    if path.is_empty() || path.contains('\0') {
        return Err(ProjectFileError {
            status: StatusCode::BAD_REQUEST,
            message: "The file path is empty or not valid.".to_string(),
        });
    }
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        project.root.join(path)
    };
    let resolved = match std::fs::canonicalize(&candidate) {
        Ok(resolved) => resolved,
        Err(error) => {
            return Err(match error.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
                    ProjectFileError {
                        status: StatusCode::NOT_FOUND,
                        message: format!("{path} is not in this checkout."),
                    }
                }
                _ => {
                    // Symbolic link loops surface as ELOOP on Unix.
                    if error.raw_os_error() == Some(40) {
                        ProjectFileError {
                            status: StatusCode::UNPROCESSABLE_ENTITY,
                            message: format!(
                                "{path} cannot be opened: its symbolic links form a loop."
                            ),
                        }
                    } else {
                        ProjectFileError {
                            status: StatusCode::INTERNAL_SERVER_ERROR,
                            message: format!("{path} could not be read."),
                        }
                    }
                }
            });
        }
    };
    let root = match std::fs::canonicalize(&project.root) {
        Ok(root) => root,
        Err(_) => project.root.clone(),
    };
    if resolved == root || !resolved.starts_with(&root) {
        return Err(ProjectFileError {
            status: StatusCode::FORBIDDEN,
            message: format!("{path} is outside the project folder."),
        });
    }
    let metadata = match std::fs::metadata(&resolved) {
        Ok(metadata) => metadata,
        Err(_) => {
            return Err(ProjectFileError {
                status: StatusCode::NOT_FOUND,
                message: format!("{path} is not in this checkout."),
            });
        }
    };
    if metadata.is_dir() {
        return Err(ProjectFileError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!("{path} is a folder, not a file."),
        });
    }
    if !metadata.is_file() {
        return Err(ProjectFileError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!("{path} is not a regular file."),
        });
    }
    Ok((resolved, metadata))
}

/// Opens one file of the project in the configured editor.
async fn open_project_file_in_editor(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let path = match &payload {
        Value::Object(map) => map
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    };
    let project = state.project.read().expect("project lock");
    if state.hosted_is_gated() && !hosted_project_file_allows(&state, &context, &project, &path) {
        let outcome = if hosted_path_escapes(&project, &path) {
            "traversal_denied"
        } else {
            "denied"
        };
        state.hosted_audit(&context, "project_file.open", outcome);
        return not_found_response();
    }
    match resolve_project_file_path(&project, &path) {
        Ok((resolved, _)) => open_in_editor_response(&state, &context, &project, &resolved, &path),
        Err(error)
            if state.hosted_is_gated()
                && matches!(error.status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN) =>
        {
            not_found_response()
        }
        Err(error) => project_file_error_with_path(&error, &path),
    }
}

/// Reads a project-relative file confined to the canonical project root.
///
/// The resolution mirrors the oracle: the candidate path is canonicalized
/// (which follows symbolic links and normalizes ".."), the canonical project
/// root must contain it, and the file must be a small text file.
fn read_project_text(project: &ProjectContext, path: &str) -> Result<String, ProjectFileError> {
    let (resolved, metadata) = resolve_project_file_path(project, path)?;
    const LIMIT: u64 = 1024 * 1024;
    if metadata.len() > LIMIT {
        return Err(ProjectFileError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!(
                "{path} is {} MB. The viewer shows files up to 1 MB.",
                format_megabytes(metadata.len())
            ),
        });
    }
    let bytes = match std::fs::read(&resolved) {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(ProjectFileError {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message: format!("{path} could not be read."),
            });
        }
    };
    if bytes.iter().take(8000).any(|byte| *byte == 0) {
        return Err(ProjectFileError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!("{path} is a binary file, so the viewer does not show it."),
        });
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn format_megabytes(bytes: u64) -> String {
    let value = ((bytes as f64 / (1024.0 * 1024.0)) * 10.0).ceil() / 10.0;
    if (value - value.round()).abs() < f64::EPSILON {
        format!("{}", value.round() as i64)
    } else {
        format!("{value}")
    }
}

/// Failure of a project file read, with the status of the oracle.
struct ProjectFileError {
    status: StatusCode,
    message: String,
}

/// Current time in milliseconds since the Unix epoch.
fn current_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_default()
}

/// Parses the stored date forms into UTC milliseconds.
fn parse_utc_millis(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = trimmed[0..4].parse().ok()?;
    let month: i64 = trimmed[5..7].parse().ok()?;
    let day: i64 = trimmed[8..10].parse().ok()?;
    let days = days_from_civil(year, month, day);
    let mut seconds = days * 86_400;
    let rest = trimmed[10..].trim_start_matches(['T', ' ']);
    let rest = rest.trim_end_matches(['Z', 'z']);
    if !rest.is_empty() {
        let time = rest.split('.').next().unwrap_or(rest);
        let parts: Vec<&str> = time.split(':').collect();
        if parts.len() >= 2 {
            let hours: i64 = parts[0].parse().ok()?;
            let minutes: i64 = parts[1].parse().ok()?;
            let secs: i64 = parts.get(2).and_then(|part| part.parse().ok()).unwrap_or(0);
            seconds += hours * 3600 + minutes * 60 + secs;
        }
    }
    Some(seconds * 1000)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let adjustment = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * adjustment + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Gated milestone list: one shared canonical criterion
/// (fourth fix wave) — a milestone file that is itself a
/// symlink, or whose canonical file/containing directory
/// escapes the canonical root or `milestones/` /
/// `archive/milestones/`, never surfaces in the hosted
/// profile. Directory escapes are refused earlier by the
/// guard. Unchanged without a gate.
fn hosted_visible_milestones(
    state: &LocalApiState,
    project: &ProjectContext,
    milestones: Vec<milestones::Milestone>,
) -> Vec<milestones::Milestone> {
    if !state.hosted_is_gated() {
        return milestones;
    }
    let allowed = [
        project.backlog_path.join("milestones"),
        project.backlog_path.join("archive").join("milestones"),
    ];
    milestones
        .into_iter()
        .filter(|milestone| {
            crate::hosted_isolation::file_confined_to_root(
                &project.root,
                &milestone.file_path,
                &allowed,
            )
        })
        .collect()
}

/// Lists the milestones of the project.
async fn list_milestones(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let milestones = hosted_visible_milestones(
        &state,
        &project,
        milestones::list_active_milestones(&project),
    );
    let body: Vec<Value> = milestones.iter().map(milestone_json).collect();
    json_response(StatusCode::OK, Value::Array(body))
}

/// Lists the archived milestones of the project.
async fn list_archived_milestones(State(state): State<LocalApiState>) -> Response {
    let project = state.project.read().expect("project lock");
    let milestones = hosted_visible_milestones(
        &state,
        &project,
        milestones::list_archived_milestones(&project),
    );
    let body: Vec<Value> = milestones.iter().map(milestone_json).collect();
    json_response(StatusCode::OK, Value::Array(body))
}

/// Reads one milestone.
async fn get_milestone(State(state): State<LocalApiState>, AxPath(id): AxPath<String>) -> Response {
    let project = state.project.read().expect("project lock");
    let all = hosted_visible_milestones(
        &state,
        &project,
        milestones::list_active_milestones(&project),
    );
    let archived = hosted_visible_milestones(
        &state,
        &project,
        milestones::list_archived_milestones(&project),
    );
    let selected = all
        .iter()
        .chain(archived.iter())
        .find(|milestone| milestone.id == id || milestone.title == id);
    match selected {
        Some(milestone) => json_response(StatusCode::OK, milestone_json(milestone)),
        None => error_response(StatusCode::NOT_FOUND, "Milestone not found"),
    }
}

/// Builds the alias keys the oracle uses to reject duplicate milestones.
fn milestone_alias_keys(value: &str) -> Vec<String> {
    let normalized = value.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Vec::new();
    }
    let mut keys = vec![normalized.clone()];
    let numeric = if normalized.chars().all(|ch| ch.is_ascii_digit()) {
        Some(normalized.as_str())
    } else {
        normalized
            .strip_prefix("m-")
            .filter(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()))
    };
    if let Some(digits) = numeric {
        if let Ok(value) = digits.parse::<u64>() {
            let canonical = value.to_string();
            keys.push(canonical.clone());
            keys.push(format!("m-{canonical}"));
        }
    }
    keys
}

/// Reports whether one active milestone claims any alias of a requested title.
fn milestone_title_taken(milestones: &[milestones::Milestone], title: &str) -> bool {
    let requested = milestone_alias_keys(title);
    if requested.is_empty() {
        return false;
    }
    milestones.iter().any(|milestone| {
        let mut keys = milestone_alias_keys(&milestone.id);
        keys.extend(milestone_alias_keys(&milestone.title));
        requested.iter().any(|key| keys.contains(key))
    })
}

/// Creates one milestone.
async fn create_milestone(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let failed = || {
        json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Failed to create milestone" }),
        )
    };
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return failed(),
    };
    if payload.is_null() {
        return failed();
    }
    let title = match payload.get("title") {
        None | Some(Value::Null) => {
            return error_response(StatusCode::BAD_REQUEST, "Milestone title is required")
        }
        Some(Value::String(value)) => value.trim().to_string(),
        Some(_) => return failed(),
    };
    if title.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Milestone title is required");
    }
    let description = payload
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_string);
    let due_date = match payload.get("dueDate") {
        None => None,
        Some(Value::String(value)) => match task::normalize_due_date(value) {
            Ok(normalized) => Some(normalized),
            Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
        },
        Some(_) => return error_response(StatusCode::BAD_REQUEST, "Due date must be a string."),
    };
    let project = state.project.read().expect("project lock");
    // Gated store confinement (HDB-33 fix wave): an escaped
    // milestones/archive/lock directory — or a planted symlink
    // file inside milestones/ — refuses the create with the
    // uniform milestone not-found before anything is written.
    if state.hosted_is_gated() {
        let milestones_dir = project.backlog_path.join("milestones");
        let planted_file_link = std::fs::read_dir(&milestones_dir)
            .map(|entries| entries.flatten().any(|entry| entry.path().is_symlink()))
            .unwrap_or(false);
        if !state.hosted_task_store_confined(&project) || planted_file_link {
            state.hosted_audit(&context, "milestone.create", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Milestone not found");
        }
    }
    let existing = milestones::list_active_milestones(&project);
    if milestone_title_taken(&existing, &title) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "A milestone with this title or ID already exists",
        );
    }
    match milestones::add_milestone(
        &project,
        &title,
        description.as_deref(),
        due_date.as_deref(),
    ) {
        Ok(milestone) => {
            state.request_watch();
            json_response(StatusCode::CREATED, milestone_json(&milestone))
        }
        Err(error) => error.http_response(),
    }
}

/// Maps a milestone failure onto the oracle's status, message and code.
fn milestone_error_response(error: &MilestoneError) -> Response {
    let (status, code) = match error {
        MilestoneError::NotFound(_) => (StatusCode::NOT_FOUND, "NOT_FOUND"),
        MilestoneError::Validation(_) => (StatusCode::BAD_REQUEST, "VALIDATION_ERROR"),
        MilestoneError::Io { .. } => (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR"),
    };
    json_response(status, json!({ "error": error.to_string(), "code": code }))
}

/// Reads the optional JSON object body of a milestone mutation.
///
/// An empty body is an empty object; malformed JSON and non-object values are
/// rejected with the oracle's validation code.
fn read_optional_json_object(body: &Bytes) -> Result<Map<String, Value>, Response> {
    let text = match std::str::from_utf8(body) {
        Ok(text) => text,
        Err(_) => {
            return Err(json_response(
                StatusCode::BAD_REQUEST,
                json!({ "error": "Request body must be valid JSON.", "code": "VALIDATION_ERROR" }),
            ))
        }
    };
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => {
            return Err(json_response(
                StatusCode::BAD_REQUEST,
                json!({ "error": "Request body must be valid JSON.", "code": "VALIDATION_ERROR" }),
            ))
        }
    };
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": "Request body must be a JSON object.", "code": "VALIDATION_ERROR" }),
        )),
    }
}

/// Formats the remove result text the same way the milestone handlers do.
fn remove_milestone_message(outcome: &milestones::RemoveOutcome) -> String {
    let mut lines = vec![format!(
        "Removed milestone \"{}\" ({}).",
        outcome.title, outcome.id
    )];
    let count = outcome.updated_task_ids.len();
    let plural = if count == 1 { "" } else { "s" };
    match outcome.handling {
        TaskHandling::Keep => {
            lines.push("Kept task milestone values unchanged (taskHandling=keep).".to_string());
        }
        TaskHandling::Reassign => {
            lines.push(format!(
                "Reassigned {count} local task{plural} to \"{}\" ({}): {}",
                outcome.reassign_title.clone().unwrap_or_default(),
                outcome.reassign_id.clone().unwrap_or_default(),
                milestones::format_task_id_summary(&outcome.updated_task_ids)
            ));
        }
        TaskHandling::Clear => {
            lines.push(format!(
                "Cleared milestone for {count} local task{plural}: {}",
                milestones::format_task_id_summary(&outcome.updated_task_ids)
            ));
        }
    }
    lines.join("\n")
}

/// Write-authorized task ids for a gated milestone mutation, or
/// `None` without a gate (local profile updates every match).
fn hosted_milestone_allowed_tasks(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    tasks: &[Task],
) -> Option<Vec<String>> {
    if !state.hosted_is_gated() {
        return None;
    }
    Some(
        tasks
            .iter()
            .filter(|task| state.hosted_can_write_task(context, &task.id))
            .map(|task| task.id.clone())
            .collect(),
    )
}

/// Anonymous withheld count for a gated milestone mutation: tasks
/// naming the milestone (by id or title) without a write decision.
/// Counted only; ids and titles of withheld tasks never surface.
fn hosted_milestone_withheld_count(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    tasks: &[Task],
    milestone_id: &str,
    titles: &[&str],
) -> usize {
    tasks
        .iter()
        .filter(|task| {
            task.milestone.as_deref().is_some_and(|value| {
                let value = value.trim();
                value.eq_ignore_ascii_case(milestone_id)
                    || titles
                        .iter()
                        .any(|title| value.eq_ignore_ascii_case(title.trim()))
            })
        })
        .filter(|task| !state.hosted_can_write_task(context, &task.id))
        .count()
}

/// Whether a gated milestone write must refuse before the core
/// runs (HDB-33 fix wave): the store family escaped the project
/// root, the target milestone file itself is a planted symlink,
/// or a write-authorized task the rename/remove would rewrite
/// sits on a symlinked file. Rename/remove also rewrite task
/// files through the mutation core, so authorized targets pass
/// the same per-file confinement as a direct task edit.
fn hosted_milestone_write_blocked(
    state: &LocalApiState,
    project: &ProjectContext,
    id: &str,
    tasks: &[Task],
    allowed: &Option<Vec<String>>,
) -> bool {
    if !state.hosted_is_gated() {
        return false;
    }
    if !state.hosted_task_store_confined(project) {
        return true;
    }
    let target_blocked = milestones::list_active_milestones(project)
        .into_iter()
        .chain(milestones::list_archived_milestones(project))
        .find(|milestone| milestone.id == id || milestone.title == id)
        .is_some_and(|milestone| !state.hosted_write_confined(project, &milestone.file_path));
    if target_blocked {
        return true;
    }
    let Some(allowed_ids) = allowed else {
        return false;
    };
    tasks.iter().any(|task| {
        allowed_ids.iter().any(|allowed_id| allowed_id == &task.id)
            && task
                .file_path
                .as_ref()
                .is_some_and(|path| !state.hosted_write_confined(project, path))
    })
}

/// Renames one milestone.
async fn put_milestone(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match read_optional_json_object(&body) {
        Ok(map) => map,
        Err(response) => return response,
    };
    let due_date = match payload.get("dueDate") {
        Some(Value::String(value)) => match task::normalize_due_date(value) {
            Ok(normalized) => DueDateChange::Set(normalized),
            Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
        },
        Some(Value::Null) => DueDateChange::Clear,
        Some(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Due date must be a string or null.",
            )
        }
        None => DueDateChange::Keep,
    };
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Milestone title is required");
    }
    let update_tasks = payload
        .get("updateTasks")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let options = RenameMilestoneOptions {
        update_tasks,
        due_date,
    };
    let project = state.project.read().expect("project lock");
    let tasks = task::load_tasks(&project).unwrap_or_default();
    state.ensure_store_metadata(&tasks);
    let allowed = hosted_milestone_allowed_tasks(&state, &context, &tasks);
    if hosted_milestone_write_blocked(&state, &project, &id, &tasks, &allowed) {
        state.hosted_audit(&context, "milestone.write", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Milestone not found");
    }
    match milestones::rename_milestone_filtered(&project, &id, &title, &options, allowed.as_deref())
    {
        Ok(outcome) => {
            state.forget_last_modified(&outcome.updated_task_ids);
            state.request_watch();
            let milestone = milestones::list_active_milestones(&project)
                .into_iter()
                .find(|milestone| milestone.id == outcome.id)
                .map(|milestone| milestone_json(&milestone))
                .unwrap_or(Value::Null);
            let message = present_rename_outcome(
                &outcome,
                outcome.due_date.clone(),
                &milestones::format_task_id_summary(&outcome.updated_task_ids),
            );
            let mut body = json!({
                "success": true,
                "milestone": milestone,
                "message": message,
            });
            if state.hosted_is_gated() {
                let withheld = hosted_milestone_withheld_count(
                    &state,
                    &context,
                    &tasks,
                    &outcome.id,
                    &[&outcome.previous_title],
                );
                if let Value::Object(map) = &mut body {
                    map.insert("coverage".to_string(), hosted_batch_coverage(withheld));
                }
            }
            json_response(StatusCode::OK, body)
        }
        Err(error) => milestone_error_response(&error),
    }
}

/// Removes one milestone.
async fn delete_milestone(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match read_optional_json_object(&body) {
        Ok(map) => map,
        Err(response) => return response,
    };
    let handling = match payload.get("taskHandling") {
        None => TaskHandling::Clear,
        Some(Value::String(value)) if value == "clear" => TaskHandling::Clear,
        Some(Value::String(value)) if value == "keep" => TaskHandling::Keep,
        Some(Value::String(value)) if value == "reassign" => TaskHandling::Reassign,
        Some(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "taskHandling must be clear, keep, or reassign",
            )
        }
    };
    let reassign_to = payload
        .get("reassignTo")
        .and_then(Value::as_str)
        .map(str::to_string);
    let project = state.project.read().expect("project lock");
    let tasks = task::load_tasks(&project).unwrap_or_default();
    state.ensure_store_metadata(&tasks);
    let allowed = hosted_milestone_allowed_tasks(&state, &context, &tasks);
    if hosted_milestone_write_blocked(&state, &project, &id, &tasks, &allowed) {
        state.hosted_audit(&context, "milestone.write", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Milestone not found");
    }
    match milestones::remove_milestone_filtered(
        &project,
        &id,
        handling,
        reassign_to.as_deref(),
        allowed.as_deref(),
    ) {
        Ok(outcome) => {
            state.forget_last_modified(&outcome.updated_task_ids);
            state.request_watch();
            let mut body = json!({
                "success": true,
                "message": remove_milestone_message(&outcome),
            });
            if state.hosted_is_gated() {
                let withheld = hosted_milestone_withheld_count(
                    &state,
                    &context,
                    &tasks,
                    &outcome.id,
                    &[&outcome.title],
                );
                if let Value::Object(map) = &mut body {
                    map.insert("coverage".to_string(), hosted_batch_coverage(withheld));
                }
            }
            json_response(StatusCode::OK, body)
        }
        Err(error) => milestone_error_response(&error),
    }
}

/// Archives one milestone.
async fn archive_milestone(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    if hosted_milestone_write_blocked(&state, &project, &id, &[], &None) {
        state.hosted_audit(&context, "milestone.archive", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Milestone not found");
    }
    match milestones::archive_milestone(&project, &id) {
        Ok(outcome) => {
            state.request_watch();
            json_response(
                StatusCode::OK,
                json!({
                    "success": true,
                    "milestone": milestone_json(&outcome.milestone),
                }),
            )
        }
        Err(MilestoneError::NotFound(_)) => {
            error_response(StatusCode::NOT_FOUND, "Milestone not found")
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Restores one archived milestone to the milestones folder.
async fn restore_milestone(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    if hosted_milestone_write_blocked(&state, &project, &id, &[], &None) {
        state.hosted_audit(&context, "milestone.restore", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Milestone not found");
    }
    match milestones::restore_milestone(&project, &id) {
        Ok(_) => {
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Err(error) => error.http_response(),
    }
}

/// Lists the documents of the project.
async fn list_documents(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.list_documents() {
        Ok(documents) => {
            let documents = state.hosted_visible_documents(&context, &project, documents);
            let body: Vec<Value> = documents.iter().map(document_list_json).collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(_) => json_response(StatusCode::OK, Value::Array(Vec::new())),
    }
}

/// Gated canonical decision for a document reached by path or id:
/// the document's file must canonicalize inside the docs
/// directories, and the decision (read or write) is taken on the
/// canonical owner document — the record the file actually is —
/// never on a symlink alias used to reach it.
fn hosted_canonical_document_allows(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &ProjectContext,
    document: &Document,
    write: bool,
) -> bool {
    if !state.hosted_is_gated() {
        return true;
    }
    let store = DocumentStore::from_project(project);
    let file_path = store.file_path(document);
    let Ok(canonical) = std::fs::canonicalize(&file_path) else {
        return false;
    };
    let canonical_root = canonical_project_root(project);
    if !canonical_inside_any_within_root(
        &canonical,
        &[store.docs_dir(), store.archive_docs_dir()],
        &canonical_root,
    ) {
        return false;
    }
    let Some(owner) = canonical_document_owner(project, &canonical) else {
        return false;
    };
    if write {
        state.hosted_can_write_document(context, &owner)
    } else {
        state.hosted_can_read_document(context, &owner)
    }
}

/// Canonical owner document for a docs-relative selector path:
/// the file at that path is canonicalized and confined to the
/// docs directories, then matched to its real owner record. This
/// is the fallback for aliases whose listed kind differs from the
/// target record (for example a symlink onto a managed document).
fn canonical_document_owner_by_path(
    project: &ProjectContext,
    store: &DocumentStore,
    path: &str,
) -> Option<Document> {
    let candidate = store.docs_dir().join(path);
    let canonical = std::fs::canonicalize(&candidate).ok()?;
    if !canonical.is_file() {
        return None;
    }
    let canonical_root = canonical_project_root(project);
    if !canonical_inside_any_within_root(
        &canonical,
        &[store.docs_dir(), store.archive_docs_dir()],
        &canonical_root,
    ) {
        return None;
    }
    canonical_document_owner(project, &canonical)
}

/// Gated canonical decision for a decision record, mirroring
/// [`hosted_canonical_document_allows`].
fn hosted_canonical_decision_allows(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &ProjectContext,
    decision: &hodei_boards_backlog::decisions::Decision,
    write: bool,
) -> bool {
    if !state.hosted_is_gated() {
        return true;
    }
    let store = DecisionStore::from_project(project);
    let file_path = store.file_path(decision);
    let Ok(canonical) = std::fs::canonicalize(&file_path) else {
        return false;
    };
    let canonical_root = canonical_project_root(project);
    if !canonical_inside_any_within_root(
        &canonical,
        &[store.decisions_dir(), store.archive_decisions_dir()],
        &canonical_root,
    ) {
        return false;
    }
    let Some(owner) = canonical_decision_owner(project, &canonical) else {
        return false;
    };
    if write {
        state.hosted_can_write_decision(context, &owner)
    } else {
        state.hosted_can_read_decision(context, &owner)
    }
}

/// Reads one ordinary Markdown file by its exact docs-relative path.
async fn get_document_file(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let path = first_query_param(raw_query.as_deref(), "path").unwrap_or_default();
    if !is_document_file_selector(&path) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Provide an exact Markdown path relative to the Docs folder.",
        );
    }
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.get_document(
        &path,
        Some(hodei_boards_backlog::documents::DocumentSelectorKind::File),
    ) {
        Ok(Some(document)) => {
            let allowed = if state.hosted_is_gated() {
                hosted_canonical_document_allows(&state, &context, &project, &document, false)
            } else {
                state.hosted_can_read_document(&context, &document)
            };
            if allowed {
                json_response(
                    StatusCode::OK,
                    with_document_revision(&store, &document, file_document_json(&document)),
                )
            } else {
                error_response(StatusCode::NOT_FOUND, "Document not found")
            }
        }
        Ok(None) | Err(_) => {
            // Gated canonical fallback: an alias whose listed kind
            // is not File (for example a symlink onto a managed
            // document) still decides on its real owner.
            let canonical_owner =
                canonical_document_owner_by_path(&project, &store, &path).filter(|owner| {
                    state.hosted_is_gated() && state.hosted_can_read_document(&context, owner)
                });
            match canonical_owner {
                Some(owner) => json_response(
                    StatusCode::OK,
                    with_document_revision(&store, &owner, document_read_json(&owner)),
                ),
                None => error_response(StatusCode::NOT_FOUND, "Document not found"),
            }
        }
    }
}

/// Reads one managed document.
async fn get_document(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.get_document(
        &id,
        Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed),
    ) {
        Ok(Some(document))
            if state.hosted_can_read_document(&context, &document)
                && hosted_canonical_document_allows(
                    &state, &context, &project, &document, false,
                ) =>
        {
            json_response(
                StatusCode::OK,
                with_document_revision(&store, &document, managed_document_json(&document)),
            )
        }
        Ok(Some(_)) => error_response(StatusCode::NOT_FOUND, "Document not found"),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Document not found"),
        Err(error) => error.http_response(),
    }
}

/// Parses the optional document type of a create or update payload.
fn parse_document_type_field(value: Option<&Value>) -> Result<Option<String>, Response> {
    match value {
        None => Ok(None),
        Some(Value::String(text)) => {
            if DOCUMENT_TYPE_VALUES.contains(&text.as_str()) {
                Ok(Some(text.clone()))
            } else {
                Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "Document type must be one of: {}.",
                        DOCUMENT_TYPE_VALUES.join(", ")
                    ),
                ))
            }
        }
        Some(_) => Err(error_response(
            StatusCode::BAD_REQUEST,
            "Document type must be a string.",
        )),
    }
}

/// Parses the optional document tags of a create or update payload.
fn parse_document_tags_field(value: Option<&Value>) -> Result<Option<Vec<String>>, Response> {
    match value {
        None => Ok(None),
        Some(Value::Array(items)) => {
            let mut tags: Vec<String> = Vec::new();
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err(error_response(
                        StatusCode::BAD_REQUEST,
                        "Document tags must be an array of strings.",
                    ));
                };
                let trimmed = text.trim();
                if !trimmed.is_empty() && !tags.iter().any(|existing| existing == trimmed) {
                    tags.push(trimmed.to_string());
                }
            }
            Ok(Some(tags))
        }
        Some(_) => Err(error_response(
            StatusCode::BAD_REQUEST,
            "Document tags must be an array of strings.",
        )),
    }
}

/// Creates one managed document.
async fn create_document(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request payload"),
    };
    let title = match payload.get("title").and_then(Value::as_str) {
        Some(value) => value.to_string(),
        None => match payload.get("filename").and_then(Value::as_str) {
            Some(filename) => filename
                .trim_end_matches(".md")
                .trim_end_matches(".MD")
                .to_string(),
            None => String::new(),
        },
    };
    if title.trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Document title is required");
    }
    let doc_type = match parse_document_type_field(payload.get("type")) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let path = match payload.get("path") {
        None => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return error_response(StatusCode::BAD_REQUEST, "Document path must be a string.")
        }
    };
    let tags = match parse_document_tags_field(payload.get("tags")) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let input = DocumentCreateInput {
        title,
        content: payload
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string),
        doc_type,
        path,
        tags,
    };
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    if !state.hosted_docs_dir_confined(&project, &store) {
        state.hosted_audit(&context, "document.create", "traversal_denied");
        return error_response(StatusCode::FORBIDDEN, "Document storage is unavailable");
    }
    // Final-destination confinement (third fix wave): the
    // requested sub-path directory must canonicalize inside the
    // project root, resolving a planted subdirectory symlink,
    // before the store creates anything. An unnormalizable path
    // is left to the store validation, which rejects it before
    // writing. Local profile is unchanged.
    if state.hosted_is_gated() {
        if let Ok(sub_path) = normalize_document_sub_path(input.path.as_deref()) {
            if !state.hosted_document_dest_dir_confined(&project, &store, &sub_path) {
                state.hosted_audit(&context, "document.create", "traversal_denied");
                return error_response(StatusCode::FORBIDDEN, "Document storage is unavailable");
            }
        }
    }
    match store.create_document(input) {
        Ok(document) => {
            state.request_watch();
            let mut response = Map::new();
            response.insert("success".to_string(), json!(true));
            if let Value::Object(fields) = managed_document_json(&document) {
                for (key, value) in fields {
                    response.insert(key, value);
                }
            }
            if let Some(revision) = document_revision(&store, &document) {
                response.insert("revision".to_string(), json!(revision));
            }
            json_response(StatusCode::CREATED, Value::Object(response))
        }
        Err(error) => error.http_response(),
    }
}

/// Fields of one document update request after validation.
struct DocumentUpdatePayload {
    content: Option<String>,
    title: Option<String>,
    doc_type: Option<String>,
    path: Option<String>,
    tags: Option<Vec<String>>,
    expected_revision: Option<String>,
}

/// Validates a document update payload like the oracle's document handler.
fn parse_document_update_payload(payload: &Value) -> Result<DocumentUpdatePayload, Response> {
    let content_value = payload.get("content");
    if let Some(content) = content_value {
        if !content.is_string() {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "Document content must be a string.",
            ));
        }
    }
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .map(|value| value.trim().to_string());
    if title.as_deref() == Some("") {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "Document title cannot be empty",
        ));
    }
    let path_present = payload.get("path").is_some();
    let path = match payload.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "Document path must be a string or null.",
            ))
        }
    };
    let doc_type = parse_document_type_field(payload.get("type"))?;
    let tags = parse_document_tags_field(payload.get("tags"))?;
    let expected_revision = match payload
        .get("expectedRevision")
        .or_else(|| payload.get("expected_revision"))
    {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "Document expectedRevision must be a string or null.",
            ))
        }
    };
    let has_changes = content_value.is_some()
        || title.is_some()
        || path_present
        || payload.get("type").is_some()
        || payload.get("tags").is_some();
    if !has_changes {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "Provide at least one document field to update.",
        ));
    }
    Ok(DocumentUpdatePayload {
        content: content_value.and_then(Value::as_str).map(str::to_string),
        title,
        doc_type,
        path,
        tags,
        expected_revision,
    })
}

/// Updates one managed document.
async fn put_document(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request payload"),
    };
    let fields = match parse_document_update_payload(&payload) {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    let input = DocumentUpdateInput {
        id: id.clone(),
        selector_kind: Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed),
        title: fields.title,
        content: fields.content,
        doc_type: fields.doc_type,
        path: fields.path,
        tags: fields.tags,
        expected_revision: fields.expected_revision,
    };
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    if state.hosted_is_gated() {
        let resolved = store
            .get_document(
                &id,
                Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed),
            )
            .ok()
            .flatten();
        let allowed = resolved.as_ref().is_some_and(|document| {
            hosted_canonical_document_allows(&state, &context, &project, document, true)
        });
        if !allowed {
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
        // Write-path confinement (HDB-33), same uniform answer.
        let confined = resolved.as_ref().is_some_and(|document| {
            crate::hosted_isolation::confine_write(&project.root, &store.file_path(document))
                .is_some()
        }) && state.hosted_docs_dir_confined(&project, &store);
        if !confined {
            state.hosted_audit(&context, "document.write", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
        // Final-destination confinement (third fix wave): a
        // move to a new sub-path must canonicalize inside the
        // root just like the origin did, resolving a planted
        // subdirectory symlink, before anything is moved or
        // written. Without a new path the destination directory
        // is the record's current one, already canonical-checked
        // above. An unnormalizable path is left to the store
        // validation, which rejects it before writing.
        let dest_confined = match resolved.as_ref() {
            Some(existing) => {
                let effective_sub_path = match input.path.as_deref() {
                    Some(raw) => normalize_document_sub_path(Some(raw)).ok(),
                    None => get_document_sub_path_from_relative_path(&existing.path).ok(),
                };
                match effective_sub_path {
                    Some(sub_path) => {
                        state.hosted_document_dest_dir_confined(&project, &store, &sub_path)
                    }
                    None => true,
                }
            }
            None => false,
        };
        if !dest_confined {
            state.hosted_audit(&context, "document.write", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
    }
    match store.update_document(input) {
        Ok(document) => {
            state.request_watch();
            let mut response = Map::new();
            response.insert("success".to_string(), json!(true));
            if let Value::Object(fields) = managed_document_json(&document) {
                for (key, value) in fields {
                    response.insert(key, value);
                }
            }
            if let Some(revision) = document_revision(&store, &document) {
                response.insert("revision".to_string(), json!(revision));
            }
            json_response(StatusCode::OK, Value::Object(response))
        }
        Err(error) => error.http_response(),
    }
}

/// Archives one document.
async fn archive_document(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    if state.hosted_is_gated() {
        let resolved = store
            .get_document(
                &id,
                Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed),
            )
            .ok()
            .flatten();
        let allowed = resolved.as_ref().is_some_and(|document| {
            hosted_canonical_document_allows(&state, &context, &project, document, true)
        });
        if !allowed {
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
        // Final-destination confinement (third fix wave): the
        // archived file path must pass `confine_write` against
        // the canonical root, so an archive subdirectory planted
        // as a symlink outside refuses before the move and the
        // origin stays in place.
        let dest_confined = resolved.as_ref().is_some_and(|document| {
            let mut moved = document.clone();
            moved.archived = true;
            crate::hosted_isolation::confine_write(&project.root, &store.file_path(&moved))
                .is_some()
        });
        if !dest_confined {
            state.hosted_audit(&context, "document.archive", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
    }
    match store.archive_document(&id) {
        Ok(Some(_)) => {
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Document not found: {id}")),
        Err(error) => error.http_response(),
    }
}

/// Lists the archived documents of the project.
async fn list_archived_documents(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.list_archived_documents() {
        Ok(documents) => {
            let documents = state.hosted_visible_documents(&context, &project, documents);
            let body: Vec<Value> = documents.iter().map(document_list_json).collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(_) => json_response(StatusCode::OK, Value::Array(Vec::new())),
    }
}

/// Restores one archived document.
async fn restore_document(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    if state.hosted_is_gated() {
        let resolved = store
            .get_document(
                &id,
                Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed),
            )
            .ok()
            .flatten();
        let allowed = resolved.as_ref().is_some_and(|document| {
            hosted_canonical_document_allows(&state, &context, &project, document, true)
        });
        if !allowed {
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
        // Final-destination confinement, mirroring archive: the
        // restored document path must pass `confine_write` against
        // the canonical root before the move.
        let dest_confined = resolved.as_ref().is_some_and(|document| {
            let mut moved = document.clone();
            moved.archived = false;
            crate::hosted_isolation::confine_write(&project.root, &store.file_path(&moved))
                .is_some()
        });
        if !dest_confined {
            state.hosted_audit(&context, "document.restore", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
    }
    match store.restore_document(&id) {
        Ok(Some(_)) => {
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Document not found: {id}")),
        Err(error) => error.http_response(),
    }
}

/// Permanently deletes one archived document.
async fn delete_document(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    if state.hosted_is_gated() {
        let resolved = store
            .get_document(
                &id,
                Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed),
            )
            .ok()
            .flatten();
        let allowed = resolved.as_ref().is_some_and(|document| {
            hosted_canonical_document_allows(&state, &context, &project, document, true)
        });
        if !allowed {
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
        // Source confinement, mirroring archive: the archived
        // document path must pass `confine_write` against the
        // canonical root before removal.
        let source_confined = resolved.as_ref().is_some_and(|document| {
            crate::hosted_isolation::confine_write(&project.root, &store.file_path(document))
                .is_some()
        });
        if !source_confined {
            state.hosted_audit(&context, "document.delete", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
    }
    match store.delete_document(&id) {
        Ok(Some(_)) => {
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Document not found: {id}")),
        Err(error) => error.http_response(),
    }
}

/// Opens one managed document in the configured editor.
async fn open_document_in_editor(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.get_document(
        &id,
        Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed),
    ) {
        Ok(Some(document)) => {
            if state.hosted_is_gated()
                && !hosted_canonical_document_allows(&state, &context, &project, &document, true)
            {
                return error_response(StatusCode::NOT_FOUND, "Document not found");
            }
            let file_path = store.file_path(&document);
            let project_path = store.content_record_project_path(&document);
            open_in_editor_response(&state, &context, &project, &file_path, &project_path)
        }
        Ok(None) => {
            if state.hosted_is_gated() {
                error_response(StatusCode::NOT_FOUND, "Document not found")
            } else {
                error_response(StatusCode::NOT_FOUND, &format!("Document not found: {id}"))
            }
        }
        Err(error) => {
            if state.hosted_is_gated() {
                error_response(StatusCode::NOT_FOUND, "Document not found")
            } else {
                error.http_response()
            }
        }
    }
}

/// Updates one ordinary Markdown file by its exact docs-relative path.
async fn put_document_files(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
    body: Bytes,
) -> Response {
    let path = first_query_param(raw_query.as_deref(), "path").unwrap_or_default();
    if !is_document_file_selector(&path) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Provide an exact Markdown path relative to the Docs folder.",
        );
    }
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request payload"),
    };
    let fields = match parse_document_update_payload(&payload) {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    let mut input = DocumentUpdateInput {
        id: path.clone(),
        selector_kind: Some(hodei_boards_backlog::documents::DocumentSelectorKind::File),
        title: fields.title,
        content: fields.content,
        doc_type: fields.doc_type,
        path: fields.path,
        tags: fields.tags,
        expected_revision: fields.expected_revision,
    };
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    // Gated profile: a per-document Write decision on the canonical
    // owner is required before any byte is written. Denied,
    // missing and ownerless paths share one uniform not-found, so
    // the route is no existence oracle (N1).
    let mut gated_write_document: Option<Document> = None;
    if state.hosted_is_gated() {
        // Confinement first (HDB-33): an escaping docs directory
        // or a planted symlink at the destination refuses before
        // any owner resolution reads outside the scope.
        let confined = state.hosted_docs_dir_confined(&project, &store)
            && crate::hosted_isolation::confine_write(&project.root, &store.docs_dir().join(&path))
                .is_some();
        if !confined {
            state.hosted_audit(&context, "document.write", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
        let resolved = store
            .get_document(
                &path,
                Some(hodei_boards_backlog::documents::DocumentSelectorKind::File),
            )
            .ok()
            .flatten();
        let allowed = resolved.as_ref().is_some_and(|document| {
            hosted_canonical_document_allows(&state, &context, &project, document, true)
        });
        if allowed {
            // File-selector resolution succeeded; keep the input.
            gated_write_document = resolved;
        } else {
            let managed_owner =
                canonical_document_owner_by_path(&project, &store, &path).filter(|owner| {
                    owner.kind != DocumentKind::File
                        && state.hosted_can_write_document(&context, owner)
                });
            match managed_owner {
                Some(owner) => {
                    // Alias onto a managed document: update the real owner.
                    gated_write_document = Some(owner.clone());
                    input.id = owner.id.clone();
                    input.selector_kind =
                        Some(hodei_boards_backlog::documents::DocumentSelectorKind::Managed);
                }
                None => return error_response(StatusCode::NOT_FOUND, "Document not found"),
            }
        }
    }
    // Write-path confinement (HDB-33): a planted symlink at the
    // destination or a docs directory escaping the root refuses
    // the write before any byte lands outside the scope.
    if state.hosted_is_gated() {
        let confined = gated_write_document.as_ref().is_some_and(|document| {
            crate::hosted_isolation::confine_write(&project.root, &store.file_path(document))
                .is_some()
        }) && state.hosted_docs_dir_confined(&project, &store);
        if !confined {
            state.hosted_audit(&context, "document.write", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
        // Final-destination confinement (third fix wave): when
        // this route updates a managed owner alias, a requested
        // new sub-path is a move destination like PUT
        // /api/docs/{id}; its directory must canonicalize inside
        // the root before the store writes or moves anything.
        let dest_confined = match gated_write_document.as_ref() {
            Some(existing) => {
                let effective_sub_path = match input.path.as_deref() {
                    Some(raw) => normalize_document_sub_path(Some(raw)).ok(),
                    None => get_document_sub_path_from_relative_path(&existing.path).ok(),
                };
                match effective_sub_path {
                    Some(sub_path) => {
                        state.hosted_document_dest_dir_confined(&project, &store, &sub_path)
                    }
                    None => true,
                }
            }
            None => false,
        };
        if !dest_confined {
            state.hosted_audit(&context, "document.write", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Document not found");
        }
    }
    match store.update_document(input) {
        Ok(document) => {
            state.request_watch();
            let mut response = Map::new();
            response.insert("success".to_string(), json!(true));
            if let Value::Object(fields) = document_read_json(&document) {
                for (key, value) in fields {
                    response.insert(key, value);
                }
            }
            if let Some(revision) = document_revision(&store, &document) {
                response.insert("revision".to_string(), json!(revision));
            }
            json_response(StatusCode::OK, Value::Object(response))
        }
        Err(error) => error.http_response(),
    }
}

/// Opens the ordinary Markdown file named by `path` in the editor.
async fn open_document_files_in_editor(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let path = first_query_param(raw_query.as_deref(), "path").unwrap_or_default();
    if !is_document_file_selector(&path) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Provide an exact Markdown path relative to the Docs folder.",
        );
    }
    let project = state.project.read().expect("project lock");
    let store = DocumentStore::from_project(&project);
    match store.get_document(
        &path,
        Some(hodei_boards_backlog::documents::DocumentSelectorKind::File),
    ) {
        Ok(Some(document)) => {
            // Same per-document Write criterion as the PUT route:
            // denied and missing paths are one uniform not-found,
            // never an existence oracle (N1).
            if state.hosted_is_gated()
                && !hosted_canonical_document_allows(&state, &context, &project, &document, true)
            {
                return error_response(StatusCode::NOT_FOUND, "Document not found");
            }
            let file_path = store.file_path(&document);
            let project_path = store.content_record_project_path(&document);
            open_in_editor_response(&state, &context, &project, &file_path, &project_path)
        }
        Ok(None) => {
            if state.hosted_is_gated() {
                match canonical_document_owner_by_path(&project, &store, &path) {
                    Some(owner) if state.hosted_can_write_document(&context, &owner) => {
                        let file_path = store.file_path(&owner);
                        let project_path = store.content_record_project_path(&owner);
                        open_in_editor_response(
                            &state,
                            &context,
                            &project,
                            &file_path,
                            &project_path,
                        )
                    }
                    _ => error_response(StatusCode::NOT_FOUND, "Document not found"),
                }
            } else {
                error_response(
                    StatusCode::NOT_FOUND,
                    &format!("Document not found: {path}"),
                )
            }
        }
        Err(error) => {
            if state.hosted_is_gated() {
                match canonical_document_owner_by_path(&project, &store, &path) {
                    Some(owner) if state.hosted_can_write_document(&context, &owner) => {
                        let file_path = store.file_path(&owner);
                        let project_path = store.content_record_project_path(&owner);
                        open_in_editor_response(
                            &state,
                            &context,
                            &project,
                            &file_path,
                            &project_path,
                        )
                    }
                    _ => error_response(StatusCode::NOT_FOUND, "Document not found"),
                }
            } else {
                error.http_response()
            }
        }
    }
}

/// Lists the decisions of the project.
async fn list_decisions(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.list_decisions() {
        Ok(decisions) => {
            let decisions = state.hosted_visible_decisions(&context, &project, decisions);
            let body: Vec<Value> = decisions.iter().map(decision_list_json).collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(error) => error.http_response(),
    }
}

/// Reads one decision.
async fn get_decision(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.get_decision(&id) {
        Ok(Some(decision))
            if state.hosted_can_read_decision(&context, &decision)
                && hosted_canonical_decision_allows(
                    &state, &context, &project, &decision, false,
                ) =>
        {
            // Reads serve the fence revision (HDB-326, mirroring
            // documents): the SHA-256 of the stored file bytes, the
            // same digest `expectedRevision` is checked against.
            let mut body = with_decision_revision(&store, &decision, decision_full_json(&decision));
            if let Some(map) = body.as_object_mut() {
                if let Ok(chain) = store.supersession_chain_where(&decision, |candidate| {
                    state.hosted_can_read_decision(&context, candidate)
                        && hosted_canonical_decision_allows(
                            &state, &context, &project, candidate, false,
                        )
                }) {
                    let encoded: Vec<Value> = chain
                        .into_iter()
                        .map(|link| {
                            json!({
                                "id": link.id,
                                "title": link.title,
                                "status": link.status,
                                "resolutionReason": link.resolution_reason,
                                "archived": link.archived,
                            })
                        })
                        .collect();
                    map.insert("supersessionChain".to_string(), Value::Array(encoded));
                }
                map.insert(
                    "availableStatuses".to_string(),
                    json!(store.configured_statuses()),
                );
            }
            json_response(StatusCode::OK, body)
        }
        Ok(Some(_)) => error_response(StatusCode::NOT_FOUND, "Decision not found"),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Decision not found"),
        Err(error) => error.http_response(),
    }
}

const DECISION_CREATE_FIELDS: &str = "title, status, context, decision, consequences, alternatives";
const DECISION_UPDATE_FIELDS: &str =
    "title, status, context, decision, consequences, alternatives, supersededBy, resolutionReason, preserveApproval, expectedRevision";

/// Validates the decision payload keys and value types like the core does.
fn validate_decision_payload(
    payload: &Value,
    operation: &str,
    allowed: &[&str],
    expected: &str,
) -> Result<Map<String, Value>, Response> {
    let Value::Object(map) = payload else {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            &format!("Decision {operation} must be a JSON object."),
        ));
    };
    for (key, value) in map {
        if !allowed.contains(&key.as_str()) {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                &format!("Invalid decision field: {key}. Expected text for {expected}."),
            ));
        }
        if key == "preserveApproval" {
            if !value.is_boolean() {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Invalid decision field: {key}. Expected boolean."),
                ));
            }
            continue;
        }
        if key == "expectedRevision" {
            // Optional fence (HDB-326, mirroring documents): a string
            // revision or null (legacy unfenced write); anything else
            // is a client error, never silently dropped.
            if !value.is_null() && !value.is_string() {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Invalid decision field: {key}. Expected text for {expected}."),
                ));
            }
            continue;
        }
        if !value.is_string() {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                &format!("Invalid decision field: {key}. Expected text for {expected}."),
            ));
        }
    }
    Ok(map.clone())
}

fn decision_text(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Creates one decision.
async fn create_decision(State(state): State<LocalApiState>, body: Bytes) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON decision create"),
    };
    let fields = match validate_decision_payload(
        &payload,
        "create",
        &[
            "title",
            "status",
            "context",
            "decision",
            "consequences",
            "alternatives",
        ],
        DECISION_CREATE_FIELDS,
    ) {
        Ok(map) => map,
        Err(response) => return response,
    };
    let title = fields
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Decision title cannot be empty.");
    }
    let input = DecisionCreateInput {
        title,
        status: decision_text(&fields, "status"),
        context: decision_text(&fields, "context"),
        decision: decision_text(&fields, "decision"),
        consequences: decision_text(&fields, "consequences"),
        alternatives: decision_text(&fields, "alternatives"),
    };
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.create_decision(input) {
        Ok(decision) => {
            state.request_watch();
            json_response(
                StatusCode::CREATED,
                with_decision_revision(&store, &decision, decision_create_json(&decision)),
            )
        }
        Err(DecisionError::Validation(message)) => {
            error_response(StatusCode::BAD_REQUEST, &message)
        }
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to create decision",
        ),
    }
}

/// Updates one decision.
async fn put_decision(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON decision update"),
    };
    let fields = match validate_decision_payload(
        &payload,
        "update",
        &[
            "title",
            "status",
            "context",
            "decision",
            "consequences",
            "alternatives",
            "supersededBy",
            "resolutionReason",
            "preserveApproval",
            "expectedRevision",
        ],
        DECISION_UPDATE_FIELDS,
    ) {
        Ok(map) => map,
        Err(response) => return response,
    };
    let preserve_approval = fields
        .get("preserveApproval")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let input = DecisionUpdateInput {
        id: id.clone(),
        title: decision_text(&fields, "title"),
        status: decision_text(&fields, "status"),
        superseded_by: decision_text(&fields, "supersededBy"),
        resolution_reason: decision_text(&fields, "resolutionReason"),
        preserve_approval,
        context: decision_text(&fields, "context"),
        decision: decision_text(&fields, "decision"),
        consequences: decision_text(&fields, "consequences"),
        alternatives: decision_text(&fields, "alternatives"),
        expected_revision: decision_text(&fields, "expectedRevision"),
    };
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    if state.hosted_is_gated() {
        let resolved = store.get_decision(&id).ok().flatten();
        let allowed = resolved.as_ref().is_some_and(|decision| {
            hosted_canonical_decision_allows(&state, &context, &project, decision, true)
        });
        if !allowed {
            return error_response(StatusCode::NOT_FOUND, "Decision not found");
        }
        if let Some(superseded) = input.superseded_by.as_deref().filter(|s| !s.is_empty()) {
            let replacement = store.get_decision(superseded).ok().flatten();
            let replacement_allowed = replacement.as_ref().is_some_and(|decision| {
                state.hosted_can_read_decision(&context, decision)
                    && hosted_canonical_decision_allows(&state, &context, &project, decision, false)
            });
            if !replacement_allowed {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Replacement decision {superseded} is not accessible."),
                );
            }
        }
    }
    match store.update_decision(input) {
        Ok(decision) => {
            state.request_watch();
            // Write responses serve the new revision (HDB-326 fence,
            // mirroring documents) so the next fenced write can chain
            // without a re-read; the Studio panel still re-reads and
            // contrasts before counting success.
            let mut body = json!({ "success": true });
            if let (Some(revision), Value::Object(fields)) =
                (decision_revision(&store, &decision), &mut body)
            {
                fields.insert("revision".to_string(), json!(revision));
            }
            json_response(StatusCode::OK, body)
        }
        Err(DecisionError::NotFound { .. }) => {
            error_response(StatusCode::NOT_FOUND, "Decision not found")
        }
        // Stale fence: the store revalidates `expectedRevision` under
        // the record lock (after the hosted gate above, for callers
        // with permission) and writes nothing on mismatch.
        Err(error @ DecisionError::Conflict { .. }) => {
            error_response(StatusCode::CONFLICT, &error.to_string())
        }
        Err(error @ (DecisionError::Ambiguous { .. } | DecisionError::Lock(_))) => {
            error_response(StatusCode::CONFLICT, &error.to_string())
        }
        Err(
            error @ (DecisionError::Validation(_)
            | DecisionError::Archived { .. }
            | DecisionError::NotArchived { .. }
            | DecisionError::FileExists { .. }),
        ) => error_response(StatusCode::BAD_REQUEST, &error.to_string()),
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update decision",
        ),
    }
}

/// Archives one decision.
async fn archive_decision(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    if state.hosted_is_gated() {
        let resolved = store.get_decision(&id).ok().flatten();
        let allowed = resolved.as_ref().is_some_and(|decision| {
            hosted_canonical_decision_allows(&state, &context, &project, decision, true)
        });
        if !allowed {
            return error_response(StatusCode::NOT_FOUND, "Decision not found");
        }
        // Final-destination confinement, mirroring documents:
        // the archived decision path must pass `confine_write`
        // against the canonical root before the move.
        let dest_confined = resolved.as_ref().is_some_and(|decision| {
            let mut moved = decision.clone();
            moved.archived = true;
            crate::hosted_isolation::confine_write(&project.root, &store.file_path(&moved))
                .is_some()
        });
        if !dest_confined {
            state.hosted_audit(&context, "decision.archive", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Decision not found");
        }
    }
    match store.archive_decision(&id) {
        Ok(Some(_)) => {
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Decision not found: {id}")),
        Err(error) => error.http_response(),
    }
}

/// Lists the archived decisions of the project.
async fn list_archived_decisions(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.list_archived_decisions() {
        Ok(decisions) => {
            let decisions = state.hosted_visible_decisions(&context, &project, decisions);
            let body: Vec<Value> = decisions.iter().map(decision_list_json).collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(error) => error.http_response(),
    }
}

/// Restores one archived decision.
async fn restore_decision(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    if state.hosted_is_gated() {
        let resolved = store.get_decision(&id).ok().flatten();
        let allowed = resolved.as_ref().is_some_and(|decision| {
            hosted_canonical_decision_allows(&state, &context, &project, decision, true)
        });
        if !allowed {
            return error_response(StatusCode::NOT_FOUND, "Decision not found");
        }
        // Final-destination confinement, mirroring archive: the
        // restored decision path must pass `confine_write` against
        // the canonical root before the move.
        let dest_confined = resolved.as_ref().is_some_and(|decision| {
            let mut moved = decision.clone();
            moved.archived = false;
            crate::hosted_isolation::confine_write(&project.root, &store.file_path(&moved))
                .is_some()
        });
        if !dest_confined {
            state.hosted_audit(&context, "decision.restore", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Decision not found");
        }
    }
    match store.restore_decision(&id) {
        Ok(Some(_)) => {
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Decision not found: {id}")),
        Err(error) => error.http_response(),
    }
}

/// Permanently deletes one archived decision.
async fn delete_decision(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    if state.hosted_is_gated() {
        let resolved = store.get_decision(&id).ok().flatten();
        let allowed = resolved.as_ref().is_some_and(|decision| {
            hosted_canonical_decision_allows(&state, &context, &project, decision, true)
        });
        if !allowed {
            return error_response(StatusCode::NOT_FOUND, "Decision not found");
        }
        // Source confinement, mirroring archive: the archived
        // decision path must pass `confine_write` against the
        // canonical root before removal.
        let source_confined = resolved.as_ref().is_some_and(|decision| {
            crate::hosted_isolation::confine_write(&project.root, &store.file_path(decision))
                .is_some()
        });
        if !source_confined {
            state.hosted_audit(&context, "decision.delete", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Decision not found");
        }
    }
    match store.delete_decision(&id) {
        Ok(Some(_)) => {
            state.request_watch();
            json_response(StatusCode::OK, json!({ "success": true }))
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, &format!("Decision not found: {id}")),
        Err(error) => error.http_response(),
    }
}

/// Opens one decision in the configured editor.
async fn open_decision_in_editor(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let project = state.project.read().expect("project lock");
    let store = DecisionStore::from_project(&project);
    match store.get_decision(&id) {
        Ok(Some(decision)) => {
            if state.hosted_is_gated()
                && !hosted_canonical_decision_allows(&state, &context, &project, &decision, true)
            {
                return error_response(StatusCode::NOT_FOUND, "Decision not found");
            }
            let file_path = store.file_path(&decision);
            let project_path = store.content_record_project_path(&decision);
            open_in_editor_response(&state, &context, &project, &file_path, &project_path)
        }
        Ok(None) => {
            if state.hosted_is_gated() {
                error_response(StatusCode::NOT_FOUND, "Decision not found")
            } else {
                error_response(StatusCode::NOT_FOUND, &format!("Decision not found: {id}"))
            }
        }
        Err(error) => {
            if state.hosted_is_gated() {
                error_response(StatusCode::NOT_FOUND, "Decision not found")
            } else {
                error.http_response()
            }
        }
    }
}

/// Captures the last-modified instant of every task file before a mutation.
/// Renders one task returned by a board mutation.
fn mutation_task_json(task: &Task) -> Value {
    task_json_with(task, TaskJsonOptions::updated())
}

/// Anonymous partial-coverage declaration for gated batch writes
/// (reopening criterion 3): withheld records are counted by kind
/// only, never named. Batch semantics in the gated profile are
/// partial: authorized records are mutated and returned, withheld
/// ones are neither mutated nor returned.
fn hosted_batch_coverage(withheld_tasks: usize) -> Value {
    json!({
        "partial": withheld_tasks > 0,
        "withheld": { "tasks": withheld_tasks },
    })
}

/// Whether `id` names one of `ids` under task-id equality.
fn task_id_in(id: &str, ids: &[String], prefix: &str) -> bool {
    ids.iter()
        .any(|candidate| task::task_ids_equal(id, candidate, prefix))
}

/// Reads an optional milestone lane from a board mutation payload.
fn target_milestone_field(payload: &Value) -> Option<Option<String>> {
    match payload.get("targetMilestone") {
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(Value::Null) => Some(None),
        _ => None,
    }
}

/// Maps one board ordering failure to the oracle response.
fn board_order_error_response(
    error: hodei_boards_backlog::board_order::BoardOrderError,
    anything_not_found: bool,
) -> Response {
    use hodei_boards_backlog::board_order::BoardOrderError;
    match error {
        BoardOrderError::Ambiguous { id, candidates } => error_response(
            StatusCode::CONFLICT,
            &MutationError::Ambiguous { id, candidates }.to_string(),
        ),
        BoardOrderError::Mutation(error) => mutation_response(&error),
        BoardOrderError::Validation(message) => {
            let client_error =
                message.contains("not found") || message.contains("Missing required");
            if client_error {
                error_response(StatusCode::BAD_REQUEST, &message)
            } else if anything_not_found {
                error_response(StatusCode::BAD_REQUEST, &message)
            } else {
                error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
            }
        }
    }
}

/// Reorders the tasks of one board lane.
async fn reorder_tasks(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let task_id = payload
        .get("taskId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let target_status = payload
        .get("targetStatus")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ordered: Vec<String> = payload
        .get("orderedTaskIds")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(js_reorder_id).collect())
        .unwrap_or_default();
    if task_id.is_empty() || target_status.is_empty() || ordered.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Missing required fields: taskId, targetStatus, and orderedTaskIds",
        );
    }
    let target_milestone = target_milestone_field(&payload);
    let project = state.project.read().expect("project lock");
    if state.hosted_is_gated() {
        // Partial batch semantics (criterion 3): the ordered lane
        // is reduced to write-authorized records before the board
        // mutation runs, so withheld records are neither mutated
        // nor returned. A withheld primary task moves nothing.
        let prefix = project
            .config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string());
        let all_tasks = task::load_tasks(&project).unwrap_or_default();
        let (allowed_ordered, withheld) =
            state.hosted_partition_write(&context, &project, &all_tasks, &ordered, &prefix);
        let primary_allowed = all_tasks
            .iter()
            .find(|task| task::task_ids_equal(&task.id, &task_id, &prefix))
            .is_some_and(|resolved| {
                state.hosted_can_write_task(&context, &resolved.id)
                    && task_id_in(&resolved.id, &allowed_ordered, &prefix)
            });
        if !primary_allowed {
            return json_response(
                StatusCode::OK,
                json!({
                    "success": false,
                    "changedTasks": [],
                    "coverage": hosted_batch_coverage(withheld),
                }),
            );
        }
        // Pre-reorder snapshot (second fix wave): the board core
        // only ever sees the confined+authorized lane, but any
        // changed record outside that set is rolled back from
        // these bytes so a neighbor rewrite can never land (or
        // stay landed) outside the authorized scope.
        let mut snapshot: HashMap<String, (PathBuf, Vec<u8>)> = HashMap::new();
        for task in &all_tasks {
            if let Some(path) = &task.file_path {
                if let Ok(bytes) = std::fs::read(path) {
                    snapshot.insert(task.id.clone(), (path.clone(), bytes));
                }
            }
        }
        let visible_tasks = state.hosted_visible_tasks(&context, all_tasks);
        let visible_documents = state.hosted_visible_documents_in(&context, &project);
        let visible_ids: Vec<String> = visible_tasks.iter().map(|task| task.id.clone()).collect();
        return match hodei_boards_backlog::board_order::reorder_task(
            &project,
            &task_id,
            &target_status,
            &allowed_ordered,
            target_milestone,
        ) {
            Ok(outcome) => {
                for changed in &outcome.changed_tasks {
                    let authorized = state.hosted_can_write_task(&context, &changed.id)
                        && task_id_in(&changed.id, &allowed_ordered, &prefix);
                    let confined = snapshot
                        .get(&changed.id)
                        .is_some_and(|(path, _)| state.hosted_write_confined(&project, path));
                    if !(authorized && confined) {
                        if let Some((path, bytes)) = snapshot.get(&changed.id) {
                            let _ = std::fs::write(path, bytes);
                        }
                    }
                }
                state.request_watch();
                let changed: Vec<Value> = outcome
                    .changed_tasks
                    .iter()
                    .filter(|task| {
                        task_id_in(&task.id, &allowed_ordered, &prefix)
                            && task_id_in(&task.id, &visible_ids, &prefix)
                    })
                    .map(|task| {
                        let mut value = mutation_task_json(task);
                        state.hosted_scrub_task_value(
                            &mut value,
                            &visible_tasks,
                            &visible_documents,
                            &prefix,
                        );
                        value
                    })
                    .collect();
                let mut body = json!({
                    "success": withheld == 0,
                    "changedTasks": changed,
                    "coverage": hosted_batch_coverage(withheld),
                });
                if task_id_in(&outcome.updated_task.id, &visible_ids, &prefix) {
                    let mut task_value = mutation_task_json(&outcome.updated_task);
                    state.hosted_scrub_task_value(
                        &mut task_value,
                        &visible_tasks,
                        &visible_documents,
                        &prefix,
                    );
                    if let Value::Object(map) = &mut body {
                        map.insert("task".to_string(), task_value);
                    }
                }
                json_response(StatusCode::OK, body)
            }
            Err(error) => {
                use hodei_boards_backlog::board_order::BoardOrderError;
                match error {
                    BoardOrderError::Validation(message)
                        if !(message.contains("not found")
                            || message.contains("Missing required")) =>
                    {
                        error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
                    }
                    other => board_order_error_response(other, false),
                }
            }
        };
    }
    match hodei_boards_backlog::board_order::reorder_task(
        &project,
        &task_id,
        &target_status,
        &ordered,
        target_milestone,
    ) {
        Ok(outcome) => {
            state.request_watch();
            json_response(
                StatusCode::OK,
                json!({
                    "success": true,
                    "task": mutation_task_json(&outcome.updated_task),
                    "changedTasks": outcome
                        .changed_tasks
                        .iter()
                        .map(mutation_task_json)
                        .collect::<Vec<_>>(),
                }),
            )
        }
        Err(error) => {
            use hodei_boards_backlog::board_order::BoardOrderError;
            match error {
                BoardOrderError::Validation(message)
                    if !(message.contains("not found") || message.contains("Missing required")) =>
                {
                    error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
                }
                other => board_order_error_response(other, false),
            }
        }
    }
}

/// Moves tasks to one board lane.
async fn move_tasks(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    // The oracle move handler keeps only string ids and drops the rest.
    let ids: Vec<String> = payload
        .get("taskIds")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let target_status = payload
        .get("targetStatus")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if ids.is_empty() || target_status.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Missing required fields: taskIds and targetStatus",
        );
    }
    let target_milestone = target_milestone_field(&payload);
    let project = state.project.read().expect("project lock");
    if state.hosted_is_gated() {
        // Partial batch semantics (criterion 3): only
        // write-authorized records are handed to the board move,
        // and only authorized records come back. The move's column
        // rebalance can rewrite neighbors that were not requested;
        // any such write to a withheld record is rolled back from
        // the pre-move snapshot below.
        let prefix = project
            .config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string());
        let all_tasks = task::load_tasks(&project).unwrap_or_default();
        let (allowed, withheld) =
            state.hosted_partition_write(&context, &project, &all_tasks, &ids, &prefix);
        if allowed.is_empty() {
            return json_response(
                StatusCode::OK,
                json!({
                    "success": false,
                    "tasks": [],
                    "changedTasks": [],
                    "failures": [],
                    "coverage": hosted_batch_coverage(withheld),
                }),
            );
        }
        let mut snapshot: HashMap<String, (PathBuf, Vec<u8>)> = HashMap::new();
        for task in &all_tasks {
            if let Some(path) = &task.file_path {
                if let Ok(bytes) = std::fs::read(path) {
                    snapshot.insert(task.id.clone(), (path.clone(), bytes));
                }
            }
        }
        let visible_tasks = state.hosted_visible_tasks(&context, all_tasks);
        let visible_documents = state.hosted_visible_documents_in(&context, &project);
        let visible_ids: Vec<String> = visible_tasks.iter().map(|task| task.id.clone()).collect();
        return match hodei_boards_backlog::board_order::move_tasks_to_status(
            &project,
            &allowed,
            &target_status,
            target_milestone,
        ) {
            Ok(outcome) => {
                // Roll back every lane neighbor the rebalance
                // rewrote without authorization OR without a
                // confined file (second fix wave): a symlinked
                // neighbor file is restored byte-identical from
                // the pre-move snapshot instead of staying
                // rewritten outside the scope.
                for changed in &outcome.changed_tasks {
                    let confined = snapshot
                        .get(&changed.id)
                        .is_some_and(|(path, _)| state.hosted_write_confined(&project, path));
                    if !state.hosted_can_write_task(&context, &changed.id) || !confined {
                        if let Some((path, bytes)) = snapshot.get(&changed.id) {
                            let _ = std::fs::write(path, bytes);
                        }
                    }
                }
                state.request_watch();
                let render = |task: &Task| {
                    let mut value = mutation_task_json(task);
                    state.hosted_scrub_task_value(
                        &mut value,
                        &visible_tasks,
                        &visible_documents,
                        &prefix,
                    );
                    value
                };
                let authorized = |task: &Task| {
                    task_id_in(&task.id, &allowed, &prefix)
                        && task_id_in(&task.id, &visible_ids, &prefix)
                };
                let tasks_out: Vec<Value> = outcome
                    .moved_tasks
                    .iter()
                    .filter(|task| authorized(task))
                    .map(|task| render(task))
                    .collect();
                let changed_out: Vec<Value> = outcome
                    .changed_tasks
                    .iter()
                    .filter(|task| {
                        state.hosted_can_write_task(&context, &task.id)
                            && task_id_in(&task.id, &visible_ids, &prefix)
                    })
                    .map(|task| render(task))
                    .collect();
                let failures_out: Vec<Value> = outcome
                    .failures
                    .iter()
                    .filter(|failure| task_id_in(&failure.task_id, &allowed, &prefix))
                    .map(|failure| json!({ "taskId": failure.task_id, "reason": failure.reason }))
                    .collect();
                json_response(
                    StatusCode::OK,
                    json!({
                        "success": failures_out.is_empty() && withheld == 0,
                        "tasks": tasks_out,
                        "changedTasks": changed_out,
                        "failures": failures_out,
                        "coverage": hosted_batch_coverage(withheld),
                    }),
                )
            }
            Err(error) => {
                use hodei_boards_backlog::board_order::BoardOrderError;
                match error {
                    BoardOrderError::Validation(message) if message.contains("required") => {
                        error_response(StatusCode::BAD_REQUEST, &message)
                    }
                    BoardOrderError::Validation(message) => {
                        error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
                    }
                    other => board_order_error_response(other, false),
                }
            }
        };
    }
    match hodei_boards_backlog::board_order::move_tasks_to_status(
        &project,
        &ids,
        &target_status,
        target_milestone,
    ) {
        Ok(outcome) => {
            state.request_watch();
            json_response(
                StatusCode::OK,
                json!({
                    "success": outcome.failures.is_empty(),
                    "tasks": outcome
                        .moved_tasks
                        .iter()
                        .map(mutation_task_json)
                        .collect::<Vec<_>>(),
                    "changedTasks": outcome
                        .changed_tasks
                        .iter()
                        .map(mutation_task_json)
                        .collect::<Vec<_>>(),
                    "failures": outcome
                        .failures
                        .iter()
                        .map(|failure| json!({ "taskId": failure.task_id, "reason": failure.reason }))
                        .collect::<Vec<_>>(),
                }),
            )
        }
        Err(error) => {
            use hodei_boards_backlog::board_order::BoardOrderError;
            match error {
                BoardOrderError::Validation(message) if message.contains("required") => {
                    error_response(StatusCode::BAD_REQUEST, &message)
                }
                BoardOrderError::Validation(message) => {
                    error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
                }
                other => board_order_error_response(other, false),
            }
        }
    }
}

/// Promotes one answered question to a project decision.
async fn promote_answer(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_body(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let index = match payload.get("index").and_then(Value::as_u64) {
        Some(value) if value >= 1 => value as u32,
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Expected a question number and decision fields.",
            )
        }
    };
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Expected a question number and decision fields.",
        );
    }
    let edits = hodei_boards_backlog::promotion::PromoteAnswerEdits {
        title: Some(title.clone()),
        decision: payload
            .get("decision")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    let project = state.project.read().expect("project lock");
    // Confinement audit (second HDB-33 fix wave): promotion
    // rewrites the source task file (question link) and creates
    // a decision file. In the gated profile a source task whose
    // own file is a planted symlink, or a decisions directory
    // that canonicalizes outside the root, refuses the whole
    // promotion with the uniform not-found before the core loads
    // or writes through either seam. Local profile unchanged.
    if state.hosted_is_gated() {
        let prefix = project.config.task_prefix.as_deref().unwrap_or("task");
        let tasks = hodei_boards_backlog::task::load_all_tasks(&project).unwrap_or_default();
        let source_confined = tasks
            .iter()
            .find(|task| task::task_ids_equal(&task.id, &id, prefix))
            .is_none_or(|task| {
                task.file_path
                    .as_ref()
                    .is_some_and(|path| state.hosted_write_confined(&project, path))
            });
        let decisions_dir = DecisionStore::from_project(&project).decisions_dir();
        let decisions_confined = state.hosted_dir_confined(&project, &decisions_dir);
        if !source_confined || !decisions_confined {
            state.hosted_audit(&context, "task.promote_answer", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
    }
    match hodei_boards_backlog::promotion::promote_answer(&project, &id, index, edits) {
        Ok(decision) => {
            state.request_watch();
            let mut body = decision_full_json(&decision);
            if let Value::Object(map) = &mut body {
                if let Some(source) = &decision.source_question {
                    map.insert(
                        "sourceQuestion".to_string(),
                        json!({ "taskId": source.task_id, "index": source.index }),
                    );
                }
                if let Some(promotion) = &decision.promotion_id {
                    map.insert("promotionId".to_string(), json!(promotion));
                }
            }
            json_response(StatusCode::OK, body)
        }
        Err(error) => error.http_response(),
    }
}

/// Shapes one planned duplicate rename as the original client expects it.
///
/// The plan comes from the doctor use case; this surface only enriches each
/// change with the title, location and source digest of the file it renames.
fn duplicate_change_json(
    project: &ProjectContext,
    change: &DuplicateRepairChange,
    tasks_by_path: &HashMap<String, Task>,
) -> Value {
    let task = tasks_by_path.get(&change.source_path);
    let archived_prefix = project
        .archived_tasks_dir()
        .strip_prefix(&project.root)
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let location = match task {
        Some(task) if task.archived => "archived",
        Some(_) => "active",
        None if !archived_prefix.is_empty()
            && change
                .source_path
                .starts_with(&format!("{archived_prefix}/")) =>
        {
            "archived"
        }
        None => "active",
    };
    let source_hash =
        sha256_hex(&std::fs::read(project.root.join(&change.source_path)).unwrap_or_default());
    json!({
        "sourcePath": change.source_path,
        "targetPath": change.target_path,
        "oldId": task.map_or(change.old_id.as_str(), |task| task.id.as_str()),
        "newId": change.new_id,
        "title": task.map_or("", |task| task.title.as_str()),
        "location": location,
        "sourceHash": source_hash,
    })
}

/// Shapes the duplicate groups of a diagnosis as the original client reads
/// them: every group carries its task records with project-relative paths.
fn duplicate_groups_json(
    project: &ProjectContext,
    tasks_by_path: &HashMap<String, Task>,
    gated: bool,
    visible_documents: &[Document],
) -> Result<Value, DoctorError> {
    let report = DoctorHandlers::new(project.clone()).diagnose()?;
    let visible_ids: Vec<String> = tasks_by_path.values().map(|task| task.id.clone()).collect();
    Ok(Value::Array(
        report
            .duplicate_tasks
            .iter()
            .filter_map(|group| {
                // Gated preview: a group is shown only when at
                // least two members are visible; a lone visible
                // member must not confirm hidden copies exist.
                let visible_paths: Vec<&String> = group
                    .paths
                    .iter()
                    .filter(|path| tasks_by_path.contains_key(*path))
                    .collect();
                if gated && visible_paths.len() < 2 {
                    return None;
                }
                let paths: Vec<String> = if gated {
                    visible_paths.into_iter().cloned().collect()
                } else {
                    group.paths.clone()
                };
                let tasks: Vec<Value> = paths
                    .iter()
                    .map(|path| match tasks_by_path.get(path) {
                        Some(task) => {
                            let mut value = task_json(task);
                            if gated {
                                crate::hosted::scrub_task_references(
                                    &mut value,
                                    &visible_ids,
                                    visible_documents,
                                    "task",
                                );
                            }
                            if let Value::Object(map) = &mut value {
                                map.insert("filePath".to_string(), json!(path));
                                map.insert(
                                    "source".to_string(),
                                    json!(if task.archived { "archived" } else { "local" }),
                                );
                            }
                            value
                        }
                        None => json!({
                            "id": group.id,
                            "title": "",
                            "filePath": path,
                        }),
                    })
                    .collect();
                Some(json!({ "id": group.id, "tasks": tasks }))
            })
            .collect(),
    ))
}

/// Indexes the active and archived tasks by project-relative path.
fn tasks_by_relative_path(project: &ProjectContext) -> HashMap<String, Task> {
    let mut tasks = task::load_tasks(project).unwrap_or_default();
    tasks.extend(task::load_archived_tasks(project).unwrap_or_default());
    let mut indexed = HashMap::new();
    for task in tasks {
        if let Some(path) = &task.file_path {
            if let Ok(relative) = path.strip_prefix(&project.root) {
                indexed.insert(relative.to_string_lossy().replace('\\', "/"), task);
            }
        }
    }
    indexed
}

/// Read-filtered task index by relative path for gated duplicate
/// servicing. Without a gate this is the full index (local profile).
fn duplicate_visible_tasks_by_path(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &ProjectContext,
) -> HashMap<String, Task> {
    let all = tasks_by_relative_path(project);
    if !state.hosted_is_gated() {
        return all;
    }
    let visible = state.hosted_visible_tasks(context, all.values().cloned().collect::<Vec<Task>>());
    let mut filtered = HashMap::new();
    for task in visible {
        if let Some(path) = &task.file_path {
            if let Ok(relative) = path.strip_prefix(&project.root) {
                filtered.insert(relative.to_string_lossy().replace('\\', "/"), task);
            }
        }
    }
    filtered
}

/// Removes withheld task-id tokens from one reference line: the
/// token is dropped (separators stay), so a line naming only a
/// withheld record reads as its own punctuation instead of naming
/// the record. Visible tokens are untouched.
fn scrub_reference_text(text: &str, withheld_ids: &[String]) -> String {
    if withheld_ids.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    let flush = |out: &mut String, token: &mut String| {
        if token.is_empty() {
            return;
        }
        let core = token.trim_end_matches('.');
        // Only an id-shaped token counts: a bare number (an
        // acceptance-criterion marker such as `#2`) canonicalizes
        // to a task id but does not name the withheld record.
        let withheld = withheld_ids.iter().any(|candidate| {
            core.eq_ignore_ascii_case(candidate)
                || (core.contains('-') && task::task_ids_equal(core, candidate, "task"))
        });
        if !withheld {
            out.push_str(token);
        }
        token.clear();
    };
    for character in text.chars() {
        if character.is_ascii_alphanumeric() || character == '.' || character == '-' {
            token.push(character);
        } else {
            flush(&mut out, &mut token);
            out.push(character);
        }
    }
    flush(&mut out, &mut token);
    out
}

/// Reference reviews filtered for the gated profile: only reviews
/// held by visible files, with ids reduced to visible ones and
/// withheld id tokens washed out of the line text as well.
fn duplicate_references_json(
    references: &[hodei_boards_backlog::doctor::ReferenceReview],
    visible_by_path: &HashMap<String, Task>,
    visible_ids: &[String],
    withheld_ids: &[String],
) -> Vec<Value> {
    references
        .iter()
        .filter(|reference| visible_by_path.contains_key(&reference.path))
        .map(|reference| {
            let mut scrub_ids: Vec<String> = withheld_ids.to_vec();
            for id in &reference.ids {
                if !task_id_in(id, visible_ids, "task")
                    && !scrub_ids
                        .iter()
                        .any(|existing| task::task_ids_equal(existing, id, "task"))
                {
                    scrub_ids.push(id.clone());
                }
            }
            json!({
                "path": reference.path,
                "line": reference.line,
                "text": scrub_reference_text(&reference.text, &scrub_ids),
                "ids": reference.ids.iter().filter(|id| task_id_in(id, visible_ids, "task")).cloned().collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// Withheld task ids of the full corpus for one project: every
/// loaded id the gated principal may not read.
fn duplicate_withheld_ids(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &ProjectContext,
) -> Vec<String> {
    let all = tasks_by_relative_path(project);
    let visible = state.hosted_visible_tasks(context, all.values().cloned().collect::<Vec<Task>>());
    let visible_ids: Vec<String> = visible.iter().map(|task| task.id.clone()).collect();
    all.values()
        .map(|task| task.id.clone())
        .filter(|id| !task_id_in(id, &visible_ids, "task"))
        .collect()
}

/// Blocked reasons that name only visible paths (gated profile).
fn duplicate_visible_blocked_reasons(
    reasons: &[String],
    visible_by_path: &HashMap<String, Task>,
) -> Vec<String> {
    reasons
        .iter()
        .filter(|reason| {
            visible_by_path
                .keys()
                .any(|path| reason.contains(path.as_str()))
        })
        .cloned()
        .collect()
}

/// Shapes a repair plan as the duplicate preview route answers it.
fn duplicate_plan_json(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    project: &ProjectContext,
    plan: &RepairPlan,
) -> Result<Value, DoctorError> {
    let gated = state.hosted_is_gated();
    let tasks_by_path = duplicate_visible_tasks_by_path(state, context, project);
    let visible_documents = state.hosted_visible_documents_in(context, project);
    let groups = duplicate_groups_json(project, &tasks_by_path, gated, &visible_documents)?;
    let group_count = groups.as_array().map(Vec::len).unwrap_or_default();
    let visible_ids: Vec<String> = tasks_by_path.values().map(|task| task.id.clone()).collect();
    let changes: Vec<Value> = plan
        .changes
        .iter()
        .filter(|change| !gated || tasks_by_path.contains_key(&change.source_path))
        .map(|change| duplicate_change_json(project, change, &tasks_by_path))
        .collect();
    let (references, blocked_reasons) = if gated {
        let withheld_ids = duplicate_withheld_ids(state, context, project);
        (
            duplicate_references_json(
                &plan.references,
                &tasks_by_path,
                &visible_ids,
                &withheld_ids,
            ),
            duplicate_visible_blocked_reasons(&plan.blocked_reasons, &tasks_by_path),
        )
    } else {
        (
            plan.references
                .iter()
                .map(|reference| {
                    json!({
                        "path": reference.path,
                        "line": reference.line,
                        "text": reference.text,
                        "ids": reference.ids,
                    })
                })
                .collect::<Vec<_>>(),
            plan.blocked_reasons.clone(),
        )
    };
    let repairable = group_count > 0 && blocked_reasons.is_empty();
    Ok(json!({
        "groups": groups,
        "crossBranchFindings": [],
        "changes": changes,
        "references": references,
        "referenceScanComplete": true,
        "blockedReasons": blocked_reasons,
        "repairable": repairable,
        "fingerprint": plan.fingerprint,
    }))
}

/// Returns the full read-only structured diagnosis of the project corpus.
///
/// Consumes `DoctorHandlers::diagnose_full` so the surface stays strictly
/// aligned with `doctor` without writing any file. A read failure never
/// reports `healthy: true`.
async fn get_doctor_diagnostics(
    State(state): State<LocalApiState>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    if state.hosted_is_gated() {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({
                "healthy": false,
                "error": "Full corpus diagnostics are not available in hosted mode.",
            }),
        );
    }
    let pairs = query_pairs(raw_query.as_deref());
    let age_days = query_first(&pairs, "age")
        .and_then(|raw| parse_age_parameter(&raw))
        .filter(|age| *age >= 0)
        .map(|age| u32::try_from(age).unwrap_or(u32::MAX))
        .unwrap_or(0);
    let project = state.project.read().expect("project lock").clone();
    let diagnosis = DoctorHandlers::new(project).diagnose_full(age_days);
    let report = &diagnosis.report;
    let body = json!({
        "healthy": diagnosis.healthy,
        "scope": diagnosis.scope,
        "reasons": diagnosis.reasons,
        "error": diagnosis.error,
        "findings": {
            "duplicateTasks": report.duplicate_tasks.iter().map(|g| json!({ "id": g.id, "paths": g.paths })).collect::<Vec<_>>(),
            "unreadableTasks": report.unreadable_tasks.iter().map(|r| json!({ "path": r.path, "reason": r.reason })).collect::<Vec<_>>(),
            "selfDependencies": report.self_dependencies.iter().map(|s| json!({ "taskId": s.task_id, "dependency": s.dependency })).collect::<Vec<_>>(),
            "dependencyCycles": report.dependency_cycles,
            "missingDependencies": report.missing_dependencies.iter().map(|m| json!({ "taskId": m.task_id, "dependency": m.dependency })).collect::<Vec<_>>(),
            "duplicateDocuments": report.duplicate_documents.iter().map(|g| json!({ "id": g.id, "paths": g.paths })).collect::<Vec<_>>(),
            "missingDocumentIds": report.missing_document_ids,
            "unreadableDocuments": report.unreadable_documents.iter().map(|r| json!({ "path": r.path, "reason": r.reason })).collect::<Vec<_>>(),
            "duplicateDecisions": report.duplicate_decisions.iter().map(|g| json!({ "id": g.id, "paths": g.paths })).collect::<Vec<_>>(),
            "missingDecisionIds": report.missing_decision_ids,
            "unreadableDecisions": report.unreadable_decisions.iter().map(|r| json!({ "path": r.path, "reason": r.reason })).collect::<Vec<_>>(),
            "duplicateDrafts": report.duplicate_drafts.iter().map(|g| json!({ "id": g.id, "paths": g.paths })).collect::<Vec<_>>(),
            "driftedDrafts": report.drifted_drafts.iter().map(|d| json!({ "path": d.path, "frontmatterId": d.frontmatter_id, "filenameId": d.filename_id })).collect::<Vec<_>>(),
            "unreadableDrafts": report.unreadable_drafts.iter().map(|r| json!({ "path": r.path, "reason": r.reason })).collect::<Vec<_>>(),
            "archivedOutside": report.archived_outside.iter().map(|m| json!({ "sourcePath": m.source_path, "targetPath": m.target_path })).collect::<Vec<_>>(),
            "blockedArchived": report.blocked_archived,
            "reservedTaskPrefix": report.reserved_task_prefix,
        },
        "repairPreview": diagnosis.repair_preview.as_ref().map(|plan| json!({
            "repairable": plan.repairable(),
            "fingerprint": plan.fingerprint,
            "changeCount": plan.changes.len(),
            "archivedMoveCount": plan.archived_moves.len(),
            "referenceCount": plan.references.len(),
            "blockedReasons": plan.blocked_reasons,
        })),
        "cleanupPreview": {
            "ageDays": age_days,
            "count": diagnosis.cleanup_candidates.len(),
            "taskIds": diagnosis.cleanup_candidates,
        },
    });
    let status = if diagnosis.error.is_some() {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::OK
    };
    json_response(status, body)
}

/// Previews the duplicate task ID repair of the project.
async fn get_duplicate_tasks(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let project = state.project.read().expect("project lock").clone();
    let handlers = DoctorHandlers::new(project.clone());
    match handlers.preview_repair() {
        Ok(plan) => match duplicate_plan_json(&state, &context, &project, &plan) {
            Ok(body) => json_response(StatusCode::OK, body),
            Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        },
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Applies the duplicate repair the preview fingerprint was issued for.
///
/// A missing fingerprint is a client error, a fingerprint the current corpus
/// no longer matches is a conflict, and nothing is renamed in either case.
async fn repair_duplicate_tasks(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    // The pinned server awaits `req.json()` outside a catch, so an empty
    // body surfaces the JSON parser message instead of the fingerprint
    // contract below. Match that text in the local profile only; the
    // gated profile keeps the washed phrase (it reveals no record data).
    if body.iter().all(|byte| byte.is_ascii_whitespace()) && !state.hosted_is_gated() {
        return error_response(StatusCode::BAD_REQUEST, "Unexpected end of JSON input");
    }
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let fingerprint = payload
        .get("fingerprint")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if fingerprint.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "A repair preview fingerprint is required.",
        );
    }
    let project = state.project.read().expect("project lock").clone();
    let handlers = DoctorHandlers::new(project.clone());
    let plan = match handlers.preview_repair() {
        Ok(plan) => plan,
        Err(error) => {
            let status = if matches!(error, DoctorError::Changed { .. }) {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            return error_response(status, &error.to_string());
        }
    };
    if plan.fingerprint != fingerprint {
        return error_response(
            StatusCode::CONFLICT,
            "Duplicate task files changed after the preview. Run 'backlog doctor' again before repairing.",
        );
    }
    let gated = state.hosted_is_gated();
    let visible_by_path = duplicate_visible_tasks_by_path(&state, &context, &project);
    let blocked_reasons = if gated {
        duplicate_visible_blocked_reasons(&plan.blocked_reasons, &visible_by_path)
    } else {
        plan.blocked_reasons.clone()
    };
    if !blocked_reasons.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, &blocked_reasons.join("\n"));
    }
    let report = match handlers.diagnose() {
        Ok(report) => report,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error.to_string()),
    };
    if report.duplicate_tasks.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "No duplicate task IDs are available to repair.",
        );
    }
    let tasks_by_path = tasks_by_relative_path(&project);
    // Partial batch semantics (criterion 3): the fingerprint still
    // binds the whole previewed corpus, but the applied plan is
    // reduced to changes and archived moves whose owning record
    // the principal may write. Withheld records are not renamed,
    // moved or returned; their count is anonymous coverage.
    let (effective_plan, withheld) = if gated {
        // Per-file confinement (second HDB-33 fix wave): a
        // duplicate whose source file is a planted symlink (or
        // whose rename target escapes) is not writable in the
        // repair partition even when the principal may write its
        // id; it stays anonymous withheld coverage, unrenamed,
        // unmoved and unnamed in the response.
        let can_write_source = |source_path: &str| -> bool {
            tasks_by_path.get(source_path).is_some_and(|owner| {
                state.hosted_can_write_task(&context, &owner.id)
                    && owner
                        .file_path
                        .as_ref()
                        .is_some_and(|path| state.hosted_write_confined(&project, path))
            })
        };
        let can_write_target = |target_path: &str| -> bool {
            state.hosted_write_confined(&project, &project.root.join(target_path))
        };
        let changes: Vec<_> = plan
            .changes
            .iter()
            .filter(|change| {
                can_write_source(&change.source_path) && can_write_target(&change.target_path)
            })
            .cloned()
            .collect();
        let archived_moves: Vec<_> = plan
            .archived_moves
            .iter()
            .filter(|movement| {
                can_write_source(&movement.source_path) && can_write_target(&movement.target_path)
            })
            .cloned()
            .collect();
        let withheld = (plan.changes.len() - changes.len())
            + (plan.archived_moves.len() - archived_moves.len());
        let effective_sources: Vec<String> = changes
            .iter()
            .map(|change| change.source_path.clone())
            .chain(
                archived_moves
                    .iter()
                    .map(|movement| movement.source_path.clone()),
            )
            .collect();
        let source_digests = plan
            .source_digests
            .iter()
            .filter(|(path, _)| effective_sources.contains(path))
            .cloned()
            .collect();
        (
            RepairPlan {
                changes,
                archived_moves,
                references: plan.references.clone(),
                blocked_reasons: Vec::new(),
                fingerprint: plan.fingerprint.clone(),
                source_digests,
            },
            withheld,
        )
    } else {
        (plan.clone(), 0)
    };
    let response_by_path = if gated {
        &visible_by_path
    } else {
        &tasks_by_path
    };
    let changes_by_source: HashMap<String, Value> = effective_plan
        .changes
        .iter()
        .map(|change| {
            (
                change.source_path.clone(),
                duplicate_change_json(&project, change, response_by_path),
            )
        })
        .collect();
    match handlers.apply_repair(&effective_plan) {
        Ok(outcome) => {
            state.request_watch();
            let visible_documents = state.hosted_visible_documents_in(&context, &project);
            let remaining =
                duplicate_groups_json(&project, response_by_path, gated, &visible_documents)
                    .unwrap_or(Value::Array(Vec::new()));
            let visible_ids: Vec<String> = response_by_path
                .values()
                .map(|task| task.id.clone())
                .collect();
            let references = if gated {
                let withheld_ids = duplicate_withheld_ids(&state, &context, &project);
                duplicate_references_json(
                    &effective_plan.references,
                    response_by_path,
                    &visible_ids,
                    &withheld_ids,
                )
            } else {
                effective_plan
                    .references
                    .iter()
                    .map(|reference| {
                        json!({
                            "path": reference.path,
                            "line": reference.line,
                            "text": reference.text,
                            "ids": reference.ids,
                        })
                    })
                    .collect::<Vec<_>>()
            };
            let mut body = json!({
                "repairedFiles": outcome.repaired.len(),
                "changes": outcome.repaired.iter().filter_map(|change| changes_by_source.get(&change.source_path).cloned()).collect::<Vec<_>>(),
                "references": references,
                "remainingGroups": remaining,
            });
            if gated {
                if let Value::Object(map) = &mut body {
                    map.insert("coverage".to_string(), hosted_batch_coverage(withheld));
                }
            }
            json_response(StatusCode::OK, body)
        }
        Err(error @ DoctorError::Changed { .. }) => {
            error_response(StatusCode::CONFLICT, &error.to_string())
        }
        Err(error) => error_response(StatusCode::BAD_REQUEST, &error.to_string()),
    }
}

/// Parses an age parameter with the prefix rule of the original server: a
/// leading integer is read and any trailing text is ignored.
fn parse_age_parameter(raw: &str) -> Option<i64> {
    let trimmed = raw.trim_start();
    let (sign, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (-1i64, rest),
        None => (1i64, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let prefix: String = digits
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    if prefix.is_empty() {
        return None;
    }
    if prefix.len() > 15 {
        return Some(sign * i64::MAX);
    }
    prefix.parse::<i64>().ok().map(|value| sign * value)
}

/// Previews the terminal tasks a cleanup of the given age would archive.
async fn get_cleanup_preview(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let pairs = query_pairs(raw_query.as_deref());
    let Some(age_param) = query_first(&pairs, "age").filter(|value| !value.is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "Missing age parameter");
    };
    let Some(age) = parse_age_parameter(&age_param).filter(|age| *age >= 0) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid age parameter");
    };
    let project = state.project.read().expect("project lock").clone();
    let age_days = u32::try_from(age).unwrap_or(u32::MAX);
    match hodei_boards_backlog::doctor::select_cleanup_candidates(&project, age_days) {
        Ok(tasks) => {
            // Gated preview (criterion 1): only read-authorized
            // candidates are counted or shown; withheld ones move
            // no count and leave no entry.
            let tasks = state.hosted_visible_tasks(&context, tasks);
            let preview: Vec<Value> = tasks
                .iter()
                .map(|task| {
                    let mut entry = json!({
                        "id": task.id,
                        "title": task.title,
                        "createdDate": task.created_date,
                    });
                    if let Some(updated) = &task.updated_date {
                        if let Value::Object(map) = &mut entry {
                            map.insert("updatedDate".to_string(), json!(updated));
                        }
                    }
                    entry
                })
                .collect();
            json_response(
                StatusCode::OK,
                json!({ "count": preview.len(), "tasks": preview }),
            )
        }
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to get cleanup preview",
        ),
    }
}

/// Archives exactly the tasks the cleanup preview showed the client.
///
/// The listed identities are rechecked against the current corpus by the
/// doctor use case, so a task that left the board or the terminal status is
/// skipped and a task that became eligible after the preview is never
/// archived by this call.
async fn execute_cleanup(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let task_ids: Option<Vec<String>> = payload
        .get("taskIds")
        .and_then(Value::as_array)
        .filter(|ids| !ids.is_empty())
        .map(|ids| {
            ids.iter()
                .map(|id| id.as_str().map(str::to_string))
                .collect::<Option<Vec<String>>>()
        })
        .flatten()
        .filter(|ids| ids.iter().all(|id| !id.trim().is_empty()));
    let Some(task_ids) = task_ids else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "taskIds must be a non-empty list of task IDs",
        );
    };
    let total_count = task_ids.len();
    let project = state.project.read().expect("project lock").clone();
    let handlers = DoctorHandlers::new(project.clone());
    // Partial batch semantics (criterion 3): in the gated profile
    // only write-authorized records reach the archive call; the
    // withheld remainder is reported as an anonymous count.
    let (effective_ids, withheld) = if state.hosted_is_gated() {
        let prefix = project
            .config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string());
        let mut corpus = task::load_tasks(&project).unwrap_or_default();
        corpus.extend(load_archived_tasks(&project).unwrap_or_default());
        state.hosted_partition_write(&context, &project, &corpus, &task_ids, &prefix)
    } else {
        (task_ids.clone(), 0)
    };
    let outcome = match handlers.archive_terminal_tasks(&effective_ids) {
        Ok(outcome) => outcome,
        Err(_) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to execute cleanup",
            );
        }
    };
    let mut lines: Vec<String> = outcome
        .skipped
        .iter()
        .map(|(id, reason)| format!("Skipped task {id}: {reason}"))
        .collect();
    lines.extend(
        outcome
            .failed
            .iter()
            .map(|(id, reason)| format!("Failed to archive task {id}: {reason}")),
    );
    lines.push(format!(
        "Successfully archived {} of {total_count} tasks.",
        outcome.archived.len()
    ));
    state.forget_last_modified(&outcome.archived);
    if outcome.archived.is_empty() {
        state.emit(EVENT_TASKS_UPDATED);
    } else {
        state.request_watch();
    }
    let mut body = json!({
        "success": true,
        "movedCount": outcome.archived.len(),
        "totalCount": total_count,
        "message": lines.join("\n"),
    });
    if state.hosted_is_gated() {
        if let Value::Object(map) = &mut body {
            map.insert("coverage".to_string(), hosted_batch_coverage(withheld));
        }
    }
    if !outcome.failed.is_empty() {
        if let Value::Object(map) = &mut body {
            map.insert(
                "failedTasks".to_string(),
                json!(outcome
                    .failed
                    .iter()
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>()),
            );
        }
    }
    json_response(StatusCode::OK, body)
}

/// Upgrades one request to the project WebSocket.
async fn websocket(
    ws: WebSocketUpgrade,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let overview =
        params.get("view").is_some_and(|value| value == "overview") && state.project_id.is_some();
    let hosted_context = context.map(|extension| extension.0);
    ws.on_upgrade(move |socket| handle_socket(socket, state, overview, hosted_context))
}

/// Wraps one broadcast message for a workspace overview socket, dropping
/// the loading states an overview socket never receives.
fn wrap_workspace_message(project_id: &str, message: &str) -> Option<String> {
    let event: Value = serde_json::from_str(message).unwrap_or_else(|_| json!(message));
    if event.get("type").and_then(Value::as_str) == Some("loading") {
        return None;
    }
    Some(json!({"projectId": project_id, "event": event}).to_string())
}

/// Serves the single-page app, or upgrades the root WebSocket.
///
/// The original client opens its socket at the project root when the server
/// runs a single project, and the oracle upgrades there; the route keeps the
/// shell for ordinary requests and upgrades only an explicit WebSocket ask.
async fn root_or_websocket(State(state): State<LocalApiState>, request: Request) -> Response {
    let asks_websocket = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    if asks_websocket {
        let hosted_context = request.extensions().get::<VerifiedContext>().cloned();
        let (mut parts, _body) = request.into_parts();
        return match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(upgrade) => upgrade
                .on_upgrade(move |socket| handle_socket(socket, state, false, hosted_context)),
            Err(rejection) => rejection.into_response(),
        };
    }
    spa_fallback().await
}

async fn handle_socket(
    mut socket: axum::extract::ws::WebSocket,
    state: LocalApiState,
    overview: bool,
    hosted_context: Option<VerifiedContext>,
) {
    // Hosted subscriptions bind to the effective bundle revision at
    // connect time and are revalidated before every delivery and on
    // a timer tick below; publication or revocation cuts the socket.
    let hosted_subscription = match (&state.hosted, &hosted_context) {
        (Some(gate), Some(ctx)) => Some(gate.subscribe(ctx)),
        _ => None,
    };
    let mut events = state.events.subscribe();
    state.connections.fetch_add(1, Ordering::SeqCst);
    if overview {
        let project_id = state.project_id.clone().unwrap_or_default();
        let loaded = json!({"projectId": project_id, "event": {"type": "loaded"}}).to_string();
        if socket
            .send(axum::extract::ws::Message::Text(loaded.into()))
            .await
            .is_err()
        {
            state.connections.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Ok(message) => {
                        if let (Some(gate), Some(ctx), Some(subscription)) = (
                            &state.hosted,
                            &hosted_context,
                            &hosted_subscription,
                        ) {
                            if !gate.subscription_allows(subscription, ctx) {
                                break;
                            }
                        }
                        let Some(text) = wrap_workspace_message(&project_id, &message) else {
                            continue;
                        };
                        if socket
                            .send(axum::extract::ws::Message::Text(text.into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                incoming = socket.recv() => match incoming {
                    Some(Ok(axum::extract::ws::Message::Text(_))) => {
                        if socket
                            .send(axum::extract::ws::Message::Text("pong".to_string().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(axum::extract::ws::Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                },
            }
        }
        state.connections.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    let loading = json!({ "type": "loading", "message": Value::Null }).to_string();
    let loaded = json!({ "type": "loaded" }).to_string();
    let initial = {
        let mut ws = state.ws_state.lock().expect("ws state lock");
        if ws.ready {
            0u8
        } else if !ws.loading_started {
            ws.loading_started = true;
            ws.ready = true;
            1u8
        } else {
            2u8
        }
    };
    let first_message = if initial == 0 {
        loaded.clone()
    } else {
        loading.clone()
    };
    if socket
        .send(axum::extract::ws::Message::Text(first_message.into()))
        .await
        .is_err()
    {
        state.connections.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    if initial == 1 {
        // The oracle publishes the loading state again when the services start
        // and then reports them loaded to every attached socket.
        state.emit(&loading);
        state.emit(&loaded);
    }
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(message) => {
                    if let (Some(gate), Some(ctx), Some(subscription)) = (
                        &state.hosted,
                        &hosted_context,
                        &hosted_subscription,
                    ) {
                        if !gate.subscription_allows(subscription, ctx) {
                            break;
                        }
                    }
                    if socket
                        .send(axum::extract::ws::Message::Text(message.into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                    if let (Some(gate), Some(ctx), Some(subscription)) = (
                        &state.hosted,
                        &hosted_context,
                        &hosted_subscription,
                    ) {
                        if !gate.subscription_allows(subscription, ctx) {
                            break;
                        }
                    }
                },
            incoming = socket.recv() => match incoming {
                Some(Ok(axum::extract::ws::Message::Text(_))) => {
                    if socket
                        .send(axum::extract::ws::Message::Text("pong".to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Some(Ok(axum::extract::ws::Message::Close(_))) | None => break,
                Some(Ok(_)) => {}
                Some(Err(_)) => break,
            },
        }
    }
    state.connections.fetch_sub(1, Ordering::SeqCst);
}

/// Watches the project records and emits the events of the oracle.
///
/// The returned handle is a shutdown handle (HDB-307): owners
/// call [`LocalApiState::request_watcher_stop`] and join it, so
/// the thread never outlives its server silently. Files are
/// signed by `(mtime, len)` first and only re-read and re-hashed
/// when that signature changed.
pub fn spawn_watcher(state: LocalApiState) -> std::thread::JoinHandle<()> {
    let signal = Arc::clone(&state.watcher_signal);
    let stop = Arc::clone(&state.watcher_stop);
    std::thread::spawn(move || {
        let mut previous = records_signature(&state, None);
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let (lock, condvar) = &*signal;
            if let Ok(mut pending) = lock.lock() {
                if !*pending {
                    match condvar.wait_timeout(pending, WATCH_INTERVAL) {
                        Ok((guard, _)) => pending = guard,
                        Err(poisoned) => pending = poisoned.into_inner().0,
                    }
                }
                *pending = false;
            }
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let current = records_signature(&state, Some(&previous));
            if current == previous {
                continue;
            }
            let event = if current.config != previous.config {
                EVENT_CONFIG_UPDATED
            } else if current.milestones != previous.milestones {
                EVENT_MILESTONES_UPDATED
            } else {
                EVENT_TASKS_UPDATED
            };
            previous = current;
            state.invalidate_read_flights();
            state.emit(event);
        }
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordsSignature {
    config: Vec<FileSignature>,
    milestones: Vec<FileSignature>,
    records: Vec<FileSignature>,
}

/// One file's watcher signature (HDB-307). Identity for change
/// detection is `(path, digest)`; `(mtime, len)` is the cheap
/// pre-hash signature: content is only re-read and re-hashed
/// when it differs from the previous poll. A same-size rewrite
/// inside the same mtime tick shares the signature and is seen
/// at the next real change — the declared watcher trade-off.
#[derive(Debug, Clone, Eq)]
struct FileSignature {
    path: String,
    digest: String,
    mtime: Option<std::time::SystemTime>,
    len: u64,
}

impl PartialEq for FileSignature {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.digest == other.digest
    }
}

fn records_signature(
    state: &LocalApiState,
    previous: Option<&RecordsSignature>,
) -> RecordsSignature {
    let project = match state.project.read() {
        Ok(project) => project,
        Err(_) => {
            return RecordsSignature {
                config: Vec::new(),
                milestones: Vec::new(),
                records: Vec::new(),
            }
        }
    };
    let previous_by_path: std::collections::HashMap<&str, &FileSignature> = previous
        .map(|previous| {
            previous
                .config
                .iter()
                .chain(&previous.milestones)
                .chain(&previous.records)
                .map(|entry| (entry.path.as_str(), entry))
                .collect()
        })
        .unwrap_or_default();
    let config = vec![file_signature(
        &project.config_path,
        previous_by_path
            .get(project.config_path.display().to_string().as_str())
            .copied(),
    )];
    let milestones = collect_signatures(
        &project.backlog_path.join("milestones"),
        &previous_by_path,
    );
    let mut records = Vec::new();
    for directory in ["tasks", "drafts", "docs", "decisions", "archive"] {
        records.extend(collect_signatures(
            &project.backlog_path.join(directory),
            &previous_by_path,
        ));
    }
    RecordsSignature {
        config,
        milestones,
        records,
    }
}

fn collect_signatures(
    directory: &Path,
    previous_by_path: &std::collections::HashMap<&str, &FileSignature>,
) -> Vec<FileSignature> {
    let mut signatures = Vec::new();
    let Ok(entries) = std::fs::read_dir(directory) else {
        return signatures;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            signatures.extend(collect_signatures(&path, previous_by_path));
            continue;
        }
        signatures.push(file_signature(
            &path,
            previous_by_path
                .get(path.display().to_string().as_str())
                .copied(),
        ));
    }
    signatures.sort_by(|left, right| left.path.cmp(&right.path));
    signatures
}

fn file_signature(path: &Path, previous: Option<&FileSignature>) -> FileSignature {
    let path_string = path.display().to_string();
    let metadata = std::fs::metadata(path).ok();
    let (mtime, len) = match &metadata {
        Some(metadata) => (metadata.modified().ok(), metadata.len()),
        None => (None, 0),
    };
    // HDB-307 AC4: unchanged (mtime, len) reuses the digest; the
    // file is only re-read and re-hashed when the signature moved.
    if let Some(previous) = previous {
        if previous.path == path_string && previous.mtime == mtime && previous.len == len {
            return previous.clone();
        }
    }
    let digest = std::fs::read(path)
        .map(|bytes| sha256_hex(&bytes))
        .unwrap_or_default();
    FileSignature {
        path: path_string,
        digest,
        mtime,
        len,
    }
}

fn parse_body(body: &Bytes) -> Result<Value, Response> {
    let text = std::str::from_utf8(body)
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, "Request body must be valid JSON."))?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text)
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, "Request body must be valid JSON."))
}

/// Parses a required JSON body; malformed JSON or an empty body is the
/// oracle's unhandled 500 text/plain response.
fn parse_json_or_internal_error(body: &Bytes) -> Result<Value, Response> {
    let text = std::str::from_utf8(body).map_err(|_| internal_server_error())?;
    if text.trim().is_empty() {
        return Err(internal_server_error());
    }
    serde_json::from_str(text).map_err(|_| internal_server_error())
}

fn internal_server_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
        "Internal Server Error",
    )
        .into_response()
}

/// Formats a JSON value with JavaScript String() semantics.
fn js_string_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string_value(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Formats `String(value ?? "")` like the oracle handlers do.
fn js_optional_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(other) => js_string_value(other),
    }
}

/// Evaluates JavaScript truthiness of a JSON value.
fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn acceptance_criteria_items_from_value(value: &Value) -> Vec<(String, bool)> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let text = js_optional_string(item.get("text"));
                    if text.is_empty() {
                        None
                    } else {
                        Some((text, js_truthy(item.get("checked"))))
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Parses a query number the way JavaScript Number.parseInt(_, 10) does.
fn js_parse_int_prefix(input: &str) -> Option<i64> {
    let trimmed = input.trim_start();
    let mut chars = trimmed.chars().peekable();
    let mut sign: i128 = 1;
    if let Some(&ch) = chars.peek() {
        if ch == '-' {
            sign = -1;
            chars.next();
        } else if ch == '+' {
            chars.next();
        }
    }
    let mut digits = String::new();
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            chars.next();
        } else {
            break;
        }
    }
    if digits.is_empty() {
        return None;
    }
    let value: i128 = digits.parse().ok()?;
    Some((value * sign).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
}

fn finite_number_array(value: &Value) -> Option<Vec<i64>> {
    let items = value.as_array()?;
    let mut numbers = Vec::with_capacity(items.len());
    for item in items {
        let number = item.as_f64()?;
        if !number.is_finite() {
            return None;
        }
        numbers.push(number as i64);
    }
    Some(numbers)
}

fn question_author(entry: Option<&Value>) -> Result<Option<String>, Response> {
    let Some(Value::Object(map)) = entry else {
        return Ok(None);
    };
    match map.get("author") {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(error_response(
            StatusCode::BAD_REQUEST,
            "The author must be text.",
        )),
    }
}

fn json_response(status: StatusCode, body: Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json;charset=utf-8")],
        body.to_string(),
    )
        .into_response()
}

fn error_response(status: StatusCode, message: &str) -> Response {
    json_response(status, json!({ "error": message }))
}

/// Rewrites the CLI lookup hint into the browser wording the oracle uses.
fn format_error_for_web(message: &str) -> String {
    const WEB_TASK_LOOKUP_HINT: &str =
        "Task lookups read only the local working copy; a task that exists only on another branch cannot be referenced yet.";
    message.replace(LOCAL_TASK_LOOKUP_HINT, WEB_TASK_LOOKUP_HINT)
}

/// Maps a core mutation failure onto the status of the oracle.
fn mutation_response(error: &MutationError) -> Response {
    let message = format_error_for_web(&error.to_string());
    match error {
        MutationError::NotFound { .. } | MutationError::InvalidId { .. } => {
            error_response(StatusCode::NOT_FOUND, &message)
        }
        MutationError::TaskChanged { .. } => json_response(
            StatusCode::CONFLICT,
            json!({ "error": message, "code": "TASK_CHANGED" }),
        ),
        MutationError::IntentConflict { .. } => json_response(
            StatusCode::CONFLICT,
            json!({ "error": message, "code": "CREATE_INTENT_CONFLICT" }),
        ),
        MutationError::IntentIncomplete { .. } => json_response(
            StatusCode::CONFLICT,
            json!({ "error": message, "code": "CREATE_INTENT_INCOMPLETE" }),
        ),
        MutationError::Ambiguous { .. } | MutationError::Lock(_) => {
            error_response(StatusCode::CONFLICT, &message)
        }
        MutationError::Validation(_) | MutationError::FrontmatterReference { .. } => {
            error_response(StatusCode::BAD_REQUEST, &message)
        }
        MutationError::Parse(_) | MutationError::Io { .. } => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
        }
    }
}

/// Maps a typed core failure onto the status of the oracle.
///
/// The classification is by error variant, never by message text: a wording
/// change in a contract message cannot silently change the HTTP status.
trait CoreErrorResponse {
    /// Builds the JSON error response with the oracle status of this failure.
    fn http_response(&self) -> Response;
}

impl CoreErrorResponse for LifecycleError {
    fn http_response(&self) -> Response {
        match self {
            Self::TaskNotFound { .. } | Self::DraftNotFound { .. } => {
                error_response(StatusCode::NOT_FOUND, &self.to_string())
            }
            Self::AmbiguousDraft { .. }
            | Self::Lock(_)
            | Self::ConfirmationRequired { .. } => {
                error_response(StatusCode::CONFLICT, &self.to_string())
            }
            Self::Mutation(inner) => mutation_response(inner),
            Self::ArchivedReadOnly { .. }
            | Self::NotArchived { .. }
            | Self::HasSubtasks { .. }
            | Self::FileExists { .. }
            | Self::Validation(_)
            | Self::DraftUnreadable { .. }
            | Self::DraftIdentity { .. } => {
                error_response(StatusCode::BAD_REQUEST, &self.to_string())
            }
            Self::Applied { .. } | Self::Io { .. } => {
                error_response(StatusCode::INTERNAL_SERVER_ERROR, &self.to_string())
            }
        }
    }
}

impl CoreErrorResponse for MilestoneError {
    fn http_response(&self) -> Response {
        let status = match self {
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::Io { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        error_response(status, &self.to_string())
    }
}

impl CoreErrorResponse for DocumentError {
    fn http_response(&self) -> Response {
        let status = match self {
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::Ambiguous { .. } | Self::Conflict { .. } | Self::Lock(_) => StatusCode::CONFLICT,
            Self::Archived { .. }
            | Self::NotArchived { .. }
            | Self::FileExists { .. }
            | Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::Io { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        error_response(status, &self.to_string())
    }
}

impl CoreErrorResponse for DecisionError {
    fn http_response(&self) -> Response {
        let status = match self {
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::Ambiguous { .. } | Self::Conflict { .. } | Self::Lock(_) => {
                StatusCode::CONFLICT
            }
            Self::Archived { .. }
            | Self::NotArchived { .. }
            | Self::FileExists { .. }
            | Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::Io { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        error_response(status, &self.to_string())
    }
}

/// Rendering switches of one task record.
#[derive(Clone, Copy)]
struct TaskJsonOptions {
    /// Include the last-modified timestamp (list and search reads).
    last_modified: bool,
    /// Source marker reported by the oracle, when the read carries one.
    source: Option<&'static str>,
}

impl TaskJsonOptions {
    fn mutation() -> Self {
        Self {
            last_modified: false,
            source: None,
        }
    }

    fn updated() -> Self {
        Self {
            last_modified: false,
            source: Some("local"),
        }
    }

    fn list() -> Self {
        Self {
            last_modified: true,
            source: Some("local"),
        }
    }

    fn detail(source: Option<&'static str>) -> Self {
        Self {
            last_modified: false,
            source,
        }
    }

    fn draft() -> Self {
        Self {
            last_modified: false,
            source: None,
        }
    }
}

fn task_json(task: &Task) -> Value {
    task_json_with(task, TaskJsonOptions::mutation())
}

fn task_json_with(task: &Task, options: TaskJsonOptions) -> Value {
    task_json_with_override(task, options, None)
}

fn task_json_with_override(
    task: &Task,
    options: TaskJsonOptions,
    last_modified_override: Option<&str>,
) -> Value {
    let mut map = Map::new();
    map.insert("revision".to_string(), json!(task_revision(task)));
    map.insert("id".to_string(), json!(task.id));
    map.insert("title".to_string(), json!(task.title));
    map.insert("status".to_string(), json!(task.status));
    map.insert("assignee".to_string(), json!(task.assignee));
    if let Some(value) = &task.reporter {
        map.insert("reporter".to_string(), json!(value));
    }
    map.insert("createdDate".to_string(), json!(task.created_date));
    if let Some(value) = &task.updated_date {
        map.insert("updatedDate".to_string(), json!(value));
    }
    if let Some(value) = &task.due_date {
        map.insert("dueDate".to_string(), json!(value));
    }
    map.insert("labels".to_string(), json!(task.labels));
    if let Some(value) = &task.milestone {
        map.insert("milestone".to_string(), json!(value));
    }
    map.insert("dependencies".to_string(), json!(task.dependencies));
    map.insert("references".to_string(), json!(task.references));
    map.insert("documentation".to_string(), json!(task.documentation));
    map.insert("modifiedFiles".to_string(), json!(task.modified_files));
    map.insert("rawContent".to_string(), json!(task.raw_content));
    map.insert(
        "acceptanceCriteriaItems".to_string(),
        Value::Array(
            task.acceptance_criteria_items
                .iter()
                .map(checklist_json)
                .collect(),
        ),
    );
    map.insert(
        "definitionOfDoneItems".to_string(),
        Value::Array(
            task.definition_of_done_items
                .iter()
                .map(checklist_json)
                .collect(),
        ),
    );
    map.insert("description".to_string(), json!(task.description));
    if let Some(value) = &task.implementation_plan {
        map.insert("implementationPlan".to_string(), json!(value));
    }
    if let Some(value) = &task.implementation_notes {
        map.insert("implementationNotes".to_string(), json!(value));
    }
    map.insert(
        "comments".to_string(),
        Value::Array(task.comments.iter().map(comment_json).collect()),
    );
    if !task.questions.is_empty() {
        map.insert(
            "questions".to_string(),
            Value::Array(task.questions.iter().map(question_json).collect()),
        );
    }
    if let Some(value) = &task.final_summary {
        map.insert("finalSummary".to_string(), json!(value));
    }
    if let Some(value) = &task.parent_task_id {
        map.insert("parentTaskId".to_string(), json!(value));
    }
    if !task.subtasks.is_empty() {
        map.insert("subtasks".to_string(), json!(task.subtasks));
    }
    if let Some(value) = &task.priority {
        map.insert("priority".to_string(), json!(normalize_priority(value)));
    }
    if let Some(value) = &task.task_type {
        map.insert("type".to_string(), json!(value));
    }
    if let Some(value) = &task.project {
        map.insert("project".to_string(), json!(value));
    }
    if let Some(value) = task.ordinal {
        map.insert("ordinal".to_string(), json!(value));
    }
    if let Some(value) = &task.on_status_change {
        map.insert("onStatusChange".to_string(), json!(value));
    }
    if let Some(value) = &task.file_path {
        map.insert("filePath".to_string(), json!(value.display().to_string()));
        if let Some(modified) = last_modified_override {
            map.insert("lastModified".to_string(), json!(modified));
        } else if options.last_modified {
            if let Some(modified) = file_modified_iso(Path::new(value)) {
                map.insert("lastModified".to_string(), json!(modified));
            }
        }
    }
    if let Some(source) = options.source {
        map.insert("source".to_string(), json!(source));
    }
    Value::Object(map)
}

/// Serializes one readiness verdict with the nested shape the
/// pinned client reads on the task detail.
fn readiness_value(readiness: &task::TaskReadiness) -> Value {
    json!({
        "isReady": readiness.is_ready,
        "isBlocked": readiness.is_blocked,
        "blockingDependencies": readiness.blocking_dependencies,
        "missingDependencies": readiness.missing_dependencies,
    })
}

/// Adds the readiness verdict to one serialized task value.
///
/// The pinned client's Ready filter requires a top-level `isReady`
/// key on list and search task values, so those reads attach the
/// same verdict the detail nests under `readiness`, computed over
/// the corpus the caller passes. Callers scrub the value afterwards
/// in the gated profile, exactly like the detail read.
/// Adds the claim dimension to one serialized task value (HDB-336),
/// under the same field names and null semantics as
/// `GET /api/tasks/{id}/eligibility`: `claimState` plus null-or-value
/// `claimHolderSubject`, `claimGeneration` and `leaseExpiresAtUnix`.
/// Additive only; consumers that ignore unknown keys are unaffected.
/// Shared by the list read (`routes_tasks`) and the search read,
/// whose task values feed the web board and list tiles.
fn attach_task_claim(value: &mut Value, summary: &task_read::TaskClaimSummary) {
    if let Value::Object(map) = value {
        map.insert(
            "claimState".to_string(),
            json!(summary.claim_state),
        );
        map.insert(
            "claimHolderSubject".to_string(),
            match &summary.holder_subject {
                Some(holder) => json!(holder),
                None => Value::Null,
            },
        );
        map.insert(
            "claimGeneration".to_string(),
            summary
                .generation
                .map_or(Value::Null, |generation| json!(generation)),
        );
        map.insert(
            "leaseExpiresAtUnix".to_string(),
            summary
                .lease_expires_at_unix
                .map_or(Value::Null, |lease| json!(lease)),
        );
    }
}

/// Adds one already-computed readiness verdict to a serialized
/// task value. The list read precomputes every verdict from the
/// single readiness index it built for the request (HDB-349), so
/// rendering never resolves dependencies per row.
fn attach_task_readiness_verdict(value: &mut Value, readiness: &task::TaskReadiness) {
    if let Value::Object(map) = value {
        map.insert("isReady".to_string(), json!(readiness.is_ready));
        map.insert("isBlocked".to_string(), json!(readiness.is_blocked));
        map.insert("readiness".to_string(), readiness_value(readiness));
    }
}

/// Adds the readiness verdict computed through a shared index
/// over the visible corpus (HDB-349): the search read builds its
/// index once for the whole response instead of scanning the
/// corpus per result.
fn attach_task_readiness_with_index(
    value: &mut Value,
    task: &Task,
    index: &task::ReadinessIndex<'_>,
    config: &hodei_boards_backlog::BacklogConfig,
) {
    let readiness = index.readiness(task, config);
    attach_task_readiness_verdict(value, &readiness);
}

/// Adds the derived relationships to a detail task read.
fn task_detail_json(
    task: &Task,
    corpus: &[Task],
    config: &hodei_boards_backlog::BacklogConfig,
    source: Option<&'static str>,
    include_last_modified: Option<&str>,
) -> Value {
    let options = TaskJsonOptions::detail(source);
    let mut body = task_json_with_override(task, options, include_last_modified);
    if let Value::Object(map) = &mut body {
        map.insert(
            "dependencyGraph".to_string(),
            hodei_boards_backlog::render::api_dependency_graph_json(task, corpus, config),
        );
        let readiness = task_readiness(task, corpus, config);
        map.insert("readiness".to_string(), readiness_value(&readiness));
    }
    body
}

fn task_revision(task: &Task) -> String {
    if let Some(path) = &task.file_path {
        if let Ok(bytes) = std::fs::read(path) {
            return sha256_hex(&bytes);
        }
    }
    sha256_hex(task.raw_content.as_bytes())
}

fn normalize_priority(value: &str) -> String {
    value
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn checklist_json(item: &task::ChecklistItem) -> Value {
    json!({
        "checked": item.checked,
        "text": item.text,
        "index": item.index,
    })
}

fn comment_json(comment: &hodei_boards_backlog::structured::TaskComment) -> Value {
    let mut map = Map::new();
    map.insert("index".to_string(), json!(comment.index));
    map.insert("body".to_string(), json!(comment.body));
    map.insert("createdDate".to_string(), json!(comment.created_date));
    if let Some(author) = &comment.author {
        map.insert("author".to_string(), json!(author));
    }
    Value::Object(map)
}

fn question_message_json(message: &hodei_boards_backlog::questions::TaskQuestionMessage) -> Value {
    let mut map = Map::new();
    map.insert("body".to_string(), json!(message.body));
    map.insert("createdDate".to_string(), json!(message.created_date));
    if let Some(author) = &message.author {
        map.insert("author".to_string(), json!(author));
    }
    Value::Object(map)
}

fn question_json(question: &hodei_boards_backlog::questions::TaskQuestion) -> Value {
    let mut map = Map::new();
    map.insert("index".to_string(), json!(question.index));
    map.insert("body".to_string(), json!(question.body));
    map.insert("createdDate".to_string(), json!(question.created_date));
    if let Some(author) = &question.author {
        map.insert("author".to_string(), json!(author));
    }
    if let Some(answer) = &question.answer {
        map.insert("answer".to_string(), question_message_json(answer));
    }
    if let Some(promotion) = &question.promotion_id {
        map.insert("promotionId".to_string(), json!(promotion));
    }
    if let Some(decision) = &question.decision_id {
        map.insert("decisionId".to_string(), json!(decision));
    }
    if let Some(pending) = &question.pending_decision_id {
        map.insert("pendingDecisionId".to_string(), json!(pending));
    }
    Value::Object(map)
}

fn file_modified_iso(path: &Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(format_iso_millis(duration.as_millis()))
}

fn format_iso_millis(total_ms: u128) -> String {
    let millis = (total_ms % 1000) as u32;
    let total_seconds = total_ms / 1000;
    let seconds = (total_seconds % 60) as u32;
    let minutes = ((total_seconds / 60) % 60) as u32;
    let hours = ((total_seconds / 3600) % 24) as u32;
    let days = (total_seconds / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z")
}

pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month, day)
}

/// Renders one milestone with the field names of the oracle.
fn milestone_json(milestone: &milestones::Milestone) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), json!(milestone.id));
    map.insert("title".to_string(), json!(milestone.title));
    if let Some(due) = &milestone.due_date {
        map.insert("dueDate".to_string(), json!(due));
    }
    map.insert("description".to_string(), json!(milestone.description));
    map.insert("rawContent".to_string(), json!(milestone.raw_content));
    Value::Object(map)
}

fn document_name(document: &Document) -> String {
    document
        .path
        .rsplit(['/', '\\'])
        .next()
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}.md", document.title))
}

/// Renders one managed document read with the field names of the oracle.
/// Revision fence of one document (HDB-322): the SHA-256 of the
/// stored file bytes, the same digest `expectedRevision` is checked
/// against on update. Served on reads and write responses so an
/// editor can fence its save and show the version it holds; a file
/// that cannot be read contributes no revision field.
fn document_revision(store: &DocumentStore, document: &Document) -> Option<String> {
    std::fs::read(store.file_path(document))
        .ok()
        .map(|bytes| sha256_hex(&bytes))
}

/// Inserts the served `revision` into a document JSON object.
fn with_document_revision(
    store: &DocumentStore,
    document: &Document,
    mut value: Value,
) -> Value {
    if let (Value::Object(fields), Some(revision)) =
        (&mut value, document_revision(store, document))
    {
        fields.insert("revision".to_string(), json!(revision));
    }
    value
}

fn managed_document_json(document: &Document) -> Value {
    let mut map = Map::new();
    map.insert("path".to_string(), json!(document.path));
    map.insert("id".to_string(), json!(document.id));
    map.insert("title".to_string(), json!(document.title));
    map.insert("type".to_string(), json!(document.doc_type));
    map.insert("createdDate".to_string(), json!(document.created_date));
    if let Some(updated) = &document.updated_date {
        map.insert("updatedDate".to_string(), json!(updated));
    }
    map.insert("rawContent".to_string(), json!(document.raw_content));
    if !document.tags.is_empty() {
        map.insert("tags".to_string(), json!(document.tags));
    }
    Value::Object(map)
}

/// Renders one ordinary Markdown file read with the field names of the oracle.
fn file_document_json(document: &Document) -> Value {
    json!({
        "kind": "file",
        "id": document.id,
        "path": document.path,
        "title": document.title,
        "rawContent": document.raw_content,
        "type": document.doc_type,
        "createdDate": document.created_date,
    })
}

fn document_read_json(document: &Document) -> Value {
    if document.kind == DocumentKind::File {
        file_document_json(document)
    } else {
        managed_document_json(document)
    }
}

/// Renders one document list row with the field names of the oracle.
fn document_list_json(document: &Document) -> Value {
    let mut map = Map::new();
    if document.kind == DocumentKind::File {
        map.insert("kind".to_string(), json!("file"));
    }
    map.insert("name".to_string(), json!(document_name(document)));
    map.insert("id".to_string(), json!(document.id));
    map.insert("title".to_string(), json!(document.title));
    map.insert("type".to_string(), json!(document.doc_type));
    map.insert("path".to_string(), json!(document.path));
    map.insert("createdDate".to_string(), json!(document.created_date));
    if let Some(updated) = &document.updated_date {
        map.insert("updatedDate".to_string(), json!(updated));
    }
    let last_modified = document
        .updated_date
        .clone()
        .unwrap_or_else(|| document.created_date.clone());
    map.insert("lastModified".to_string(), json!(last_modified));
    map.insert("tags".to_string(), json!(document.tags));
    Value::Object(map)
}

/// Revision fence of one decision (HDB-326): the SHA-256 of the
/// stored file bytes, the same digest `expectedRevision` is checked
/// against on update. Served on single reads and write responses so
/// an editor can fence its save and show the version it holds; a
/// file that cannot be read contributes no revision field.
fn decision_revision(
    store: &DecisionStore,
    decision: &hodei_boards_backlog::decisions::Decision,
) -> Option<String> {
    std::fs::read(store.file_path(decision))
        .ok()
        .map(|bytes| sha256_hex(&bytes))
}

/// Inserts the served `revision` into a decision JSON object.
fn with_decision_revision(
    store: &DecisionStore,
    decision: &hodei_boards_backlog::decisions::Decision,
    mut value: Value,
) -> Value {
    if let (Value::Object(fields), Some(revision)) =
        (&mut value, decision_revision(store, decision))
    {
        fields.insert("revision".to_string(), json!(revision));
    }
    value
}

/// Renders one decision list row with the field names of the oracle.
fn decision_list_json(decision: &hodei_boards_backlog::decisions::Decision) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), json!(decision.id));
    map.insert("title".to_string(), json!(decision.title));
    map.insert("status".to_string(), json!(decision.status));
    map.insert("date".to_string(), json!(decision.date));
    if let Some(updated) = &decision.updated_date {
        map.insert("updatedDate".to_string(), json!(updated));
    }
    if let Some(superseded) = &decision.superseded_by {
        map.insert("supersededBy".to_string(), json!(superseded));
    }
    map.insert("context".to_string(), json!(decision.context));
    map.insert("decision".to_string(), json!(decision.decision));
    map.insert("consequences".to_string(), json!(decision.consequences));
    if let Some(alternatives) = &decision.alternatives {
        map.insert("alternatives".to_string(), json!(alternatives));
    }
    Value::Object(map)
}

/// Renders one decision read with the field names of the oracle.
fn decision_full_json(decision: &hodei_boards_backlog::decisions::Decision) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), json!(decision.id));
    map.insert("title".to_string(), json!(decision.title));
    map.insert("date".to_string(), json!(decision.date));
    if let Some(updated) = &decision.updated_date {
        map.insert("updatedDate".to_string(), json!(updated));
    }
    if let Some(superseded) = &decision.superseded_by {
        map.insert("supersededBy".to_string(), json!(superseded));
    }
    if let Some(reason) = &decision.resolution_reason {
        map.insert("resolutionReason".to_string(), json!(reason));
    }
    map.insert("status".to_string(), json!(decision.status));
    map.insert("context".to_string(), json!(decision.context));
    map.insert("decision".to_string(), json!(decision.decision));
    map.insert("consequences".to_string(), json!(decision.consequences));
    if let Some(alternatives) = &decision.alternatives {
        map.insert("alternatives".to_string(), json!(alternatives));
    }
    map.insert("rawContent".to_string(), json!(decision.raw_content));
    map.insert("path".to_string(), json!(decision.path));
    Value::Object(map)
}

/// Renders the decision envelope returned by creation and answer promotion.
///
/// Unlike the stored read, the oracle envelope omits the file path and keeps
/// the optional origin fields only when the decision carries them.
fn decision_create_json(decision: &hodei_boards_backlog::decisions::Decision) -> Value {
    let mut map = Map::new();
    map.insert("id".to_string(), json!(decision.id));
    map.insert("title".to_string(), json!(decision.title));
    map.insert("date".to_string(), json!(decision.date));
    if let Some(updated) = &decision.updated_date {
        map.insert("updatedDate".to_string(), json!(updated));
    }
    if let Some(superseded) = &decision.superseded_by {
        map.insert("supersededBy".to_string(), json!(superseded));
    }
    if let Some(source) = &decision.source_question {
        map.insert(
            "sourceQuestion".to_string(),
            json!({ "taskId": source.task_id, "index": source.index }),
        );
    }
    if let Some(promotion) = &decision.promotion_id {
        map.insert("promotionId".to_string(), json!(promotion));
    }
    map.insert("status".to_string(), json!(decision.status));
    map.insert("context".to_string(), json!(decision.context));
    map.insert("decision".to_string(), json!(decision.decision));
    map.insert("consequences".to_string(), json!(decision.consequences));
    if let Some(alternatives) = &decision.alternatives {
        map.insert("alternatives".to_string(), json!(alternatives));
    }
    map.insert("rawContent".to_string(), json!(decision.raw_content));
    Value::Object(map)
}

/// Reorders a JSON object to the snapshot key order, keeping any extra
/// keys afterwards in their original order.
fn reorder_json_keys(value: Value, order: &[&str]) -> Value {
    let Value::Object(mut map) = value else {
        return value;
    };
    let mut out = Map::new();
    for key in order {
        if let Some(entry) = map.shift_remove(*key) {
            out.insert((*key).to_string(), entry);
        }
    }
    for (key, entry) in map {
        out.insert(key, entry);
    }
    Value::Object(out)
}

/// Renders one task for the static browser snapshot: the parser shape
/// without the server-only revision, file path, status hook and computed
/// subtask list, in the snapshot field order.
pub(crate) fn snapshot_task_json(task: &Task) -> Value {
    let value = task_json_with(task, TaskJsonOptions::mutation());
    let Value::Object(mut map) = value else {
        return value;
    };
    for key in [
        "revision",
        "filePath",
        "lastModified",
        "onStatusChange",
        "source",
        "subtasks",
    ] {
        map.shift_remove(key);
    }
    reorder_json_keys(
        Value::Object(map),
        &[
            "id",
            "title",
            "status",
            "assignee",
            "reporter",
            "createdDate",
            "updatedDate",
            "dueDate",
            "labels",
            "milestone",
            "dependencies",
            "references",
            "documentation",
            "modifiedFiles",
            "rawContent",
            "acceptanceCriteriaItems",
            "definitionOfDoneItems",
            "description",
            "implementationPlan",
            "implementationNotes",
            "comments",
            "questions",
            "finalSummary",
            "parentTaskId",
            "priority",
            "type",
            "project",
            "ordinal",
        ],
    )
}

/// Renders one document for the static browser snapshot. Ordinary
/// Markdown files keep the read shape order; managed documents follow
/// the snapshot record order.
pub(crate) fn snapshot_document_json(document: &Document) -> Value {
    if document.kind == DocumentKind::File {
        return document_read_json(document);
    }
    reorder_json_keys(
        document_read_json(document),
        &[
            "path",
            "id",
            "title",
            "type",
            "createdDate",
            "updatedDate",
            "rawContent",
            "tags",
            "kind",
        ],
    )
}

/// Renders one decision for the static browser snapshot.
pub(crate) fn snapshot_decision_json(
    decision: &hodei_boards_backlog::decisions::Decision,
) -> Value {
    reorder_json_keys(
        decision_full_json(decision),
        &[
            "id",
            "title",
            "date",
            "updatedDate",
            "supersededBy",
            "status",
            "context",
            "decision",
            "consequences",
            "alternatives",
            "rawContent",
            "path",
        ],
    )
}

/// Renders one milestone for the static browser snapshot.
pub(crate) fn snapshot_milestone_json(milestone: &milestones::Milestone) -> Value {
    milestone_json(milestone)
}

/// Renders the published subset of the project configuration carried by
/// the static snapshot, in the snapshot order. Decision statuses are
/// published only when decisions are part of the export.
pub(crate) fn snapshot_config_json(project: &ProjectContext, include_decisions: bool) -> Value {
    let config = &project.config;
    let mut map = Map::new();
    map.insert("projectName".to_string(), json!(config.project_name));
    map.insert("statuses".to_string(), json!(config.statuses));
    if include_decisions {
        if let Some(value) = &config.decision_statuses {
            map.insert("decisionStatuses".to_string(), json!(value));
        }
    }
    map.insert("labels".to_string(), json!(config.labels));
    if let Some(value) = &config.task_types {
        map.insert("types".to_string(), json!(value));
    }
    if let Some(value) = &config.priorities {
        map.insert("priorities".to_string(), json!(value));
    }
    if let Some(value) = &config.projects {
        map.insert("projects".to_string(), json!(value));
    }
    map.insert("dateFormat".to_string(), json!(config.date_format));
    if let Some(value) = &config.default_status {
        map.insert("defaultStatus".to_string(), json!(value));
    }
    if let Some(value) = &config.definition_of_done {
        map.insert("definitionOfDone".to_string(), json!(value));
    }
    if let Some(value) = config.hide_empty_columns {
        map.insert("hideEmptyColumns".to_string(), json!(value));
    }
    if let Some(value) = &config.max_column_width {
        map.insert("maxColumnWidth".to_string(), config_number(value));
    }
    if let Some(value) = &config.zero_padded_ids {
        map.insert("zeroPaddedIds".to_string(), config_number(value));
    }
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    map.insert("prefixes".to_string(), json!({ "task": prefix }));
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_mode_environment_document_fails_closed_without_podman() {
        // HDB-331 / R9-19: a missing runtime must read ready=false
        // with its stable reason, never as available support.
        let executor = crate::code_mode::PodmanExecutor::with_runtime(
            "/nonexistent-hdb331/podman",
            crate::code_mode::DEFAULT_IMAGE,
        );
        let document = code_mode_environment_document(&executor);
        assert_eq!(document["ready"], json!(false));
        assert_eq!(document["executor"], json!("podman"));
        assert_eq!(document["binaryPresent"], json!(false));
        let reasons = document["reasons"]
            .as_array()
            .expect("reasons stays an array");
        assert!(
            reasons
                .iter()
                .any(|reason| reason == crate::code_mode::environment_reasons::PODMAN_MISSING),
            "missing podman must be reported, not hidden: {reasons:?}"
        );
    }

    #[test]
    fn typed_core_errors_map_to_oracle_statuses() {
        // These messages carry none of the old keyword list: classification by
        // variant still lands on the oracle status.
        let bad_requests = [
            MilestoneError::Validation(
                "A milestone with this title or ID already exists".to_string(),
            )
            .http_response(),
            DocumentError::Archived {
                id: "doc-1".to_string(),
            }
            .http_response(),
            DecisionError::Archived {
                id: "decision-1".to_string(),
            }
            .http_response(),
            LifecycleError::ArchivedReadOnly {
                id: "task-1".to_string(),
            }
            .http_response(),
        ];
        for response in &bad_requests {
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            MilestoneError::NotFound("Milestone not found".to_string())
                .http_response()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            DocumentError::Ambiguous {
                id: "doc-1".to_string(),
                candidates: Vec::new(),
            }
            .http_response()
            .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            DocumentError::Conflict {
                id: "doc-1".to_string(),
                expected_revision: "aaa".to_string(),
                current_revision: "bbb".to_string(),
            }
            .http_response()
            .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            DecisionError::Io {
                path: "backlog/decisions".to_string(),
                message: "boom".to_string(),
            }
            .http_response()
            .status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            DecisionError::Conflict {
                id: "decision-1".to_string(),
                expected_revision: "aaa".to_string(),
                current_revision: "bbb".to_string(),
            }
            .http_response()
            .status(),
            StatusCode::CONFLICT
        );
    }

    fn metadata_state() -> LocalApiState {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default();
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-hdb134-meta-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        LocalApiState::uninitialized(
            root,
            "127.0.0.1",
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        )
    }

    fn meta_task(id: &str, file_path: Option<PathBuf>, archived: bool) -> Task {
        Task {
            id: id.to_string(),
            file_path,
            archived,
            ..Task::default()
        }
    }

    #[derive(Clone, Default)]
    struct LoadGate {
        state: Arc<(Mutex<GateFlags>, Condvar)>,
    }

    #[derive(Default)]
    struct GateFlags {
        entered: bool,
        released: bool,
    }

    impl LoadGate {
        fn wait_until_released(&self) {
            let mut flags = self.state.0.lock().expect("gate lock");
            flags.entered = true;
            self.state.1.notify_all();
            while !flags.released {
                flags = self.state.1.wait(flags).expect("gate condvar");
            }
        }

        fn wait_entered(&self) {
            let mut flags = self.state.0.lock().expect("gate lock");
            while !flags.entered {
                flags = self.state.1.wait(flags).expect("gate condvar");
            }
        }

        fn release(&self) {
            let mut flags = self.state.0.lock().expect("gate lock");
            flags.released = true;
            self.state.1.notify_all();
        }

        fn is_released(&self) -> bool {
            self.state.0.lock().expect("gate lock").released
        }
    }

    #[test]
    fn slow_metadata_load_does_not_hold_the_lock() {
        let state = metadata_state();
        let tasks = vec![meta_task("TASK-1", Some(PathBuf::from("task-1.md")), false)];
        let gate = LoadGate::default();
        let slow_gate = gate.clone();
        let slow_state = state.clone();
        let slow_tasks = tasks.clone();
        let handle = std::thread::spawn(move || {
            slow_state.ensure_store_metadata_with(&slow_tasks, move |_path: &Path| {
                slow_gate.wait_until_released();
                Some("2026-01-01T00:00:00.000Z".to_string())
            })
        });
        gate.wait_entered();

        // A forget needs the metadata lock. It must complete while the
        // slow load is still blocked in I/O, not only after it.
        let (tx, rx) = std::sync::mpsc::channel();
        let probe_state = state.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            probe_state.forget_last_modified(&["TASK-1".to_string()]);
            let _ = tx.send(started.elapsed());
        });
        let waited = rx.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| {
            panic!("metadata lock held during slow load: probe blocked over 2s")
        });
        assert!(
            !gate.is_released(),
            "probe must finish before the load is released"
        );
        assert!(
            waited < Duration::from_millis(500),
            "probe waited {waited:?} during slow load"
        );
        eprintln!("HDB-134 slow-load probe wait while load blocked: {waited:?}");

        gate.release();
        let snapshot = handle.join().expect("slow load thread");
        assert_eq!(
            snapshot.get("TASK-1").map(String::as_str),
            Some("2026-01-01T00:00:00.000Z")
        );
    }

    #[test]
    fn late_finishing_load_does_not_replace_newer_metadata() {
        let state = metadata_state();
        let tasks = vec![meta_task("TASK-1", Some(PathBuf::from("task-1.md")), false)];
        let gate = LoadGate::default();
        let slow_gate = gate.clone();
        let slow_state = state.clone();
        let slow_tasks = tasks.clone();
        let handle = std::thread::spawn(move || {
            slow_state.ensure_store_metadata_with(&slow_tasks, move |_path: &Path| {
                slow_gate.wait_until_released();
                Some("2026-01-01T00:00:00.000Z".to_string())
            })
        });
        gate.wait_entered();

        let newer = state.ensure_store_metadata_with(&tasks, |_path: &Path| {
            Some("2026-02-02T00:00:00.000Z".to_string())
        });
        assert_eq!(
            newer.get("TASK-1").map(String::as_str),
            Some("2026-02-02T00:00:00.000Z")
        );

        gate.release();
        let stale = handle.join().expect("stale load thread");
        assert_eq!(
            stale.get("TASK-1").map(String::as_str),
            Some("2026-02-02T00:00:00.000Z"),
            "a stale load must be discarded silently"
        );
        let after = state.ensure_store_metadata(&tasks);
        assert_eq!(
            after.get("TASK-1").map(String::as_str),
            Some("2026-02-02T00:00:00.000Z")
        );
        assert!(
            Arc::ptr_eq(&after, &newer),
            "the newer publication must survive untouched"
        );
    }

    fn set_mtime(path: &Path, stamp: SystemTime) {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open for mtime");
        file.set_modified(stamp).expect("set mtime");
    }

    #[test]
    fn first_read_search_and_refresh_preserve_their_rules() {
        static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default();
        let dir = std::env::temp_dir().join(format!(
            "hodei-boards-hdb134-files-{}-{stamp}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("fixture dir");
        let present = dir.join("task-1.md");
        let archived_file = dir.join("task-3.md");
        std::fs::write(&present, "one").expect("task file");
        std::fs::write(&archived_file, "three").expect("archived file");
        let first_stamp = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_mtime(&present, first_stamp);
        set_mtime(&archived_file, first_stamp);
        let iso_first = file_modified_iso(&present).expect("first stamp");
        let tasks = vec![
            meta_task("TASK-1", Some(present.clone()), false),
            meta_task("TASK-2", Some(dir.join("missing.md")), false),
            meta_task("TASK-3", Some(archived_file.clone()), true),
        ];

        // First service read carries the loaded metadata; the refresh clears it.
        let state = metadata_state();
        let first = state.service_read_metadata(&tasks);
        assert_eq!(
            first.len(),
            1,
            "missing and archived tasks carry no metadata: {first:?}"
        );
        assert_eq!(first.get("TASK-1"), Some(&iso_first));
        assert!(state.service_read_metadata(&tasks).is_empty());

        // A search that includes tasks primes on its first read and clears on refresh.
        let state = metadata_state();
        state.search_read_metadata(&tasks, true);
        assert_eq!(
            state.ensure_store_metadata(&tasks).get("TASK-1"),
            Some(&iso_first)
        );
        state.search_read_metadata(&tasks, true);
        assert!(state.ensure_store_metadata(&tasks).is_empty());

        // A search without tasks never clears.
        let state = metadata_state();
        state.search_read_metadata(&tasks, false);
        state.search_read_metadata(&tasks, false);
        assert_eq!(
            state.ensure_store_metadata(&tasks).get("TASK-1"),
            Some(&iso_first)
        );

        // The detail read includes metadata only from a cold store and always clears.
        let state = metadata_state();
        assert_eq!(
            state.detail_read_metadata(&tasks, "TASK-1"),
            Some(iso_first.clone())
        );
        assert_eq!(state.detail_read_metadata(&tasks, "TASK-1"), None);
        assert!(state.ensure_store_metadata(&tasks).is_empty());

        // A cold detail for a missing file includes nothing and still clears.
        let state = metadata_state();
        assert_eq!(state.detail_read_metadata(&tasks, "TASK-2"), None);
        assert!(state.ensure_store_metadata(&tasks).is_empty());

        // A mutation load warms the store, so the next detail drops metadata.
        let state = metadata_state();
        assert_eq!(
            state.mutation_metadata(&tasks, "TASK-1"),
            Some(iso_first.clone())
        );
        assert_eq!(state.detail_read_metadata(&tasks, "TASK-1"), None);

        // Changed file: a fresh load reads the new stamp; a warm store keeps its loaded one.
        let warm = metadata_state();
        assert_eq!(
            warm.ensure_store_metadata(&tasks).get("TASK-1"),
            Some(&iso_first)
        );
        let second_stamp = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        set_mtime(&present, second_stamp);
        let iso_second = file_modified_iso(&present).expect("second stamp");
        assert_ne!(iso_second, iso_first);
        assert_eq!(
            warm.ensure_store_metadata(&tasks).get("TASK-1"),
            Some(&iso_first),
            "the store loads once per lifetime"
        );
        let fresh = metadata_state();
        assert_eq!(
            fresh.ensure_store_metadata(&tasks).get("TASK-1"),
            Some(&iso_second)
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ready_snapshots_are_shared_without_copying_entries() {
        let state = metadata_state();
        let tasks: Vec<Task> = (0..400)
            .map(|index| {
                meta_task(
                    &format!("TASK-{index}"),
                    Some(PathBuf::from(format!("task-{index}.md"))),
                    false,
                )
            })
            .collect();
        let published =
            state.ensure_store_metadata_with(&tasks, |path: &Path| Some(format!("stamp-{path:?}")));
        assert_eq!(published.len(), 400);

        let mut durations = Vec::new();
        for _ in 0..200 {
            let started = std::time::Instant::now();
            let snapshot = state.ensure_store_metadata(&tasks);
            durations.push(started.elapsed());
            assert!(
                Arc::ptr_eq(&snapshot, &published),
                "ready snapshots must share the published map without copying entries"
            );
        }
        durations.sort();
        let index = ((durations.len() as f64 * 0.95).ceil() as usize).saturating_sub(1);
        let p95 = durations[index.min(durations.len() - 1)];
        eprintln!(
            "HDB-134 ready snapshot: entries=400 iterations={} copies_per_snapshot=0 p95={p95:?}",
            durations.len()
        );
        assert!(
            p95 < Duration::from_millis(50),
            "ready snapshot p95 {p95:?} over budget"
        );
    }
}
