//! Board ordering rules shared with the local API.
//!
//! Mirrors the pinned upstream ordinal placement, block placement and conflict
//! resolution so reorder and move mutations rewrite the same ordinals with the
//! same failures as the oracle.

use crate::mutate::{self, EditTaskInput, MutationError};
use crate::project::ProjectContext;
use crate::task::{self, canonical_task_id, Task};

/// Ordinal step used when the caller does not provide one.
pub const DEFAULT_ORDINAL_STEP: i64 = 1000;
const EPSILON: f64 = 1e-6;

/// Failure of a board ordering mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardOrderError {
    /// Validation error reported as a client error.
    Validation(String),
    /// More than one task claims one of the requested identifiers.
    Ambiguous {
        /// Canonical identifier shown in the message.
        id: String,
        /// Conflicting task file paths.
        candidates: Vec<String>,
    },
    /// A task write failed.
    Mutation(MutationError),
}

impl std::fmt::Display for BoardOrderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validation(message) => write!(f, "{message}"),
            Self::Ambiguous { id, candidates } => write!(
                f,
                "{}",
                MutationError::Ambiguous {
                    id: id.clone(),
                    candidates: candidates.clone(),
                }
            ),
            Self::Mutation(error) => error.fmt(f),
        }
    }
}

impl From<MutationError> for BoardOrderError {
    fn from(error: MutationError) -> Self {
        Self::Mutation(error)
    }
}

/// Result of reordering one task inside a board lane.
#[derive(Debug, Clone)]
pub struct ReorderOutcome {
    /// Task that was moved.
    pub updated_task: Task,
    /// Tasks whose status, ordinal or milestone changed.
    pub changed_tasks: Vec<Task>,
}

/// One task that could not be moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveFailure {
    /// Requested identifier echoed as received.
    pub task_id: String,
    /// Reason reported to the client.
    pub reason: String,
}

/// Result of moving tasks into a status lane.
#[derive(Debug, Clone)]
pub struct MoveOutcome {
    /// Tasks requested to move, with their resulting state.
    pub moved_tasks: Vec<Task>,
    /// Tasks whose status, ordinal or milestone changed.
    pub changed_tasks: Vec<Task>,
    /// Tasks that could not be moved.
    pub failures: Vec<MoveFailure>,
}

/// Ordinal placement between two neighbours, matching upstream.
fn calculate_new_ordinal(previous: Option<i64>, next: Option<i64>, step: i64) -> (f64, bool) {
    match (previous, next) {
        (None, None) => (step as f64, false),
        (None, Some(next_ordinal)) => {
            let candidate = next_ordinal as f64 / 2.0;
            let requires = !candidate.is_finite()
                || candidate <= 0.0
                || candidate >= next_ordinal as f64 - EPSILON;
            (candidate, requires)
        }
        (Some(previous_ordinal), None) => {
            let candidate = previous_ordinal as f64 + step as f64;
            (candidate, !candidate.is_finite())
        }
        (Some(previous_ordinal), Some(next_ordinal)) => {
            let gap = next_ordinal as f64 - previous_ordinal as f64;
            if gap <= EPSILON {
                return (previous_ordinal as f64 + step as f64, true);
            }
            let candidate = previous_ordinal as f64 + gap / 2.0;
            let requires = candidate <= previous_ordinal as f64 + EPSILON
                || candidate >= next_ordinal as f64 - EPSILON;
            (candidate, requires)
        }
    }
}

