//! Separated milestone selection and team/iteration planning preview
//! and apply orchestration (HDB-247 / UXLAB-S07).
//!
//! Keeps milestone changes (`keep`, `clear`, `assign`) distinct from
//! team/iteration planning updates so omitting a milestone on an
//! iteration move always preserves it. Reuses
//! [`preview_bulk_iteration_change`] and [`build_hierarchy_view`]
//! before applying any change, checks per-task expected revisions
//! via [`check_review_revision_guard`], and degrades stale or
//! incompatible tasks to per-task conflicts without blocking the
//! rest of the batch.

use std::collections::BTreeMap;

use hodei_boards_backlog::extension::{apply_planning_patch, PlanningPatch};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput, Patch};
use hodei_boards_backlog::planning::assign_planning;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task;
use hodei_boards_core::{
    build_hierarchy_view, preview_bulk_iteration_change, ExperienceScope,
    PLANNING_SCHEMA_VERSION, PLANNING_STATE_UNPARSEABLE,
};
use serde::{Deserialize, Serialize};

use super::panels::check_review_revision_guard;
use super::{
    configured_statuses, local_scope, planning_error, work_inputs, WorkError,
};
use crate::task_context;

/// Explicit milestone operation kept separate from iteration and team
/// planning changes. Defaults to [`MilestoneChange::Keep`] so omitting
/// milestone selection on a cycle move never clears or overwrites it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "value", rename_all = "camelCase")]
pub enum MilestoneChange {
    /// Leave every task's existing milestone untouched.
    #[default]
    Keep,
    /// Remove the milestone from eligible tasks.
    Clear,
    /// Reassign eligible tasks to the given milestone title or id.
    Assign(String),
}

/// Request for a team/iteration batch preview or apply.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamPlanRequest {
    /// Task identifiers to include in the batch.
    pub requested_ids: Vec<String>,
    /// Target iteration (cycle) to move tasks into.
    pub target_iteration: String,
    /// Optional team update; `None` leaves each task's team untouched.
    #[serde(default)]
    pub team: Option<String>,
    /// Explicit milestone operation; defaults to `Keep` when omitted.
    #[serde(default)]
    pub milestone: MilestoneChange,
    /// Optional observed SHA-256 revisions keyed by task identifier.
    /// A mismatch leaves only that task intact as a conflict.
    #[serde(default)]
    pub expected_revisions: BTreeMap<String, String>,
}

/// Per-task outcome of a team/iteration planning preview or apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamPlanEntry {
    /// Canonical task identifier when resolved, or the requested id.
    pub task_id: String,
    /// `apply`, `applied`, `unchanged`, or `conflict`.
    pub action: String,
    /// Iteration before the change, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_iteration: Option<String>,
    /// Requested target iteration (trimmed).
    pub to_iteration: String,
    /// Team before the change, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_team: Option<String>,
    /// Team after the change, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_team: Option<String>,
    /// Milestone before the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_milestone: Option<String>,
    /// Milestone after the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_milestone: Option<String>,
    /// True when the task's milestone is preserved unchanged.
    pub milestone_preserved: bool,
    /// Current SHA-256 revision of the task file, when present in slice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<String>,
    /// Direct parent task id from the hierarchy view, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    /// Direct child task ids from the hierarchy view.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children_task_ids: Vec<String>,
    /// Explanation for `unchanged` and `conflict` outcomes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Batch preview or apply report for team/iteration and milestone planning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamPlanReport {
    /// DTO schema version.
    pub schema_version: u32,
    /// Scope the operation ran in.
    pub scope: ExperienceScope,
    /// Requested target iteration (trimmed).
    pub target_iteration: String,
    /// Requested team update, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Requested milestone operation.
    pub milestone_change: MilestoneChange,
    /// True when nothing was written (preview).
    pub preview_only: bool,
    /// Per-task entries sorted by task identifier.
    pub entries: Vec<TeamPlanEntry>,
}

