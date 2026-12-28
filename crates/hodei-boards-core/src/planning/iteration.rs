//! Iteration and backlog planning view (HDB-184): grouping of
//! the selected slice by configured status (iteration mode)
//! or by known iteration (backlog mode).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::experience::{
    eq_ci, ExperienceScope, WorkFilter, WorkTaskInput, PLANNING_STATE_KNOWN,
    PLANNING_STATE_UNKNOWN_VERSION, PLANNING_STATE_UNPARSEABLE,
};

use super::groups::{self, PlanningGroup};
use super::{
    children_map, find_link_cycles, scope_slice, PlanningError, ABSENT_PLANNING_DATA,
    PLANNING_SCHEMA_VERSION,
};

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
                groups.push(groups::group(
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
                groups.push(groups::group(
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
                groups.push(groups::group(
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
            groups.push(groups::group(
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
            groups.push(groups::group(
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
