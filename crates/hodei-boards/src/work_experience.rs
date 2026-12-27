//! Work-experience use cases shared by CLI, the local API and the
//! TUI (HDB-39 / UX-01).
//!
//! Every rule (scope, work roles, saved-query execution, deep-link
//! authorization, shell purge and focus navigation) lives in the
//! pure `hodei-boards-core::experience` module; this adapter only
//! collects already-authorized data through the same services the
//! agents consume — the context capsule builder (AG-02), the file
//! claim store and eligibility explanation (AG-01), the semantic
//! explanation (SEM-01) and the federation service (HST-04) — and
//! projects them into the experience DTOs. There is no second
//! rules engine per surface.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::extension::{
    apply_planning_patch, parse_extension, read_planning_fields, PlanningPatch, PlanningRead,
};
use hodei_boards_backlog::git_events::load_git_push_registry;
use hodei_boards_backlog::planning::{assign_planning, PlanningAssignError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::FileProposalStore;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_backlog::workspace::list_task_worktree_manifests;
use hodei_boards_core::{
    build_hierarchy_view, build_my_work, build_parallel_work, build_planning_view,
    execute_saved_query, open_parallel_detail, parse_parallel_stable_key,
    preview_bulk_iteration_change, project_work_item, BacklogSource, BoardsDeliveryView,
    ClaimRecord, ContextCapsule, DeepLink, DeepLinkError, ExperienceScope, GitDeliveryView,
    GitRefView, HierarchyView, PanelMeta, ParallelTaskView, ParallelWorkView, PlanningError,
    PlanningFields, PlanningView, ProjectLaneInput, ProjectLaneView, SavedQuery,
    TaskWorkContextView, WorkFilter, WorkItemView, WorkTaskInput, BOARDS_PENDING, BOARDS_UNKNOWN,
    EXPERIENCE_SCHEMA_VERSION, GIT_CONFIRMED, GIT_INTEGRATED, GIT_REJECTED, GIT_REQUESTED,
    GIT_UNKNOWN, PLANNING_SCHEMA_VERSION, PLANNING_STATE_ABSENT, PLANNING_STATE_KNOWN,
    PLANNING_STATE_UNKNOWN_VERSION, PLANNING_STATE_UNPARSEABLE,
};
use serde::Serialize;

use crate::federation::{FederationError, FederationService, IndexState};
use crate::hosted::{HostedAuthorizer, TrustedScope};
use crate::registry::RegistryService;
use crate::semantic_query::{SemanticBudgetRequest, SemanticExplanation};
use crate::task_context;

/// Typed failure of a work-experience request at the application seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkError {
    /// The task or query does not exist here, is withheld, or the
    /// deep link belongs to another scope (one uniform absence).
    NotFound,
    /// Caller input is malformed.
    Invalid(String),
    /// An authorized source could not be read (sanitized message).
    Io(String),
}

impl std::fmt::Display for WorkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("task not found"),
            Self::Invalid(message) => f.write_str(message),
            Self::Io(message) => write!(f, "work source unavailable: {message}"),
        }
    }
}

impl std::error::Error for WorkError {}

/// The local profile scope of an opened project.
#[must_use]
pub fn local_scope(project: &ProjectContext) -> ExperienceScope {
    ExperienceScope {
        account: task_context::LOCAL_ACCOUNT.to_string(),
        project_id: task_context::project_identifier(project),
        source_id: task_context::default_source_id(project),
    }
}

/// Adapts an already-authorized task corpus into core inputs.
///
/// Planning fields (UX-02) come from the portable extension read
/// from each task document; a block whose version is not
/// interpreted or that cannot be parsed declares its state and
/// contributes no fields, never an invented empty planning.
#[must_use]
pub fn work_inputs(tasks: &[Task], scope: &ExperienceScope) -> Vec<WorkTaskInput> {
    tasks
        .iter()
        .map(|task| {
            let bytes = task_context::task_file_bytes(task);
            let content = String::from_utf8_lossy(&bytes);
            let (team, work_type, iteration, planning_state) = match read_planning_fields(&content)
            {
                PlanningRead::Known(fields) => (
                    fields.team,
                    fields.work_type,
                    fields.iteration,
                    PLANNING_STATE_KNOWN.to_string(),
                ),
                PlanningRead::Absent => (None, None, None, PLANNING_STATE_ABSENT.to_string()),
                PlanningRead::UnknownVersion(_) => {
                    (None, None, None, PLANNING_STATE_UNKNOWN_VERSION.to_string())
                }
                PlanningRead::Unparseable => {
                    (None, None, None, PLANNING_STATE_UNPARSEABLE.to_string())
                }
            };
            WorkTaskInput {
                id: task.id.clone(),
                title: task.title.clone(),
                status: task.status.clone(),
                assignees: task.assignee.clone(),
                labels: task.labels.clone(),
                milestone: task.milestone.clone(),
                scope: scope.clone(),
                team,
                work_type,
                iteration,
                planning_state,
                parent_task_id: task.parent_task_id.clone(),
                dependencies: task.dependencies.clone(),
            }
        })
        .collect()
}

/// Reads the current local claim record of every corpus task.
/// Any store failure declares the claim dimension unknown for the
/// whole report instead of inventing held/free states.
#[must_use]
pub fn claims_map_local(
    project: &ProjectContext,
    tasks: &[Task],
) -> (BTreeMap<String, Option<ClaimRecord>>, bool) {
    let store = FileClaimStore::for_project(project);
    let mut claims = BTreeMap::new();
    for task in tasks {
        match store.current(&task.id) {
            Ok(record) => {
                claims.insert(task.id.clone(), record);
            }
            Err(_) => return (BTreeMap::new(), false),
        }
    }
    (claims, true)
}

fn stored_deep_link(task: &Task, scope: &ExperienceScope) -> DeepLink {
    let bytes = task_context::task_file_bytes(task);
    let content = String::from_utf8_lossy(&bytes);
    let identity = parse_extension(&content)
        .document
        .and_then(|document| document.identity)
        .filter(|identity| identity.validate().is_ok() && identity.task_id == task.id);
    match identity.and_then(|identity| DeepLink::from_identity(&identity)) {
        Some(link) => link,
        None => DeepLink {
            account: scope.account.clone(),
            source_id: scope.source_id.clone(),
            lane: None,
            task_id: task.id.clone(),
            incarnation: None,
        },
    }
}

/// One work item plus its stable deep link by task identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemOut {
    /// Shared work view with the three roles kept apart.
    #[serde(flatten)]
    pub item: WorkItemView,
    /// Stable deep link authorized again at open time.
    pub deep_link: String,
}

/// Adjoins the stable deep link of `task` to its shared work view.
#[must_use]
pub fn work_item_out(item: WorkItemView, task: &Task, scope: &ExperienceScope) -> WorkItemOut {
    WorkItemOut {
        deep_link: stored_deep_link(task, scope).format(),
        item,
    }
}

