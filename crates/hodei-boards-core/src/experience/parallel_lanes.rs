//! Parallel project lanes (HDB-167): one lane per project over
//! the My Work rules, with homonym-safe destinations and
//! independent Git / Boards delivery states. A lane can never
//! smuggle another project's task under its label.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::claims::ClaimRecord;

use super::scope::{valid_token, ExperienceScope};
use super::{
    build_my_work, DeepLink, DeepLinkError, WorkFilter, WorkItemView, WorkTaskInput,
    EXPERIENCE_SCHEMA_VERSION,
};

/// Git delivery headline when no push was ever recorded here.
pub const GIT_NOT_RECORDED: &str = "not-recorded";
/// Git delivery: a push was requested but nothing verified it.
pub const GIT_REQUESTED: &str = "requested";
/// Git delivery: the remote ref was observed at the expected commit.
pub const GIT_CONFIRMED: &str = "confirmed";
/// Git delivery: a merge of the published commit stands integrated.
pub const GIT_INTEGRATED: &str = "integrated";
/// Git delivery: the remote proved the ref was not published.
pub const GIT_REJECTED: &str = "rejected";
/// Git delivery: the outcome could not be observed. Never a success.
pub const GIT_UNKNOWN: &str = "unknown";

/// Boards delivery when the local surface observed no pending
/// proposal, draft or prepared operation for the project.
pub const BOARDS_SYNCED: &str = "synced";
/// Boards delivery: work waits to be applied or published in Boards.
pub const BOARDS_PENDING: &str = "pending";
/// Boards delivery: a candidate conflicts with the current state.
pub const BOARDS_CONFLICT: &str = "conflict";
/// Boards delivery: the pending state could not be observed.
pub const BOARDS_UNKNOWN: &str = "unknown";
/// Boards delivery when no Boards surface was composed here.
pub const BOARDS_NOT_RECORDED: &str = "not-recorded";

/// Publication state of one remote ref inside a Git delivery view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRefView {
    /// Remote ref name (`refs/heads/...`).
    pub remote_ref: String,
    /// Ref publication state (`requested`, `confirmed`,
    /// `integrated`, `rejected` or `unknown`).
    pub state: String,
    /// Commit expected on the remote ref, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_commit: Option<String>,
}

/// Git-side delivery state of one project lane (DIST-GIT3). It is
/// copied verbatim into the view: published in Git never implies
/// synced in Boards, and the reverse never holds either.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitDeliveryView {
    /// Headline state: `not-recorded`, `requested`, `confirmed`,
    /// `integrated`, `rejected` or `unknown`.
    pub state: String,
    /// Per-ref states when the registry recorded them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<GitRefView>,
    /// Plain coverage statement (never a credential-bearing locator).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl GitDeliveryView {
    /// A lane whose Git surface recorded no push attempt.
    #[must_use]
    pub fn not_recorded(detail: impl Into<String>) -> Self {
        Self {
            state: GIT_NOT_RECORDED.to_string(),
            refs: Vec::new(),
            detail: Some(detail.into()),
        }
    }
}

/// Boards-side delivery state of one project lane (DIST-SYN5
/// pending work). Independent from the Git state by construction:
/// both are inputs, neither is derived from the other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardsDeliveryView {
    /// `synced`, `pending`, `conflict`, `unknown` or `not-recorded`.
    pub state: String,
    /// Items waiting to be applied or published in Boards.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub pending_items: usize,
    /// Plain coverage statement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

impl BoardsDeliveryView {
    /// A lane with no pending Boards work observed.
    #[must_use]
    pub fn synced(detail: impl Into<String>) -> Self {
        Self {
            state: BOARDS_SYNCED.to_string(),
            pending_items: 0,
            detail: Some(detail.into()),
        }
    }

    /// A lane whose Boards pending state was not composed here.
    #[must_use]
    pub fn not_recorded(detail: impl Into<String>) -> Self {
        Self {
            state: BOARDS_NOT_RECORDED.to_string(),
            pending_items: 0,
            detail: Some(detail.into()),
        }
    }
}

/// Session and worktree context of one task, adapted by the caller
/// (claim holder session, DIST-WT1 task-worktree manifest). Labels
/// only: they name where the work happens, never grant access.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWorkContextView {
    /// Session reference holding or serving the task, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Worktree label (branch and path), when one is bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

