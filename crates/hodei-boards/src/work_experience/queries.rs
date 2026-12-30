//! Saved queries, My Work projection and deep-link opening
//! (HDB-174): the state calculation over an authorized corpus.
//! Presentation lives in `super::presentation`; the shared scope,
//! input and claim helpers stay in the facade.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use hodei_boards_backlog::board_order::{self, BoardOrderError, ReorderOutcome};
use hodei_boards_backlog::extension::parse_extension;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::search::{search_tasks, TaskFilterOptions};
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    build_my_work, execute_saved_query, normalize_principal, project_work_item, ClaimRecord,
    DeepLink, DeepLinkError, ExperienceScope, SavedQuery, WorkFilter, WorkItemView,
    EXPERIENCE_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};

use super::{
    claims_map_local, lane_token_for_root, local_scope, open_exact_local_project,
    unique_lane_tokens, work_inputs, WorkError,
};
use crate::task_context;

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

    /// Inserts or replaces a definition scoped to `actor` so two
    /// actors can keep independent views with the same identifier.
    pub fn save_for_actor(&self, actor: &str, query: &SavedQuery) -> Result<(), WorkError> {
        let actor_key = normalize_principal(actor);
        if actor_key.is_empty() {
            return Err(WorkError::Invalid("actor is required".to_string()));
        }
        let mut stored = query.clone();
        stored.owner = actor_key.clone();
        let mut queries = self.load()?;
        if let Some(existing) = queries
            .iter_mut()
            .find(|item| normalize_principal(&item.owner) == actor_key && item.id == stored.id)
        {
            *existing = stored;
        } else {
            queries.push(stored);
        }
        queries.sort_by(|left, right| {
            normalize_principal(&left.owner)
                .cmp(&normalize_principal(&right.owner))
                .then_with(|| left.id.cmp(&right.id))
        });
        self.persist(&queries)
    }

    /// Loads only the definitions owned by `actor`.
    pub fn load_for_actor(&self, actor: &str) -> Result<Vec<SavedQuery>, WorkError> {
        let actor_key = normalize_principal(actor);
        if actor_key.is_empty() {
            return Err(WorkError::Invalid("actor is required".to_string()));
        }
        Ok(self
            .load()?
            .into_iter()
            .filter(|item| normalize_principal(&item.owner) == actor_key)
            .collect())
    }

    /// Finds one definition owned by `actor` by identifier.
    pub fn find_for_actor(&self, actor: &str, id: &str) -> Result<Option<SavedQuery>, WorkError> {
        Ok(self
            .load_for_actor(actor)?
            .into_iter()
            .find(|item| item.id == id))
    }

    /// Deletes one definition owned by `actor`; returns whether it existed.
    pub fn delete_for_actor(&self, actor: &str, id: &str) -> Result<bool, WorkError> {
        let actor_key = normalize_principal(actor);
        if actor_key.is_empty() {
            return Err(WorkError::Invalid("actor is required".to_string()));
        }
        let mut queries = self.load()?;
        let before = queries.len();
        queries
            .retain(|item| !(normalize_principal(&item.owner) == actor_key && item.id == id));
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

/// Saves a view bound to both the current project scope and `actor`.
/// Another actor saving the same `id` keeps a separate entry.
pub fn save_query_for_actor_local(
    project: &ProjectContext,
    id: &str,
    title: &str,
    actor: &str,
    filter: WorkFilter,
) -> Result<SavedQuery, WorkError> {
    let actor_key = normalize_principal(actor);
    if actor_key.is_empty() {
        return Err(WorkError::Invalid("actor is required".to_string()));
    }
    let query = SavedQuery::new(id, title, actor_key.clone(), local_scope(project), filter)
        .ok_or_else(|| WorkError::Invalid("saved query id is malformed".to_string()))?;
    SavedQueryStore::for_project(project).save_for_actor(&actor_key, &query)?;
    Ok(query)
}

/// Lists saved definitions owned by `actor` in this project.
pub fn list_saved_queries_for_actor_local(
    project: &ProjectContext,
    actor: &str,
) -> Result<Vec<SavedQuery>, WorkError> {
    SavedQueryStore::for_project(project).load_for_actor(actor)
}

/// Reopens a saved view owned by `actor` and executes it against
/// the current project's authorized slice. Missing views and views
/// owned by a different actor return the same `WorkError::NotFound`.
pub fn reopen_saved_query_for_actor_local(
    project: &ProjectContext,
    id: &str,
    actor: &str,
) -> Result<SavedQueryExecution, WorkError> {
    let query = SavedQueryStore::for_project(project)
        .find_for_actor(actor, id)?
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

// ---------------------------------------------------------------------------
// HDB-246: board sort guard, CLI search parity and explicit batch selection.
// ---------------------------------------------------------------------------

/// Sort mode governing a board or saved view. Any mode other than
/// `Manual` is automatic and rejects silent manual reordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BoardSortMode {
    /// Explicit manual ordering; drag-and-drop / reorder is allowed.
    #[default]
    Manual,
    /// Ascending task identifier order.
    IdAsc,
    /// Status lane order followed by ascending task identifier.
    StatusThenId,
    /// Priority order followed by ascending task identifier.
    PriorityThenId,
    /// Order produced by the shared CLI search engine.
    SearchRelevance,
}

impl BoardSortMode {
    /// Returns `true` when this mode computes order automatically.
    #[must_use]
    pub const fn is_automatic(self) -> bool {
        !matches!(self, Self::Manual)
    }

    /// Stable kebab-case name used in error messages and DTOs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::IdAsc => "id-asc",
            Self::StatusThenId => "status-then-id",
            Self::PriorityThenId => "priority-then-id",
            Self::SearchRelevance => "search-relevance",
        }
    }
}