/// My Work report: the asking principal's assigned and
/// claim-held authorized tasks, with the claim dimension coverage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MyWorkReport {
    /// DTO schema version.
    pub schema_version: u32,
    /// Scope the report was assembled for.
    pub scope: ExperienceScope,
    /// Asking principal the roles are projected for.
    pub principal: String,
    /// `complete` when claims were read, `unknown` otherwise.
    pub claims_status: String,
    /// Items with assignee / claim-holder / agent-execution apart.
    pub items: Vec<WorkItemOut>,
}

fn claims_status_label(known: bool) -> String {
    if known {
        "complete".to_string()
    } else {
        "unknown".to_string()
    }
}

/// Builds My Work over an explicit authorized corpus and claim
/// map (the hosted gate passes its visibility-filtered corpus and
/// washed claim records here; the local profile passes its corpus).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn my_work_authorized(
    authorized: &[Task],
    claims: &BTreeMap<String, Option<ClaimRecord>>,
    claims_known: bool,
    scope: &ExperienceScope,
    principal: &str,
    filter: &WorkFilter,
    now_unix: i64,
) -> MyWorkReport {
    let inputs = work_inputs(authorized, scope);
    let items = build_my_work(&inputs, claims, claims_known, principal, filter, now_unix);
    let by_id: BTreeMap<&str, &Task> = authorized
        .iter()
        .map(|task| (task.id.as_str(), task))
        .collect();
    let items = items
        .into_iter()
        .filter_map(|item| {
            by_id
                .get(item.task_id.as_str())
                .map(|task| work_item_out(item, task, scope))
        })
        .collect();
    MyWorkReport {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        scope: scope.clone(),
        principal: principal.to_string(),
        claims_status: claims_status_label(claims_known),
        items,
    }
}

/// Builds My Work for the local profile over the active corpus.
pub fn my_work_local(
    project: &ProjectContext,
    actor: &str,
    filter: &WorkFilter,
) -> Result<MyWorkReport, WorkError> {
    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let (claims, known) = claims_map_local(project, &tasks);
    let scope = local_scope(project);
    Ok(my_work_authorized(
        &tasks,
        &claims,
        known,
        &scope,
        actor,
        filter,
        crate::task_claims::claim_now(),
    ))
}

/// Plain-text form of a My Work report.
#[must_use]
pub fn render_my_work_plain(report: &MyWorkReport) -> String {
    let mut out = format!(
        "My Work for {} (scope {}/{}/{}) claims: {}\n",
        report.principal,
        report.scope.account,
        report.scope.project_id.as_deref().unwrap_or("-"),
        report.scope.source_id,
        report.claims_status
    );
    if report.items.is_empty() {
        out.push_str("No work matches for this principal in this scope.\n");
        return out;
    }
    for entry in &report.items {
        let item = &entry.item;
        let mut roles = String::new();
        if item.is_assignee {
            roles.push_str("assignee ");
        }
        if item.claim_role.held_by_principal() {
            roles.push_str("claim-holder ");
        }
        out.push_str(&format!(
            "- {} [{}] {} claim:{}",
            item.task_id,
            roles.trim(),
            item.title,
            item.claim_role.state
        ));
        if let Some(holder) = &item.claim_role.holder_subject {
            out.push_str(&format!(" ({holder})"));
        }
        if let Some(agent) = &item.agent_execution {
            out.push_str(&format!(" agent-execution:{}", agent.reference));
        }
        out.push_str(&format!("\n  link: {}\n", entry.deep_link));
    }
    out
}

/// Persistence of saved queries at
/// `<backlog>/.work/saved-queries.json`. Writes are atomic
/// (temp file plus rename); each file holds the definitions of
/// one project, and executing one never writes tasks.
pub struct SavedQueryStore {
    backlog_path: PathBuf,
}

static SAVED_QUERY_COUNTER: AtomicU64 = AtomicU64::new(0);

impl SavedQueryStore {
    /// Builds the store for an explicit backlog path.
    #[must_use]
    pub fn new(backlog_path: impl Into<PathBuf>) -> Self {
        Self {
            backlog_path: backlog_path.into(),
        }
    }

    /// Builds the store of an opened project.
    #[must_use]
    pub fn for_project(project: &ProjectContext) -> Self {
        Self::new(project.backlog_path.clone())
    }

    fn work_dir(&self) -> PathBuf {
        self.backlog_path.join(".work")
    }

    fn store_path(&self) -> PathBuf {
        self.work_dir().join("saved-queries.json")
    }

    /// Loads every saved definition (empty when none was saved).
    pub fn load(&self) -> Result<Vec<SavedQuery>, WorkError> {
        match std::fs::read_to_string(self.store_path()) {
            Ok(content) => serde_json::from_str(&content)
                .map_err(|_| WorkError::Io("saved-query store unavailable".to_string())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(_) => Err(WorkError::Io("saved-query store unavailable".to_string())),
        }
    }

    fn persist(&self, queries: &[SavedQuery]) -> Result<(), WorkError> {
        let dir = self.work_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|_| WorkError::Io("saved-query store unavailable".to_string()))?;
        let counter = SAVED_QUERY_COUNTER.fetch_add(1, Ordering::SeqCst);
        let tmp = dir.join(format!(
            ".saved-queries.{}.{}-{counter}.tmp",
            std::process::id(),
            crate::task_claims::claim_now()
        ));
        let content = serde_json::to_string_pretty(queries)
            .map_err(|_| WorkError::Io("saved-query store unavailable".to_string()))?;
        std::fs::write(&tmp, content)
            .map_err(|_| WorkError::Io("saved-query store unavailable".to_string()))?;
        std::fs::rename(&tmp, self.store_path()).map_err(|_| {
            let _ = std::fs::remove_file(&tmp);
            WorkError::Io("saved-query store unavailable".to_string())
        })
    }

    /// Inserts or replaces one definition by identifier.
    pub fn save(&self, query: &SavedQuery) -> Result<(), WorkError> {
        let mut queries = self.load()?;
        if let Some(existing) = queries.iter_mut().find(|item| item.id == query.id) {
            *existing = query.clone();
        } else {
            queries.push(query.clone());
        }
        queries.sort_by(|left, right| left.id.cmp(&right.id));
        self.persist(&queries)
    }

    /// Deletes one definition; returns whether it existed.
    pub fn delete(&self, id: &str) -> Result<bool, WorkError> {
        let mut queries = self.load()?;
        let before = queries.len();
        queries.retain(|item| item.id != id);
        let existed = queries.len() != before;
        if existed {
            self.persist(&queries)?;
        }
        Ok(existed)
    }
}

