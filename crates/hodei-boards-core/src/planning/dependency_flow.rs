//! Cross-project dependency flow traversal and incremental updates
//! (HDB-245 / UXLAB-S03).
//!
//! Pure rules over an already-authorized slice of tasks across one or
//! more projects/sources:
//! - Resolves direct prerequisites (`dependencies`) and direct
//!   dependents (unlocks) across sources without leaking titles or
//!   metadata for references outside the authorized slice.
//! - Uses [`crate::portfolio::GlobalReference`] for cross-source
//!   references (`account/source/project-or-dash/task`, `boards://...`,
//!   or global HRN ids); bare references resolve only inside the owning
//!   task's source.
//! - Produces an eligibility explanation aligned with `task.why`
//!   (`isReady`, `isBlocked`, `visibleBlockingDependencies`,
//!   `hiddenOrMissingDependencies`, `dependents`, `dependentsCount`,
//!   `eligible`, `reasons`, `resumeCondition`).
//! - Blocks relation writes when a source policy declares read-only
//!   capabilities ([`SourceCapabilities`]).
//! - Rejects circular links across sources with [`PlanningError::Cycle`]
//!   without returning or mutating any updated state.
//! - Recomputes only the affected connected subgraph (never unrelated
//!   projects/tasks).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::experience::{eq_ci, ExperienceScope, WorkTaskInput};
use crate::portfolio::GlobalReference;
use crate::registry::SourceCapabilities;

use super::{PlanningError, PLANNING_SCHEMA_VERSION};

/// Dependency state: resolved and completed in its owning source.
pub const FLOW_DEP_RESOLVED_COMPLETED: &str = "resolved-completed";
/// Dependency state: resolved and not yet completed in its owning source.
pub const FLOW_DEP_RESOLVED_NOT_COMPLETED: &str = "resolved-not-completed";
/// Dependency state: absent, withheld or ambiguous in the authorized
/// slice (uniform absence; never leaks title or metadata).
pub const FLOW_DEP_NOT_IN_SLICE: &str = "not-in-authorized-slice";

/// Per-source policy supplying status semantics and editability for
/// cross-project dependency flow operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowSourcePolicy {
    /// Scope this policy governs.
    pub scope: ExperienceScope,
    /// Optional configured initial status for `task.why` readiness parity.
    pub initial_status: Option<String>,
    /// Optional configured terminal status marking completion.
    pub terminal_status: Option<String>,
    /// Whether this source supports editing relations through Boards.
    pub capabilities: SourceCapabilities,
}

impl FlowSourcePolicy {
    /// Builds a read-write policy for an owned editable source.
    #[must_use]
    pub fn read_write(
        scope: ExperienceScope,
        initial_status: Option<impl Into<String>>,
        terminal_status: Option<impl Into<String>>,
    ) -> Self {
        Self {
            scope,
            initial_status: initial_status.map(Into::into),
            terminal_status: terminal_status.map(Into::into),
            capabilities: SourceCapabilities::read_write(),
        }
    }

    /// Builds a read-only policy for a federated or view-only source
    /// that does not support editing relations.
    #[must_use]
    pub fn read_only(
        scope: ExperienceScope,
        initial_status: Option<impl Into<String>>,
        terminal_status: Option<impl Into<String>>,
    ) -> Self {
        Self {
            scope,
            initial_status: initial_status.map(Into::into),
            terminal_status: terminal_status.map(Into::into),
            capabilities: SourceCapabilities::read_only(),
        }
    }
}

/// One node in a dependency flow view (`prerequisites`, `selected`, or
/// `dependents`).
///
/// When `visible` is `false`, `scope`, `task_id`, `title`, `status`,
/// `assignees`, and `can_edit_relations` are guaranteed absent so a
/// non-visible reference never exposes title or metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyFlowNodeRef {
    /// Reference string as written on the owning task (or the task id
    /// for the selected node and visible dependents).
    pub written_ref: String,
    /// Whether the target resolved uniquely inside the authorized slice.
    pub visible: bool,
    /// Canonical owning scope when visible; `None` when hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ExperienceScope>,
    /// Canonical task identifier when visible; `None` when hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Task title when visible; `None` when hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Task status when visible; `None` when hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Human assignees when visible; empty when hidden.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    /// `resolved-completed`, `resolved-not-completed`, or
    /// `not-in-authorized-slice`.
    pub state: String,
    /// Whether the owning source allows editing relations, when visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_edit_relations: Option<bool>,
}

