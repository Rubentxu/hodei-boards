//! Versioned JSON rendering for tasks, task lists and graphs.

use std::path::Path;

use serde::ser::SerializeMap;
use serde::Serialize;

use crate::config::BacklogConfig;
use crate::task::{task_readiness, ChecklistItem, ReadinessIndex, Task};

use super::graph::build_dependency_graph_data;
use super::ordering::{default_task_prefix, direct_subtask_tasks};

/// Public lifecycle stamp: the recorded instant plus its provenance.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleStampJson {
    /// Instant of the transition, normalized like the other dates.
    pub at: Option<String>,
    /// Provenance of the recorded instant (`shared-write` or `journal`).
    pub origin: String,
}

/// Projects a stored lifecycle stamp; absent stays absent (unknown).
fn lifecycle_stamp_json(stamp: &Option<crate::task::LifecycleStamp>) -> Option<LifecycleStampJson> {
    stamp.as_ref().map(|stamp| LifecycleStampJson {
        at: normalize_public_date(Some(&stamp.at)),
        origin: stamp.origin.as_str().to_string(),
    })
}

/// Public summary of one task.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSummaryJson {
    /// Task identifier.
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task status.
    pub status: String,
    /// Whether the task comes from the archive.
    pub archived: bool,
    /// Configured task type.
    #[serde(rename = "type")]
    pub task_type: Option<String>,
    /// Configured priority.
    pub priority: Option<String>,
    /// Configured project.
    pub project: Option<String>,
    /// Assignees of the task.
    pub assignees: Vec<String>,
    /// Reporter of the task.
    pub reporter: Option<String>,
    /// Labels of the task.
    pub labels: Vec<String>,
    /// Milestone of the task.
    pub milestone: Option<String>,
    /// Parent task identifier.
    pub parent_task_id: Option<String>,
    /// Number of checked acceptance criteria.
    pub acceptance_criteria_completed: usize,
    /// Number of acceptance criteria.
    pub acceptance_criteria_count: usize,
    /// Direct dependency identifiers.
    pub dependencies: Vec<String>,
    /// Reference URLs or paths.
    pub references: Vec<String>,
    /// Files modified by the task.
    pub modified_files: Vec<String>,
    /// Ordering ordinal.
    pub ordinal: Option<i64>,
    /// Public creation date.
    pub created_at: Option<String>,
    /// Public update date.
    pub updated_at: Option<String>,
    /// Public due date.
    pub due_date: Option<String>,
    /// Reliable completion stamp; `null` when unknown.
    pub completed_at: Option<LifecycleStampJson>,
    /// Reliable latest-archiving stamp; `null` when unknown.
    pub archived_at: Option<LifecycleStampJson>,
    /// Reliable latest-restoration stamp; `null` when unknown.
    pub restored_at: Option<LifecycleStampJson>,
    /// Whether the task has no open blocker.
    pub is_ready: bool,
    /// Whether the task has unanswered questions.
    pub needs_feedback: bool,
}

struct GraphNodeJson {
    id: String,
    title: Option<String>,
    status: Option<String>,
    state: &'static str,
    completed: bool,
    dependency_depth: Option<i64>,
    dependent_depth: Option<i64>,
}

impl Serialize for GraphNodeJson {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("title", &self.title)?;
        map.serialize_entry("status", &self.status)?;
        map.serialize_entry("state", &self.state)?;
        if self.state == "resolved" {
            map.serialize_entry("completed", &self.completed)?;
            map.serialize_entry("dependencyDepth", &self.dependency_depth)?;
            map.serialize_entry("dependentDepth", &self.dependent_depth)?;
        } else {
            map.serialize_entry("dependencyDepth", &self.dependency_depth)?;
            map.serialize_entry("dependentDepth", &self.dependent_depth)?;
            map.serialize_entry("completed", &self.completed)?;
        }
        map.end()
    }
}

#[derive(Serialize)]
struct GraphEdgeJson {
    from: String,
    to: String,
}

