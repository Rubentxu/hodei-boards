//! Planning views and bulk iteration-change preview (HDB-40 /
//! UX-02): iteration/backlog grouping over configured project
//! statuses, native hierarchy versus dependency distinction,
//! circular-link detection and the per-task preview of a bulk
//! iteration change.
//!
//! Everything here is a pure rule over an already-authorized task
//! slice: inputs outside the requested scope are dropped before
//! any grouping, exactly like saved-query execution in
//! [`crate::experience`]. No capacity, points or productivity
//! metric is computed: data the portable format does not carry is
//! declared in `absent_data`, never estimated.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::experience::{
    eq_ci, ExperienceScope, WorkFilter, WorkTaskInput, PLANNING_STATE_KNOWN,
    PLANNING_STATE_UNKNOWN_VERSION, PLANNING_STATE_UNPARSEABLE,
};
use crate::extension::PlanningFields;

/// DTO schema version emitted by the planning rules.
pub const PLANNING_SCHEMA_VERSION: u32 = 1;

/// Data dimensions the portable format does not carry and these
/// rules never estimate. Declared on every planning view so an
/// absent number can never be mistaken for a measured zero.
pub const ABSENT_PLANNING_DATA: [&str; 4] = [
    "capacity",
    "storyPoints",
    "individualProductivity",
    "velocity",
];

/// Typed failures of the planning rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanningError {
    /// Caller input is malformed (for example an empty iteration).
    Invalid(String),
    /// The named task is not in the authorized slice for the scope.
    NotFound,
    /// A circular parent or dependency link was detected; the
    /// cycle path is named and no partial view is produced.
    Cycle {
        /// Link kind: `parent` or `dependency`.
        kind: &'static str,
        /// Cycle path with the repeated node closing the loop.
        path: Vec<String>,
    },
}

impl fmt::Display for PlanningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::NotFound => f.write_str("task not found"),
            Self::Cycle { kind, path } => {
                write!(f, "circular {kind} link: {}", path.join(" -> "))
            }
        }
    }
}

impl std::error::Error for PlanningError {}

/// One circular link found in a task slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkCycle {
    /// Link kind: `parent` or `dependency`.
    pub kind: String,
    /// Cycle path with the repeated node closing the loop.
    pub path: Vec<String>,
}

fn resolve_in_slice<'a>(wanted: &str, slice: &'a [WorkTaskInput]) -> Option<&'a WorkTaskInput> {
    if let Some(found) = slice.iter().find(|task| task.id == wanted) {
        return Some(found);
    }
    let mut ci_matches = slice.iter().filter(|task| eq_ci(&task.id, wanted));
    let first = ci_matches.next()?;
    if ci_matches.next().is_some() {
        return None;
    }
    Some(first)
}

fn scope_slice<'a>(
    authorized: &'a [WorkTaskInput],
    scope: &ExperienceScope,
) -> Vec<&'a WorkTaskInput> {
    authorized
        .iter()
        .filter(|task| &task.scope == scope)
        .collect()
}

/// Children of every task in `slice`, keyed by canonical task id,
/// derived only from native `parent_task_id` links that resolve
/// inside the same slice.
fn children_map(slice: &[WorkTaskInput]) -> BTreeMap<String, Vec<String>> {
    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for task in slice {
        if let Some(parent_id) = &task.parent_task_id {
            if let Some(parent) = resolve_in_slice(parent_id, slice) {
                children
                    .entry(parent.id.clone())
                    .or_default()
                    .push(task.id.clone());
            }
        }
    }
    for list in children.values_mut() {
        list.sort();
        list.dedup();
    }
    children
}

/// Finds a circular parent chain reachable in `slice`, if any.
/// Deterministic: tasks are walked in identifier order and the
/// reported path starts at the repeated node.
#[must_use]
pub fn find_parent_cycle(slice: &[WorkTaskInput]) -> Option<Vec<String>> {
    let mut starts: Vec<&WorkTaskInput> = slice.iter().collect();
    starts.sort_by(|left, right| left.id.cmp(&right.id));
    for start in starts {
        let mut path: Vec<String> = Vec::new();
        let mut current: Option<&WorkTaskInput> = Some(start);
        while let Some(task) = current {
            if let Some(position) = path.iter().position(|seen| seen == &task.id) {
                let mut cycle = path[position..].to_vec();
                cycle.push(task.id.clone());
                return Some(cycle);
            }
            path.push(task.id.clone());
            // A self-parent resolves to the task itself and the
            // loop above closes the cycle on the next iteration.
            current = task
                .parent_task_id
                .as_deref()
                .and_then(|parent| resolve_in_slice(parent, slice));
        }
    }
    None
}

