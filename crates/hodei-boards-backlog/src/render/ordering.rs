//! Task ordering rules for rendering: prefix resolution, direct
//! subtask ordering and the list sort delegation. The sort rules
//! themselves stay single-sourced in `crate::task::sort_tasks`; this
//! module only owns the render-facing entry points.

use crate::config::BacklogConfig;
use crate::task::{compare_task_ids, sort_tasks, task_ids_equal, Task};

pub(crate) fn default_task_prefix(config: &BacklogConfig) -> &str {
    config
        .task_prefix
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("task")
}

pub(crate) fn direct_subtask_tasks<'a>(
    task: &Task,
    all_tasks: &'a [Task],
    prefix: &str,
) -> Vec<&'a Task> {
    let mut subtasks: Vec<&Task> = all_tasks
        .iter()
        .filter(|candidate| !candidate.archived)
        .filter(|candidate| {
            candidate
                .parent_task_id
                .as_deref()
                .is_some_and(|parent| task_ids_equal(parent, &task.id, prefix))
        })
        .collect();
    subtasks.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    subtasks
}

/// Sorts and renders tasks for the list command with the requested output mode.
#[must_use]
pub fn sort_for_list(
    tasks: &[Task],
    sort_field: Option<&str>,
    config: &BacklogConfig,
) -> Vec<Task> {
    sort_tasks(tasks, sort_field, config)
}