/// Saves a query bound to the project's current scope.
pub fn save_query_local(
    project: &ProjectContext,
    id: &str,
    title: &str,
    owner: &str,
    filter: WorkFilter,
) -> Result<SavedQuery, WorkError> {
    let query = SavedQuery::new(id, title, owner, local_scope(project), filter)
        .ok_or_else(|| WorkError::Invalid("saved query id is malformed".to_string()))?;
    SavedQueryStore::for_project(project).save(&query)?;
    Ok(query)
}

/// Lists saved definitions of the project (visibility of a
/// definition grants no access to the data it returns).
pub fn list_saved_queries_local(project: &ProjectContext) -> Result<Vec<SavedQuery>, WorkError> {
    SavedQueryStore::for_project(project).load()
}

/// Result of executing one saved query for one principal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQueryExecution {
    /// The conserved definition executed.
    pub query: SavedQuery,
    /// Whether the query scope is the current project scope.
    pub scope_matches: bool,
    /// `complete` when claims were read, `unknown` otherwise.
    pub claims_status: String,
    /// Hits over the executor's authorized slice only.
    pub items: Vec<WorkItemOut>,
}

/// Executes a saved query over an explicit authorized corpus.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn execute_saved_query_authorized(
    query: &SavedQuery,
    authorized: &[Task],
    claims: &BTreeMap<String, Option<ClaimRecord>>,
    claims_known: bool,
    scope: &ExperienceScope,
    principal: &str,
    now_unix: i64,
) -> SavedQueryExecution {
    let scope_matches = query.scope == *scope;
    let items = if scope_matches {
        let inputs = work_inputs(authorized, scope);
        let projected =
            execute_saved_query(query, &inputs, claims, claims_known, principal, now_unix);
        let by_id: BTreeMap<&str, &Task> = authorized
            .iter()
            .map(|task| (task.id.as_str(), task))
            .collect();
        projected
            .into_iter()
            .filter_map(|item| {
                by_id
                    .get(item.task_id.as_str())
                    .map(|task| work_item_out(item, task, scope))
            })
            .collect()
    } else {
        Vec::new()
    };
    SavedQueryExecution {
        query: query.clone(),
        scope_matches,
        claims_status: claims_status_label(claims_known),
        items,
    }
}

/// Executes a saved query in the local profile. A query saved
/// against another scope conserves its definition but returns no
/// items here; a withheld task never appears.
pub fn execute_saved_query_local(
    project: &ProjectContext,
    id: &str,
    actor: &str,
) -> Result<SavedQueryExecution, WorkError> {
    let query = SavedQueryStore::for_project(project)
        .load()?
        .into_iter()
        .find(|item| item.id == id)
        .ok_or(WorkError::NotFound)?;
    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let (claims, known) = claims_map_local(project, &tasks);
    let scope = local_scope(project);
    Ok(execute_saved_query_authorized(
        &query,
        &tasks,
        &claims,
        known,
        &scope,
        actor,
        crate::task_claims::claim_now(),
    ))
}

/// A deep link opened successfully at authorization time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedLink {
    /// The parsed stable link by task identity.
    pub link: DeepLink,
    /// Current scope the link was authorized against.
    pub scope: ExperienceScope,
    /// The opened task with its roles for the principal.
    pub item: WorkItemOut,
}

/// Opens a deep link in the local profile: the link is authorized
/// against the current scope and corpus at this moment. A link
/// from another scope and a missing task answer the identical
/// `NotFound`, and no content is exposed before authorization.
///
/// A link carrying a `lane` discriminator is pinned to that lane:
/// it only opens here when this project's lane token matches.
/// Otherwise the answer is the same uniform `NotFound` — opening
/// the homonym project that happens to be at hand would be a
/// silent jump between destinations (HDB-95 re-review).
pub fn open_deep_link_local(
    project: &ProjectContext,
    link_text: &str,
    actor: &str,
) -> Result<OpenedLink, WorkError> {
    let link = DeepLink::parse(link_text)
        .map_err(|_| WorkError::Invalid("deep link is malformed".to_string()))?;
    if let Some(lane) = &link.lane {
        if *lane != lane_token_for_root(&project.root) {
            return Err(WorkError::NotFound);
        }
    }
    open_parsed_link_local(project, &link, actor)
}

/// Opens an already-parsed link inside one opened project: scope
/// authorization plus visibility, roles projected for `actor`.
/// Lane pinning is the caller's duty (checked before delegating
/// here); this helper never widens visibility.
fn open_parsed_link_local(
    project: &ProjectContext,
    link: &DeepLink,
    actor: &str,
) -> Result<OpenedLink, WorkError> {
    let tasks = task::load_all_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let scope = local_scope(project);
    let visible_ids: Vec<String> = tasks.iter().map(|task| task.id.clone()).collect();
    let task_id = link
        .authorize(&scope, &visible_ids)
        .map_err(|error| match error {
            DeepLinkError::NotFound => WorkError::NotFound,
            DeepLinkError::Invalid => WorkError::Invalid("deep link is malformed".to_string()),
        })?;
    let found = tasks
        .iter()
        .find(|task| task.id == task_id)
        .ok_or(WorkError::NotFound)?;
    let (claims, known) = claims_map_local(project, std::slice::from_ref(found));
    let claim = claims.get(&task_id).and_then(|record| record.as_ref());
    let input = work_inputs(std::slice::from_ref(found), &scope);
    let item = project_work_item(
        &input[0],
        claim,
        known,
        actor,
        crate::task_claims::claim_now(),
    );
    let mut out_item = work_item_out(item, found, &scope);
    if link.lane.is_some() {
        // The opened link is the lane-pinned one the caller handed
        // us; the stored lane-less form would lose the destination.
        out_item.deep_link = link.format();
    }
    Ok(OpenedLink {
        link: link.clone(),
        scope: scope.clone(),
        item: out_item,
    })
}

/// Opens a deep link over an explicit set of local project roots.
///
/// A lane-carrying link is pinned to its lane: the lane tokens
/// are composed over `roots` and the task opens only from the
/// project whose lane the link names. A lane outside `roots`
/// (or a task not visible
/// there) answers the uniform `NotFound` — never a silent open of
/// whichever homonym project is at hand. A legacy lane-less link
/// keeps its single-project behaviour per root, except that with
/// several roots an ambiguous homonym match refuses instead of
/// guessing. Visibility only: no My Work filter narrows the open.
pub fn open_deep_link_parallel_local(
    roots: &[PathBuf],
    link_text: &str,
    actor: &str,
) -> Result<OpenedLink, WorkError> {
    let link = DeepLink::parse(link_text)
        .map_err(|_| WorkError::Invalid("deep link is malformed".to_string()))?;
    if let Some(lane) = &link.lane {
        // Pin by lane token over the composed roots: only the
        // project whose lane the link names may open, and opening
        // keeps plain visibility semantics (no My Work narrowing).
        let tokens = unique_lane_tokens(roots);
        let Some((root, _)) = roots.iter().zip(&tokens).find(|(_, token)| *token == lane) else {
            return Err(WorkError::NotFound);
        };
        let project = open_exact_local_project(root)?;
        return open_parsed_link_local(&project, &link, actor);
    }
    let mut opened: Option<OpenedLink> = None;
    for root in roots {
        let project = open_exact_local_project(root)?;
        match open_deep_link_local(&project, link_text, actor) {
            Ok(one) => {
                if opened.is_some() {
                    // Several homonym roots match a lane-less link:
                    // refuse rather than silently pick a destination.
                    return Err(WorkError::NotFound);
                }
                opened = Some(one);
            }
            Err(WorkError::NotFound) => continue,
            Err(error) => return Err(error),
        }
    }
    opened.ok_or(WorkError::NotFound)
}