/// Finds a circular dependency chain reachable in `slice`, if any.
#[must_use]
pub fn find_dependency_cycle(slice: &[WorkTaskInput]) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Visiting,
        Done,
    }
    fn visit(
        node: &WorkTaskInput,
        slice: &[WorkTaskInput],
        marks: &mut BTreeMap<String, Mark>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        marks.insert(node.id.clone(), Mark::Visiting);
        stack.push(node.id.clone());
        let mut targets: Vec<&WorkTaskInput> = node
            .dependencies
            .iter()
            .filter_map(|dependency| resolve_in_slice(dependency, slice))
            .collect();
        targets.sort_by(|left, right| left.id.cmp(&right.id));
        targets.dedup_by(|left, right| left.id == right.id);
        for target in targets {
            match marks.get(&target.id) {
                Some(Mark::Visiting) => {
                    let position = stack.iter().position(|seen| seen == &target.id)?;
                    let mut cycle = stack[position..].to_vec();
                    cycle.push(target.id.clone());
                    return Some(cycle);
                }
                Some(Mark::Done) => {}
                None => {
                    if let Some(cycle) = visit(target, slice, marks, stack) {
                        return Some(cycle);
                    }
                }
            }
        }
        stack.pop();
        marks.insert(node.id.clone(), Mark::Done);
        None
    }
    let mut starts: Vec<&WorkTaskInput> = slice.iter().collect();
    starts.sort_by(|left, right| left.id.cmp(&right.id));
    let mut marks: BTreeMap<String, Mark> = BTreeMap::new();
    for start in starts {
        if marks.contains_key(&start.id) {
            continue;
        }
        let mut stack = Vec::new();
        if let Some(cycle) = visit(start, slice, &mut marks, &mut stack) {
            return Some(cycle);
        }
    }
    None
}

/// Every circular parent or dependency link in `slice`.
#[must_use]
pub fn find_link_cycles(slice: &[WorkTaskInput]) -> Vec<LinkCycle> {
    let mut cycles = Vec::new();
    if let Some(path) = find_parent_cycle(slice) {
        cycles.push(LinkCycle {
            kind: "parent".to_string(),
            path,
        });
    }
    if let Some(path) = find_dependency_cycle(slice) {
        cycles.push(LinkCycle {
            kind: "dependency".to_string(),
            path,
        });
    }
    cycles
}

/// Canonical ids of tasks that participate in any circular link
/// of `slice` (the cycle members, excluding the closing repeat).
#[must_use]
pub fn cyclic_task_ids(slice: &[WorkTaskInput]) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for cycle in find_link_cycles(slice) {
        let mut members = cycle.path.clone();
        members.pop();
        ids.extend(members);
    }
    ids
}

/// Direct dependency of one planned item, resolved against the
/// authorized slice. `not-in-authorized-slice` covers both absent
/// and withheld ids uniformly: the view never reveals which.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyRef {
    /// Dependency identifier as written on the task.
    pub task_id: String,
    /// Canonical identifier when resolved in the slice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_task_id: Option<String>,
    /// `resolved-completed`, `resolved-not-completed` or
    /// `not-in-authorized-slice`.
    pub state: String,
}

fn dependency_refs(
    task: &WorkTaskInput,
    slice: &[WorkTaskInput],
    terminal_status: Option<&str>,
) -> Vec<DependencyRef> {
    task.dependencies
        .iter()
        .map(|dependency| match resolve_in_slice(dependency, slice) {
            Some(target) => {
                let completed =
                    terminal_status.is_some_and(|terminal| eq_ci(&target.status, terminal));
                DependencyRef {
                    task_id: dependency.clone(),
                    resolved_task_id: Some(target.id.clone()),
                    state: if completed {
                        "resolved-completed".to_string()
                    } else {
                        "resolved-not-completed".to_string()
                    },
                }
            }
            None => DependencyRef {
                task_id: dependency.clone(),
                resolved_task_id: None,
                state: "not-in-authorized-slice".to_string(),
            },
        })
        .collect()
}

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

