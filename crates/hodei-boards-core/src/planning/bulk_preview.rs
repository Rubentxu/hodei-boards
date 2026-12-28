//! Bulk iteration-change preview (HDB-184): the per-task
//! outcome of moving a requested subset to a target iteration,
//! computed without writing anything.

use serde::{Deserialize, Serialize};

use crate::experience::{
    eq_ci, ExperienceScope, WorkTaskInput, PLANNING_STATE_UNKNOWN_VERSION,
    PLANNING_STATE_UNPARSEABLE,
};
use crate::extension::PlanningFields;

use super::{
    cyclic_task_ids, resolve_in_slice, scope_slice, PlanningError, PLANNING_SCHEMA_VERSION,
};

/// One per-task outcome of a bulk iteration-change preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkPreviewEntry {
    /// Canonical task identifier when resolved in the slice;
    /// the requested spelling otherwise.
    pub task_id: String,
    /// `apply`, `unchanged` or `conflict`.
    pub action: String,
    /// Iteration before the change, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_iteration: Option<String>,
    /// Requested target iteration (trimmed).
    pub to_iteration: String,
    /// Reason for `unchanged` and `conflict` entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Preview of a bulk iteration change: what would change task by
/// task, and which tasks conflict without blocking the rest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkPreview {
    /// DTO schema version.
    pub schema_version: u32,
    /// Scope the preview was computed for.
    pub scope: ExperienceScope,
    /// Requested target iteration (trimmed).
    pub target_iteration: String,
    /// Per-task entries sorted by task identifier.
    pub entries: Vec<BulkPreviewEntry>,
}

/// Computes the per-task preview of changing the iteration of
/// `requested_ids` to `target_iteration` inside `scope`.
///
/// Each requested task gets its own outcome and never blocks the
/// others: `apply` (only `planning.iteration` would change),
/// `unchanged` (already in the target iteration; a retry after a
/// successful apply lands here, which makes the operation
/// idempotent) or `conflict` with a reason — not present in the
/// authorized slice for this scope (one uniform answer for
/// absent, withheld and foreign-scope ids), extension not
/// interpreted, participant of a circular link, or completed
/// work (status equal to the configured terminal status), which
/// a bulk move leaves untouched.
pub fn preview_bulk_iteration_change(
    authorized: &[WorkTaskInput],
    scope: &ExperienceScope,
    requested_ids: &[String],
    target_iteration: &str,
    terminal_status: Option<&str>,
) -> Result<BulkPreview, PlanningError> {
    let target = target_iteration.trim().to_string();
    PlanningFields {
        team: None,
        work_type: None,
        iteration: Some(target.clone()),
    }
    .validate()
    .map_err(|error| PlanningError::Invalid(error.to_string()))?;

    let owned_refs = scope_slice(authorized, scope);
    let owned: Vec<WorkTaskInput> = owned_refs.into_iter().cloned().collect();
    let cyclic = cyclic_task_ids(&owned);
    let terminal = terminal_status
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let mut requested: Vec<String> = Vec::new();
    for raw in requested_ids {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !requested.iter().any(|seen| eq_ci(seen, trimmed)) {
            requested.push(trimmed.to_string());
        }
    }

    let mut entries: Vec<BulkPreviewEntry> = Vec::new();
    for wanted in &requested {
        let Some(task) = resolve_in_slice(wanted, &owned) else {
            entries.push(BulkPreviewEntry {
                task_id: wanted.clone(),
                action: "conflict".to_string(),
                from_iteration: None,
                to_iteration: target.clone(),
                reason: Some(
                    "not in the authorized slice for this scope; left unchanged".to_string(),
                ),
            });
            continue;
        };
        let (action, reason) = if task.planning_state == PLANNING_STATE_UNKNOWN_VERSION
            || task.planning_state == PLANNING_STATE_UNPARSEABLE
        {
            (
                "conflict",
                Some(format!(
                    "portable extension is not interpreted (planningState={}); left unchanged",
                    task.planning_state
                )),
            )
        } else if cyclic.contains(&task.id) {
            (
                "conflict",
                Some(
                    "task participates in a circular parent or dependency link; left unchanged"
                        .to_string(),
                ),
            )
        } else if task
            .iteration
            .as_deref()
            .is_some_and(|current| eq_ci(current, &target))
        {
            (
                "unchanged",
                Some("already in the target iteration".to_string()),
            )
        } else if terminal.is_some_and(|terminal| eq_ci(&task.status, terminal)) {
            (
                "conflict",
                Some(format!(
                    "task is completed (status '{}'); a bulk iteration change leaves completed work unchanged",
                    task.status
                )),
            )
        } else {
            ("apply", None)
        };
        entries.push(BulkPreviewEntry {
            task_id: task.id.clone(),
            action: action.to_string(),
            from_iteration: task.iteration.clone(),
            to_iteration: target.clone(),
            reason,
        });
    }
    entries.sort_by(|left, right| left.task_id.cmp(&right.task_id));
    Ok(BulkPreview {
        schema_version: PLANNING_SCHEMA_VERSION,
        scope: scope.clone(),
        target_iteration: target,
        entries,
    })
}
