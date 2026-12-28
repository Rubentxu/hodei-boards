//! Per-item and per-group construction for planning views
//! (HDB-184): status classification and the `PlanningItem` /
//! `PlanningGroup` DTOs assembled from one authorized slice.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::experience::{eq_ci, WorkTaskInput};

use super::{dependency_refs, DependencyRef};

/// One task inside a planning view. Hierarchy (`parent_task_id`,
/// `children_task_ids`) and dependencies are separate fields on
/// purpose: a parent is never reported as a dependency and a
/// dependency never as a parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanningItem {
    /// Visible task identifier.
    pub task_id: String,
    /// Task title.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// `pending`, `completed` (configured terminal status) or
    /// `unconfigured` (status not in the project configuration).
    pub status_class: String,
    /// Human assignees as written.
    pub assignees: Vec<String>,
    /// Optional planning team, when the extension was interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Optional planning work type, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    /// Optional planning iteration, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<String>,
    /// Planning extension state (`absent`, `known`,
    /// `unknown-version`, `unparseable`).
    pub planning_state: String,
    /// Native parent task identifier as written, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    /// Direct children inside the same authorized selection,
    /// derived from native parent links only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children_task_ids: Vec<String>,
    /// Direct dependencies resolved against the authorized slice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<DependencyRef>,
}

/// One named group of a planning view with its grouping rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanningGroup {
    /// Stable group key (configured status, iteration name,
    /// `unassigned`, the raw unconfigured status, or
    /// `planning-not-interpreted`).
    pub key: String,
    /// `status`, `iteration`, `unassigned`, `unconfigured-status`
    /// or `planning-not-interpreted`.
    pub kind: String,
    /// Configured status of a status group, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Iteration of an iteration group, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<String>,
    /// `pending`, `completed`, `unconfigured`, `unassigned` or
    /// `not-interpreted`.
    pub class: String,
    /// Plain statement of the rule that placed items here.
    pub explanation: String,
    /// Items of the group, sorted by task identifier.
    pub items: Vec<PlanningItem>,
    /// Number of items in the group.
    pub item_count: usize,
}

fn status_class(task: &WorkTaskInput, statuses: &[String], terminal: Option<&str>) -> String {
    if terminal.is_some_and(|terminal| eq_ci(&task.status, terminal)) {
        "completed".to_string()
    } else if statuses.iter().any(|status| eq_ci(status, &task.status)) {
        "pending".to_string()
    } else {
        "unconfigured".to_string()
    }
}

fn planning_item(
    task: &WorkTaskInput,
    _selected: &[WorkTaskInput],
    scope_owned: &[WorkTaskInput],
    children: &BTreeMap<String, Vec<String>>,
    statuses: &[String],
    terminal: Option<&str>,
) -> PlanningItem {
    PlanningItem {
        task_id: task.id.clone(),
        title: task.title.clone(),
        status: task.status.clone(),
        status_class: status_class(task, statuses, terminal),
        assignees: task.assignees.clone(),
        team: task.team.clone(),
        work_type: task.work_type.clone(),
        iteration: task.iteration.clone(),
        planning_state: task.planning_state.clone(),
        parent_task_id: task.parent_task_id.clone(),
        children_task_ids: children.get(&task.id).cloned().unwrap_or_default(),
        dependencies: dependency_refs(task, scope_owned, terminal),
    }
}

fn sorted_tasks<'a>(tasks: &mut Vec<&'a WorkTaskInput>) {
    tasks.sort_by(|left, right| left.id.cmp(&right.id));
}

pub(super) fn group(
    key: impl Into<String>,
    kind: &str,
    status: Option<String>,
    iteration: Option<String>,
    class: &str,
    explanation: impl Into<String>,
    selected: &[WorkTaskInput],
    scope_owned: &[WorkTaskInput],
    children: &BTreeMap<String, Vec<String>>,
    statuses: &[String],
    terminal: Option<&str>,
    mut members: Vec<&WorkTaskInput>,
) -> PlanningGroup {
    sorted_tasks(&mut members);
    let items: Vec<PlanningItem> = members
        .iter()
        .map(|task| planning_item(task, selected, scope_owned, children, statuses, terminal))
        .collect();
    let item_count = items.len();
    PlanningGroup {
        key: key.into(),
        kind: kind.to_string(),
        status,
        iteration,
        class: class.to_string(),
        explanation: explanation.into(),
        items,
        item_count,
    }
}