/// Rejects manual reordering whenever an automatic sort mode is active.
pub fn guard_manual_reorder(mode: BoardSortMode) -> Result<(), WorkError> {
    if mode.is_automatic() {
        return Err(WorkError::Invalid(format!(
            "manual reorder rejected while automatic sort '{}' is active",
            mode.as_str()
        )));
    }
    Ok(())
}

/// Reorders a task only when `mode` is `BoardSortMode::Manual`.
/// When automatic sorting is active, returns `WorkError::Invalid`
/// before touching any task file on disk.
pub fn reorder_task_guarded_local(
    project: &ProjectContext,
    mode: BoardSortMode,
    task_id: &str,
    target_status: &str,
    ordered_task_ids: &[String],
    target_milestone: Option<Option<String>>,
) -> Result<ReorderOutcome, WorkError> {
    guard_manual_reorder(mode)?;
    board_order::reorder_task(
        project,
        task_id,
        target_status,
        ordered_task_ids,
        target_milestone,
    )
    .map_err(|error| match error {
        BoardOrderError::Validation(message) => WorkError::Invalid(message),
        BoardOrderError::Ambiguous { .. } => WorkError::Invalid(error.to_string()),
        BoardOrderError::Mutation(inner) => WorkError::Io(inner.to_string()),
    })
}

/// Parity comparison between the IDs and order of a saved view and
/// the IDs and order returned by CLI search over the same filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchParityReport {
    /// Task IDs produced by the view in display order.
    pub view_ids: Vec<String>,
    /// Task IDs produced by the shared CLI search engine in order.
    pub cli_ids: Vec<String>,
    /// True when both sides contain the exact same set of task IDs.
    pub matches_ids: bool,
    /// True when both sides contain the exact same IDs in the same order.
    pub matches_order: bool,
}

/// Compares a view's ordered task IDs against CLI search's ordered IDs.
#[must_use]
pub fn compare_with_cli_search(view_ids: &[String], cli_ids: &[String]) -> SearchParityReport {
    let view_set: BTreeSet<&str> = view_ids.iter().map(String::as_str).collect();
    let cli_set: BTreeSet<&str> = cli_ids.iter().map(String::as_str).collect();
    let matches_ids = view_set == cli_set;
    let matches_order = view_ids == cli_ids;
    SearchParityReport {
        view_ids: view_ids.to_vec(),
        cli_ids: cli_ids.to_vec(),
        matches_ids,
        matches_order,
    }
}

/// Executes the shared CLI search engine (`search_tasks`) for a
/// `WorkFilter` and returns the matching task IDs in CLI order.
pub fn cli_search_ids_for_filter_local(
    project: &ProjectContext,
    filter: &WorkFilter,
) -> Result<Vec<String>, WorkError> {
    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let mut options = TaskFilterOptions::default();
    if !filter.statuses.is_empty() {
        options.status = filter.statuses.clone();
    }
    if let Some(assignee) = &filter.assignee {
        options.assignee = vec![assignee.clone()];
    }
    if let Some(label) = &filter.label {
        options.labels = vec![label.clone()];
    }
    let query_text = filter.text.as_deref().unwrap_or("");
    let matched = search_tasks(&tasks, query_text, &options);
    let ids = matched
        .into_iter()
        .filter(|task| match &filter.milestone {
            Some(wanted) => task
                .milestone
                .as_deref()
                .is_some_and(|candidate| candidate.trim().eq_ignore_ascii_case(wanted.trim())),
            None => true,
        })
        .map(|task| task.id.clone())
        .collect();
    Ok(ids)
}