/// Eligibility explanation for a node in the dependency flow view,
/// aligned with `task.why` (`EligibilityReport`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyEligibility {
    /// Canonical task identifier.
    pub task_id: String,
    /// Task status as written.
    pub status: String,
    /// Baseline readiness (dependencies resolved and initial status).
    pub is_ready: bool,
    /// Baseline blocked flag (unfinished or hidden/missing dependencies).
    pub is_blocked: bool,
    /// Visible unfinished dependency identifiers (never hidden ones).
    pub visible_blocking_dependencies: Vec<String>,
    /// Count of dependencies with no visible resolution; their titles
    /// and metadata are never exposed.
    pub hidden_or_missing_dependencies: usize,
    /// Direct and transitive dependent task keys impacted by this task,
    /// deduplicated.
    pub dependents: Vec<String>,
    /// Count of `dependents`.
    pub dependents_count: usize,
    /// Whether the task is eligible based on dependencies and status.
    pub eligible: bool,
    /// Ordered deterministic reason codes matching `task.why`.
    pub reasons: Vec<String>,
    /// Deterministic resume condition matching `task.why`.
    pub resume_condition: String,
    /// A graph recommendation never reserves or authorizes a task.
    pub suggestion_does_not_reserve: bool,
}

/// Focused dependency flow view for one task across authorized
/// projects/sources: prerequisites, selected task, direct dependents,
/// eligibility explanation and editability status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyFlowView {
    /// DTO schema version.
    pub schema_version: u32,
    /// Focused task node.
    pub selected: DependencyFlowNodeRef,
    /// Direct prerequisites (requirements) of the selected task.
    pub prerequisites: Vec<DependencyFlowNodeRef>,
    /// Direct dependents (tasks unlocked by the selected task).
    pub dependents: Vec<DependencyFlowNodeRef>,
    /// Eligibility explanation matching `task.why`.
    pub eligibility: DependencyEligibility,
    /// Whether the selected task's source supports editing relations.
    pub can_edit_relations: bool,
    /// Explanation when `can_edit_relations` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_reason: Option<String>,
    /// Canonical keys of the affected connected subgraph computed
    /// without reloading unrelated projects.
    pub affected_task_ids: Vec<String>,
}

/// Result of a validated pure dependency-flow mutation (adding a link
/// or completing a prerequisite). Only the affected subgraph views are
/// recomputed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyFlowUpdate {
    /// Updated task slice (returned only when all invariants hold).
    pub tasks: Vec<WorkTaskInput>,
    /// Canonical keys of tasks in the affected subgraph, sorted.
    pub affected_task_ids: Vec<String>,
    /// Recomputed flow views keyed by canonical node key for every
    /// task in `affected_task_ids`.
    pub views: BTreeMap<String, DependencyFlowView>,
}

/// Canonical unique key for a task inside an authorized multi-source
/// slice: prevents collisions between homonymous task IDs in different
/// projects or sources.
#[must_use]
pub fn flow_node_key(scope: &ExperienceScope, task_id: &str) -> String {
    match scope.project_id.as_deref() {
        Some(project) => format!("{}/{}/{project}/{task_id}", scope.account, scope.source_id),
        None => format!("{}/{}/{task_id}", scope.account, scope.source_id),
    }
}

fn find_policy<'a>(
    policies: &'a [FlowSourcePolicy],
    scope: &ExperienceScope,
) -> Option<&'a FlowSourcePolicy> {
    policies.iter().find(|policy| &policy.scope == scope)
}

fn is_source_editable(policies: &[FlowSourcePolicy], scope: &ExperienceScope) -> bool {
    find_policy(policies, scope).is_some_and(|policy| policy.capabilities.is_editable())
}

fn read_only_reason(policies: &[FlowSourcePolicy], scope: &ExperienceScope) -> Option<String> {
    match find_policy(policies, scope) {
        Some(policy) if policy.capabilities.is_editable() => None,
        Some(_) => Some(format!(
            "source '{}' is read-only and does not support editing relations",
            scope.source_id
        )),
        None => Some(format!(
            "source '{}' has no writable relation policy declared",
            scope.source_id
        )),
    }
}

