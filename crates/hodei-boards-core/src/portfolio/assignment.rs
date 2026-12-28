//! Assignment simulation (HDB-156): pure multi-worker
//! what-if over a built portfolio view. It never reserves,
//! never persists an assignment as delegation and never
//! estimates a duration; file collisions stay advisory.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use super::aggregation::{PortfolioEntry, PortfolioView};
use super::blockers::DEP_RESOLVED_COMPLETED;
use super::scope::valid_token;

/// DTO schema version emitted by the assignment simulation.
pub const ASSIGNMENT_SIMULATION_SCHEMA_VERSION: u32 = 1;

/// File origin: predicted from the plan for a task.
pub const FILE_ORIGIN_PREDICTED: &str = "predicted";
/// File origin: observed from real events for a task.
pub const FILE_ORIGIN_OBSERVED: &str = "observed";

/// Unassigned reason: the task is already completed in the view.
pub const UNASSIGNED_COMPLETED: &str = "completed";
/// Unassigned reason: visible unfinished dependencies remain
/// unassigned (including dependency cycles).
pub const UNASSIGNED_BLOCKED: &str = "blocked";
/// Unassigned reason: dependency state is (partly) unknown, so
/// the task is never presented as assignable.
pub const UNASSIGNED_UNKNOWN: &str = "unknown-dependency-state";

/// Duration status: every assigned task carries a known duration.
pub const DURATION_STATUS_KNOWN: &str = "known";
/// Duration status: at least one assigned task has no known
/// duration; uncertainty is declared, never estimated.
pub const DURATION_STATUS_UNKNOWN: &str = "unknown";
/// Absent-data dimension named when durations are unknown.
pub const ABSENT_DURATION_DATA: &str = "duration";

fn valid_file_path(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Typed failures of the assignment simulation. Caller input is
/// rejected as a value, never by panic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignmentSimulationError {
    /// The worker list is empty: nobody could receive work.
    EmptyWorkers,
    /// A worker identifier is malformed (empty, whitespace or
    /// control characters, or a portfolio token separator).
    InvalidWorker(String),
    /// The same worker identifier appears twice.
    DuplicateWorker(String),
    /// A file hint names a canonical task key absent from the view.
    UnknownTask(String),
    /// A predicted or observed file path is malformed.
    InvalidFile(String),
    /// A known duration is present but not positive.
    InvalidDuration(String),
    /// Two hints for one task carry different known durations.
    ConflictingDuration(String),
}

impl fmt::Display for AssignmentSimulationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyWorkers => f.write_str("at least one worker is required"),
            Self::InvalidWorker(worker) => write!(f, "invalid worker identifier: {worker}"),
            Self::DuplicateWorker(worker) => write!(f, "duplicate worker identifier: {worker}"),
            Self::UnknownTask(task_key) => {
                write!(f, "file hint names a task outside the view: {task_key}")
            }
            Self::InvalidFile(file) => write!(f, "invalid file path: {file}"),
            Self::InvalidDuration(task_key) => {
                write!(f, "known duration for {task_key} must be positive")
            }
            Self::ConflictingDuration(task_key) => {
                write!(f, "conflicting known durations for {task_key}")
            }
        }
    }
}

impl std::error::Error for AssignmentSimulationError {}

/// Per-task file and duration hints for the simulation, keyed by
/// canonical portfolio key. `predicted_files` come from the plan;
/// `observed_files` come from real events. Both are caller data:
/// the simulation never invents a file or a duration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFileHint {
    /// Canonical portfolio key of the task (`account/source/...`).
    pub task_key: String,
    /// Files the plan predicts this task will affect.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub predicted_files: Vec<String>,
    /// Files real events observed this task affecting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observed_files: Vec<String>,
    /// Caller-known duration in seconds, when actually known.
    /// `None` declares the duration unknown; it is never estimated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_duration_secs: Option<u64>,
}