fn priority_rank(priority: Option<&str>) -> u8 {
    match priority
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("high") => 0,
        Some("medium") => 1,
        Some("low") => 2,
        _ => 3,
    }
}

/// Reopens an actor-owned saved view and sorts its items according to
/// `sort_mode`. When `sort_mode` is `SearchRelevance`, the item order
/// matches the shared CLI search engine exactly.
pub fn execute_saved_query_for_actor_with_sort_local(
    project: &ProjectContext,
    id: &str,
    actor: &str,
    sort_mode: BoardSortMode,
) -> Result<SavedQueryExecution, WorkError> {
    let mut execution = reopen_saved_query_for_actor_local(project, id, actor)?;
    if !execution.scope_matches || execution.items.len() <= 1 {
        return Ok(execution);
    }
    match sort_mode {
        BoardSortMode::Manual | BoardSortMode::IdAsc => {
            execution
                .items
                .sort_by(|left, right| left.item.task_id.cmp(&right.item.task_id));
        }
        BoardSortMode::StatusThenId => {
            execution.items.sort_by(|left, right| {
                left.item
                    .status
                    .to_ascii_lowercase()
                    .cmp(&right.item.status.to_ascii_lowercase())
                    .then_with(|| left.item.task_id.cmp(&right.item.task_id))
            });
        }
        BoardSortMode::PriorityThenId => {
            let tasks =
                task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
            let priorities: BTreeMap<String, Option<String>> = tasks
                .into_iter()
                .map(|task| (task.id, task.priority))
                .collect();
            execution.items.sort_by(|left, right| {
                let left_rank = priority_rank(
                    priorities
                        .get(&left.item.task_id)
                        .and_then(|value| value.as_deref()),
                );
                let right_rank = priority_rank(
                    priorities
                        .get(&right.item.task_id)
                        .and_then(|value| value.as_deref()),
                );
                left_rank
                    .cmp(&right_rank)
                    .then_with(|| left.item.task_id.cmp(&right.item.task_id))
            });
        }
        BoardSortMode::SearchRelevance => {
            let cli_ids = cli_search_ids_for_filter_local(project, &execution.query.filter)?;
            let positions: BTreeMap<&str, usize> = cli_ids
                .iter()
                .enumerate()
                .map(|(index, task_id)| (task_id.as_str(), index))
                .collect();
            execution.items.sort_by(|left, right| {
                let left_pos = positions
                    .get(left.item.task_id.as_str())
                    .copied()
                    .unwrap_or(usize::MAX);
                let right_pos = positions
                    .get(right.item.task_id.as_str())
                    .copied()
                    .unwrap_or(usize::MAX);
                left_pos
                    .cmp(&right_pos)
                    .then_with(|| left.item.task_id.cmp(&right.item.task_id))
            });
        }
    }
    Ok(execution)
}

/// Partition of a user's selection into currently visible and hidden IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionPartition {
    /// Selected task IDs present in the current visible slice.
    pub visible_selected: Vec<String>,
    /// Selected task IDs absent from the current visible slice.
    pub hidden_selected: Vec<String>,
}