#[derive(Serialize)]
struct DependencyGraphJson {
    root: String,
    nodes: Vec<GraphNodeJson>,
    edges: Vec<GraphEdgeJson>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadinessJson {
    is_ready: bool,
    is_blocked: bool,
    blocking_dependencies: Vec<String>,
    missing_dependencies: Vec<String>,
}

#[derive(Serialize)]
struct ChecklistItemJson {
    index: u32,
    text: String,
    checked: bool,
}

#[derive(Serialize)]
struct SubtaskJson {
    id: String,
    title: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskEntryJson {
    body: String,
    created_at: Option<String>,
    author: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CommentJson {
    index: u32,
    body: String,
    created_at: Option<String>,
    author: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QuestionJson {
    index: u32,
    body: String,
    created_at: Option<String>,
    author: Option<String>,
    answer: Option<TaskEntryJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskDetailsJson {
    id: String,
    title: String,
    status: String,
    archived: bool,
    #[serde(rename = "type")]
    task_type: Option<String>,
    priority: Option<String>,
    project: Option<String>,
    assignees: Vec<String>,
    reporter: Option<String>,
    labels: Vec<String>,
    milestone: Option<String>,
    parent_task_id: Option<String>,
    acceptance_criteria_completed: usize,
    acceptance_criteria_count: usize,
    dependencies: Vec<String>,
    references: Vec<String>,
    modified_files: Vec<String>,
    ordinal: Option<i64>,
    created_at: Option<String>,
    updated_at: Option<String>,
    due_date: Option<String>,
    completed_at: Option<LifecycleStampJson>,
    archived_at: Option<LifecycleStampJson>,
    restored_at: Option<LifecycleStampJson>,
    is_ready: bool,
    needs_feedback: bool,
    path: Option<String>,
    description: Option<String>,
    dependency_graph: DependencyGraphJson,
    readiness: ReadinessJson,
    documentation: Vec<String>,
    subtasks: Vec<SubtaskJson>,
    acceptance_criteria: Vec<ChecklistItemJson>,
    definition_of_done: Vec<ChecklistItemJson>,
    implementation_plan: Option<String>,
    implementation_notes: Option<String>,
    comments: Vec<CommentJson>,
    questions: Vec<QuestionJson>,
    final_summary: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskListDocumentJson {
    schema_version: u32,
    kind: &'static str,
    tasks: Vec<TaskSummaryJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_skip: Option<Option<usize>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskViewDocumentJson {
    schema_version: u32,
    kind: &'static str,
    task: TaskDetailsJson,
}

/// Normalizes a stored date into the public date format.
pub fn normalize_public_date(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    if value.is_empty() {
        return None;
    }
    let bytes = value.as_bytes();
    if bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
    {
        return Some(value.to_string());
    }
    let (date, rest) = if let Some(at) = value.find(['T', ' ']) {
        (&value[..at], &value[at + 1..])
    } else {
        (value, "")
    };
    if date.len() == 10 && rest.len() >= 5 {
        let time = rest.trim_end_matches(['Z', 'z']).trim();
        let time = time.split('.').next().unwrap_or(time);
        let parts: Vec<&str> = time.split(':').collect();
        if parts.len() >= 2
            && parts[0].len() == 2
            && parts[1].len() == 2
            && parts
                .iter()
                .all(|part| part.chars().all(|ch| ch.is_ascii_digit()))
        {
            let seconds = parts.get(2).copied().unwrap_or("00");
            return Some(format!("{date}T{}:{}:{seconds}Z", parts[0], parts[1]));
        }
    }
    Some(value.to_string())
}

fn checklist_counts(items: &[ChecklistItem]) -> (usize, usize) {
    let checked = items.iter().filter(|item| item.checked).count();
    (checked, items.len())
}

/// Builds the public summary of one task.
///
/// The summary carries the readiness verdict and the pending feedback of the
/// task, so every reading surface reports the same facts.
pub fn summary_of(task: &Task, all_tasks: &[Task], config: &BacklogConfig) -> TaskSummaryJson {
    let readiness = task_readiness(task, all_tasks, config);
    summary_with_ready(task, readiness.is_ready)
}

/// Builds the public summary of one task from a precomputed readiness verdict.
fn summary_with_ready(task: &Task, is_ready: bool) -> TaskSummaryJson {
    let (checked, total) = checklist_counts(&task.acceptance_criteria_items);
    TaskSummaryJson {
        id: task.id.clone(),
        title: task.title.clone(),
        status: task.status.clone(),
        archived: task.archived,
        task_type: task.task_type.clone(),
        priority: task.priority.clone(),
        project: task.project.clone(),
        assignees: task.assignee.clone(),
        reporter: task.reporter.clone(),
        labels: task.labels.clone(),
        milestone: task.milestone.clone(),
        parent_task_id: task.parent_task_id.clone(),
        acceptance_criteria_completed: checked,
        acceptance_criteria_count: total,
        dependencies: task.dependencies.clone(),
        references: task.references.clone(),
        modified_files: task.modified_files.clone(),
        ordinal: task.ordinal,
        created_at: normalize_public_date(Some(task.created_date.as_str())),
        updated_at: normalize_public_date(task.updated_date.as_deref()),
        due_date: normalize_public_date(task.due_date.as_deref()),
        completed_at: lifecycle_stamp_json(&task.completed_at),
        archived_at: lifecycle_stamp_json(&task.archived_at),
        restored_at: lifecycle_stamp_json(&task.restored_at),
        is_ready,
        needs_feedback: crate::questions::needs_feedback(task),
    }
}

/// Builds one summary using a shared [`ReadinessIndex`] over `all_tasks`.
#[must_use]
pub fn summary_with_index(
    task: &Task,
    index: &ReadinessIndex<'_>,
    config: &BacklogConfig,
) -> TaskSummaryJson {
    summary_with_ready(task, index.readiness(task, config).is_ready)
}

/// Builds the summaries of a batch with one shared readiness index, so a
/// whole-corpus listing resolves every dependency against a hash index
/// instead of rescanning the corpus per task. Output is identical to
/// mapping [`summary_of`] over the same slice.
#[must_use]
pub fn summaries_of(
    tasks: &[Task],
    all_tasks: &[Task],
    config: &BacklogConfig,
) -> Vec<TaskSummaryJson> {
    let index = ReadinessIndex::new(all_tasks, config);
    tasks
        .iter()
        .map(|task| summary_with_index(task, &index, config))
        .collect()
}

fn build_dependency_graph(
    task: &Task,
    all_tasks: &[Task],
    config: &BacklogConfig,
) -> DependencyGraphJson {
    let data = build_dependency_graph_data(task, all_tasks, config);
    DependencyGraphJson {
        root: data.root_id,
        nodes: data
            .nodes
            .into_iter()
            .map(|node| GraphNodeJson {
                id: node.id,
                title: node.title,
                status: node.status,
                state: node.state,
                completed: node.completed,
                dependency_depth: node.dependency_depth,
                dependent_depth: node.dependent_depth,
            })
            .collect(),
        edges: data
            .edges
            .into_iter()
            .map(|edge| GraphEdgeJson {
                from: edge.from,
                to: edge.to,
            })
            .collect(),
    }
}

/// Renders the dependency graph of one task with the browser field names.
///
/// The browser detail read names the root "rootId"; the CLI document keeps
/// its own schema built by "build_dependency_graph".
#[must_use]
pub fn api_dependency_graph_json(
    task: &Task,
    all_tasks: &[Task],
    config: &BacklogConfig,
) -> serde_json::Value {
    let data = build_dependency_graph_data(task, all_tasks, config);
    serde_json::json!({
        "rootId": data.root_id,
        "nodes": data
            .nodes
            .into_iter()
            .map(|node| {
                // The browser field order follows the oracle: resolved nodes list
                // "completed" before the depths and unresolved ones after them.
                serde_json::to_value(GraphNodeJson {
                    id: node.id,
                    title: node.title,
                    status: node.status,
                    state: node.state,
                    completed: node.completed,
                    dependency_depth: node.dependency_depth,
                    dependent_depth: node.dependent_depth,
                })
                .unwrap_or(serde_json::Value::Null)
            })
            .collect::<Vec<_>>(),
        "edges": data
            .edges
            .into_iter()
            .map(|edge| serde_json::json!({ "from": edge.from, "to": edge.to }))
            .collect::<Vec<_>>(),
    })
}

fn checklist_json(items: &[ChecklistItem]) -> Vec<ChecklistItemJson> {
    let mut sorted = items.to_vec();
    sorted.sort_by_key(|item| item.index);
    sorted
        .into_iter()
        .map(|item| ChecklistItemJson {
            index: item.index,
            text: item.text,
            checked: item.checked,
        })
        .collect()
}

fn details_of(
    task: &Task,
    all_tasks: &[Task],
    config: &BacklogConfig,
    project_root: &Path,
) -> TaskDetailsJson {
    let summary = summary_of(task, all_tasks, config);
    let readiness_value = task_readiness(task, all_tasks, config);
    let relative_path = task.file_path.as_ref().map(|path| {
        let absolute = if path.is_absolute() {
            path.clone()
        } else {
            project_root.join(path)
        };
        let relative = absolute.strip_prefix(project_root).unwrap_or(path);
        relative.to_string_lossy().replace('\\', "/")
    });
    TaskDetailsJson {
        id: summary.id,
        title: summary.title,
        status: summary.status,
        archived: summary.archived,
        task_type: summary.task_type,
        priority: summary.priority,
        project: summary.project,
        assignees: summary.assignees,
        reporter: summary.reporter,
        labels: summary.labels,
        milestone: summary.milestone,
        parent_task_id: summary.parent_task_id,
        acceptance_criteria_completed: summary.acceptance_criteria_completed,
        acceptance_criteria_count: summary.acceptance_criteria_count,
        dependencies: summary.dependencies,
        references: summary.references,
        modified_files: summary.modified_files,
        ordinal: summary.ordinal,
        created_at: summary.created_at,
        updated_at: summary.updated_at,
        due_date: summary.due_date,
        completed_at: summary.completed_at,
        archived_at: summary.archived_at,
        restored_at: summary.restored_at,
        is_ready: summary.is_ready,
        needs_feedback: summary.needs_feedback,
        path: relative_path,
        description: Some(task.description.clone()).filter(|text| !text.is_empty()),
        dependency_graph: build_dependency_graph(task, all_tasks, config),
        readiness: ReadinessJson {
            is_ready: readiness_value.is_ready,
            is_blocked: readiness_value.is_blocked,
            blocking_dependencies: readiness_value.blocking_dependencies,
            missing_dependencies: readiness_value.missing_dependencies,
        },
        documentation: task.documentation.clone(),
        subtasks: direct_subtask_tasks(task, all_tasks, default_task_prefix(config))
            .into_iter()
            .map(|subtask| SubtaskJson {
                id: subtask.id.clone(),
                title: subtask.title.clone(),
            })
            .collect(),
        acceptance_criteria: checklist_json(&task.acceptance_criteria_items),
        definition_of_done: checklist_json(&task.definition_of_done_items),
        implementation_plan: task.implementation_plan.clone(),
        implementation_notes: task.implementation_notes.clone(),
        comments: {
            let mut comments: Vec<&crate::structured::TaskComment> = task.comments.iter().collect();
            comments.sort_by_key(|comment| comment.index);
            comments
                .into_iter()
                .map(|comment| CommentJson {
                    index: comment.index,
                    body: comment.body.clone(),
                    created_at: normalize_public_date(Some(comment.created_date.as_str())),
                    author: comment.author.clone(),
                })
                .collect()
        },
        questions: task
            .questions
            .iter()
            .map(|question| QuestionJson {
                index: question.index,
                body: question.body.clone(),
                created_at: normalize_public_date(Some(question.created_date.as_str())),
                author: question.author.clone(),
                answer: question.answer.as_ref().map(|answer| TaskEntryJson {
                    body: answer.body.clone(),
                    created_at: normalize_public_date(Some(answer.created_date.as_str())),
                    author: answer.author.clone(),
                }),
                decision_id: task.question_decision_links.get(&question.index).cloned(),
            })
            .collect(),
        final_summary: task.final_summary.clone(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftSummaryJson {
    id: String,
    title: String,
    status: String,
    archived: bool,
    #[serde(rename = "type")]
    task_type: Option<String>,
    priority: Option<String>,
    project: Option<String>,
    assignees: Vec<String>,
    reporter: Option<String>,
    labels: Vec<String>,
    milestone: Option<String>,
    parent_task_id: Option<String>,
    acceptance_criteria_completed: usize,
    acceptance_criteria_count: usize,
    dependencies: Vec<String>,
    references: Vec<String>,
    modified_files: Vec<String>,
    ordinal: Option<i64>,
    created_at: Option<String>,
    updated_at: Option<String>,
    due_date: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftListDocumentJson {
    schema_version: u32,
    kind: &'static str,
    drafts: Vec<DraftSummaryJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_skip: Option<Option<usize>>,
}

fn draft_summary_of(task: &Task) -> DraftSummaryJson {
    let (checked, total) = checklist_counts(&task.acceptance_criteria_items);
    DraftSummaryJson {
        id: task.id.clone(),
        title: task.title.clone(),
        status: task.status.clone(),
        archived: task.archived,
        task_type: task.task_type.clone(),
        priority: task.priority.clone(),
        project: task.project.clone(),
        assignees: task.assignee.clone(),
        reporter: task.reporter.clone(),
        labels: task.labels.clone(),
        milestone: task.milestone.clone(),
        parent_task_id: task.parent_task_id.clone(),
        acceptance_criteria_completed: checked,
        acceptance_criteria_count: total,
        dependencies: task.dependencies.clone(),
        references: task.references.clone(),
        modified_files: task.modified_files.clone(),
        ordinal: task.ordinal,
        created_at: normalize_public_date(Some(task.created_date.as_str())),
        updated_at: normalize_public_date(task.updated_date.as_deref()),
        due_date: normalize_public_date(task.due_date.as_deref()),
    }
}

/// Renders the versioned JSON draft list document.
#[must_use]
pub fn render_draft_list_json(drafts: &[Task], page: Option<(usize, Option<usize>)>) -> String {
    let (total, next_skip) = match page {
        Some((total, next)) => (Some(total), Some(next)),
        None => (None, None),
    };
    let document = DraftListDocumentJson {
        schema_version: 1,
        kind: "draft-list",
        drafts: drafts.iter().map(draft_summary_of).collect(),
        total,
        next_skip,
    };
    format!(
        "{}\n",
        serde_json::to_string_pretty(&document).unwrap_or_else(|_| "{}".to_string())
    )
}

/// Renders the versioned JSON task list document.
#[must_use]
pub fn render_task_list_json(
    tasks: &[Task],
    all_tasks: &[Task],
    config: &BacklogConfig,
    page: Option<(usize, Option<usize>)>,
) -> String {
    let (total, next_skip) = match page {
        Some((total, next)) => (Some(total), Some(next)),
        None => (None, None),
    };
    let document = TaskListDocumentJson {
        schema_version: 1,
        kind: "task-list",
        tasks: summaries_of(tasks, all_tasks, config),
        total,
        next_skip,
    };
    format!(
        "{}\n",
        serde_json::to_string_pretty(&document).unwrap_or_else(|_| "{}".to_string())
    )
}

/// Renders the versioned JSON task view document.
#[must_use]
pub fn render_task_view_json(
    task: &Task,
    all_tasks: &[Task],
    config: &BacklogConfig,
    project_root: &Path,
) -> String {
    let document = TaskViewDocumentJson {
        schema_version: 1,
        kind: "task-view",
        task: details_of(task, all_tasks, config, project_root),
    };
    format!(
        "{}\n",
        serde_json::to_string_pretty(&document).unwrap_or_else(|_| "{}".to_string())
    )
}
