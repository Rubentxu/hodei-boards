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
//!
//! The implementation is split by reason to change into private
//! submodules: `groups` (per-item and per-group construction),
//! `iteration` (the iteration/backlog `PlanningView` and its
//! grouping branches) and `bulk_preview` (the per-task preview
//! of a bulk iteration change). This facade keeps the error
//! type, the shared link/cycle/dependency rules, the hierarchy
//! view and the re-exports at the original `planning::` paths;
//! each public entry point stays the single coordinator of its
//! scope slice, cycle check and grouping or preview steps.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use serde::{Deserialize, Serialize};

mod bulk_preview;
mod dependency_flow;
mod groups;
mod iteration;

pub use bulk_preview::{preview_bulk_iteration_change, BulkPreview, BulkPreviewEntry};
pub use dependency_flow::{
    add_dependency_link, build_dependency_flow_view, complete_dependency_prerequisite,
    flow_node_key, DependencyEligibility, DependencyFlowNodeRef, DependencyFlowUpdate,
    DependencyFlowView, FlowSourcePolicy, FLOW_DEP_NOT_IN_SLICE, FLOW_DEP_RESOLVED_COMPLETED,
    FLOW_DEP_RESOLVED_NOT_COMPLETED,
};
pub use groups::{PlanningGroup, PlanningItem};
pub use iteration::{build_planning_view, PlanningView};