fn dedup_preserve_order(ids: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in ids {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Splits `selected_ids` into visible and hidden groups relative to
/// `visible_ids`, deduplicating while keeping input order.
#[must_use]
pub fn partition_selection(selected_ids: &[String], visible_ids: &[String]) -> SelectionPartition {
    let visible_set: BTreeSet<&str> = visible_ids.iter().map(|id| id.trim()).collect();
    let mut visible_selected = Vec::new();
    let mut hidden_selected = Vec::new();
    for id in dedup_preserve_order(selected_ids) {
        if visible_set.contains(id.as_str()) {
            visible_selected.push(id);
        } else {
            hidden_selected.push(id);
        }
    }
    SelectionPartition {
        visible_selected,
        hidden_selected,
    }
}

/// Input contract for a confirmed batch operation over an explicit
/// visible selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSelectionRequest {
    /// All task IDs currently selected by the actor.
    pub selected_ids: Vec<String>,
    /// Task IDs currently visible in the active view.
    pub visible_ids: Vec<String>,
    /// Task IDs explicitly included in the confirmation dialog.
    pub confirmed_ids: Vec<String>,
}

/// Outcome of one targeted task inside a confirmed batch execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSelectionEntry {
    /// Targeted task identifier.
    pub task_id: String,
    /// `applied`, `unchanged` or `rejected`.
    pub status: String,
    /// Rejection reason when `status` is `rejected`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Report of a confirmed batch operation: records visible vs hidden
/// selection, never touches hidden or unconfirmed IDs, and keeps
/// rejected IDs plus reasons on partial failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSelectionReport {
    /// Selected IDs visible in the active view.
    pub visible_selected: Vec<String>,
    /// Selected IDs hidden from the active view (never touched).
    pub hidden_selected: Vec<String>,
    /// Visible selected IDs omitted from confirmation (never touched).
    pub unconfirmed_visible: Vec<String>,
    /// Visible, selected and confirmed IDs actually targeted.
    pub targeted_ids: Vec<String>,
    /// Per-task execution outcomes for `targeted_ids`.
    pub entries: Vec<BatchSelectionEntry>,
    /// Failed IDs kept selected after a partial or total rejection.
    pub retained_selection: Vec<String>,
}

/// Runs `apply_one` strictly over `selected_ids ∩ visible_ids ∩ confirmed_ids`.
/// Hidden tasks and unconfirmed visible tasks are never passed to
/// `apply_one`. Any rejected task keeps its ID in `retained_selection`
/// alongside its failure reason in `entries`.
pub fn apply_confirmed_batch_local<F>(
    project: &ProjectContext,
    request: &BatchSelectionRequest,
    mut apply_one: F,
) -> BatchSelectionReport
where
    F: FnMut(&ProjectContext, &str) -> Result<bool, WorkError>,
{
    let partition = partition_selection(&request.selected_ids, &request.visible_ids);
    let confirmed_set: BTreeSet<String> = dedup_preserve_order(&request.confirmed_ids)
        .into_iter()
        .collect();
    let mut unconfirmed_visible = Vec::new();
    let mut targeted_ids = Vec::new();
    for id in &partition.visible_selected {
        if confirmed_set.contains(id) {
            targeted_ids.push(id.clone());
        } else {
            unconfirmed_visible.push(id.clone());
        }
    }

    let mut entries = Vec::with_capacity(targeted_ids.len());
    let mut retained_selection = Vec::new();
    for task_id in &targeted_ids {
        match apply_one(project, task_id) {
            Ok(true) => entries.push(BatchSelectionEntry {
                task_id: task_id.clone(),
                status: "applied".to_string(),
                reason: None,
            }),
            Ok(false) => entries.push(BatchSelectionEntry {
                task_id: task_id.clone(),
                status: "unchanged".to_string(),
                reason: None,
            }),
            Err(error) => {
                retained_selection.push(task_id.clone());
                entries.push(BatchSelectionEntry {
                    task_id: task_id.clone(),
                    status: "rejected".to_string(),
                    reason: Some(error.to_string()),
                });
            }
        }
    }

    BatchSelectionReport {
        visible_selected: partition.visible_selected,
        hidden_selected: partition.hidden_selected,
        unconfirmed_visible,
        targeted_ids,
        entries,
        retained_selection,
    }
}

/// One breakdown row of the statistics summary (HDB-325 / R9-24):
/// the count is computed in Rust over the authorized corpus and
/// `share_percent` is the same single division the bars draw, so
/// an empty corpus yields `0.0`, never NaN or infinity.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatisticsBucketOut {
    /// Stable bucket key (configured label, assignee name, or the
    /// `unassigned` / `no-priority` sentinels).
    pub key: String,
    /// Display label served with the bucket.
    pub label: String,
    /// Tasks in the bucket over the authorized corpus.
    pub count: usize,
    /// `count * 100 / total` in Rust; `0.0` when `total` is zero.
    pub share_percent: f64,
}

/// One task requiring attention (HDB-325): an unfinished task with
/// served reasons, computed in Rust from its unfinished or missing
/// dependencies, an active reservation held by another principal,
/// or an unanswered question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatisticsAttentionOut {
    /// Task identifier as stored.
    pub task_id: String,
    /// Task title as stored.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// Dependency identifiers that block this task (unfinished or
    /// absent from the authorized corpus), in stored order.
    pub blockers: Vec<String>,
    /// Human reasons served in Rust, in contract order.
    pub reasons: Vec<String>,
}