/// Already-authorized input of one project lane. `lane_id` is the
/// stable discriminator the caller assigns per destination (a
/// tenant/project/source token, or a repository token in the local
/// profile where homonym projects share one scope): display names
/// may collide, lane identities never do within one view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectLaneInput {
    /// Stable lane discriminator token (no `/`, `@` or whitespace).
    pub lane_id: String,
    /// Human project name; may collide with another lane.
    pub display_name: String,
    /// Owning authorized scope of every task in this lane.
    pub scope: ExperienceScope,
    /// Repository label (path or source HRN), when known.
    pub repository: Option<String>,
    /// Git delivery state of the project, kept independent.
    pub git: GitDeliveryView,
    /// Boards delivery state of the project, kept independent.
    pub boards: BoardsDeliveryView,
    /// Authorized tasks of this project only.
    pub tasks: Vec<WorkTaskInput>,
    /// Claim records of this lane's tasks, keyed by task id.
    pub claims: BTreeMap<String, Option<ClaimRecord>>,
    /// Whether this lane's claim dimension was actually read.
    pub claims_known: bool,
    /// Session/worktree context per task id, when adapted.
    pub task_contexts: BTreeMap<String, TaskWorkContextView>,
}

/// One My Work task inside a project lane, with its stable parallel
/// key and the accessible label a screen reader speaks. The label
/// always carries the lane disambiguator, so two homonym projects
/// (same name, same task id) never announce identically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParallelTaskView {
    /// Shared work view with the three roles kept apart.
    #[serde(flatten)]
    pub item: WorkItemView,
    /// Stable key `account/source/project/lane/task`.
    pub stable_key: String,
    /// Spoken label distinguishing the destination without a mouse.
    pub accessible_label: String,
    /// Stable deep link by task identity within the lane scope.
    pub deep_link: String,
    /// Session reference, when adapted for this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Worktree label, when bound to this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Repository label of the owning lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

/// One project lane of the parallel view: project, repository and
/// its tasks, with Git and Boards delivery states side by side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectLaneView {
    /// Stable lane discriminator token.
    pub lane_id: String,
    /// Human project name (may collide across lanes).
    pub display_name: String,
    /// Authorized scope owning the lane.
    pub scope: ExperienceScope,
    /// Repository label, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Git publication state, independent from Boards.
    pub git: GitDeliveryView,
    /// Boards pending state, independent from Git.
    pub boards: BoardsDeliveryView,
    /// Spoken label distinguishing this destination.
    pub accessible_label: String,
    /// Whether another lane shares this display name (homonym).
    pub is_homonym: bool,
    /// The principal's tasks in this lane, in My Work order.
    pub tasks: Vec<ParallelTaskView>,
}

/// Parallel My Work: the principal's work across several projects
/// at once, one lane per project, input order preserved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParallelWorkView {
    /// DTO schema version.
    pub schema_version: u32,
    /// Asking principal the roles are projected for.
    pub principal: String,
    /// Project lanes in caller order.
    pub lanes: Vec<ProjectLaneView>,
}

/// Spoken, keyboard-equivalent label of one destination: display
/// name plus the full disambiguator. Two lanes with the same
/// display name still announce differently whenever their tenant,
/// source, project or lane token differs.
#[must_use]
pub fn lane_accessible_label(display_name: &str, scope: &ExperienceScope, lane_id: &str) -> String {
    format!(
        "{display_name}, account {}, source {}, project {}, lane {}",
        scope.account,
        scope.source_id,
        scope.project_id.as_deref().unwrap_or("-"),
        lane_id
    )
}

/// Stable parallel key of one task: `account/source/project/lane/task`.
#[must_use]
pub fn parallel_stable_key(scope: &ExperienceScope, lane_id: &str, task_id: &str) -> String {
    format!(
        "{}/{}/{}/{lane_id}/{task_id}",
        scope.account,
        scope.source_id,
        scope.project_id.as_deref().unwrap_or("-")
    )
}

/// Parses a parallel stable key into its scope, lane and task id.
/// Returns `None` for malformed text (the caller's own input).
#[must_use]
pub fn parse_parallel_stable_key(value: &str) -> Option<(ExperienceScope, String, String)> {
    let mut parts = value.trim().split('/');
    let account = parts.next()?;
    let source_id = parts.next()?;
    let project = parts.next()?;
    let lane_id = parts.next()?;
    let task_id = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let project_id = if project == "-" {
        None
    } else {
        Some(project.to_string())
    };
    let scope = ExperienceScope::new(account, project_id, source_id)?;
    if !valid_token(lane_id) || !valid_token(task_id) {
        return None;
    }
    Some((scope, lane_id.to_string(), task_id.to_string()))
}