fn is_completed(task: &WorkTaskInput, policies: &[FlowSourcePolicy]) -> bool {
    find_policy(policies, &task.scope)
        .and_then(|policy| policy.terminal_status.as_deref())
        .is_some_and(|terminal| eq_ci(&task.status, terminal))
}

fn is_initial_status(task: &WorkTaskInput, policies: &[FlowSourcePolicy]) -> bool {
    match find_policy(policies, &task.scope).and_then(|policy| policy.initial_status.as_deref()) {
        Some(initial) => eq_ci(&task.status, initial),
        None => !is_completed(task, policies),
    }
}

fn find_task_index(
    authorized: &[WorkTaskInput],
    scope: &ExperienceScope,
    task_id: &str,
) -> Option<usize> {
    if let Some(pos) = authorized
        .iter()
        .position(|task| &task.scope == scope && task.id == task_id)
    {
        return Some(pos);
    }
    let mut matches = authorized
        .iter()
        .enumerate()
        .filter(|(_, task)| &task.scope == scope && eq_ci(&task.id, task_id));
    let (first, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first)
}

fn resolve_dependency_index(
    written_ref: &str,
    owner_scope: &ExperienceScope,
    authorized: &[WorkTaskInput],
) -> Option<usize> {
    let trimmed = written_ref.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(reference) = GlobalReference::parse(trimmed) {
        let mut candidates: Vec<usize> = authorized
            .iter()
            .enumerate()
            .filter(|(_, task)| {
                task.scope.account == reference.account
                    && task.scope.source_id == reference.source_id
                    && reference
                        .project_id
                        .as_ref()
                        .is_none_or(|project| task.scope.project_id.as_deref() == Some(project))
                    && eq_ci(&task.id, &reference.task_id)
            })
            .map(|(idx, _)| idx)
            .collect();
        candidates.sort_unstable();
        candidates.dedup();
        return (candidates.len() == 1).then(|| candidates[0]);
    }
    // Bare references resolve strictly inside the owning source to
    // avoid cross-source homonym collisions.
    let mut candidates: Vec<usize> = authorized
        .iter()
        .enumerate()
        .filter(|(_, task)| &task.scope == owner_scope && eq_ci(&task.id, trimmed))
        .map(|(idx, _)| idx)
        .collect();
    candidates.sort_unstable();
    candidates.dedup();
    (candidates.len() == 1).then(|| candidates[0])
}

fn visible_node_ref(
    written_ref: String,
    task: &WorkTaskInput,
    policies: &[FlowSourcePolicy],
) -> DependencyFlowNodeRef {
    let completed = is_completed(task, policies);
    DependencyFlowNodeRef {
        written_ref,
        visible: true,
        scope: Some(task.scope.clone()),
        task_id: Some(task.id.clone()),
        title: Some(task.title.clone()),
        status: Some(task.status.clone()),
        assignees: task.assignees.clone(),
        state: if completed {
            FLOW_DEP_RESOLVED_COMPLETED.to_string()
        } else {
            FLOW_DEP_RESOLVED_NOT_COMPLETED.to_string()
        },
        can_edit_relations: Some(is_source_editable(policies, &task.scope)),
    }
}

fn hidden_node_ref(written_ref: String) -> DependencyFlowNodeRef {
    DependencyFlowNodeRef {
        written_ref,
        visible: false,
        scope: None,
        task_id: None,
        title: None,
        status: None,
        assignees: Vec::new(),
        state: FLOW_DEP_NOT_IN_SLICE.to_string(),
        can_edit_relations: None,
    }
}

/// Computes the indices of tasks in the connected dependency subgraph
/// containing `seeds` (following both prerequisites and dependents),
/// without scanning unrelated components beyond adjacency checks.
fn affected_subgraph_indices(authorized: &[WorkTaskInput], seeds: &[usize]) -> Vec<usize> {
    let mut deps_of: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut rev_of: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (idx, task) in authorized.iter().enumerate() {
        for dep in &task.dependencies {
            if let Some(target_idx) = resolve_dependency_index(dep, &task.scope, authorized) {
                deps_of.entry(idx).or_default().push(target_idx);
                rev_of.entry(target_idx).or_default().push(idx);
            }
        }
    }

    let mut visited: BTreeSet<usize> = BTreeSet::new();
    let mut queue: VecDeque<usize> = VecDeque::new();
    for &seed in seeds {
        if visited.insert(seed) {
            queue.push_back(seed);
        }
    }
    while let Some(current) = queue.pop_front() {
        if let Some(deps) = deps_of.get(&current) {
            for &next in deps {
                if visited.insert(next) {
                    queue.push_back(next);
                }
            }
        }
        if let Some(dependents) = rev_of.get(&current) {
            for &next in dependents {
                if visited.insert(next) {
                    queue.push_back(next);
                }
            }
        }
    }
    visited.into_iter().collect()
}