/// One worker's simulated assignment, in assignment order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerAssignment {
    /// Worker identifier as supplied by the caller.
    pub worker: String,
    /// Canonical keys assigned to this worker, in assignment order.
    pub task_keys: Vec<String>,
    /// Number of simulated assignments (a count, never a duration).
    pub assigned_count: usize,
}

/// One simulated assignment: a task placed on a worker in a
/// dependency round, with the tie-break keys that ranked it and
/// placed it there stated verbatim for replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulatedAssignment {
    /// Canonical portfolio key of the assigned task.
    pub task_key: String,
    /// Visible task identifier inside its project.
    pub task_id: String,
    /// Worker receiving the task in this simulation.
    pub worker: String,
    /// Dependency round (0-based): every direct dependency is
    /// completed in the view or assigned in an earlier round.
    pub round: usize,
    /// Zero-based rank inside its round, by the tie-break keys.
    pub rank_in_round: usize,
    /// Ordered reproducible tie-break keys for this placement.
    pub tie_break_keys: Vec<String>,
    /// Plain statement of why this task went to this worker now.
    pub explanation: String,
    /// Caller-known duration, echoed when known; never estimated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_duration_secs: Option<u64>,
    /// Whether this task's duration is unknown (declared).
    pub duration_uncertain: bool,
}

/// One task the simulation deliberately did not assign, with the
/// reason: completed, blocked by named unfinished dependencies,
/// or blocked by unknown dependency state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnassignedTask {
    /// Canonical portfolio key of the task.
    pub task_key: String,
    /// Visible task identifier inside its project.
    pub task_id: String,
    /// `completed`, `blocked` or `unknown-dependency-state`.
    pub reason: String,
    /// Canonical keys of visible unfinished dependencies that
    /// remain unassigned, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking_task_keys: Vec<String>,
    /// Number of unresolved dependency references, when any.
    pub unknown_dependency_count: usize,
}

/// One task's participation in a file-collision warning, with the
/// origin(s) of its claim on the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollisionTask {
    /// Canonical portfolio key of the task.
    pub task_key: String,
    /// `predicted` and/or `observed`, sorted.
    pub origins: Vec<String>,
}

/// Advisory warning: two or more assigned tasks affect the same
/// file. The warning is advisory only; it neither grants nor
/// denies authority, and effective delegation still has to
/// revalidate its reservation through the claim contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileCollisionWarning {
    /// The contested file path, as supplied in the hints.
    pub file: String,
    /// Assigned tasks affecting the file, with file origins.
    pub tasks: Vec<CollisionTask>,
    /// Always true: the warning never decides authority.
    pub advisory_only: bool,
    /// Authority effect, always `none` by construction.
    pub authority_effect: String,
    /// Plain statement of the advisory rule.
    pub explanation: String,
}

/// Result of a pure multi-worker assignment simulation over one
/// portfolio view. `reservations_acquired` is zero by
/// construction: simulating never reserves, persists no assignment
/// as delegation, and writes no state. Effective delegation
/// afterwards revalidates its reservation through the claim
/// contract; the advisory file-collision warnings carried here
/// neither grant nor deny that authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioAssignmentSimulation {
    /// DTO schema version.
    pub schema_version: u32,
    /// Per-worker simulated assignments, in caller worker order.
    pub workers: Vec<WorkerAssignment>,
    /// Simulated assignments in round and rank order.
    pub assignments: Vec<SimulatedAssignment>,
    /// Tasks deliberately not assigned, with the reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unassigned: Vec<UnassignedTask>,
    /// Advisory warnings for files affected by two or more
    /// assigned tasks, each with its task origins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_collisions: Vec<FileCollisionWarning>,
    /// Number of dependency rounds the simulation ran.
    pub rounds: usize,
    /// `known` only when every assigned task carries a known
    /// duration; otherwise `unknown` (declared, never estimated).
    pub duration_status: String,
    /// Absent dimensions named when unknown (here: `duration`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent_data: Vec<String>,
    /// Reservations acquired by simulating: always zero.
    pub reservations_acquired: usize,
    /// Plain statement of the simulation and advisory rules.
    pub explanation: String,
}

