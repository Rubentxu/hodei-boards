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
//!
//! The implementation is split by reason to change into private
//! submodules (HDB-174): `queries` (My Work projection, saved
//! queries and deep-link opening over an authorized corpus),
//! `panels` (context/eligibility/evidence panels), `source_status`
//! (source administration, Git/Boards delivery and task worktree
//! contexts) and `presentation` (plain-text renderers). This
//! module keeps the public facade: the shared error, scope/input/
//! claim helpers, the shell snapshot, planning and parallel
//! coordination, and it re-exports the submodule items at their
//! original paths.

mod panels;
mod presentation;
mod queries;
mod source_status;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::extension::{
    apply_planning_patch, read_planning_fields, PlanningPatch, PlanningRead,
};
use hodei_boards_backlog::planning::{assign_planning, PlanningAssignError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    build_hierarchy_view, build_parallel_work, build_planning_view, open_parallel_detail,
    parse_parallel_stable_key, preview_bulk_iteration_change, ClaimRecord, DeepLinkError,
    ExperienceScope, HierarchyView, ParallelTaskView, ParallelWorkView, PlanningError,
    PlanningFields, PlanningView, ProjectLaneInput, ProjectLaneView, SavedQuery, WorkFilter,
    WorkTaskInput, EXPERIENCE_SCHEMA_VERSION, PLANNING_SCHEMA_VERSION, PLANNING_STATE_ABSENT,
    PLANNING_STATE_KNOWN, PLANNING_STATE_UNKNOWN_VERSION, PLANNING_STATE_UNPARSEABLE,
};
use serde::Serialize;

use crate::task_context;

pub use panels::{
    build_panels, panels_local, ContextPanel, EligibilityPanel, EvidencePanel, ExperiencePanels,
};
pub use presentation::{render_my_work_plain, render_parallel_plain};
pub use queries::{
    execute_saved_query_authorized, execute_saved_query_local, list_saved_queries_local,
    my_work_authorized, my_work_local, open_deep_link_local, open_deep_link_parallel_local,
    save_query_local, work_item_out, MyWorkReport, OpenedLink, SavedQueryExecution,
    SavedQueryStore, WorkItemOut,
};
pub use source_status::{
    boards_delivery_local, git_delivery_local, sources_local, task_contexts_local,
    visible_sources_hosted, SourceAdminView, SourceSyncState,
};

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