/// Ordinals for a block of moved tasks between two neighbours.
fn calculate_block_ordinals(
    previous: Option<i64>,
    next: Option<i64>,
    count: usize,
    step: i64,
) -> (Vec<f64>, bool) {
    let base = previous.unwrap_or(0) as f64;
    let positions: Vec<f64> = (1..=count).map(|index| index as f64).collect();
    let Some(next_ordinal) = next else {
        let ordinals: Vec<f64> = positions
            .iter()
            .map(|position| base + step as f64 * position)
            .collect();
        let requires = ordinals.iter().any(|ordinal| !ordinal.is_finite());
        return (ordinals, requires);
    };
    let gap = next_ordinal as f64 - base;
    if gap <= EPSILON {
        let ordinals: Vec<f64> = positions
            .iter()
            .map(|position| base + step as f64 * position)
            .collect();
        return (ordinals, true);
    }
    let step_size = gap / (count as f64 + 1.0);
    let ordinals: Vec<f64> = positions
        .iter()
        .map(|position| base + step_size * position)
        .collect();
    let requires = ordinals.iter().any(|ordinal| {
        !ordinal.is_finite()
            || *ordinal <= base + EPSILON
            || *ordinal >= next_ordinal as f64 - EPSILON
            || (previous.is_none() && *ordinal <= 0.0)
    });
    (ordinals, requires)
}

/// Reassigns ordinals that collide or arrive without one.
fn resolve_ordinal_conflicts(
    tasks: &[Task],
    step: i64,
    start: i64,
    force_sequential: bool,
) -> Vec<(usize, i64)> {
    let mut updates = Vec::new();
    let mut last_ordinal: Option<i64> = None;
    for (index, task) in tasks.iter().enumerate() {
        let assigned = if force_sequential || task.ordinal.is_none() {
            if index == 0 {
                start
            } else {
                last_ordinal.unwrap_or(start) + step
            }
        } else if let (Some(last), Some(current)) = (last_ordinal, task.ordinal) {
            if current <= last {
                last + step
            } else {
                current
            }
        } else {
            task.ordinal.unwrap_or(start)
        };
        if task.ordinal != Some(assigned) {
            updates.push((index, assigned));
        }
        last_ordinal = Some(assigned);
    }
    updates
}

fn normalized_target_milestone(target: &Option<Option<String>>) -> Option<Option<String>> {
    target.as_ref().map(|value| {
        value.as_ref().and_then(|name| {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
    })
}

fn canonical_prefix(project: &ProjectContext) -> String {
    project
        .config
        .task_prefix
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "task".to_string())
}

fn resolve_requested<'a>(
    tasks: &'a [Task],
    requested: &[String],
    prefix: &str,
) -> Result<Vec<Option<&'a Task>>, BoardOrderError> {
    let mut resolutions = Vec::new();
    for raw in requested {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        match mutate::resolve_task_strict(tasks, trimmed, prefix) {
            mutate::TaskResolution::Found(task) => resolutions.push(Some(task)),
            mutate::TaskResolution::Ambiguous(items) => {
                return Err(BoardOrderError::Ambiguous {
                    id: canonical_task_id(trimmed, prefix),
                    candidates: items
                        .iter()
                        .filter_map(|task| task.file_path.as_ref())
                        .map(|path| path.display().to_string())
                        .collect(),
                })
            }
            mutate::TaskResolution::NotFound | mutate::TaskResolution::Invalid => {
                resolutions.push(None)
            }
        }
    }
    Ok(resolutions)
}

fn unique_requested(ids: &[String], prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for raw in ids {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = canonical_task_id(trimmed, prefix);
        if seen.iter().any(|existing| existing == &key) {
            continue;
        }
        seen.push(key);
        out.push(trimmed.to_string());
    }
    out
}

fn changes_from(
    changed: &[Task],
    original: &[Task],
    _has_target_milestone: bool,
    _target_milestone: &Option<String>,
) -> Vec<Task> {
    changed
        .iter()
        .filter(|task| {
            let before = original.iter().find(|candidate| candidate.id == task.id);
            let Some(before) = before else {
                return true;
            };
            before.ordinal != task.ordinal
                || before.status != task.status
                || before.milestone != task.milestone
        })
        .cloned()
        .collect()
}