/// Builds the parallel My Work view from already-authorized lane
/// inputs. Each lane reuses [`build_my_work`], so assignee, claim
/// holder and agent execution stay apart exactly as in the single
/// project view. Tasks whose own scope differs from their lane
/// scope are dropped: a lane can never smuggle another project's
/// task under its label. Git and Boards states are copied
/// verbatim, side by side, never derived from each other.
#[must_use]
pub fn build_parallel_work(
    lanes: &[ProjectLaneInput],
    principal: &str,
    filter: &WorkFilter,
    now_unix: i64,
) -> ParallelWorkView {
    let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
    for lane in lanes {
        *name_counts
            .entry(lane.display_name.trim().to_lowercase())
            .or_default() += 1;
    }
    let lane_views = lanes
        .iter()
        .map(|lane| {
            let owned: Vec<WorkTaskInput> = lane
                .tasks
                .iter()
                .filter(|task| task.scope == lane.scope)
                .cloned()
                .collect();
            let items = build_my_work(
                &owned,
                &lane.claims,
                lane.claims_known,
                principal,
                filter,
                now_unix,
            );
            let accessible_label =
                lane_accessible_label(&lane.display_name, &lane.scope, &lane.lane_id);
            let is_homonym = name_counts
                .get(lane.display_name.trim().to_lowercase().as_str())
                .is_some_and(|count| *count > 1);
            let tasks = items
                .into_iter()
                .map(|item| {
                    let stable_key = parallel_stable_key(&lane.scope, &lane.lane_id, &item.task_id);
                    // Homonym destinations share account/source/task,
                    // so their generated links carry the lane token;
                    // lone lanes keep the classic three-segment form.
                    let deep_link = DeepLink {
                        account: lane.scope.account.clone(),
                        source_id: lane.scope.source_id.clone(),
                        lane: is_homonym.then(|| lane.lane_id.clone()),
                        task_id: item.task_id.clone(),
                        incarnation: None,
                    }
                    .format();
                    let context = lane.task_contexts.get(&item.task_id);
                    ParallelTaskView {
                        accessible_label: format!(
                            "{}, task {}: {}",
                            accessible_label, item.task_id, item.title
                        ),
                        session: context.and_then(|value| value.session.clone()),
                        worktree: context.and_then(|value| value.worktree.clone()),
                        repository: lane.repository.clone(),
                        item,
                        stable_key,
                        deep_link,
                    }
                })
                .collect();
            ProjectLaneView {
                lane_id: lane.lane_id.clone(),
                display_name: lane.display_name.clone(),
                scope: lane.scope.clone(),
                repository: lane.repository.clone(),
                git: lane.git.clone(),
                boards: lane.boards.clone(),
                accessible_label,
                is_homonym,
                tasks,
            }
        })
        .collect();
    ParallelWorkView {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        principal: principal.to_string(),
        lanes: lane_views,
    }
}

/// Opens one task detail pinned to its authorized destination: the
/// stable key must name the task and the pinned scope must own it.
/// A homonym task in another lane — same display name, same task
/// id — never satisfies the pin, and every failure beyond a
/// malformed key answers the same `NotFound` (no oracle).
pub fn open_parallel_detail<'a>(
    view: &'a ParallelWorkView,
    stable_key: &str,
    pinned_scope: &ExperienceScope,
) -> Result<&'a ParallelTaskView, DeepLinkError> {
    let (key_scope, _lane_id, _task_id) =
        parse_parallel_stable_key(stable_key).ok_or(DeepLinkError::Invalid)?;
    if key_scope != *pinned_scope {
        return Err(DeepLinkError::NotFound);
    }
    view.lanes
        .iter()
        .flat_map(|lane| lane.tasks.iter())
        .find(|task| task.stable_key == stable_key && task.item.scope == *pinned_scope)
        .ok_or(DeepLinkError::NotFound)
}

/// Replaces exactly the lane identified by `refreshed.lane_id` and
/// scope, leaving every other lane untouched. Returns 1 when a
/// lane was replaced, 0 when no lane matched (view unchanged), so
/// resolving one project's conflict never refreshes the rest.
pub fn refresh_parallel_lane(view: &mut ParallelWorkView, refreshed: ProjectLaneView) -> usize {
    let Some(slot) = view
        .lanes
        .iter_mut()
        .find(|lane| lane.lane_id == refreshed.lane_id && lane.scope == refreshed.scope)
    else {
        return 0;
    };
    *slot = refreshed;
    // A lane rebuilt on its own cannot see its homonym siblings, so
    // its flag arrives as a lone lane's `false`. Homonym status is a
    // property of the whole view: recompute it after replacement
    // instead of trusting the refreshed lane's stale flag.
    recompute_homonym_flags(&mut view.lanes);
    1
}

/// Recomputes every lane's `is_homonym` from the display names
/// present in `lanes` (case-insensitive, trimmed).
fn recompute_homonym_flags(lanes: &mut [ProjectLaneView]) {
    let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
    for lane in lanes.iter() {
        *name_counts
            .entry(lane.display_name.trim().to_lowercase())
            .or_default() += 1;
    }
    for lane in lanes.iter_mut() {
        lane.is_homonym = name_counts
            .get(lane.display_name.trim().to_lowercase().as_str())
            .is_some_and(|count| *count > 1);
    }
}

/// Finds one lane by its stable discriminator token.
#[must_use]
pub fn parallel_lane_by_id<'a>(
    view: &'a ParallelWorkView,
    lane_id: &str,
) -> Option<&'a ProjectLaneView> {
    view.lanes.iter().find(|lane| lane.lane_id == lane_id)
}