use crate::experience::{eq_ci, ExperienceScope, WorkTaskInput};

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
    /// The source does not support editing relations; write is blocked.
    ReadOnlySource {
        /// Source identifier that refused the write.
        source_id: String,
        /// Plain explanation of why editing is blocked.
        reason: String,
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
            Self::ReadOnlySource { source_id, reason } => {
                write!(f, "read-only source '{source_id}': {reason}")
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::experience::{
        ExperienceScope, WorkFilter, PLANNING_STATE_ABSENT, PLANNING_STATE_KNOWN,
        PLANNING_STATE_UNKNOWN_VERSION,
    };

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

    #[test]
    fn dependency_flow_updates_both_endpoints_with_task_why_parity() {
        // Mirrors Studio flujo.png: ND-101 -> HOD-101 -> HOD-116, plus an unrelated PK-101.
        let nd_scope = scope("acme", "nextdraw");
        let hod_scope = scope("acme", "hodei-boards");
        let pk_scope = scope("acme", "pipelinek");

        let nd_101 = task("ND-101", "To Do", &nd_scope);
        let mut hod_101 = task("HOD-101", "To Do", &hod_scope);
        hod_101.dependencies = vec!["acme/nextdraw/-/ND-101".to_string()];
        let mut hod_116 = task("HOD-116", "To Do", &hod_scope);
        hod_116.dependencies = vec!["HOD-101".to_string()];
        let pk_101 = task("PK-101", "To Do", &pk_scope);

        let policies = vec![
            FlowSourcePolicy::read_write(nd_scope.clone(), Some("To Do"), Some("Done")),
            FlowSourcePolicy::read_write(hod_scope.clone(), Some("To Do"), Some("Done")),
            FlowSourcePolicy::read_write(pk_scope.clone(), Some("To Do"), Some("Done")),
        ];
        let corpus = vec![nd_101, hod_101, hod_116, pk_101];

        let before = build_dependency_flow_view(&corpus, &policies, &hod_scope, "HOD-101")
            .expect("flow view before completing ND-101");
        assert_eq!(before.prerequisites.len(), 1);
        assert_eq!(before.prerequisites[0].state, FLOW_DEP_RESOLVED_NOT_COMPLETED);
        assert_eq!(before.dependents.len(), 1);
        assert_eq!(before.dependents[0].task_id.as_deref(), Some("HOD-116"));
        assert!(before.eligibility.is_blocked);
        assert!(!before.eligibility.is_ready);
        assert!(!before.eligibility.eligible);
        assert_eq!(before.eligibility.visible_blocking_dependencies, vec!["ND-101"]);
        assert!(before.eligibility.reasons.contains(&"blocked-by-dependencies".to_string()));
        assert_eq!(
            before.eligibility.resume_condition,
            "finish blocking dependencies first"
        );
        assert!(before.eligibility.suggestion_does_not_reserve);

        // Completing prerequisite ND-101 updates BOTH endpoints and recomputes only the affected subgraph.
        let update = complete_dependency_prerequisite(&corpus, &policies, &nd_scope, "ND-101")
            .expect("complete ND-101");
        assert_eq!(
            update.affected_task_ids,
            vec![
                flow_node_key(&hod_scope, "HOD-101"),
                flow_node_key(&hod_scope, "HOD-116"),
                flow_node_key(&nd_scope, "ND-101"),
            ]
        );
        assert!(!update.views.contains_key(&flow_node_key(&pk_scope, "PK-101")));

        let nd_after = &update.views[&flow_node_key(&nd_scope, "ND-101")];
        assert_eq!(nd_after.selected.state, FLOW_DEP_RESOLVED_COMPLETED);
        assert!(nd_after.eligibility.reasons.contains(&"terminal-or-archived".to_string()));
        assert_eq!(
            nd_after.eligibility.resume_condition,
            "none; task is terminal or archived"
        );

        let hod_after = &update.views[&flow_node_key(&hod_scope, "HOD-101")];
        assert_eq!(hod_after.prerequisites[0].state, FLOW_DEP_RESOLVED_COMPLETED);
        assert!(!hod_after.eligibility.is_blocked);
        assert!(hod_after.eligibility.is_ready);
        assert!(hod_after.eligibility.eligible);
        assert!(hod_after.eligibility.visible_blocking_dependencies.is_empty());
        assert_eq!(hod_after.eligibility.hidden_or_missing_dependencies, 0);
        assert!(hod_after.eligibility.reasons.contains(&"dependencies-resolved".to_string()));
        assert_eq!(
            hod_after.eligibility.resume_condition,
            "may claim now; a confirmed claim is still required before mutating"
        );
        assert_eq!(hod_after.eligibility.dependents_count, 1);
    }

    #[test]
    fn dependency_flow_rejects_inverse_cycle_without_persisting_change() {
        let nd_scope = scope("acme", "nextdraw");
        let hod_scope = scope("acme", "hodei-boards");

        let nd_101 = task("ND-101", "To Do", &nd_scope);
        let mut hod_101 = task("HOD-101", "To Do", &hod_scope);
        hod_101.dependencies = vec!["acme/nextdraw/-/ND-101".to_string()];

        let policies = vec![
            FlowSourcePolicy::read_write(nd_scope.clone(), Some("To Do"), Some("Done")),
            FlowSourcePolicy::read_write(hod_scope.clone(), Some("To Do"), Some("Done")),
        ];
        let corpus = vec![nd_101, hod_101];
        let snapshot = corpus.clone();

        let err = add_dependency_link(
            &corpus,
            &policies,
            &nd_scope,
            "ND-101",
            "acme/hodei-boards/-/HOD-101",
        )
        .expect_err("inverse link must fail with cycle");

        match err {
            PlanningError::Cycle { kind, path } => {
                assert_eq!(kind, "dependency");
                assert!(path.iter().any(|node| node.contains("ND-101")));
                assert!(path.iter().any(|node| node.contains("HOD-101")));
                assert_eq!(path.first(), path.last());
            }
            other => panic!("expected Cycle error, got {other:?}"),
        }
        // Original slice is completely untouched.
        assert_eq!(corpus, snapshot);
        assert!(corpus[0].dependencies.is_empty());
    }

    #[test]
    fn dependency_flow_hides_title_and_metadata_of_invisible_references() {
        let hod_scope = scope("acme", "hodei-boards");
        let mut hod_101 = task("HOD-101", "To Do", &hod_scope);
        hod_101.dependencies = vec!["acme/secret-src/-/SEC-999".to_string()];

        let policies = vec![FlowSourcePolicy::read_write(
            hod_scope.clone(),
            Some("To Do"),
            Some("Done"),
        )];
        let corpus = vec![hod_101];

        let view = build_dependency_flow_view(&corpus, &policies, &hod_scope, "HOD-101")
            .expect("flow view with hidden reference");
        assert_eq!(view.prerequisites.len(), 1);
        let hidden = &view.prerequisites[0];
        assert!(!hidden.visible);
        assert_eq!(hidden.state, FLOW_DEP_NOT_IN_SLICE);
        assert!(hidden.scope.is_none());
        assert!(hidden.task_id.is_none());
        assert!(hidden.title.is_none());
        assert!(hidden.status.is_none());
        assert!(hidden.assignees.is_empty());
        assert!(hidden.can_edit_relations.is_none());

        let json = serde_json::to_value(hidden).expect("serialize hidden ref");
        assert!(json.get("title").is_none());
        assert!(json.get("status").is_none());
        assert!(json.get("assignees").is_none());
        assert!(json.get("scope").is_none());
        assert!(json.get("taskId").is_none());
        assert!(json.get("canEditRelations").is_none());

        assert_eq!(view.eligibility.hidden_or_missing_dependencies, 1);
        assert!(view.eligibility.is_blocked);
        assert!(!view.eligibility.eligible);
        assert!(view
            .eligibility
            .reasons
            .contains(&"hidden-or-missing-dependencies".to_string()));
        assert_eq!(
            view.eligibility.resume_condition,
            "resolve visibility of hidden or missing dependencies"
        );
    }

    #[test]
    fn dependency_flow_blocks_writes_on_read_only_source() {
        let fed_scope = scope("acme", "federated-ro");
        let hod_scope = scope("acme", "hodei-boards");

        let fed_task = task("FED-1", "To Do", &fed_scope);
        let hod_task = task("HOD-101", "To Do", &hod_scope);

        let policies = vec![
            FlowSourcePolicy::read_only(fed_scope.clone(), Some("To Do"), Some("Done")),
            FlowSourcePolicy::read_write(hod_scope.clone(), Some("To Do"), Some("Done")),
        ];
        let corpus = vec![fed_task, hod_task];

        let view = build_dependency_flow_view(&corpus, &policies, &fed_scope, "FED-1")
            .expect("read-only flow view should still be readable");
        assert!(!view.can_edit_relations);
        assert!(view
            .read_only_reason
            .as_deref()
            .unwrap_or_default()
            .contains("read-only"));

        let link_err = add_dependency_link(
            &corpus,
            &policies,
            &fed_scope,
            "FED-1",
            "acme/hodei-boards/-/HOD-101",
        )
        .expect_err("read-only source must block link creation");
        assert!(matches!(link_err, PlanningError::ReadOnlySource { .. }));

        let complete_err =
            complete_dependency_prerequisite(&corpus, &policies, &fed_scope, "FED-1")
                .expect_err("read-only source must block status completion");
        assert!(matches!(
            complete_err,
            PlanningError::ReadOnlySource { .. }
        ));
    }
}