fn edit_input_for(
    original: Option<&Task>,
    task: &Task,
    has_target_milestone: bool,
    target_milestone: &Option<String>,
) -> EditTaskInput {
    let mut input = EditTaskInput::default();
    if original.is_none_or(|before| before.status != task.status) {
        input.status = Some(task.status.clone());
    }
    if original.is_none_or(|before| before.ordinal != task.ordinal) {
        input.ordinal = task.ordinal;
    }
    if has_target_milestone && original.is_none_or(|before| before.milestone != *target_milestone) {
        input.milestone = Some(target_milestone.clone());
    }
    input
}

fn apply_changes(
    project: &ProjectContext,
    changed: &[Task],
    original: &[Task],
    has_target_milestone: bool,
    target_milestone: &Option<String>,
) -> Result<Vec<Task>, BoardOrderError> {
    let mut written = Vec::new();
    for task in changed {
        let before = original.iter().find(|candidate| candidate.id == task.id);
        let input = edit_input_for(before, task, has_target_milestone, target_milestone);
        if input.status.is_none() && input.ordinal.is_none() && input.milestone.is_none() {
            written.push(task.clone());
            continue;
        }
        let mutated = mutate::edit_task(project, &task.id, input)?;
        written.push(mutated.task);
    }
    Ok(written)
}

/// Reorders one task inside a target status lane.
pub fn reorder_task(
    project: &ProjectContext,
    task_id: &str,
    target_status: &str,
    ordered_task_ids: &[String],
    target_milestone: Option<Option<String>>,
) -> Result<ReorderOutcome, BoardOrderError> {
    let task_id = task_id.trim();
    let target_status = target_status.trim();
    let raw_ordered: Vec<String> = ordered_task_ids
        .iter()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    if task_id.is_empty() {
        return Err(BoardOrderError::Validation(
            "taskId is required".to_string(),
        ));
    }
    if target_status.is_empty() {
        return Err(BoardOrderError::Validation(
            "targetStatus is required".to_string(),
        ));
    }
    if raw_ordered.is_empty() {
        return Err(BoardOrderError::Validation(
            "orderedTaskIds must include at least one task".to_string(),
        ));
    }
    let prefix = canonical_prefix(project);
    let task_id = canonical_task_id(task_id, &prefix);
    let ordered: Vec<String> = raw_ordered
        .iter()
        .map(|id| canonical_task_id(id, &prefix))
        .collect();
    if !ordered.iter().any(|id| id == &task_id) {
        return Err(BoardOrderError::Validation(
            "orderedTaskIds must include the task being moved".to_string(),
        ));
    }
    let mut seen: Vec<String> = Vec::new();
    for id in &ordered {
        if seen.iter().any(|existing| existing == id) {
            return Err(BoardOrderError::Validation(format!(
                "Duplicate task id {id} in orderedTaskIds"
            )));
        }
        seen.push(id.clone());
    }
    let tasks = task::load_tasks(project)
        .map_err(|error| BoardOrderError::Validation(error.to_string()))?;
    let resolutions = resolve_requested(&tasks, &ordered, &prefix)?;
    let valid_tasks: Vec<&Task> = resolutions.into_iter().flatten().collect();
    let moved_index = valid_tasks
        .iter()
        .position(|task| canonical_task_id(&task.id, &prefix) == task_id)
        .ok_or_else(|| {
            BoardOrderError::Validation(format!("Task {task_id} not found while reordering"))
        })?;
    let moved_task = valid_tasks[moved_index].clone();
    let previous = if moved_index > 0 {
        valid_tasks[moved_index - 1].ordinal
    } else {
        None
    };
    let next = if moved_index + 1 < valid_tasks.len() {
        valid_tasks[moved_index + 1].ordinal
    } else {
        None
    };
    let (new_ordinal, requires_rebalance) =
        calculate_new_ordinal(previous, next, DEFAULT_ORDINAL_STEP);
    let has_target = target_milestone.is_some();
    let normalized_target = normalized_target_milestone(&target_milestone).flatten();
    let mut updated_moved = moved_task.clone();
    updated_moved.status = target_status.to_string();
    if has_target {
        updated_moved.milestone = normalized_target.clone();
    }
    updated_moved.ordinal = Some(new_ordinal.round() as i64);
    let mut in_order: Vec<Task> = valid_tasks.iter().map(|task| (*task).clone()).collect();
    in_order[moved_index] = updated_moved.clone();
    let updates = resolve_ordinal_conflicts(
        &in_order,
        DEFAULT_ORDINAL_STEP,
        DEFAULT_ORDINAL_STEP,
        requires_rebalance,
    );
    let mut merged = in_order.clone();
    for (index, ordinal) in updates {
        merged[index].ordinal = Some(ordinal);
    }
    let original: Vec<Task> = valid_tasks.iter().map(|task| (*task).clone()).collect();
    let changed = changes_from(&merged, &original, has_target, &normalized_target);
    let written = apply_changes(project, &changed, &original, has_target, &normalized_target)?;
    let updated_task = written
        .iter()
        .find(|task| task.id == moved_task.id)
        .cloned()
        .unwrap_or(updated_moved);
    Ok(ReorderOutcome {
        updated_task,
        changed_tasks: written,
    })
}