/// Statistics summary for the Studio page (HDB-325 / R9-24): totals,
/// per-status / per-priority / per-assignee bars and the attention
/// list, all computed in Rust over one authorized corpus slice.
/// `total` is `null` only when coverage is unknown (scope
/// mismatch): unknown coverage is declared, never served as zero.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatisticsSummary {
    /// DTO schema version.
    pub schema_version: u32,
    /// Scope the summary was assembled for.
    pub scope: ExperienceScope,
    /// Asking principal the attention reasons are projected for.
    pub principal: String,
    /// `complete`, `partial` or `unknown` coverage.
    pub coverage_status: String,
    /// True whenever coverage is not complete.
    pub partial: bool,
    /// Total tasks in the corpus slice; `null` when unknown.
    pub total: Option<usize>,
    /// Breakdown by configured status (extras appended).
    pub statuses: Vec<StatisticsBucketOut>,
    /// Breakdown by configured priority (extras, then no-priority).
    pub priorities: Vec<StatisticsBucketOut>,
    /// Workload by assignee (count descending, first-seen on ties).
    pub assignees: Vec<StatisticsBucketOut>,
    /// Unfinished tasks requiring attention, in corpus order.
    pub attention: Vec<StatisticsAttentionOut>,
}

/// One explained-collection item (HDB-325): a concrete task that
/// composes an indicator, with the served reason for its
/// belonging according to the active origin filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatisticsCollectionItem {
    /// Task identifier as stored.
    pub task_id: String,
    /// Task title as stored.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// Task priority as written, when any.
    pub priority: Option<String>,
    /// Assignees as stored.
    pub assignees: Vec<String>,
    /// Why this task belongs to the collection, served in Rust.
    pub reason: String,
}

/// Explained collection behind one indicator (HDB-325 / R9-24).
/// `total` equals `items.len()` by construction; when coverage is
/// unknown `total` is `null` and `items` is empty (never a false
/// zero collection).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatisticsCollection {
    /// DTO schema version.
    pub schema_version: u32,
    /// Scope the collection was assembled for.
    pub scope: ExperienceScope,
    /// Asking principal the reasons are projected for.
    pub principal: String,
    /// `complete`, `partial` or `unknown` coverage.
    pub coverage_status: String,
    /// True whenever coverage is not complete.
    pub partial: bool,
    /// Origin filter description served for the header chips.
    pub origin: String,
    /// Number of items; `null` when coverage is unknown.
    pub total: Option<usize>,
    /// The concrete tasks composing the indicator.
    pub items: Vec<StatisticsCollectionItem>,
}

/// Origin filter selecting one explained collection (HDB-325).
/// Present fields compose conjunctively; `task` names the dependent
/// task whose blockers (plus itself) form the collection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatisticsOrigin {
    /// Required status (case-insensitive), when any.
    pub status: Option<String>,
    /// Required assignee (normalized comparison), when any.
    pub assignee: Option<String>,
    /// Required priority (case-insensitive), when any.
    pub priority: Option<String>,
    /// Only tasks requiring attention, when true.
    pub attention: bool,
    /// Dependent task for the blockers collection, when any.
    pub task: Option<String>,
}

fn statistics_share(count: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        count as f64 * 100.0 / total as f64
    }
}

/// The statistics corpus slice: the authorized tasks without
/// drafts, in stable task-id order. Drafts are working copies,
/// not board work, mirroring the board counts.
fn statistics_corpus(authorized: &[Task]) -> Vec<&Task> {
    let mut corpus: Vec<&Task> = authorized
        .iter()
        .filter(|task| !task.status.trim().eq_ignore_ascii_case("draft"))
        .collect();
    corpus.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    corpus
}

fn statistics_is_terminal(task: &Task, terminal: Option<&str>) -> bool {
    terminal.is_some_and(|terminal| task.status.trim().eq_ignore_ascii_case(terminal.trim()))
}