/// Transitive dependents of `start_idx` in `authorized`, sorted and
/// deduplicated (each dependent counted once even in diamonds).
fn transitive_dependents(authorized: &[WorkTaskInput], start_idx: usize) -> Vec<String> {
    let mut rev_of: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (idx, task) in authorized.iter().enumerate() {
        for dep in &task.dependencies {
            if let Some(target_idx) = resolve_dependency_index(dep, &task.scope, authorized) {
                rev_of.entry(target_idx).or_default().push(idx);
            }
        }
    }

    let mut visited: BTreeSet<usize> = BTreeSet::from([start_idx]);
    let mut queue: VecDeque<usize> = VecDeque::from([start_idx]);
    let mut found: Vec<String> = Vec::new();
    while let Some(current) = queue.pop_front() {
        if let Some(dependents) = rev_of.get(&current) {
            for &dep_idx in dependents {
                if visited.insert(dep_idx) {
                    let task = &authorized[dep_idx];
                    found.push(flow_node_key(&task.scope, &task.id));
                    queue.push_back(dep_idx);
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Finds a cross-source dependency cycle reachable inside `subgraph`
/// (a slice of indices into `authorized`). Returns the cycle path of
/// canonical node keys with the repeated node closing the loop.
fn find_subgraph_dependency_cycle(
    authorized: &[WorkTaskInput],
    subgraph: &[usize],
) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Visiting,
        Done,
    }
    fn visit(
        idx: usize,
        authorized: &[WorkTaskInput],
        allowed: &BTreeSet<usize>,
        marks: &mut BTreeMap<usize, Mark>,
        stack: &mut Vec<usize>,
    ) -> Option<Vec<String>> {
        marks.insert(idx, Mark::Visiting);
        stack.push(idx);
        let task = &authorized[idx];
        let mut targets: Vec<usize> = task
            .dependencies
            .iter()
            .filter_map(|dep| resolve_dependency_index(dep, &task.scope, authorized))
            .filter(|target| allowed.contains(target))
            .collect();
        targets.sort_by_key(|&t| flow_node_key(&authorized[t].scope, &authorized[t].id));
        targets.dedup();
        for target in targets {
            match marks.get(&target) {
                Some(Mark::Visiting) => {
                    let position = stack.iter().position(|&seen| seen == target)?;
                    let mut cycle: Vec<String> = stack[position..]
                        .iter()
                        .map(|&node| flow_node_key(&authorized[node].scope, &authorized[node].id))
                        .collect();
                    cycle.push(flow_node_key(
                        &authorized[target].scope,
                        &authorized[target].id,
                    ));
                    return Some(cycle);
                }
                Some(Mark::Done) => {}
                None => {
                    if let Some(cycle) = visit(target, authorized, allowed, marks, stack) {
                        return Some(cycle);
                    }
                }
            }
        }
        stack.pop();
        marks.insert(idx, Mark::Done);
        None
    }

    let allowed: BTreeSet<usize> = subgraph.iter().copied().collect();
    let mut starts: Vec<usize> = subgraph.to_vec();
    starts.sort_by_key(|&idx| flow_node_key(&authorized[idx].scope, &authorized[idx].id));
    let mut marks: BTreeMap<usize, Mark> = BTreeMap::new();
    for start in starts {
        if marks.contains_key(&start) {
            continue;
        }
        let mut stack = Vec::new();
        if let Some(cycle) = visit(start, authorized, &allowed, &mut marks, &mut stack) {
            return Some(cycle);
        }
    }
    None
}

fn build_view_at_index(
    authorized: &[WorkTaskInput],
    policies: &[FlowSourcePolicy],
    selected_idx: usize,
) -> DependencyFlowView {
    let task = &authorized[selected_idx];
    let mut prerequisites: Vec<DependencyFlowNodeRef> = Vec::new();
    let mut visible_blocking: Vec<String> = Vec::new();
    let mut hidden_or_missing: usize = 0;

    for dep in &task.dependencies {
        match resolve_dependency_index(dep, &task.scope, authorized) {
            Some(target_idx) => {
                let target = &authorized[target_idx];
                let node_ref = visible_node_ref(dep.clone(), target, policies);
                if node_ref.state == FLOW_DEP_RESOLVED_NOT_COMPLETED {
                    visible_blocking.push(target.id.clone());
                }
                prerequisites.push(node_ref);
            }
            None => {
                hidden_or_missing += 1;
                prerequisites.push(hidden_node_ref(dep.clone()));
            }
        }
    }
    visible_blocking.sort();
    visible_blocking.dedup();

    let mut direct_dependents: Vec<DependencyFlowNodeRef> = authorized
        .iter()
        .filter(|candidate| {
            candidate.dependencies.iter().any(|dep| {
                resolve_dependency_index(dep, &candidate.scope, authorized) == Some(selected_idx)
            })
        })
        .map(|candidate| visible_node_ref(candidate.id.clone(), candidate, policies))
        .collect();
    direct_dependents.sort_by(|left, right| left.task_id.cmp(&right.task_id));

    let dependents = transitive_dependents(authorized, selected_idx);
    let dependents_count = dependents.len();

    let completed = is_completed(task, policies);
    let initial = is_initial_status(task, policies);
    let is_blocked = !completed && (!visible_blocking.is_empty() || hidden_or_missing > 0);
    let is_ready = !completed && initial && !is_blocked;
    let eligible = is_ready;

    let mut reasons: Vec<String> = Vec::new();
    if completed {
        reasons.push("terminal-or-archived".to_string());
    } else if is_ready {
        reasons.push("dependencies-resolved".to_string());
    } else if is_blocked {
        reasons.push("blocked-by-dependencies".to_string());
    } else {
        reasons.push("status-not-initial".to_string());
    }
    if hidden_or_missing > 0 {
        reasons.push("hidden-or-missing-dependencies".to_string());
    }

    let resume_condition = if completed {
        "none; task is terminal or archived"
    } else if !visible_blocking.is_empty() {
        "finish blocking dependencies first"
    } else if hidden_or_missing > 0 {
        "resolve visibility of hidden or missing dependencies"
    } else if eligible {
        "may claim now; a confirmed claim is still required before mutating"
    } else {
        "move the task to its initial status"
    }
    .to_string();

    let subgraph = affected_subgraph_indices(authorized, &[selected_idx]);
    let mut affected_task_ids: Vec<String> = subgraph
        .iter()
        .map(|&idx| flow_node_key(&authorized[idx].scope, &authorized[idx].id))
        .collect();
    affected_task_ids.sort();
    affected_task_ids.dedup();

    let editable = is_source_editable(policies, &task.scope);
    let ro_reason = read_only_reason(policies, &task.scope);

    DependencyFlowView {
        schema_version: PLANNING_SCHEMA_VERSION,
        selected: visible_node_ref(task.id.clone(), task, policies),
        prerequisites,
        dependents: direct_dependents,
        eligibility: DependencyEligibility {
            task_id: task.id.clone(),
            status: task.status.clone(),
            is_ready,
            is_blocked,
            visible_blocking_dependencies: visible_blocking,
            hidden_or_missing_dependencies: hidden_or_missing,
            dependents,
            dependents_count,
            eligible,
            reasons,
            resume_condition,
            suggestion_does_not_reserve: true,
        },
        can_edit_relations: editable,
        read_only_reason: ro_reason,
        affected_task_ids,
    }
}

fn build_update_for_seeds(
    tasks: Vec<WorkTaskInput>,
    policies: &[FlowSourcePolicy],
    seeds: &[usize],
) -> DependencyFlowUpdate {
    let subgraph = affected_subgraph_indices(&tasks, seeds);
    let mut views: BTreeMap<String, DependencyFlowView> = BTreeMap::new();
    let mut affected_task_ids: Vec<String> = Vec::new();
    for idx in subgraph {
        let key = flow_node_key(&tasks[idx].scope, &tasks[idx].id);
        let view = build_view_at_index(&tasks, policies, idx);
        views.insert(key.clone(), view);
        affected_task_ids.push(key);
    }
    affected_task_ids.sort();
    affected_task_ids.dedup();
    DependencyFlowUpdate {
        tasks,
        affected_task_ids,
        views,
    }
}

/// Builds the focused cross-project dependency flow view for one task.
pub fn build_dependency_flow_view(
    authorized: &[WorkTaskInput],
    policies: &[FlowSourcePolicy],
    scope: &ExperienceScope,
    task_id: &str,
) -> Result<DependencyFlowView, PlanningError> {
    let Some(selected_idx) = find_task_index(authorized, scope, task_id) else {
        return Err(PlanningError::NotFound);
    };
    let subgraph = affected_subgraph_indices(authorized, &[selected_idx]);
    if let Some(path) = find_subgraph_dependency_cycle(authorized, &subgraph) {
        return Err(PlanningError::Cycle {
            kind: "dependency",
            path,
        });
    }
    Ok(build_view_at_index(authorized, policies, selected_idx))
}

/// Adds a dependency link from `(from_scope, from_task_id)` to
/// `dependency_ref` after checking source editability and cycle safety.
///
/// Fails with:
/// - [`PlanningError::NotFound`] when the source task is missing.
/// - [`PlanningError::ReadOnlySource`] when the source policy forbids
///   editing relations.
/// - [`PlanningError::Cycle`] when the new link would introduce a cycle
///   across sources; no change is returned or persisted.
///
/// Recomputes only the affected connected subgraph.
pub fn add_dependency_link(
    authorized: &[WorkTaskInput],
    policies: &[FlowSourcePolicy],
    from_scope: &ExperienceScope,
    from_task_id: &str,
    dependency_ref: &str,
) -> Result<DependencyFlowUpdate, PlanningError> {
    let trimmed = dependency_ref.trim();
    if trimmed.is_empty() {
        return Err(PlanningError::Invalid(
            "dependency reference must not be empty".to_string(),
        ));
    }
    let Some(from_idx) = find_task_index(authorized, from_scope, from_task_id) else {
        return Err(PlanningError::NotFound);
    };
    if !is_source_editable(policies, from_scope) {
        return Err(PlanningError::ReadOnlySource {
            source_id: from_scope.source_id.clone(),
            reason: read_only_reason(policies, from_scope)
                .unwrap_or_else(|| "source does not support editing relations".to_string()),
        });
    }

    let mut candidate = authorized.to_vec();
    let already_present = candidate[from_idx]
        .dependencies
        .iter()
        .any(|existing| eq_ci(existing.trim(), trimmed));
    if !already_present {
        candidate[from_idx].dependencies.push(trimmed.to_string());
    }

    let mut seeds = vec![from_idx];
    if let Some(target_idx) = resolve_dependency_index(trimmed, from_scope, &candidate) {
        seeds.push(target_idx);
    }
    let subgraph = affected_subgraph_indices(&candidate, &seeds);
    if let Some(path) = find_subgraph_dependency_cycle(&candidate, &subgraph) {
        return Err(PlanningError::Cycle {
            kind: "dependency",
            path,
        });
    }
    Ok(build_update_for_seeds(candidate, policies, &seeds))
}

/// Marks a prerequisite task as completed using its source policy's
/// `terminal_status`, then recomputes only the affected subgraph views
/// so both the prerequisite and every impacted dependent update.
pub fn complete_dependency_prerequisite(
    authorized: &[WorkTaskInput],
    policies: &[FlowSourcePolicy],
    scope: &ExperienceScope,
    task_id: &str,
) -> Result<DependencyFlowUpdate, PlanningError> {
    let Some(idx) = find_task_index(authorized, scope, task_id) else {
        return Err(PlanningError::NotFound);
    };
    if !is_source_editable(policies, scope) {
        return Err(PlanningError::ReadOnlySource {
            source_id: scope.source_id.clone(),
            reason: read_only_reason(policies, scope)
                .unwrap_or_else(|| "source does not support editing relations".to_string()),
        });
    }
    let Some(terminal) =
        find_policy(policies, scope).and_then(|policy| policy.terminal_status.clone())
    else {
        return Err(PlanningError::Invalid(format!(
            "source '{}' has no configured terminal status",
            scope.source_id
        )));
    };

    let mut updated = authorized.to_vec();
    updated[idx].status = terminal;
    Ok(build_update_for_seeds(updated, policies, &[idx]))
}