/// Moves tasks into a status lane, appending after the rendered column.
pub fn move_tasks_to_status(
    project: &ProjectContext,
    task_ids: &[String],
    target_status: &str,
    target_milestone: Option<Option<String>>,
) -> Result<MoveOutcome, BoardOrderError> {
    let target_status = target_status.trim();
    if target_status.is_empty() {
        return Err(BoardOrderError::Validation(
            "targetStatus is required".to_string(),
        ));
    }
    let prefix = canonical_prefix(project);
    let requested = unique_requested(task_ids, &prefix);
    if requested.is_empty() {
        return Err(BoardOrderError::Validation(
            "taskIds must include at least one task".to_string(),
        ));
    }
    let tasks = task::load_tasks(project)
        .map_err(|error| BoardOrderError::Validation(error.to_string()))?;
    let mut failures: Vec<MoveFailure> = Vec::new();
    let mut tasks_to_move: Vec<Task> = Vec::new();
    for raw in &requested {
        match mutate::resolve_task_strict(&tasks, raw, &prefix) {
            mutate::TaskResolution::Found(task) => tasks_to_move.push(task.clone()),
            mutate::TaskResolution::Ambiguous(items) => {
                let error = MutationError::Ambiguous {
                    id: canonical_task_id(raw, &prefix),
                    candidates: items
                        .iter()
                        .filter_map(|task| task.file_path.as_ref())
                        .map(|path| path.display().to_string())
                        .collect(),
                };
                failures.push(MoveFailure {
                    task_id: raw.clone(),
                    reason: error.to_string(),
                });
            }
            mutate::TaskResolution::NotFound | mutate::TaskResolution::Invalid => {
                failures.push(MoveFailure {
                    task_id: raw.clone(),
                    reason: format!("Task {raw} not found."),
                });
            }
        }
    }
    if tasks_to_move.is_empty() {
        return Ok(MoveOutcome {
            moved_tasks: Vec::new(),
            changed_tasks: Vec::new(),
            failures,
        });
    }
    let has_target = target_milestone.is_some();
    let normalized_target = normalized_target_milestone(&target_milestone).flatten();
    let apply_move = |task: &Task| -> Task {
        let mut moved = task.clone();
        moved.status = target_status.to_string();
        if has_target {
            moved.milestone = normalized_target.clone();
        }
        moved
    };
    let moved_ids: Vec<String> = tasks_to_move
        .iter()
        .map(|task| canonical_task_id(&task.id, &prefix))
        .collect();
    let staying_ids: Vec<String> = tasks_to_move
        .iter()
        .filter(|task| task.status == target_status)
        .map(|task| canonical_task_id(&task.id, &prefix))
        .collect();
    let arriving: Vec<&Task> = tasks_to_move
        .iter()
        .filter(|task| !staying_ids.contains(&canonical_task_id(&task.id, &prefix)))
        .collect();
    let (moved, changed, original): (Vec<Task>, Vec<Task>, Vec<Task>) = if arriving.is_empty() {
        let moved: Vec<Task> = tasks_to_move.iter().map(apply_move).collect();
        let original = tasks_to_move.clone();
        let changed: Vec<Task> = moved
            .iter()
            .filter(|task| {
                let before = original
                    .iter()
                    .find(|candidate| candidate.id == task.id)
                    .expect("original task exists");
                before.status != task.status || before.milestone != task.milestone
            })
            .cloned()
            .collect();
        (moved, changed, original)
    } else {
        let in_target_lane = |task: &Task| -> bool {
            if !has_target {
                return true;
            }
            let lane = task.milestone.as_deref().map(str::trim).unwrap_or("");
            lane == normalized_target.as_deref().unwrap_or("")
        };
        let column_tasks: Vec<Task> = {
            let mut column: Vec<Task> = tasks
                .iter()
                .filter(|task| task.status == target_status)
                .filter(|task| {
                    let key = canonical_task_id(&task.id, &prefix);
                    if staying_ids.contains(&key) {
                        true
                    } else {
                        !moved_ids.contains(&key) && in_target_lane(task)
                    }
                })
                .cloned()
                .collect();
            column.sort_by(|left, right| match (left.ordinal, right.ordinal) {
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(left_ordinal), Some(right_ordinal)) => left_ordinal
                    .cmp(&right_ordinal)
                    .then_with(|| crate::task::compare_task_ids(&left.id, &right.id)),
                (None, None) => crate::task::compare_task_ids(&left.id, &right.id),
            });
            column
        };
        let mut column_applied: Vec<Task> = column_tasks
            .iter()
            .map(|task| {
                if staying_ids.contains(&canonical_task_id(&task.id, &prefix)) {
                    apply_move(task)
                } else {
                    task.clone()
                }
            })
            .collect();
        let mut arriving_rows: Vec<Task> = arriving
            .iter()
            .map(|task| {
                let mut row = apply_move(task);
                row.ordinal = None;
                row
            })
            .collect();
        column_applied.append(&mut arriving_rows);
        let updates = resolve_ordinal_conflicts(
            &column_applied,
            DEFAULT_ORDINAL_STEP,
            DEFAULT_ORDINAL_STEP,
            false,
        );
        for (index, ordinal) in updates {
            column_applied[index].ordinal = Some(ordinal);
        }
        let original: Vec<Task> = {
            let mut base: Vec<Task> = tasks
                .iter()
                .filter(|task| task.status == target_status)
                .cloned()
                .collect();
            for task in &tasks_to_move {
                if !base.iter().any(|candidate| candidate.id == task.id) {
                    base.push(task.clone());
                }
            }
            base
        };
        let moved: Vec<Task> = tasks_to_move
            .iter()
            .map(|task| {
                column_applied
                    .iter()
                    .find(|candidate| candidate.id == task.id)
                    .cloned()
                    .unwrap_or_else(|| apply_move(task))
            })
            .collect();
        let changed: Vec<Task> = column_applied
            .iter()
            .filter(|task| {
                let Some(before) = original.iter().find(|candidate| candidate.id == task.id) else {
                    return true;
                };
                before.status != task.status
                    || before.ordinal != task.ordinal
                    || before.milestone != task.milestone
            })
            .cloned()
            .collect();
        (moved, changed, original)
    };
    let written = apply_changes(project, &changed, &original, has_target, &normalized_target)?;
    let resolve_written = |task: &Task| -> Task {
        written
            .iter()
            .find(|candidate| candidate.id == task.id)
            .cloned()
            .unwrap_or_else(|| task.clone())
    };
    let moved_tasks: Vec<Task> = moved.iter().map(|task| resolve_written(task)).collect();
    Ok(MoveOutcome {
        moved_tasks,
        changed_tasks: written,
        failures,
    })
}