/// Context panel: the shared AG-02 capsule verbatim plus its
/// provenance metadata. No editorial summary is derived here.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPanel {
    /// Provenance, coverage and revision of the capsule source.
    pub meta: PanelMeta,
    /// The same versioned capsule DTO agents receive.
    pub capsule: ContextCapsule,
}

/// Eligibility panel: the shared SEM-01 eligibility section
/// verbatim (AG-01 composed) plus provenance metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EligibilityPanel {
    /// Provenance, coverage and revision of the source.
    pub meta: PanelMeta,
    /// Semantic eligibility section as computed by the service.
    pub section: crate::semantic_query::SemanticEligibility,
}

/// Evidence panel: the shared SEM-01 evidence section verbatim
/// (AG-03 composed) plus provenance metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidencePanel {
    /// Provenance, coverage and revision of the source.
    pub meta: PanelMeta,
    /// Semantic evidence section as computed by the service.
    pub section: crate::semantic_query::SemanticEvidence,
}

/// The three shell panels of one task, assembled from the same
/// services every other surface consumes.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperiencePanels {
    /// DTO schema version.
    pub schema_version: u32,
    /// Focus task identifier.
    pub task_id: String,
    /// Scope the panels were assembled for.
    pub scope: ExperienceScope,
    /// Context capsule panel.
    pub context: ContextPanel,
    /// Eligibility panel (freshness is its `freshness` dimension).
    pub eligibility: EligibilityPanel,
    /// Evidence panel.
    pub evidence: EvidencePanel,
}

fn section_meta(section: &crate::semantic_query::SemanticSection) -> PanelMeta {
    PanelMeta {
        source: section.source.clone(),
        status: section.status.clone(),
        revision: section.revision.clone(),
        coverage: section.coverage.clone(),
    }
}

/// Builds the panels from an already-authorized capsule and
/// semantic explanation; provenance and coverage come from the
/// services' own section declarations and capsule manifest.
#[must_use]
pub fn build_panels(
    scope: ExperienceScope,
    capsule: ContextCapsule,
    explanation: SemanticExplanation,
) -> ExperiencePanels {
    let context_meta = PanelMeta {
        source: "context-capsule".to_string(),
        status: "complete".to_string(),
        revision: Some(capsule.manifest.digest()),
        coverage: format!(
            "context capsule over {} source(s); omissions are declared inside the capsule",
            capsule.manifest.sources.len()
        ),
    };
    let task_id = explanation.task_id.clone();
    ExperiencePanels {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        task_id,
        scope,
        context: ContextPanel {
            meta: context_meta,
            capsule,
        },
        eligibility: EligibilityPanel {
            meta: section_meta(&explanation.eligibility.section),
            section: explanation.eligibility,
        },
        evidence: EvidencePanel {
            meta: section_meta(&explanation.evidence.section),
            section: explanation.evidence,
        },
    }
}

/// Builds the panels of one task in the local profile from the
/// shared capsule builder and semantic explanation. A task that
/// does not exist answers the uniform `NotFound`.
pub fn panels_local(
    project: &ProjectContext,
    task_id: &str,
    actor: Option<&str>,
) -> Result<ExperiencePanels, WorkError> {
    let request = task_context::ContextRequestParams::new(task_id, crate::task_claims::claim_now());
    let capsule = task_context::build_local(project, &request).map_err(|error| match error {
        task_context::TaskContextError::NotFound => WorkError::NotFound,
        task_context::TaskContextError::Io(message) => WorkError::Io(message),
        task_context::TaskContextError::Build(build_error) => {
            WorkError::Invalid(build_error.to_string())
        }
    })?;
    let all = task::load_all_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let task = task::resolve_task_for_view(project, &all, task_id)
        .map_err(|error| WorkError::Io(error.to_string()))?
        .ok_or(WorkError::NotFound)?;
    let explanation = crate::semantic_query::explain_task_semantic(
        project,
        &task,
        &all,
        actor,
        SemanticBudgetRequest {
            max_depth: None,
            max_nodes: None,
            max_time_ms: None,
            page_size: None,
            page_offset: None,
        },
    );
    Ok(build_panels(local_scope(project), capsule, explanation))
}

/// Synchronization state of one visible source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSyncState {
    /// Provider status label (`ok`, `complete`, ...).
    pub status: String,
    /// Last observed source revision, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Observation instant (Unix seconds), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_unix: Option<i64>,
    /// Plain coverage statement (never a server path).
    pub coverage: String,
}

/// One source as the asking principal may see and administer it.
/// Withheld sources never appear here; only their count does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceAdminView {
    /// Stable source identifier inside the account.
    pub source_id: String,
    /// Owning source HRN, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hrn: Option<String>,
    /// Scope owning the source.
    pub scope: ExperienceScope,
    /// Whether the principal may read the source.
    pub visible: bool,
    /// Whether the principal may administer (write) the source.
    pub manageable: bool,
    /// Whether the source accepts edits through Boards.
    pub editable: bool,
    /// Synchronization and freshness state.
    pub sync: SourceSyncState,
}

/// The single local source of an opened project.
#[must_use]
pub fn sources_local(project: &ProjectContext) -> Vec<SourceAdminView> {
    let scope = local_scope(project);
    vec![SourceAdminView {
        source_id: scope.source_id.clone(),
        source_hrn: None,
        scope,
        visible: true,
        manageable: true,
        editable: true,
        sync: SourceSyncState {
            status: "complete".to_string(),
            revision: Some(task_context::config_revision(project)),
            observed_at_unix: Some(crate::task_claims::claim_now()),
            coverage: "local source read from the project files at request time".to_string(),
        },
    }]
}