/// Served attention reasons for one task over the corpus (HDB-325):
/// unfinished or missing dependencies first in stored order, then
/// an active reservation held by another principal, then an
/// unanswered question. Returns `(blockers, reasons)`; both empty
/// means the task requires no attention.
fn statistics_attention_reasons(
    task: &Task,
    corpus: &[&Task],
    claims: &BTreeMap<String, Option<ClaimRecord>>,
    claims_known: bool,
    principal: &str,
    terminal: Option<&str>,
    now_unix: i64,
) -> (Vec<String>, Vec<String>) {
    let mut blockers = Vec::new();
    let mut reasons = Vec::new();
    for dependency in &task.dependencies {
        let blocker = corpus.iter().find(|candidate| {
            task::task_ids_equal(dependency, &candidate.id, "task")
                || normalize_principal(dependency) == normalize_principal(&candidate.id)
        });
        let unfinished = match blocker {
            Some(found) => !statistics_is_terminal(found, terminal),
            None => true,
        };
        if unfinished {
            blockers.push(dependency.clone());
            reasons.push(format!("Espera a {dependency}"));
        }
    }
    if claims_known {
        if let Some(Some(record)) = claims.get(&task.id) {
            if record.status == "active" && record.lease_expires_at_unix > now_unix {
                if let Some(holder) = &record.holder_subject {
                    if normalize_principal(holder) != normalize_principal(principal)
                        && !holder.trim().is_empty()
                    {
                        reasons.push(format!("Reserva de {holder}"));
                    }
                }
            }
        }
    }
    if task
        .questions
        .iter()
        .any(|question| question.answer.is_none())
    {
        reasons.push("Falta respuesta".to_string());
    }
    (blockers, reasons)
}

fn statistics_coverage(claims_known: bool) -> (String, bool) {
    if claims_known {
        ("complete".to_string(), false)
    } else {
        ("partial".to_string(), true)
    }
}

/// Builds the statistics summary over an explicit authorized corpus
/// (HDB-325). Aggregation happens here, in Rust, never in the
/// client: every bucket count and share is served ready to draw.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn statistics_summary_authorized(
    authorized: &[Task],
    claims: &BTreeMap<String, Option<ClaimRecord>>,
    claims_known: bool,
    scope: &ExperienceScope,
    principal: &str,
    configured_statuses: &[String],
    configured_priorities: &[String],
    terminal: Option<&str>,
    now_unix: i64,
) -> StatisticsSummary {
    let corpus = statistics_corpus(authorized);
    let total = corpus.len();
    let (coverage_status, partial) = statistics_coverage(claims_known);

    let canonical = |value: &str, configured: &[String]| -> String {
        configured
            .iter()
            .find(|candidate| candidate.trim().eq_ignore_ascii_case(value.trim()))
            .cloned()
            .unwrap_or_else(|| value.to_string())
    };

    let mut status_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut status_seen: Vec<String> = Vec::new();
    for task in &corpus {
        let key = canonical(&task.status, configured_statuses);
        if !status_counts.contains_key(&key) {
            status_seen.push(key.clone());
        }
        *status_counts.entry(key).or_insert(0) += 1;
    }
    let mut statuses = Vec::new();
    for status in configured_statuses {
        let count = status_counts.get(status).copied().unwrap_or(0);
        statuses.push(StatisticsBucketOut {
            key: status.clone(),
            label: status.clone(),
            count,
            share_percent: statistics_share(count, total),
        });
    }
    for key in &status_seen {
        if configured_statuses.contains(key) {
            continue;
        }
        let count = status_counts[key];
        statuses.push(StatisticsBucketOut {
            key: key.clone(),
            label: key.clone(),
            count,
            share_percent: statistics_share(count, total),
        });
    }

    let mut priority_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut priority_seen: Vec<String> = Vec::new();
    for task in &corpus {
        let key = match task.priority.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => canonical(value, configured_priorities),
            _ => "no-priority".to_string(),
        };
        if !priority_counts.contains_key(&key) {
            priority_seen.push(key.clone());
        }
        *priority_counts.entry(key).or_insert(0) += 1;
    }
    let mut priorities = Vec::new();
    for priority in configured_priorities {
        let count = priority_counts.get(priority).copied().unwrap_or(0);
        priorities.push(StatisticsBucketOut {
            key: priority.clone(),
            label: priority.clone(),
            count,
            share_percent: statistics_share(count, total),
        });
    }
    for key in &priority_seen {
        if configured_priorities.contains(key) || key == "no-priority" {
            continue;
        }
        let count = priority_counts[key];
        priorities.push(StatisticsBucketOut {
            key: key.clone(),
            label: key.clone(),
            count,
            share_percent: statistics_share(count, total),
        });
    }
    if let Some(count) = priority_counts.get("no-priority") {
        let count = *count;
        priorities.push(StatisticsBucketOut {
            key: "no-priority".to_string(),
            label: "Sin prioridad".to_string(),
            count,
            share_percent: statistics_share(count, total),
        });
    }

    let mut assignee_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut assignee_seen: Vec<String> = Vec::new();
    for task in &corpus {
        for raw in &task.assignee {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            if !assignee_counts.contains_key(name) {
                assignee_seen.push(name.to_string());
            }
            *assignee_counts.entry(name.to_string()).or_insert(0) += 1;
        }
    }
    let mut ordered_assignees: Vec<&String> = assignee_seen.iter().collect();
    ordered_assignees.sort_by(|left, right| {
        assignee_counts[*right]
            .cmp(&assignee_counts[*left])
            .then_with(|| {
                assignee_seen
                    .iter()
                    .position(|name| name == *left)
                    .cmp(&assignee_seen.iter().position(|name| name == *right))
            })
    });
    let assignees = ordered_assignees
        .into_iter()
        .map(|name| {
            let count = assignee_counts[name];
            StatisticsBucketOut {
                key: name.clone(),
                label: name.clone(),
                count,
                share_percent: statistics_share(count, total),
            }
        })
        .collect();

    let mut attention = Vec::new();
    for task in &corpus {
        if statistics_is_terminal(task, terminal) {
            continue;
        }
        let (blockers, reasons) = statistics_attention_reasons(
            task,
            &corpus,
            claims,
            claims_known,
            principal,
            terminal,
            now_unix,
        );
        if reasons.is_empty() {
            continue;
        }
        attention.push(StatisticsAttentionOut {
            task_id: task.id.clone(),
            title: task.title.clone(),
            status: task.status.clone(),
            blockers,
            reasons,
        });
    }

    StatisticsSummary {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        scope: scope.clone(),
        principal: principal.to_string(),
        coverage_status,
        partial,
        total: Some(total),
        statuses,
        priorities,
        assignees,
        attention,
    }
}