fn normalized_team(team: &Option<String>) -> Result<Option<String>, WorkError> {
    let Some(raw) = team.as_deref() else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WorkError::Invalid(
            "team must not be empty when specified".to_string(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn normalized_milestone(change: &MilestoneChange) -> Result<MilestoneChange, WorkError> {
    match change {
        MilestoneChange::Keep => Ok(MilestoneChange::Keep),
        MilestoneChange::Clear => Ok(MilestoneChange::Clear),
        MilestoneChange::Assign(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(WorkError::Invalid(
                    "milestone must not be empty when assigning".to_string(),
                ));
            }
            Ok(MilestoneChange::Assign(trimmed.to_string()))
        }
    }
}

fn eq_ci(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn expected_revision_for<'a>(
    map: &'a BTreeMap<String, String>,
    canonical_id: &str,
    requested_ids: &[String],
) -> Option<&'a str> {
    if let Some(exact) = map.get(canonical_id) {
        return Some(exact.as_str());
    }
    map.iter()
        .find(|(key, _)| {
            eq_ci(key, canonical_id)
                || requested_ids
                    .iter()
                    .any(|req| eq_ci(req, canonical_id) && eq_ci(req, key))
        })
        .map(|(_, rev)| rev.as_str())
}

fn compute_milestone_transition(
    current: &Option<String>,
    change: &MilestoneChange,
) -> (Option<String>, bool, bool) {
    match change {
        MilestoneChange::Keep => (current.clone(), true, false),
        MilestoneChange::Clear => {
            let changed = current.is_some();
            (None, !changed, changed)
        }
        MilestoneChange::Assign(target) => {
            let same = current
                .as_deref()
                .is_some_and(|existing| eq_ci(existing.trim(), target));
            (Some(target.clone()), same, !same)
        }
    }
}

fn build_planning_patch(
    to_iteration: &str,
    iteration_changed: bool,
    requested_team: Option<&str>,
    team_changed: bool,
) -> Option<PlanningPatch> {
    let mut patch = PlanningPatch::default();
    let mut any = false;
    if iteration_changed {
        patch.iteration = Some(Some(to_iteration.to_string()));
        any = true;
    }
    if team_changed {
        if let Some(team) = requested_team {
            patch.team = Some(Some(team.to_string()));
            any = true;
        }
    }
    any.then_some(patch)
}

fn current_file_revision(task: &task::Task) -> String {
    sha256_hex(&task_context::task_file_bytes(task))
}

fn run_team_plan_local(
    project: &ProjectContext,
    request: &TeamPlanRequest,
    apply: bool,
) -> Result<TeamPlanReport, WorkError> {
    let requested_team = normalized_team(&request.team)?;
    let milestone_change = normalized_milestone(&request.milestone)?;

    let tasks = task::load_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let scope = local_scope(project);
    let inputs = work_inputs(&tasks, &scope);
    let (_, terminal) = configured_statuses(project);

    let preview = preview_bulk_iteration_change(
        &inputs,
        &scope,
        &request.requested_ids,
        &request.target_iteration,
        terminal.as_deref(),
    )
    .map_err(planning_error)?;

    let mut content_by_id: BTreeMap<String, String> = BTreeMap::new();
    let mut revision_by_id: BTreeMap<String, String> = BTreeMap::new();
    let mut input_by_id: BTreeMap<String, &hodei_boards_core::WorkTaskInput> = BTreeMap::new();
    for (task, input) in tasks.iter().zip(inputs.iter()) {
        let bytes = task_context::task_file_bytes(task);
        revision_by_id.insert(task.id.clone(), sha256_hex(&bytes));
        content_by_id.insert(
            task.id.clone(),
            String::from_utf8_lossy(&bytes).into_owned(),
        );
        input_by_id.insert(task.id.clone(), input);
    }

    let mut entries: Vec<TeamPlanEntry> = Vec::with_capacity(preview.entries.len());
    for core_entry in preview.entries {
        let task_id = core_entry.task_id;
        let input = input_by_id.get(&task_id).copied();
        let current_revision = revision_by_id.get(&task_id).cloned();

        let from_team = input.and_then(|item| item.team.clone());
        let to_team = match (&requested_team, input) {
            (Some(team), Some(_)) => Some(team.clone()),
            _ => from_team.clone(),
        };
        let from_milestone = input.and_then(|item| item.milestone.clone());
        let (to_milestone, milestone_preserved, milestone_changed) =
            compute_milestone_transition(&from_milestone, &milestone_change);

        let (parent_task_id, children_task_ids) = if input.is_some() {
            match build_hierarchy_view(&inputs, &scope, &task_id, terminal.as_deref()) {
                Ok(hierarchy) => (hierarchy.parent_task_id, hierarchy.children_task_ids),
                Err(_) => (
                    input.and_then(|item| item.parent_task_id.clone()),
                    Vec::new(),
                ),
            }
        } else {
            (None, Vec::new())
        };

        let mut action = core_entry.action;
        let mut reason = core_entry.reason;

        let iteration_changed = core_entry
            .from_iteration
            .as_deref()
            .is_none_or(|cur| !eq_ci(cur, &core_entry.to_iteration));
        let team_changed = requested_team
            .as_deref()
            .is_some_and(|want| from_team.as_deref().is_none_or(|cur| !eq_ci(cur, want)));

        // If the task is already in the target iteration, a requested
        // team or milestone change can still make this an apply entry.
        if action == "unchanged" && (team_changed || milestone_changed) {
            action = "apply".to_string();
            reason = None;
        }

        // Check expected revision guard before simulating or applying writes.
        if action == "apply" {
            if let (Some(expected), Some(current)) = (
                expected_revision_for(
                    &request.expected_revisions,
                    &task_id,
                    &request.requested_ids,
                ),
                current_revision.as_deref(),
            ) {
                if let Err(conflict) = check_review_revision_guard(expected, current) {
                    action = "conflict".to_string();
                    reason = Some(format!("{conflict}; left unchanged"));
                }
            }
        }

        // Simulate surgical validation matching the planning writer.
        let planning_patch = build_planning_patch(
            &core_entry.to_iteration,
            iteration_changed,
            requested_team.as_deref(),
            team_changed,
        );
        let surgical_check = action == "apply"
            || action == "unchanged"
            || (action == "conflict"
                && input.is_some_and(|item| item.planning_state == PLANNING_STATE_UNPARSEABLE));
        if surgical_check {
            if let (Some(content), Some(patch)) = (
                content_by_id.get(&task_id),
                planning_patch.as_ref().or(Some(&PlanningPatch::iteration(
                    &core_entry.to_iteration,
                ))),
            ) {
                if let Err(error) = apply_planning_patch(content, patch) {
                    action = "conflict".to_string();
                    reason = Some(error.to_string());
                }
            }
        }

        if apply && action == "apply" {
            // Re-read the task file right before mutating to catch
            // concurrent updates between preview and apply.
            let latest_rev = task::load_tasks(project)
                .ok()
                .and_then(|all| all.into_iter().find(|t| t.id == task_id))
                .map(|t| current_file_revision(&t));
            let expected = expected_revision_for(
                &request.expected_revisions,
                &task_id,
                &request.requested_ids,
            )
            .or(current_revision.as_deref());
            if let (Some(exp), Some(cur)) = (expected, latest_rev.as_deref()) {
                if let Err(conflict) = check_review_revision_guard(exp, cur) {
                    action = "conflict".to_string();
                    reason = Some(format!("{conflict}; left unchanged"));
                }
            }

            if action == "apply" {
                let mut any_changed = false;
                let mut failed_reason: Option<String> = None;

                // Apply milestone update first (with expected_revision
                // under the task lock) so a stale revision rejects the
                // write before any planning line is touched.
                if milestone_changed {
                    let input_edit = EditTaskInput {
                        milestone: Patch::from(Some(to_milestone.clone())),
                        expected_revision: expected.map(str::to_string),
                        ..EditTaskInput::default()
                    };
                    match edit_task(project, &task_id, input_edit) {
                        Ok(_) => {
                            any_changed = true;
                        }
                        Err(error) => {
                            failed_reason = Some(error.to_string());
                        }
                    }
                }

                if failed_reason.is_none() {
                    if let Some(patch) = &planning_patch {
                        match assign_planning(project, &task_id, patch) {
                            Ok(assignment) => {
                                any_changed |= assignment.changed;
                            }
                            Err(error) => {
                                failed_reason = Some(error.to_string());
                            }
                        }
                    }
                }

                if let Some(msg) = failed_reason {
                    action = "conflict".to_string();
                    reason = Some(msg);
                } else {
                    action = if any_changed {
                        "applied".to_string()
                    } else {
                        "unchanged".to_string()
                    };
                }
            }
        }

        entries.push(TeamPlanEntry {
            task_id,
            action,
            from_iteration: core_entry.from_iteration,
            to_iteration: core_entry.to_iteration,
            from_team,
            to_team,
            from_milestone,
            to_milestone,
            milestone_preserved,
            current_revision,
            parent_task_id,
            children_task_ids,
            reason,
        });
    }

    Ok(TeamPlanReport {
        schema_version: PLANNING_SCHEMA_VERSION,
        scope,
        target_iteration: preview.target_iteration,
        team: requested_team,
        milestone_change,
        preview_only: !apply,
        entries,
    })
}

/// Previews a batch team/iteration and milestone change without
/// writing any file. Reuses [`preview_bulk_iteration_change`] and
/// [`build_hierarchy_view`] and reports stale revisions as per-task
/// conflicts.
pub fn preview_team_plan_local(
    project: &ProjectContext,
    request: &TeamPlanRequest,
) -> Result<TeamPlanReport, WorkError> {
    run_team_plan_local(project, request, false)
}

/// Applies a batch team/iteration and milestone change. Only eligible
/// tasks are updated; stale revisions and conflicts leave those tasks
/// untouched with an explanation. When `milestone` is omitted
/// ([`MilestoneChange::Keep`]), milestones are strictly preserved.
pub fn apply_team_plan_local(
    project: &ProjectContext,
    request: &TeamPlanRequest,
) -> Result<TeamPlanReport, WorkError> {
    run_team_plan_local(project, request, true)
}