/// Lists the sources the verified principal may see and administer
/// in the hosted federation, with per-source sync state taken
/// from the federation query itself. Sources the principal cannot
/// read are redacted by the query (no id, no HRN) and surface
/// only as an anonymous withheld count.
pub fn visible_sources_hosted(
    federation: &FederationService,
    registry: &RegistryService,
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    now_unix: i64,
) -> Result<(Vec<SourceAdminView>, usize), FederationError> {
    let query = federation.query(context, None, now_unix)?;
    let sources = registry.list_sources(context)?;
    let by_id: BTreeMap<&str, &BacklogSource> = sources
        .iter()
        .map(|source| (source.source_id().as_str(), source))
        .collect();
    let mut views = Vec::new();
    let mut withheld_sources = 0usize;
    for provider in &query.providers {
        let Some(source_id) = &provider.source_id else {
            withheld_sources += 1;
            continue;
        };
        let Some(source) = by_id.get(source_id.as_str()) else {
            continue;
        };
        let project_hrn = registry.find_project_hrn_for_source(context, source.source_id())?;
        let trusted = TrustedScope::new(
            context.account().as_str(),
            project_hrn.clone(),
            source.hrn().clone(),
        )?;
        let manageable = authorizer.can_write_source(context, &trusted);
        let scope = ExperienceScope {
            account: context.account().as_str().to_string(),
            project_id: project_hrn.map(|hrn| hrn.resource_id().to_string()),
            source_id: source_id.clone(),
        };
        views.push(SourceAdminView {
            source_id: source_id.clone(),
            source_hrn: Some(source.hrn().canonical()),
            scope,
            visible: true,
            manageable,
            editable: source.is_editable() && manageable,
            sync: SourceSyncState {
                status: provider.status.as_str().to_string(),
                revision: provider
                    .revision
                    .as_ref()
                    .map(|revision| revision.value().to_string()),
                observed_at_unix: provider.freshness.map(|fresh| fresh.observed_at_unix()),
                coverage: format!(
                    "federation provider {}; withheld items: {}; index: {}",
                    provider.status.as_str(),
                    provider.withheld_items,
                    match provider.index_state {
                        IndexState::Rebuilt => "rebuilt",
                        IndexState::Cached => "cached",
                        IndexState::Unavailable => "unavailable",
                    }
                ),
            },
        });
    }
    views.sort_by(|left, right| left.source_id.cmp(&right.source_id));
    Ok((views, withheld_sources))
}

/// Shell snapshot of the local profile: clear tenant/project/
/// source, the principal's work count, saved definitions and the
/// visible sources with their sync state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellSnapshot {
    /// DTO schema version.
    pub schema_version: u32,
    /// Current scope.
    pub scope: ExperienceScope,
    /// Asking principal.
    pub principal: String,
    /// List state (`ready` or `empty`) for the shell header.
    pub ui_state: String,
    /// How many items My Work currently holds.
    pub my_work_count: usize,
    /// `complete` when claims were read, `unknown` otherwise.
    pub claims_status: String,
    /// Saved query definitions conserved in this scope.
    pub saved_queries: Vec<SavedQuery>,
    /// Visible/administered sources with sync state.
    pub sources: Vec<SourceAdminView>,
    /// Derived views cached by the long-lived shell (0 for the
    /// stateless CLI; the API reports its purged cache size here).
    pub cached_views: usize,
}

/// Builds the local shell snapshot for one principal.
pub fn shell_local(project: &ProjectContext, actor: &str) -> Result<ShellSnapshot, WorkError> {
    let report = my_work_local(project, actor, &WorkFilter::default())?;
    let saved_queries = list_saved_queries_local(project)?;
    let ui_state = if report.items.is_empty() {
        "empty"
    } else {
        "ready"
    }
    .to_string();
    Ok(ShellSnapshot {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        scope: report.scope.clone(),
        principal: actor.to_string(),
        ui_state,
        my_work_count: report.items.len(),
        claims_status: report.claims_status.clone(),
        saved_queries,
        sources: sources_local(project),
        cached_views: 0,
    })
}

// ---------------------------------------------------------------------------
// Planning (HDB-40 / UX-02): iteration and backlog views, native
// hierarchy, single assignment and bulk iteration change over the
// same authorized corpus and scope rules as My Work above.
// ---------------------------------------------------------------------------

fn planning_error(error: PlanningError) -> WorkError {
    match error {
        PlanningError::NotFound => WorkError::NotFound,
        PlanningError::Invalid(message) => WorkError::Invalid(message),
        PlanningError::Cycle { .. } => WorkError::Invalid(error.to_string()),
    }
}

fn configured_statuses(project: &ProjectContext) -> (Vec<String>, Option<String>) {
    (
        project.config.statuses.clone(),
        task::terminal_status(&project.config).map(str::to_string),
    )
}

/// Builds the iteration (`Some`) or backlog (`None`) planning
/// view of the local profile over the active authorized corpus.
pub fn planning_view_local(
    project: &ProjectContext,
    iteration: Option<&str>,
    filter: &WorkFilter,
) -> Result<PlanningView, WorkError> {
    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let scope = local_scope(project);
    let inputs = work_inputs(&tasks, &scope);
    let (statuses, terminal) = configured_statuses(project);
    build_planning_view(
        &inputs,
        &scope,
        &statuses,
        terminal.as_deref(),
        iteration,
        filter,
    )
    .map_err(planning_error)
}

/// Builds a planning view over an explicit authorized corpus
/// (hosted gate passes its visibility-filtered corpus and its
/// trusted scope; the local profile passes its corpus).
#[must_use]
pub fn planning_view_authorized(
    authorized: &[Task],
    scope: &ExperienceScope,
    configured_statuses: &[String],
    terminal_status: Option<&str>,
    iteration: Option<&str>,
    filter: &WorkFilter,
) -> Result<PlanningView, WorkError> {
    let inputs = work_inputs(authorized, scope);
    build_planning_view(
        &inputs,
        scope,
        configured_statuses,
        terminal_status,
        iteration,
        filter,
    )
    .map_err(planning_error)
}

/// Builds a hierarchy view over an explicit authorized corpus.
#[must_use]
pub fn hierarchy_authorized(
    authorized: &[Task],
    scope: &ExperienceScope,
    task_id: &str,
    terminal_status: Option<&str>,
) -> Result<HierarchyView, WorkError> {
    let inputs = work_inputs(authorized, scope);
    build_hierarchy_view(&inputs, scope, task_id, terminal_status).map_err(planning_error)
}

/// Builds the native hierarchy view of one task in the local
/// profile. Hierarchy and dependencies stay separate fields.
pub fn hierarchy_local(
    project: &ProjectContext,
    task_id: &str,
) -> Result<HierarchyView, WorkError> {
    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let scope = local_scope(project);
    let inputs = work_inputs(&tasks, &scope);
    let (_, terminal) = configured_statuses(project);
    build_hierarchy_view(&inputs, &scope, task_id, terminal.as_deref()).map_err(planning_error)
}

/// Report of one planning assignment: before/after fields and
/// whether any byte changed. No server path is exposed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssignPlanningReport {
    /// DTO schema version.
    pub schema_version: u32,
    /// Canonical task identifier.
    pub task_id: String,
    /// Planning fields before the assignment.
    pub before: PlanningFields,
    /// Planning fields after the assignment.
    pub after: PlanningFields,
    /// Whether the task file bytes changed.
    pub changed: bool,
}