/// Builds the explained collection for one origin filter over an
/// explicit authorized corpus (HDB-325). Membership and the served
/// reason follow the real contract fields of each task.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn statistics_collection_authorized(
    authorized: &[Task],
    claims: &BTreeMap<String, Option<ClaimRecord>>,
    claims_known: bool,
    scope: &ExperienceScope,
    principal: &str,
    terminal: Option<&str>,
    origin_filter: &StatisticsOrigin,
    now_unix: i64,
) -> StatisticsCollection {
    let corpus = statistics_corpus(authorized);
    let (coverage_status, partial) = statistics_coverage(claims_known);

    let describes = origin_filter.status.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(|v| format!("Estado: {v}"))
        .or_else(|| origin_filter.assignee.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(|v| format!("Responsable: {v}")))
        .or_else(|| origin_filter.priority.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(|v| format!("Prioridad: {v}")))
        .or_else(|| origin_filter.task.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(|v| format!("Bloqueos de {v}")))
        .unwrap_or_else(|| {
            if origin_filter.attention {
                "Trabajo que requiere atención".to_string()
            } else {
                "Todas las tareas".to_string()
            }
        });

    let item = |task: &Task, reason: String| StatisticsCollectionItem {
        task_id: task.id.clone(),
        title: task.title.clone(),
        status: task.status.clone(),
        priority: task.priority.clone(),
        assignees: task.assignee.clone(),
        reason,
    };

    let mut items = Vec::new();
    if let Some(task_ref) = origin_filter
        .task
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some(dependent) = corpus.iter().find(|task| {
            normalize_principal(&task.id) == normalize_principal(task_ref)
        }) {
            let (blockers, reasons) = statistics_attention_reasons(
                dependent,
                &corpus,
                claims,
                claims_known,
                principal,
                terminal,
                now_unix,
            );
            let own_reason = if reasons.is_empty() {
                format!("Estado: {}", dependent.status)
            } else {
                reasons.join(" · ")
            };
            items.push(item(dependent, own_reason));
            for blocker_id in &blockers {
                if let Some(blocker) = corpus.iter().find(|task| {
                    normalize_principal(&task.id) == normalize_principal(blocker_id)
                }) {
                    items.push(item(
                        blocker,
                        format!("Bloquea a {} · Estado: {}", dependent.id, blocker.status),
                    ));
                }
            }
        }
    } else {
        for task in &corpus {
            if let Some(status) = origin_filter
                .status
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                if !task.status.trim().eq_ignore_ascii_case(status) {
                    continue;
                }
            }
            if let Some(assignee) = origin_filter
                .assignee
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                let wanted = normalize_principal(assignee);
                if !task
                    .assignee
                    .iter()
                    .any(|name| normalize_principal(name) == wanted)
                {
                    continue;
                }
            }
            if let Some(priority) = origin_filter
                .priority
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                let stored = task.priority.as_deref().unwrap_or("").trim();
                let matches = if priority == "no-priority" {
                    stored.is_empty()
                } else {
                    stored.eq_ignore_ascii_case(priority)
                };
                if !matches {
                    continue;
                }
            }
            let mut own_reasons: Vec<String> = Vec::new();
            if origin_filter.status.is_some() {
                own_reasons.push(format!("Estado: {}", task.status));
            }
            if origin_filter.assignee.is_some() {
                own_reasons.push(format!("Responsable: {}", task.assignee.join(", ")));
            }
            if origin_filter.priority.is_some() {
                own_reasons.push(format!(
                    "Prioridad: {}",
                    task.priority.as_deref().unwrap_or("Sin prioridad")
                ));
            }
            if origin_filter.attention {
                if statistics_is_terminal(task, terminal) {
                    continue;
                }
                let (_, reasons) = statistics_attention_reasons(
                    task,
                    &corpus,
                    claims,
                    claims_known,
                    principal,
                    terminal,
                    now_unix,
                );
                if reasons.is_empty() {
                    continue;
                }
                own_reasons.extend(reasons);
            }
            let reason = if own_reasons.is_empty() {
                format!("Estado: {}", task.status)
            } else {
                own_reasons.join(" · ")
            };
            items.push(item(task, reason));
        }
    }

    let total = items.len();
    StatisticsCollection {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        scope: scope.clone(),
        principal: principal.to_string(),
        coverage_status,
        partial,
        origin: describes,
        total: Some(total),
        items,
    }
}