/// Iteration or backlog planning view over one authorized scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanningView {
    /// DTO schema version.
    pub schema_version: u32,
    /// `iteration` or `backlog`.
    pub mode: String,
    /// Requested iteration in iteration mode; `None` in backlog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<String>,
    /// Scope the view was assembled for; tasks from any other
    /// scope never appear.
    pub scope: ExperienceScope,
    /// Configured project statuses in configuration order.
    pub configured_statuses: Vec<String>,
    /// Configured terminal status (last configured), when any.
    /// `None` declares none configured: nothing is completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_status: Option<String>,
    /// How tasks were selected and grouped, in plain words.
    pub grouping_explanation: String,
    /// Named groups in display order.
    pub groups: Vec<PlanningGroup>,
    /// Total listed items across groups.
    pub total_items: usize,
    /// Dimensions absent from the portable format and never
    /// estimated by this view.
    pub absent_data: Vec<String>,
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

fn group(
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

/// Builds the iteration view (`iteration = Some`) or the backlog
/// view (`iteration = None`) over the authorized slice of
/// `scope`, narrowed by `filter`.
///
/// Iteration mode groups the tasks of that iteration by every
/// configured status (pending, and completed for the terminal
/// status); statuses outside the configuration keep their own
/// declared groups. Backlog mode groups by known iteration and
/// always shows `unassigned` work plus, separately, work whose
/// planning extension was not interpreted.
///
/// Fails with [`PlanningError::Cycle`] naming the cycle when a
/// selected task participates in a circular parent or dependency
/// link; no partial view is returned in that case.
pub fn build_planning_view(
    authorized: &[WorkTaskInput],
    scope: &ExperienceScope,
    configured_statuses: &[String],
    terminal_status: Option<&str>,
    iteration: Option<&str>,
    filter: &WorkFilter,
) -> Result<PlanningView, PlanningError> {
    let owned_refs = scope_slice(authorized, scope);
    let owned: Vec<WorkTaskInput> = owned_refs.into_iter().cloned().collect();
    let selected: Vec<WorkTaskInput> = owned
        .iter()
        .filter(|task| filter.matches(task))
        .cloned()
        .collect();

    let mode_owned: Vec<WorkTaskInput> = match iteration {
        Some(wanted) => {
            let wanted = wanted.trim();
            selected
                .iter()
                .filter(|task| {
                    task.planning_state == PLANNING_STATE_KNOWN
                        && task
                            .iteration
                            .as_deref()
                            .is_some_and(|value| eq_ci(value, wanted))
                })
                .cloned()
                .collect()
        }
        None => selected.clone(),
    };

    for cycle in find_link_cycles(&mode_owned) {
        return Err(PlanningError::Cycle {
            kind: if cycle.kind == "parent" {
                "parent"
            } else {
                "dependency"
            },
            path: cycle.path,
        });
    }

    let children = children_map(&mode_owned);
    let statuses: Vec<String> = {
        let mut out: Vec<String> = Vec::new();
        for status in configured_statuses {
            let trimmed = status.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !out.iter().any(|existing| eq_ci(existing, trimmed)) {
                out.push(trimmed.to_string());
            }
        }
        out
    };
    let terminal = terminal_status
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let (mode, iteration_field, groups, explanation) = match iteration {
        Some(wanted) => {
            let wanted = wanted.trim().to_string();
            let mut groups = Vec::new();
            let mut grouped_ids: BTreeSet<String> = BTreeSet::new();
            for status in &statuses {
                let class = if terminal
                    .as_deref()
                    .is_some_and(|terminal| eq_ci(terminal, status))
                {
                    "completed"
                } else {
                    "pending"
                };
                let members: Vec<&WorkTaskInput> = mode_owned
                    .iter()
                    .filter(|task| eq_ci(&task.status, status))
                    .inspect(|task| {
                        grouped_ids.insert(task.id.clone());
                    })
                    .collect();
                let why = if class == "completed" {
                    format!(
                        "status equals the configured terminal status '{status}': completed work of iteration '{wanted}'"
                    )
                } else {
                    format!(
                        "status equals the configured status '{status}': pending work of iteration '{wanted}'"
                    )
                };
                groups.push(group(
                    status.clone(),
                    "status",
                    Some(status.clone()),
                    Some(wanted.clone()),
                    class,
                    why,
                    &mode_owned,
                    &owned,
                    &children,
                    &statuses,
                    terminal.as_deref(),
                    members,
                ));
            }
            let mut unconfigured: BTreeMap<String, Vec<&WorkTaskInput>> = BTreeMap::new();
            for task in &mode_owned {
                if !grouped_ids.contains(&task.id) {
                    unconfigured
                        .entry(task.status.clone())
                        .or_default()
                        .push(task);
                }
            }
            let mut unconfigured_keys: Vec<&String> = unconfigured.keys().collect();
            unconfigured_keys.sort_by(|left, right| {
                left.to_lowercase()
                    .cmp(&right.to_lowercase())
                    .then(left.cmp(right))
            });
            for key in unconfigured_keys {
                let members = unconfigured.get(key).cloned().unwrap_or_default();
                groups.push(group(
                    key.clone(),
                    "unconfigured-status",
                    None,
                    Some(wanted.clone()),
                    "unconfigured",
                    format!(
                        "status '{key}' is not one of the configured statuses; shown as written, neither pending nor completed (iteration '{wanted}')"
                    ),
                    &mode_owned,
                    &owned,
                    &children,
                    &statuses,
                    terminal.as_deref(),
                    members,
                ));
            }
            let terminal_note = match &terminal {
                Some(terminal) => format!(
                    ", and completed alone means the configured terminal status '{terminal}'"
                ),
                None => {
                    ", and no terminal status is configured, so nothing is classified completed"
                        .to_string()
                }
            };
            let explanation = format!(
                "scope {}/{}/{}: tasks whose known planning iteration equals '{wanted}' (case-insensitive), grouped by configured project status in configuration order{terminal_note}; tasks without an iteration are not listed here (see the backlog view); tasks from other scopes never appear",
                scope.account,
                scope.project_id.as_deref().unwrap_or("-"),
                scope.source_id,
            );
            ("iteration", Some(wanted), groups, explanation)
        }
        None => {
            let mut groups = Vec::new();
            let mut by_iteration: BTreeMap<String, (String, Vec<&WorkTaskInput>)> = BTreeMap::new();
            let mut unassigned: Vec<&WorkTaskInput> = Vec::new();
            let mut not_interpreted: Vec<&WorkTaskInput> = Vec::new();
            for task in &mode_owned {
                if task.planning_state == PLANNING_STATE_UNKNOWN_VERSION
                    || task.planning_state == PLANNING_STATE_UNPARSEABLE
                {
                    not_interpreted.push(task);
                } else if let Some(iteration) = &task.iteration {
                    let key = iteration.trim().to_lowercase();
                    let entry = by_iteration
                        .entry(key)
                        .or_insert_with(|| (iteration.trim().to_string(), Vec::new()));
                    // The display spelling follows the first task
                    // by identifier, not discovery order.
                    if task.id
                        < entry
                            .1
                            .first()
                            .map_or("~".to_string(), |first| first.id.clone())
                    {
                        entry.0 = iteration.trim().to_string();
                    }
                    entry.1.push(task);
                } else {
                    unassigned.push(task);
                }
            }
            let mut iteration_keys: Vec<String> = by_iteration.keys().cloned().collect();
            iteration_keys.sort();
            for key in iteration_keys {
                let (display, members) = by_iteration.get(&key).cloned().unwrap_or_default();
                groups.push(group(
                    display.clone(),
                    "iteration",
                    None,
                    Some(display.clone()),
                    "mixed",
                    format!(
                        "known planning iteration equals '{display}'; items keep their configured status and pending/completed class individually"
                    ),
                    &mode_owned,
                    &owned,
                    &children,
                    &statuses,
                    terminal.as_deref(),
                    members,
                ));
            }
            groups.push(group(
                "unassigned",
                "unassigned",
                None,
                None,
                "unassigned",
                "no planning iteration assigned (absent or empty known extension); shown separately and never presented as any principal's own work",
                &mode_owned,
                &owned,
                &children,
                &statuses,
                terminal.as_deref(),
                unassigned,
            ));
            groups.push(group(
                "planning-not-interpreted",
                "planning-not-interpreted",
                None,
                None,
                "not-interpreted",
                "portable extension declares an unsupported version or could not be parsed; planning fields are not interpreted and the task is never grouped as unassigned",
                &mode_owned,
                &owned,
                &children,
                &statuses,
                terminal.as_deref(),
                not_interpreted,
            ));
            let terminal_note = match &terminal {
                Some(terminal) => {
                    format!("; completed means the configured terminal status '{terminal}'")
                }
                None => "; no terminal status is configured, so nothing is classified completed"
                    .to_string(),
            };
            let explanation = format!(
                "scope {}/{}/{}: every selected task grouped by its known planning iteration{terminal_note}; tasks without iteration are listed under 'unassigned'; tasks whose extension was not interpreted are listed separately; tasks from other scopes never appear",
                scope.account,
                scope.project_id.as_deref().unwrap_or("-"),
                scope.source_id,
            );
            ("backlog", None, groups, explanation)
        }
    };

    let total_items = groups.iter().map(|entry| entry.item_count).sum();
    Ok(PlanningView {
        schema_version: PLANNING_SCHEMA_VERSION,
        mode: mode.to_string(),
        iteration: iteration_field,
        scope: scope.clone(),
        configured_statuses: statuses,
        terminal_status: terminal,
        grouping_explanation: explanation,
        groups,
        total_items,
        absent_data: ABSENT_PLANNING_DATA
            .iter()
            .map(|value| value.to_string())
            .collect(),
    })
}

/// Native hierarchy of one task: ancestors and descendants over
/// `parent_task_id` links, kept apart from its direct
/// dependencies and dependents. Fails with
/// [`PlanningError::NotFound`] when the task is not in the
/// authorized slice for `scope`, and with
/// [`PlanningError::Cycle`] when the hierarchy is circular.
pub fn build_hierarchy_view(
    authorized: &[WorkTaskInput],
    scope: &ExperienceScope,
    task_id: &str,
    terminal_status: Option<&str>,
) -> Result<HierarchyView, PlanningError> {
    let owned_refs = scope_slice(authorized, scope);
    let owned: Vec<WorkTaskInput> = owned_refs.into_iter().cloned().collect();
    let Some(task) = resolve_in_slice(task_id, &owned) else {
        return Err(PlanningError::NotFound);
    };
    let task = task.clone();

    // Ancestors, nearest parent first, with cycle rejection.
    let mut ancestors: Vec<String> = Vec::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    seen.insert(task.id.clone(), 0);
    let mut cursor = task.clone();
    loop {
        let Some(parent_id) = cursor.parent_task_id.clone() else {
            break;
        };
        let Some(parent) = resolve_in_slice(&parent_id, &owned) else {
            break;
        };
        if let Some(&position) = seen.get(&parent.id) {
            let mut path = vec![task.id.clone()];
            path.extend(ancestors.iter().cloned());
            path.push(parent.id.clone());
            let _ = position;
            return Err(PlanningError::Cycle {
                kind: "parent",
                path,
            });
        }
        seen.insert(parent.id.clone(), ancestors.len() + 1);
        ancestors.push(parent.id.clone());
        cursor = parent.clone();
    }

    // Descendants over derived children, with cycle rejection.
    let children = children_map(&owned);
    let mut descendants: Vec<String> = Vec::new();
    let mut visited: BTreeSet<String> = BTreeSet::from([task.id.clone()]);
    let mut queue: VecDeque<String> = VecDeque::new();
    queue.push_back(task.id.clone());
    let mut parent_of: BTreeMap<String, String> = BTreeMap::new();
    while let Some(current) = queue.pop_front() {
        for child in children.get(&current).cloned().unwrap_or_default() {
            if visited.contains(&child) {
                let mut path = vec![child.clone()];
                let mut step = current.clone();
                path.push(step.clone());
                while step != child {
                    match parent_of.get(&step) {
                        Some(parent) => {
                            step = parent.clone();
                            path.push(step.clone());
                        }
                        None => break,
                    }
                }
                path.reverse();
                return Err(PlanningError::Cycle {
                    kind: "parent",
                    path,
                });
            }
            visited.insert(child.clone());
            parent_of.insert(child.clone(), current.clone());
            descendants.push(child.clone());
            queue.push_back(child);
        }
    }
    descendants.sort();

    // A dependency cycle through this task also rejects the view:
    // the link graph the caller asked to navigate is not sound.
    if let Some(path) = find_dependency_cycle(&owned) {
        if path.iter().any(|member| member == &task.id) {
            return Err(PlanningError::Cycle {
                kind: "dependency",
                path,
            });
        }
    }

    let mut dependents: Vec<String> = owned
        .iter()
        .filter(|candidate| {
            candidate.dependencies.iter().any(|dependency| {
                resolve_in_slice(dependency, &owned).is_some_and(|target| target.id == task.id)
            })
        })
        .map(|candidate| candidate.id.clone())
        .collect();
    dependents.sort();
    dependents.dedup();

    Ok(HierarchyView {
        schema_version: PLANNING_SCHEMA_VERSION,
        scope: scope.clone(),
        task_id: task.id.clone(),
        parent_task_id: task.parent_task_id.clone(),
        children_task_ids: children.get(&task.id).cloned().unwrap_or_default(),
        ancestors,
        descendants,
        dependencies: dependency_refs(&task, &owned, terminal_status),
        dependents,
        explanation: format!(
            "hierarchy follows only native parent links (ancestors nearest-first, descendants derived from children); dependencies and dependents are the separate native dependency links and never imply parentage"
        ),
    })
}

/// Native hierarchy of one task within an authorized scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HierarchyView {
    /// DTO schema version.
    pub schema_version: u32,
    /// Scope the view was assembled for.
    pub scope: ExperienceScope,
    /// Canonical task identifier.
    pub task_id: String,
    /// Native parent as written, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    /// Direct children in the authorized slice, sorted.
    pub children_task_ids: Vec<String>,
    /// Ancestor chain, nearest parent first.
    pub ancestors: Vec<String>,
    /// Every descendant in the authorized slice, sorted.
    pub descendants: Vec<String>,
    /// Direct dependencies resolved against the slice.
    pub dependencies: Vec<DependencyRef>,
    /// Tasks of the slice that directly depend on this task.
    pub dependents: Vec<String>,
    /// How hierarchy was distinguished from dependencies.
    pub explanation: String,
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::experience::{ExperienceScope, WorkFilter, PLANNING_STATE_ABSENT};

    fn scope(account: &str, source: &str) -> ExperienceScope {
        ExperienceScope::new(account, None, source).expect("scope")
    }

    fn task(id: &str, status: &str, scope: &ExperienceScope) -> WorkTaskInput {
        WorkTaskInput {
            id: id.to_string(),
            title: format!("Title {id}"),
            status: status.to_string(),
            assignees: Vec::new(),
            labels: Vec::new(),
            milestone: None,
            scope: scope.clone(),
            team: None,
            work_type: None,
            iteration: None,
            planning_state: PLANNING_STATE_ABSENT.to_string(),
            parent_task_id: None,
            dependencies: Vec::new(),
        }
    }

    fn planned(task: &mut WorkTaskInput, iteration: &str) {
        task.iteration = Some(iteration.to_string());
        task.planning_state = PLANNING_STATE_KNOWN.to_string();
    }

    fn statuses() -> Vec<String> {
        vec![
            "To Do".to_string(),
            "In Progress".to_string(),
            "Done".to_string(),
        ]
    }

    #[test]
    fn iteration_view_groups_by_configured_statuses_without_scope_leak() {
        let mine = scope("acme", "src-a");
        let foreign = scope("acme", "src-b");
        let mut one = task("TASK-1", "To Do", &mine);
        planned(&mut one, "2026-12");
        let mut two = task("TASK-2", "Done", &mine);
        planned(&mut two, "2026-12");
        let mut three = task("TASK-3", "Custom State", &mine);
        planned(&mut three, "2026-12");
        let mut alien = task("TASK-9", "To Do", &foreign);
        planned(&mut alien, "2026-12");
        let corpus = vec![one, two, three, alien];
        let view = build_planning_view(
            &corpus,
            &mine,
            &statuses(),
            Some("Done"),
            Some("2026-12"),
            &WorkFilter::default(),
        )
        .expect("iteration view");
        assert_eq!(view.total_items, 3);
        let by_key: BTreeMap<&str, &PlanningGroup> = view
            .groups
            .iter()
            .map(|entry| (entry.key.as_str(), entry))
            .collect();
        assert_eq!(by_key["To Do"].class, "pending");
        assert_eq!(by_key["To Do"].item_count, 1);
        assert_eq!(by_key["Done"].class, "completed");
        assert_eq!(by_key["Done"].items[0].task_id, "TASK-2");
        assert_eq!(by_key["In Progress"].item_count, 0);
        assert_eq!(by_key["Custom State"].kind, "unconfigured-status");
        assert_eq!(by_key["Custom State"].items[0].status_class, "unconfigured");
        assert!(view.absent_data.iter().any(|entry| entry == "storyPoints"));
        assert!(view.grouping_explanation.contains("src-a"));
        assert!(!view.grouping_explanation.contains("src-b"));
    }

    #[test]
    fn backlog_view_shows_unassigned_and_not_interpreted_separately() {
        let mine = scope("acme", "src-a");
        let mut assigned = task("TASK-1", "To Do", &mine);
        planned(&mut assigned, "2026-12");
        let plain = task("TASK-2", "To Do", &mine);
        let mut unknown = task("TASK-3", "To Do", &mine);
        unknown.planning_state = PLANNING_STATE_UNKNOWN_VERSION.to_string();
        let corpus = vec![assigned, plain, unknown];
        let view = build_planning_view(
            &corpus,
            &mine,
            &statuses(),
            Some("Done"),
            None,
            &WorkFilter::default(),
        )
        .expect("backlog view");
        assert_eq!(view.mode, "backlog");
        let by_key: BTreeMap<&str, &PlanningGroup> = view
            .groups
            .iter()
            .map(|entry| (entry.key.as_str(), entry))
            .collect();
        assert_eq!(by_key["2026-12"].item_count, 1);
        assert_eq!(by_key["unassigned"].items[0].task_id, "TASK-2");
        assert_eq!(
            by_key["planning-not-interpreted"].items[0].task_id,
            "TASK-3"
        );
        assert_eq!(view.total_items, 3);
    }

    #[test]
    fn hierarchy_distinguishes_parent_from_dependencies() {
        let mine = scope("acme", "src-a");
        let parent = task("TASK-1", "To Do", &mine);
        let mut child = task("TASK-2", "To Do", &mine);
        child.parent_task_id = Some("TASK-1".to_string());
        child.dependencies = vec!["TASK-3".to_string(), "TASK-99".to_string()];
        let blocker = task("TASK-3", "Done", &mine);
        let corpus = vec![parent, child, blocker];
        let view =
            build_hierarchy_view(&corpus, &mine, "TASK-2", Some("Done")).expect("hierarchy view");
        assert_eq!(view.parent_task_id.as_deref(), Some("TASK-1"));
        assert_eq!(view.ancestors, vec!["TASK-1".to_string()]);
        assert_eq!(view.dependencies.len(), 2);
        assert_eq!(view.dependencies[0].state, "resolved-completed");
        assert_eq!(view.dependencies[1].state, "not-in-authorized-slice");
        assert!(!view
            .dependencies
            .iter()
            .any(|dep| dep.resolved_task_id.as_deref() == Some("TASK-1")));
        let parent_view =
            build_hierarchy_view(&corpus, &mine, "TASK-1", Some("Done")).expect("parent hierarchy");
        assert_eq!(parent_view.children_task_ids, vec!["TASK-2".to_string()]);
        assert_eq!(parent_view.descendants, vec!["TASK-2".to_string()]);
        assert!(parent_view.dependencies.is_empty());
        let blocker_view = build_hierarchy_view(&corpus, &mine, "TASK-3", Some("Done"))
            .expect("blocker hierarchy");
        assert_eq!(blocker_view.dependents, vec!["TASK-2".to_string()]);
        assert!(blocker_view.children_task_ids.is_empty());
    }

    #[test]
    fn parent_and_dependency_cycles_are_rejected_with_paths() {
        let mine = scope("acme", "src-a");
        let mut first = task("TASK-1", "To Do", &mine);
        first.parent_task_id = Some("TASK-2".to_string());
        let mut second = task("TASK-2", "To Do", &mine);
        second.parent_task_id = Some("TASK-1".to_string());
        planned(&mut first, "2026-12");
        planned(&mut second, "2026-12");
        let corpus = vec![first, second];
        let error = build_planning_view(
            &corpus,
            &mine,
            &statuses(),
            Some("Done"),
            Some("2026-12"),
            &WorkFilter::default(),
        )
        .expect_err("cyclic iteration view must fail");
        assert!(
            error.to_string().contains("circular parent link"),
            "{error}"
        );
        assert!(error.to_string().contains("TASK-1"), "{error}");

        let mut dep_a = task("TASK-1", "To Do", &mine);
        dep_a.dependencies = vec!["TASK-2".to_string()];
        let mut dep_b = task("TASK-2", "To Do", &mine);
        dep_b.dependencies = vec!["TASK-1".to_string()];
        planned(&mut dep_a, "2026-12");
        planned(&mut dep_b, "2026-12");
        let dep_corpus = vec![dep_a, dep_b];
        let error = build_hierarchy_view(&dep_corpus, &mine, "TASK-1", Some("Done"))
            .expect_err("cyclic dependency hierarchy must fail");
        assert!(
            error.to_string().contains("circular dependency link"),
            "{error}"
        );
        assert_eq!(
            cyclic_task_ids(&dep_corpus),
            BTreeSet::from(["TASK-1".to_string(), "TASK-2".to_string()])
        );
    }

    #[test]
    fn bulk_preview_keeps_conflicts_per_task_and_is_idempotent_input() {
        let mine = scope("acme", "src-a");
        let foreign = scope("acme", "src-b");
        let open = task("TASK-1", "To Do", &mine);
        let mut done_task = task("TASK-2", "Done", &mine);
        planned(&mut done_task, "2026-11");
        let mut already = task("TASK-3", "To Do", &mine);
        planned(&mut already, "2026-12");
        let mut alien = task("TASK-4", "To Do", &foreign);
        planned(&mut alien, "2026-11");
        let mut cyclic = task("TASK-5", "To Do", &mine);
        cyclic.parent_task_id = Some("TASK-6".to_string());
        planned(&mut cyclic, "2026-11");
        let mut cyclic_partner = task("TASK-6", "To Do", &mine);
        cyclic_partner.parent_task_id = Some("TASK-5".to_string());
        planned(&mut cyclic_partner, "2026-11");
        let corpus = vec![open, done_task, already, alien, cyclic, cyclic_partner];
        let requested: Vec<String> = ["TASK-1", "TASK-2", "TASK-3", "TASK-4", "TASK-5", "TASK-99"]
            .iter()
            .map(|value| value.to_string())
            .collect();
        let preview =
            preview_bulk_iteration_change(&corpus, &mine, &requested, "2026-12", Some("Done"))
                .expect("bulk preview");
        let by_id: BTreeMap<&str, &BulkPreviewEntry> = preview
            .entries
            .iter()
            .map(|entry| (entry.task_id.as_str(), entry))
            .collect();
        assert_eq!(by_id["TASK-1"].action, "apply");
        assert_eq!(by_id["TASK-2"].action, "conflict");
        assert!(by_id["TASK-2"]
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("completed"));
        assert_eq!(by_id["TASK-3"].action, "unchanged");
        assert_eq!(by_id["TASK-3"].from_iteration.as_deref(), Some("2026-12"));
        // Foreign-scope and absent ids answer identically.
        assert_eq!(by_id["TASK-4"].action, "conflict");
        assert_eq!(by_id["TASK-99"].action, "conflict");
        assert_eq!(by_id["TASK-4"].reason, by_id["TASK-99"].reason);
        assert_eq!(by_id["TASK-5"].action, "conflict");
        assert!(by_id["TASK-5"]
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("circular"));
        // An empty target is malformed input, not a silent no-op.
        let error = preview_bulk_iteration_change(&corpus, &mine, &requested, "  ", Some("Done"))
            .expect_err("empty target must fail");
        assert!(error.to_string().contains("planning.iteration"), "{error}");
    }

    #[test]
    fn filter_matches_planning_clauses() {
        let mine = scope("acme", "src-a");
        let mut planned_task = task("TASK-1", "To Do", &mine);
        planned_task.team = Some("Core".to_string());
        planned(&mut planned_task, "2026-12");
        let plain = task("TASK-2", "To Do", &mine);
        let corpus = vec![planned_task, plain];
        let by_team = WorkFilter {
            team: Some("core".to_string()),
            ..WorkFilter::default()
        };
        let hits: Vec<&str> = corpus
            .iter()
            .filter(|entry| by_team.matches(entry))
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(hits, vec!["TASK-1"]);
        let unassigned = WorkFilter {
            unassigned_iteration_only: true,
            ..WorkFilter::default()
        };
        let hits: Vec<&str> = corpus
            .iter()
            .filter(|entry| unassigned.matches(entry))
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(hits, vec!["TASK-2"]);
    }
}