/// Assigns planning fields to one task in the local profile.
/// Only the `hodei.planning` lines change; archived tasks and
/// refused patches leave the file untouched.
pub fn assign_planning_local(
    project: &ProjectContext,
    task_id: &str,
    patch: &PlanningPatch,
) -> Result<AssignPlanningReport, WorkError> {
    let assignment = assign_planning(project, task_id, patch).map_err(|error| match error {
        PlanningAssignError::NotFound(_) => WorkError::NotFound,
        PlanningAssignError::Patch(inner) => WorkError::Invalid(inner.to_string()),
        PlanningAssignError::Archived(message_id) => WorkError::Invalid(format!(
            "task {message_id} is archived and read-only; restore it to the board before assigning planning fields"
        )),
        PlanningAssignError::Ambiguous(id) => WorkError::Invalid(format!(
            "task identifier {id} is ambiguous; nothing was written"
        )),
        PlanningAssignError::Lock(message) => WorkError::Io(message),
        PlanningAssignError::Io { message, .. } => WorkError::Io(message),
    })?;
    Ok(AssignPlanningReport {
        schema_version: PLANNING_SCHEMA_VERSION,
        task_id: assignment.task_id,
        before: assignment.before,
        after: assignment.after,
        changed: assignment.changed,
    })
}

/// One per-task entry of a bulk iteration-change report. The
/// wrapped core entry keeps its preview action (`apply`,
/// `unchanged`, `conflict`); when applied, `action` becomes
/// `applied` (bytes changed), stays `unchanged`, or degrades to
/// `conflict` with the writer's reason — never silently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkEntryOut {
    /// Shared preview entry.
    #[serde(flatten)]
    pub entry: hodei_boards_core::BulkPreviewEntry,
}

/// Report of a bulk iteration change, preview-only or applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkIterationReport {
    /// DTO schema version.
    pub schema_version: u32,
    /// Scope the operation ran in.
    pub scope: ExperienceScope,
    /// Requested target iteration (trimmed).
    pub target_iteration: String,
    /// True when nothing was written (preview).
    pub preview_only: bool,
    /// Per-task outcomes sorted by task identifier.
    pub entries: Vec<BulkEntryOut>,
}

/// Previews or applies a bulk iteration change in the local
/// profile. Preview writes nothing. Apply writes only the
/// `apply` entries, one locked surgical write per task; a
/// writer failure degrades only that entry to `conflict`.
/// Re-running after a successful apply reports the moved tasks
/// as `unchanged` and writes no byte (idempotent).
pub fn bulk_iteration_local(
    project: &ProjectContext,
    requested_ids: &[String],
    target_iteration: &str,
    apply: bool,
) -> Result<BulkIterationReport, WorkError> {
    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let scope = local_scope(project);
    let inputs = work_inputs(&tasks, &scope);
    let (_, terminal) = configured_statuses(project);
    let preview = preview_bulk_iteration_change(
        &inputs,
        &scope,
        requested_ids,
        target_iteration,
        terminal.as_deref(),
    )
    .map_err(planning_error)?;

    // The preview must simulate the same surgical validation
    // the apply runs (see `apply_planning_patch` in the backlog
    // extension writer) over each task's current bytes: a task
    // the writer would refuse (flow-style planning, duplicated
    // or nested touched fields, tab-indented or duplicated
    // header shapes) previews as `conflict` with the writer's
    // own reason, never as `apply`. Outcomes the core preview
    // already decides well — completed, cyclic, unknown
    // version, not in scope — keep their entries byte-stable.
    let mut content_by_id: BTreeMap<String, String> = BTreeMap::new();
    let mut state_by_id: BTreeMap<String, String> = BTreeMap::new();
    for (task, input) in tasks.iter().zip(inputs.iter()) {
        content_by_id.insert(
            task.id.clone(),
            String::from_utf8_lossy(&task_context::task_file_bytes(task)).into_owned(),
        );
        state_by_id.insert(task.id.clone(), input.planning_state.clone());
    }

    let mut entries: Vec<BulkEntryOut> = Vec::with_capacity(preview.entries.len());
    for mut entry in preview.entries {
        let surgical_check = entry.action == "apply"
            || entry.action == "unchanged"
            || (entry.action == "conflict"
                && state_by_id
                    .get(&entry.task_id)
                    .is_some_and(|state| state == PLANNING_STATE_UNPARSEABLE));
        if surgical_check {
            if let Some(content) = content_by_id.get(&entry.task_id) {
                if let Err(error) =
                    apply_planning_patch(content, &PlanningPatch::iteration(&entry.to_iteration))
                {
                    entry.action = "conflict".to_string();
                    entry.reason = Some(error.to_string());
                }
            }
        }
        if apply && entry.action == "apply" {
            match assign_planning(
                project,
                &entry.task_id,
                &PlanningPatch::iteration(&entry.to_iteration),
            ) {
                Ok(assignment) => {
                    entry.action = if assignment.changed {
                        "applied".to_string()
                    } else {
                        "unchanged".to_string()
                    };
                }
                Err(error) => {
                    entry.action = "conflict".to_string();
                    entry.reason = Some(error.to_string());
                }
            }
        }
        entries.push(BulkEntryOut { entry });
    }
    Ok(BulkIterationReport {
        schema_version: PLANNING_SCHEMA_VERSION,
        scope: preview.scope,
        target_iteration: preview.target_iteration,
        preview_only: !apply,
        entries,
    })
}

// ---------------------------------------------------------------------------
// Parallel projects over My Work (HDB-95 / DIST-UX1): one lane per
// project root. Every lane is composed through the same local
// services as the single-project view (task corpus, file claims),
// plus the DIST-GIT3 push registry, the DIST-SYN5 proposal sidecar
// pending work and the DIST-WT1 task-worktree manifests. Git and
// Boards states are read independently and never derived from
// each other: published in Git says nothing about Boards pending.
// ---------------------------------------------------------------------------

/// Stable lane discriminator token derived from a project root.
///
/// In the local profile two homonym projects (same `project_name`)
/// share one scope, so the canonical root path is the only stable
/// discriminator; the token is its slug. Display names may collide,
/// lane tokens never do within one view (see
/// [`unique_lane_tokens`]).
#[must_use]
pub fn lane_token_for_root(root: &Path) -> String {
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let raw = canonical.to_string_lossy();
    let mut token = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            token.push(ch);
        } else {
            token.push('-');
        }
    }
    let token = token.trim_matches('-').to_string();
    if token.is_empty() {
        "lane".to_string()
    } else {
        token
    }
}

