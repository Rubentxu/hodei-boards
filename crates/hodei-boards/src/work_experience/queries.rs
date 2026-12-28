//! Saved queries, My Work projection and deep-link opening
//! (HDB-174): the state calculation over an authorized corpus.
//! Presentation lives in `super::presentation`; the shared scope,
//! input and claim helpers stay in the facade.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use hodei_boards_backlog::extension::parse_extension;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    build_my_work, execute_saved_query, project_work_item, ClaimRecord, DeepLink, DeepLinkError,
    ExperienceScope, SavedQuery, WorkFilter, WorkItemView, EXPERIENCE_SCHEMA_VERSION,
};
use serde::Serialize;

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