/// Simulates assigning the view's tasks to several workers.
///
/// Pure what-if: the only inputs are the already-built view
/// (its dependency graph and entry states), the worker
/// identifiers, and the caller's per-task file/duration hints.
/// Nothing is reserved (no claim store is consulted), nothing
/// is persisted, and no task is assigned before every direct
/// dependency of it is completed in the view or assigned in an
/// earlier dependency round. Within a round, tasks rank by
/// dependents impact (descending), listed unlocks (descending),
/// then canonical key (ascending); each task goes to the least
/// loaded worker by assigned count, with caller worker order
/// breaking worker ties. Every placement records its tie-break
/// keys and a plain explanation. Durations are never used for
/// ranking and never estimated: a missing known duration is
/// declared uncertain. File collisions among assigned tasks are
/// advisory warnings carrying each task's file origin
/// (`predicted` vs `observed`); a warning neither grants nor
/// denies authority — effective delegation revalidates its
/// reservation through the claim contract outside this function.
pub fn simulate_portfolio_assignment(
    view: &PortfolioView,
    workers: &[String],
    hints: &[TaskFileHint],
) -> Result<PortfolioAssignmentSimulation, AssignmentSimulationError> {
    if workers.is_empty() {
        return Err(AssignmentSimulationError::EmptyWorkers);
    }
    let mut seen_workers: BTreeSet<&str> = BTreeSet::new();
    for worker in workers {
        if !valid_token(worker) {
            return Err(AssignmentSimulationError::InvalidWorker(worker.clone()));
        }
        if !seen_workers.insert(worker.as_str()) {
            return Err(AssignmentSimulationError::DuplicateWorker(worker.clone()));
        }
    }

    // Unique entries by canonical key, in canonical order.
    let mut by_key: BTreeMap<String, &PortfolioEntry> = BTreeMap::new();
    for entry in &view.entries {
        by_key.entry(entry.canonical_key.clone()).or_insert(entry);
    }
    let entries: Vec<&PortfolioEntry> = by_key.values().copied().collect();

    // Merge and validate hints; files are trimmed caller data.
    let mut merged_hints: BTreeMap<String, TaskFileHint> = BTreeMap::new();
    for hint in hints {
        if !by_key.contains_key(&hint.task_key) {
            return Err(AssignmentSimulationError::UnknownTask(
                hint.task_key.clone(),
            ));
        }
        if hint.known_duration_secs == Some(0) {
            return Err(AssignmentSimulationError::InvalidDuration(
                hint.task_key.clone(),
            ));
        }
        let mut predicted_files = Vec::with_capacity(hint.predicted_files.len());
        for file in &hint.predicted_files {
            let Some(file) = valid_file_path(file) else {
                return Err(AssignmentSimulationError::InvalidFile(file.clone()));
            };
            predicted_files.push(file);
        }
        let mut observed_files = Vec::with_capacity(hint.observed_files.len());
        for file in &hint.observed_files {
            let Some(file) = valid_file_path(file) else {
                return Err(AssignmentSimulationError::InvalidFile(file.clone()));
            };
            observed_files.push(file);
        }
        let slot = merged_hints.entry(hint.task_key.clone()).or_default();
        slot.task_key.clone_from(&hint.task_key);
        slot.predicted_files.extend(predicted_files);
        slot.observed_files.extend(observed_files);
        match (slot.known_duration_secs, hint.known_duration_secs) {
            (Some(existing), Some(new)) if existing != new => {
                return Err(AssignmentSimulationError::ConflictingDuration(
                    hint.task_key.clone(),
                ));
            }
            (None, Some(new)) => slot.known_duration_secs = Some(new),
            _ => {}
        }
    }

    // Dependents impact per task: listed entries whose transitive
    // blockers contain it. Stated, never estimated.
    let mut dependents_impact: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &entries {
        for blocker in &entry.transitive_blocker_keys {
            *dependents_impact.entry(blocker.clone()).or_default() += 1;
        }
    }

    let mut assigned: BTreeSet<String> = BTreeSet::new();
    let mut assignments: Vec<SimulatedAssignment> = Vec::new();
    let mut worker_task_keys: Vec<Vec<String>> = vec![Vec::new(); workers.len()];
    let mut round = 0usize;
    loop {
        let mut candidates: Vec<&PortfolioEntry> = entries
            .iter()
            .copied()
            .filter(|entry| {
                !assigned.contains(&entry.canonical_key)
                    && entry.status_class != "completed"
                    && entry.transitive_unknown_count == 0
                    && entry.dependencies.iter().all(|dep| {
                        dep.state == DEP_RESOLVED_COMPLETED
                            || dep
                                .resolved_key
                                .as_ref()
                                .is_some_and(|key| assigned.contains(key))
                    })
            })
            .collect();
        if candidates.is_empty() {
            break;
        }
        candidates.sort_by(|left, right| {
            dependents_impact
                .get(&right.canonical_key)
                .copied()
                .unwrap_or(0)
                .cmp(
                    &dependents_impact
                        .get(&left.canonical_key)
                        .copied()
                        .unwrap_or(0),
                )
                .then_with(|| right.unlocks.len().cmp(&left.unlocks.len()))
                .then_with(|| left.canonical_key.cmp(&right.canonical_key))
        });
        let mut round_keys: Vec<String> = Vec::with_capacity(candidates.len());
        for (rank, entry) in candidates.iter().enumerate() {
            // Workers are validated non-empty above, so a least
            // loaded index always exists; input order breaks ties.
            let worker_index = (0..workers.len())
                .min_by_key(|&index| (worker_task_keys[index].len(), index))
                .unwrap_or(0);
            let worker = workers[worker_index].clone();
            let worker_assigned_before = worker_task_keys[worker_index].len();
            let impact = dependents_impact
                .get(&entry.canonical_key)
                .copied()
                .unwrap_or(0);
            let known_duration_secs = merged_hints
                .get(&entry.canonical_key)
                .and_then(|hint| hint.known_duration_secs);
            let tie_break_keys = vec![
                format!("dependents-impact={impact}"),
                format!("listed-unlocks={}", entry.unlocks.len()),
                format!("canonical-key={}", entry.canonical_key),
                format!("worker={worker}"),
                format!("worker-assigned-before={worker_assigned_before}"),
            ];
            assignments.push(SimulatedAssignment {
                task_key: entry.canonical_key.clone(),
                task_id: entry.task_id.clone(),
                worker: worker.clone(),
                round,
                rank_in_round: rank,
                explanation: format!(
                    "Round {round}, ranked {} in the round by dependents-impact={impact}, \
                     listed-unlocks={}, then canonical-key={}; assigned to {worker}, the \
                     least loaded worker ({worker_assigned_before} assigned before this \
                     placement, caller worker order breaks worker ties); every direct \
                     dependency is completed in the view or assigned in an earlier round",
                    rank + 1,
                    entry.unlocks.len(),
                    entry.canonical_key,
                ),
                tie_break_keys,
                known_duration_secs,
                duration_uncertain: known_duration_secs.is_none(),
            });
            worker_task_keys[worker_index].push(entry.canonical_key.clone());
            round_keys.push(entry.canonical_key.clone());
        }
        assigned.extend(round_keys);
        round += 1;
    }
    let rounds = round;

    // Everything not assigned is named with its reason; blocked
    // tasks name their still-unassigned unfinished dependencies.
    let mut unassigned: Vec<UnassignedTask> = Vec::new();
    for entry in &entries {
        if assigned.contains(&entry.canonical_key) {
            continue;
        }
        let reason = if entry.status_class == "completed" {
            UNASSIGNED_COMPLETED
        } else if entry.transitive_unknown_count > 0 {
            UNASSIGNED_UNKNOWN
        } else {
            UNASSIGNED_BLOCKED
        };
        let mut blocking: BTreeSet<String> = BTreeSet::new();
        for dep in &entry.dependencies {
            if let Some(target_key) = &dep.resolved_key {
                let target_completed = by_key
                    .get(target_key)
                    .is_some_and(|target| target.status_class == "completed");
                if !target_completed && !assigned.contains(target_key) {
                    blocking.insert(target_key.clone());
                }
            }
        }
        for blocker in &entry.transitive_blocker_keys {
            let target_completed = by_key
                .get(blocker)
                .is_some_and(|target| target.status_class == "completed");
            if !target_completed && !assigned.contains(blocker) {
                blocking.insert(blocker.clone());
            }
        }
        unassigned.push(UnassignedTask {
            task_key: entry.canonical_key.clone(),
            task_id: entry.task_id.clone(),
            reason: reason.to_string(),
            blocking_task_keys: blocking.into_iter().collect(),
            unknown_dependency_count: entry.transitive_unknown_count,
        });
    }

    // Advisory collisions among assigned tasks only: a file
    // predicted or observed for two or more of them, each task
    // carrying the origin(s) of its claim on the file.
    let mut by_file: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    for assignment in &assignments {
        let Some(hint) = merged_hints.get(&assignment.task_key) else {
            continue;
        };
        for file in &hint.predicted_files {
            by_file
                .entry(file.clone())
                .or_default()
                .entry(assignment.task_key.clone())
                .or_default()
                .insert(FILE_ORIGIN_PREDICTED.to_string());
        }
        for file in &hint.observed_files {
            by_file
                .entry(file.clone())
                .or_default()
                .entry(assignment.task_key.clone())
                .or_default()
                .insert(FILE_ORIGIN_OBSERVED.to_string());
        }
    }
    let mut file_collisions: Vec<FileCollisionWarning> = Vec::new();
    for (file, tasks) in by_file {
        if tasks.len() < 2 {
            continue;
        }
        file_collisions.push(FileCollisionWarning {
            file,
            tasks: tasks
                .into_iter()
                .map(|(task_key, origins)| CollisionTask {
                    task_key,
                    origins: origins.into_iter().collect(),
                })
                .collect(),
            advisory_only: true,
            authority_effect: "none".to_string(),
            explanation: "Advisory only: this collision warning neither grants nor denies \
                          authority; effective delegation revalidates its reservation \
                          through the claim contract"
                .to_string(),
        });
    }

    let any_uncertain = assignments
        .iter()
        .any(|assignment| assignment.duration_uncertain);
    let duration_status = if !assignments.is_empty() && !any_uncertain {
        DURATION_STATUS_KNOWN
    } else {
        DURATION_STATUS_UNKNOWN
    };
    let absent_data = if duration_status == DURATION_STATUS_UNKNOWN {
        vec![ABSENT_DURATION_DATA.to_string()]
    } else {
        Vec::new()
    };
    let workers_out: Vec<WorkerAssignment> = workers
        .iter()
        .zip(worker_task_keys)
        .map(|(worker, task_keys)| WorkerAssignment {
            assigned_count: task_keys.len(),
            worker: worker.clone(),
            task_keys,
        })
        .collect();

    Ok(PortfolioAssignmentSimulation {
        schema_version: ASSIGNMENT_SIMULATION_SCHEMA_VERSION,
        workers: workers_out,
        assignments,
        unassigned,
        file_collisions,
        rounds,
        duration_status: duration_status.to_string(),
        absent_data,
        reservations_acquired: 0,
        explanation: format!(
            "Pure what-if simulation over the portfolio view in {rounds} dependency \
             round(s): a task only enters a round after every direct dependency is \
             completed in the view or assigned in an earlier round, tasks rank by \
             dependents-impact, listed-unlocks and canonical-key, and the least \
             loaded worker (by assigned count, caller order breaking ties) receives \
             each task. No reservation is acquired and no assignment is persisted \
             as delegation; file collisions are advisory warnings only. Durations \
             are never estimated: missing durations are declared uncertain."
        ),
    })
}