fn unique_lane_tokens(roots: &[PathBuf]) -> Vec<String> {
    let mut used: BTreeSet<String> = BTreeSet::new();
    roots
        .iter()
        .map(|root| {
            let base = lane_token_for_root(root);
            let mut candidate = base.clone();
            let mut suffix = 2u32;
            while !used.insert(candidate.clone()) {
                candidate = format!("{base}-{suffix}");
                suffix += 1;
            }
            candidate
        })
        .collect()
}

/// Clone-common Git directory of a checkout, when Git can resolve
/// it. `None` declares the Git surface unobserved, never a state.
fn git_common_dir(root: &Path) -> Option<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(PathBuf::from(text))
    }
}

/// Git delivery of one local project from its DIST-GIT3 push
/// registry. The headline is the least-resolved ref state
/// (rejected, then unknown, requested, confirmed, integrated):
/// a lane never reads as published while any recorded ref is
/// unresolved, and every ref keeps its own state alongside.
#[must_use]
pub fn git_delivery_local(project: &ProjectContext) -> GitDeliveryView {
    let Some(common) = git_common_dir(&project.root) else {
        return GitDeliveryView::not_recorded(
            "no Git repository observed for this project; nothing recorded as published",
        );
    };
    match load_git_push_registry(&common) {
        Ok(pushes) if pushes.is_empty() => GitDeliveryView::not_recorded(
            "no Git push recorded for this project; publication is not claimed",
        ),
        Ok(pushes) => {
            let mut refs: Vec<GitRefView> = Vec::new();
            for push in &pushes {
                for record in &push.refs {
                    refs.push(GitRefView {
                        remote_ref: record.remote_ref.clone(),
                        state: record.state.as_str().to_string(),
                        expected_commit: Some(record.expected_commit.clone()),
                    });
                }
            }
            refs.sort_by(|left, right| {
                left.remote_ref
                    .cmp(&right.remote_ref)
                    .then_with(|| left.state.cmp(&right.state))
            });
            refs.dedup();
            let headline = [
                GIT_REJECTED,
                GIT_UNKNOWN,
                GIT_REQUESTED,
                GIT_CONFIRMED,
                GIT_INTEGRATED,
            ]
            .into_iter()
            .find(|candidate| refs.iter().any(|record| record.state == *candidate))
            .unwrap_or(GIT_UNKNOWN)
            .to_string();
            GitDeliveryView {
                state: headline,
                detail: Some(format!(
                    "{} push attempt(s) and {} ref(s) recorded in the Git push registry",
                    pushes.len(),
                    refs.len()
                )),
                refs,
            }
        }
        Err(_) => GitDeliveryView {
            state: GIT_UNKNOWN.to_string(),
            refs: Vec::new(),
            detail: Some("Git push registry could not be read; publication is unknown".to_string()),
        },
    }
}

/// Boards delivery of one local project: preserved drafts and
/// prepared (receipt-less) operations in the proposal sidecar
/// that target this lane's visible tasks are pending in Boards.
/// Anything unreadable declares `unknown` instead of inventing a
/// synced state; a symlink in the sidecar fails closed the same
/// way the store itself refuses it.
#[must_use]
pub fn boards_delivery_local(
    project: &ProjectContext,
    visible_task_ids: &BTreeSet<String>,
) -> BoardsDeliveryView {
    let store = FileProposalStore::for_project(project);
    let root = store.proposals_dir_path();
    let mut pending = 0usize;
    let mut unreadable = false;
    for sub in ["drafts", "operations"] {
        let dir = root.join(sub);
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                        unreadable = true;
                        continue;
                    };
                    if metadata.file_type().is_symlink() || !metadata.is_file() {
                        unreadable = true;
                        continue;
                    }
                    if path.extension().is_none_or(|ext| ext != "json") {
                        continue;
                    }
                    let Ok(content) = std::fs::read_to_string(&path) else {
                        unreadable = true;
                        continue;
                    };
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
                        unreadable = true;
                        continue;
                    };
                    let Some(task_id) = value.get("taskId").and_then(serde_json::Value::as_str)
                    else {
                        continue;
                    };
                    if !visible_task_ids.contains(task_id) {
                        continue;
                    }
                    if sub == "operations"
                        && value.get("state").and_then(serde_json::Value::as_str)
                            != Some("prepared")
                    {
                        continue;
                    }
                    pending += 1;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => unreadable = true,
        }
    }
    if unreadable {
        BoardsDeliveryView {
            state: BOARDS_UNKNOWN.to_string(),
            pending_items: pending,
            detail: Some(
                "Boards pending work could not be fully read; the count shown is partial"
                    .to_string(),
            ),
        }
    } else if pending > 0 {
        BoardsDeliveryView {
            state: BOARDS_PENDING.to_string(),
            pending_items: pending,
            detail: Some(format!(
                "{pending} preserved draft(s) or prepared operation(s) wait in Boards"
            )),
        }
    } else {
        BoardsDeliveryView::synced(
            "no preserved draft or prepared operation pending in Boards for this project",
        )
    }
}