/// Unknown-coverage summary for a scope mismatch (HDB-325): totals
/// are `null`, buckets and attention are empty, and coverage says
/// `unknown` — incomplete is declared, never counted as zero.
#[must_use]
pub fn statistics_summary_unknown(
    scope: ExperienceScope,
    principal: &str,
) -> StatisticsSummary {
    StatisticsSummary {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        scope,
        principal: principal.to_string(),
        coverage_status: "unknown".to_string(),
        partial: true,
        total: None,
        statuses: Vec::new(),
        priorities: Vec::new(),
        assignees: Vec::new(),
        attention: Vec::new(),
    }
}

/// Unknown-coverage collection for a scope mismatch (HDB-325):
/// `total` is `null` with no items, never a false empty collection.
#[must_use]
pub fn statistics_collection_unknown(
    scope: ExperienceScope,
    principal: &str,
    origin: String,
) -> StatisticsCollection {
    StatisticsCollection {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        scope,
        principal: principal.to_string(),
        coverage_status: "unknown".to_string(),
        partial: true,
        origin,
        total: None,
        items: Vec::new(),
    }
}

/// Builds the statistics summary for the local profile.
pub fn statistics_summary_local(
    project: &ProjectContext,
    actor: &str,
) -> Result<StatisticsSummary, WorkError> {
    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let (claims, known) = claims_map_local(project, &tasks);
    let scope = local_scope(project);
    let priorities: Vec<String> = hodei_boards_backlog::config::priority_options(&project.config)
        .into_iter()
        .map(|(_, value)| value.to_string())
        .collect();
    Ok(statistics_summary_authorized(
        &tasks,
        &claims,
        known,
        &scope,
        actor,
        &project.config.statuses,
        &priorities,
        task::terminal_status(&project.config),
        crate::task_claims::claim_now(),
    ))
}

/// Builds an explained collection for the local profile.
pub fn statistics_collection_local(
    project: &ProjectContext,
    actor: &str,
    origin_filter: &StatisticsOrigin,
) -> Result<StatisticsCollection, WorkError> {
    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let (claims, known) = claims_map_local(project, &tasks);
    let scope = local_scope(project);
    Ok(statistics_collection_authorized(
        &tasks,
        &claims,
        known,
        &scope,
        actor,
        task::terminal_status(&project.config),
        origin_filter,
        crate::task_claims::claim_now(),
    ))
}