/// Session and worktree context per task from the DIST-WT1
/// manifests of the project's clone-common Git directory. The
/// latest manifest per task wins; its entries are joined into one
/// label (`branch @ worktree (status)` per repository).
#[must_use]
pub fn task_contexts_local(
    project: &ProjectContext,
    tasks: &[Task],
) -> BTreeMap<String, TaskWorkContextView> {
    let mut contexts = BTreeMap::new();
    let Some(common) = git_common_dir(&project.root) else {
        return contexts;
    };
    for task in tasks {
        let Ok(manifests) = list_task_worktree_manifests(&common, &task.id) else {
            continue;
        };
        let Some(manifest) = manifests.last() else {
            continue;
        };
        let worktree = manifest
            .entries
            .iter()
            .map(|entry| {
                format!(
                    "{} @ {} ({})",
                    entry.branch,
                    entry.worktree.display(),
                    entry.status.as_str()
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        contexts.insert(
            task.id.clone(),
            TaskWorkContextView {
                session: Some(manifest.session_id.clone()),
                worktree: Some(worktree),
            },
        );
    }
    contexts
}

/// Composes one authorized lane input for an opened local project.
pub fn parallel_lane_input_local(
    project: &ProjectContext,
    lane_id: String,
) -> Result<ProjectLaneInput, WorkError> {
    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let (claims, known) = claims_map_local(project, &tasks);
    let visible_ids: BTreeSet<String> = tasks.iter().map(|task| task.id.clone()).collect();
    Ok(ProjectLaneInput {
        lane_id,
        display_name: project.config.project_name.clone(),
        scope: local_scope(project),
        repository: Some(project.root.display().to_string()),
        git: git_delivery_local(project),
        boards: boards_delivery_local(project, &visible_ids),
        tasks: work_inputs(&tasks, &local_scope(project)),
        claims,
        claims_known: known,
        task_contexts: task_contexts_local(project, &tasks),
    })
}

/// Opens the project living exactly at `root`.
///
/// `ProjectContext::open` resolves the enclosing project, which
/// would silently turn a mistyped or missing lane root into its
/// ancestor project (a duplicated destination under a homonym
/// view). An exact lane root refuses anything else instead.
fn open_exact_local_project(root: &Path) -> Result<ProjectContext, WorkError> {
    let unavailable = || WorkError::Io(format!("project at {} unavailable", root.display()));
    let project = ProjectContext::open(root).map_err(|_| unavailable())?;
    let same = match (
        std::fs::canonicalize(&project.root),
        std::fs::canonicalize(root),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => project.root == root,
    };
    if same {
        Ok(project)
    } else {
        Err(unavailable())
    }
}

/// Builds the parallel My Work view over explicit local project
/// roots for `actor`. Each root is opened exactly; an unreadable
/// root fails the whole request with a typed error (no partial
/// view silently drops a destination the caller asked for).
pub fn parallel_work_local(
    roots: &[PathBuf],
    actor: &str,
    filter: &WorkFilter,
) -> Result<ParallelWorkView, WorkError> {
    let tokens = unique_lane_tokens(roots);
    let mut inputs = Vec::with_capacity(roots.len());
    for (root, token) in roots.iter().zip(tokens) {
        let project = open_exact_local_project(root)?;
        inputs.push(parallel_lane_input_local(&project, token)?);
    }
    Ok(build_parallel_work(
        &inputs,
        actor,
        filter,
        crate::task_claims::claim_now(),
    ))
}

/// Builds the parallel view over already-authorized lane inputs
/// (the hosted gate passes its visibility-filtered composition).
#[must_use]
pub fn parallel_work_authorized(
    inputs: &[ProjectLaneInput],
    principal: &str,
    filter: &WorkFilter,
    now_unix: i64,
) -> ParallelWorkView {
    build_parallel_work(inputs, principal, filter, now_unix)
}

/// Opens one task detail by parallel stable key, pinned to the
/// scope the key itself names: the local corpus is rebuilt per
/// root and the core pin decides, so a homonym destination never
/// substitutes the requested one.
pub fn open_parallel_detail_local(
    roots: &[PathBuf],
    actor: &str,
    filter: &WorkFilter,
    stable_key: &str,
) -> Result<ParallelTaskView, WorkError> {
    let (pinned_scope, _lane_id, _task_id) = parse_parallel_stable_key(stable_key)
        .ok_or_else(|| WorkError::Invalid("stable key is malformed".to_string()))?;
    let view = parallel_work_local(roots, actor, filter)?;
    open_parallel_detail(&view, stable_key, &pinned_scope)
        .cloned()
        .map_err(|error| match error {
            DeepLinkError::Invalid => WorkError::Invalid("stable key is malformed".to_string()),
            DeepLinkError::NotFound => WorkError::NotFound,
        })
}

/// Rebuilds exactly one lane (one project root) for a selective
/// refresh: the caller replaces only that lane in its view and
/// every other project keeps its already-rendered state.
///
/// `sibling_roots` carries the other lane roots of the caller's
/// view when known: homonym status is a whole-view property, so a
/// lane rebuilt alone would wrongly report `is_homonym: false`.
/// With siblings present the full view is composed and only the
/// requested lane is returned; without them the lane is rebuilt
/// alone and its flag is recomputed against `root` only.
pub fn refresh_parallel_lane_local(
    root: &Path,
    lane_id: &str,
    actor: &str,
    filter: &WorkFilter,
    sibling_roots: &[PathBuf],
) -> Result<ProjectLaneView, WorkError> {
    if sibling_roots.is_empty() {
        let project = open_exact_local_project(root)?;
        let input = parallel_lane_input_local(&project, lane_id.to_string())?;
        let view = build_parallel_work(&[input], actor, filter, crate::task_claims::claim_now());
        return view.lanes.into_iter().next().ok_or(WorkError::NotFound);
    }
    let view = parallel_work_local(sibling_roots, actor, filter)?;
    view.lanes
        .into_iter()
        .find(|lane| lane.lane_id == lane_id)
        .ok_or(WorkError::NotFound)
}

/// Plain-text form of the parallel view: one block per project
/// with its repository, Git and Boards states side by side, then
/// the principal's tasks with session and worktree labels. This
/// renderer is the CLI twin of the browser lanes.
#[must_use]
pub fn render_parallel_plain(view: &ParallelWorkView) -> String {
    let mut out = format!(
        "My Work in parallel for {} ({} project(s))\n",
        view.principal,
        view.lanes.len()
    );
    for lane in &view.lanes {
        out.push_str(&format!(
            "\nProject: {} [{}{}]\n",
            lane.display_name,
            lane.accessible_label,
            if lane.is_homonym {
                "; homonym name"
            } else {
                ""
            }
        ));
        if let Some(repository) = &lane.repository {
            out.push_str(&format!("  repository: {repository}\n"));
        }
        out.push_str(&format!(
            "  git: {}{}\n",
            lane.git.state,
            lane.git
                .detail
                .as_ref()
                .map(|detail| format!(" ({detail})"))
                .unwrap_or_default()
        ));
        for git_ref in &lane.git.refs {
            out.push_str(&format!(
                "    ref {}: {}{}\n",
                git_ref.remote_ref,
                git_ref.state,
                git_ref
                    .expected_commit
                    .as_ref()
                    .map(|commit| format!(" @{commit}"))
                    .unwrap_or_default()
            ));
        }
        out.push_str(&format!(
            "  boards: {}{}\n",
            lane.boards.state,
            lane.boards
                .detail
                .as_ref()
                .map(|detail| format!(" ({detail})"))
                .unwrap_or_default()
        ));
        if lane.tasks.is_empty() {
            out.push_str("  No work matches for this principal in this project.\n");
            continue;
        }
        for entry in &lane.tasks {
            let item = &entry.item;
            let mut roles = String::new();
            if item.is_assignee {
                roles.push_str("assignee ");
            }
            if item.claim_role.held_by_principal() {
                roles.push_str("claim-holder ");
            }
            out.push_str(&format!(
                "  - {} [{}] {} claim:{}",
                item.task_id,
                roles.trim(),
                item.title,
                item.claim_role.state
            ));
            if let Some(holder) = &item.claim_role.holder_subject {
                out.push_str(&format!(" ({holder})"));
            }
            if let Some(agent) = &item.agent_execution {
                out.push_str(&format!(" agent-execution:{}", agent.reference));
            }
            out.push_str(&format!("\n    key: {}\n", entry.stable_key));
            out.push_str(&format!("    label: {}\n", entry.accessible_label));
            if let Some(session) = &entry.session {
                out.push_str(&format!("    session: {session}\n"));
            }
            if let Some(worktree) = &entry.worktree {
                out.push_str(&format!("    worktree: {worktree}\n"));
            }
            out.push_str(&format!("    link: {}\n", entry.deep_link));
        }
    }
    out
}
