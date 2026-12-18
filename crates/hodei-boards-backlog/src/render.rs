//! Plain-text and versioned JSON rendering for tasks and task lists.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::ser::SerializeMap;
use serde::Serialize;

use crate::config::BacklogConfig;
use crate::task::{
    canonical_task_id, compare_task_ids, is_terminal_status, section_tasks, sort_tasks,
    task_ids_equal, task_readiness, ChecklistItem, ReadinessIndex, Task,
};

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

#[derive(Debug, Clone)]
struct GraphNodeData {
    key: String,
    id: String,
    title: Option<String>,
    status: Option<String>,
    state: &'static str,
    completed: bool,
    dependency_depth: Option<i64>,
    dependent_depth: Option<i64>,
}

#[derive(Debug, Clone)]
struct GraphEdgeData {
    from: String,
    to: String,
}

struct DependencyGraphData {
    root_id: String,
    nodes: Vec<GraphNodeData>,
    edges: Vec<GraphEdgeData>,
}

enum TaskLookup<'a> {
    Resolved(&'a Task),
    Ambiguous,
    Missing,
}

fn lookup_task<'a>(records: &'a HashMap<String, Vec<&'a Task>>, key: &str) -> TaskLookup<'a> {
    match records.get(key) {
        None => TaskLookup::Missing,
        Some(list) if list.len() == 1 => TaskLookup::Resolved(list[0]),
        Some(_) => TaskLookup::Ambiguous,
    }
}

fn ensure_graph_node(
    nodes: &mut HashMap<String, GraphNodeData>,
    records: &HashMap<String, Vec<&Task>>,
    key: &str,
    reference: &str,
    config: &BacklogConfig,
) {
    if nodes.contains_key(key) {
        return;
    }
    let node = match lookup_task(records, key) {
        TaskLookup::Missing => {
            let trimmed = reference.trim();
            GraphNodeData {
                key: key.to_string(),
                id: if trimmed.is_empty() {
                    key.to_string()
                } else {
                    trimmed.to_string()
                },
                title: None,
                status: None,
                state: "missing",
                completed: false,
                dependency_depth: None,
                dependent_depth: None,
            }
        }
        TaskLookup::Ambiguous => GraphNodeData {
            key: key.to_string(),
            id: key.to_string(),
            title: None,
            status: None,
            state: "ambiguous",
            completed: false,
            dependency_depth: None,
            dependent_depth: None,
        },
        TaskLookup::Resolved(task) => GraphNodeData {
            key: key.to_string(),
            id: task.id.clone(),
            title: Some(task.title.clone()),
            status: Some(task.status.clone()),
            state: "resolved",
            completed: is_terminal_status(&task.status, config),
            dependency_depth: None,
            dependent_depth: None,
        },
    };
    nodes.insert(key.to_string(), node);
}

#[derive(Clone, Copy)]
enum GraphDirection {
    Dependencies,
    Dependents,
}

fn build_dependency_graph_data(
    root: &Task,
    all_tasks: &[Task],
    config: &BacklogConfig,
) -> DependencyGraphData {
    let mut records: HashMap<String, Vec<&Task>> = HashMap::new();
    for task in all_tasks {
        records
            .entry(canonical_task_id(&task.id, "task"))
            .or_default()
            .push(task);
    }
    let root_key = canonical_task_id(&root.id, "task");
    let mut nodes: HashMap<String, GraphNodeData> = HashMap::new();
    nodes.insert(
        root_key.clone(),
        GraphNodeData {
            key: root_key.clone(),
            id: root.id.clone(),
            title: Some(root.title.clone()),
            status: Some(root.status.clone()),
            state: "resolved",
            completed: is_terminal_status(&root.status, config),
            dependency_depth: Some(0),
            dependent_depth: Some(0),
        },
    );

    let mut declarers: HashMap<String, Vec<String>> = HashMap::new();
    for task in all_tasks {
        let from_key = canonical_task_id(&task.id, "task");
        for dependency in &task.dependencies {
            let to_key = canonical_task_id(dependency, "task");
            let list = declarers.entry(to_key).or_default();
            if !list.contains(&from_key) {
                list.push(from_key.clone());
            }
        }
    }
    for list in declarers.values_mut() {
        list.sort_by(|left, right| compare_task_ids(left, right));
    }

    let mut edges: HashSet<(String, String)> = HashSet::new();
    for direction in [GraphDirection::Dependencies, GraphDirection::Dependents] {
        let mut queue: Vec<(String, i64)> = vec![(root_key.clone(), 0)];
        let mut cursor = 0usize;
        while cursor < queue.len() {
            let (current_key, depth) = queue[cursor].clone();
            cursor += 1;
            let current_resolved = nodes
                .get(&current_key)
                .is_some_and(|node| node.state == "resolved");
            if !current_resolved {
                continue;
            }
            let neighbours: Vec<(String, String)> = match direction {
                GraphDirection::Dependencies => {
                    let declared: Vec<String> = if current_key == root_key {
                        root.dependencies.clone()
                    } else {
                        match lookup_task(&records, &current_key) {
                            TaskLookup::Resolved(task) => task.dependencies.clone(),
                            _ => Vec::new(),
                        }
                    };
                    declared
                        .into_iter()
                        .map(|reference| {
                            let key = canonical_task_id(&reference, "task");
                            (key, reference)
                        })
                        .collect()
                }
                GraphDirection::Dependents => declarers
                    .get(&current_key)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|key| (key.clone(), key))
                    .collect(),
            };
            for (neighbour_key, reference) in neighbours {
                ensure_graph_node(&mut nodes, &records, &neighbour_key, &reference, config);
                match direction {
                    GraphDirection::Dependencies => {
                        edges.insert((current_key.clone(), neighbour_key.clone()));
                    }
                    GraphDirection::Dependents => {
                        edges.insert((neighbour_key.clone(), current_key.clone()));
                    }
                }
                let already_reached =
                    nodes
                        .get(&neighbour_key)
                        .is_some_and(|node| match direction {
                            GraphDirection::Dependencies => node.dependency_depth.is_some(),
                            GraphDirection::Dependents => node.dependent_depth.is_some(),
                        });
                if already_reached {
                    continue;
                }
                if let Some(node) = nodes.get_mut(&neighbour_key) {
                    match direction {
                        GraphDirection::Dependencies => node.dependency_depth = Some(depth + 1),
                        GraphDirection::Dependents => node.dependent_depth = Some(depth + 1),
                    }
                }
                queue.push((neighbour_key, depth + 1));
            }
        }
    }

    let root_node = nodes.remove(&root_key);
    let mut ordered: Vec<GraphNodeData> = Vec::new();
    if let Some(root_node) = root_node {
        ordered.push(root_node);
    }
    let mut others: Vec<GraphNodeData> = nodes.into_values().collect();
    others.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    ordered.extend(others);
    let id_by_key: HashMap<String, String> = ordered
        .iter()
        .map(|node| (node.key.clone(), node.id.clone()))
        .collect();
    let mut edge_list: Vec<GraphEdgeData> = edges
        .into_iter()
        .map(|(from_key, to_key)| GraphEdgeData {
            from: id_by_key
                .get(&from_key)
                .cloned()
                .unwrap_or_else(|| from_key.clone()),
            to: id_by_key
                .get(&to_key)
                .cloned()
                .unwrap_or_else(|| to_key.clone()),
        })
        .collect();
    edge_list.sort_by(|left, right| {
        compare_task_ids(&left.from, &right.from)
            .then_with(|| compare_task_ids(&left.to, &right.to))
    });
    DependencyGraphData {
        root_id: root.id.clone(),
        nodes: ordered,
        edges: edge_list,
    }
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

struct ArenaNode {
    node_index: usize,
    repeat: Option<&'static str>,
    children: Vec<usize>,
}

#[derive(Clone, Copy)]
enum TreeTarget {
    Roots,
    Node(usize),
}

struct TreeFrame {
    id: String,
    child_ids: Vec<String>,
    position: usize,
    target: TreeTarget,
}

fn build_dependency_tree(
    graph: &DependencyGraphData,
    direction: GraphDirection,
) -> (Vec<ArenaNode>, Vec<usize>) {
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &graph.edges {
        let (parent, child) = match direction {
            GraphDirection::Dependencies => (edge.from.as_str(), edge.to.as_str()),
            GraphDirection::Dependents => (edge.to.as_str(), edge.from.as_str()),
        };
        children.entry(parent).or_default().push(child);
    }
    for list in children.values_mut() {
        list.sort_by(|left, right| compare_task_ids(left, right));
    }
    let node_index: HashMap<&str, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(index, node)| (node.id.as_str(), index))
        .collect();
    let root_id = graph.root_id.as_str();
    let mut expanded: HashSet<String> = HashSet::new();
    expanded.insert(root_id.to_string());
    let mut branch: HashSet<String> = HashSet::new();
    branch.insert(root_id.to_string());
    let mut arena: Vec<ArenaNode> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    let initial_children: Vec<String> = children
        .get(root_id)
        .map(|list| list.iter().map(|id| (*id).to_string()).collect())
        .unwrap_or_default();
    let mut stack: Vec<TreeFrame> = vec![TreeFrame {
        id: root_id.to_string(),
        child_ids: initial_children,
        position: 0,
        target: TreeTarget::Roots,
    }];
    loop {
        let Some(frame) = stack.last_mut() else {
            break;
        };
        if frame.position >= frame.child_ids.len() {
            let finished = stack.pop();
            if let Some(finished) = finished {
                branch.remove(&finished.id);
            }
            continue;
        }
        let child_id = frame.child_ids[frame.position].clone();
        frame.position += 1;
        let target = frame.target;
        let Some(&child_index) = node_index.get(child_id.as_str()) else {
            continue;
        };
        let push_node = |repeat: Option<&'static str>,
                         arena: &mut Vec<ArenaNode>,
                         roots: &mut Vec<usize>|
         -> usize {
            let arena_index = arena.len();
            arena.push(ArenaNode {
                node_index: child_index,
                repeat,
                children: Vec::new(),
            });
            match target {
                TreeTarget::Roots => roots.push(arena_index),
                TreeTarget::Node(parent) => arena[parent].children.push(arena_index),
            }
            arena_index
        };
        if branch.contains(&child_id) {
            push_node(Some("cycle"), &mut arena, &mut roots);
            continue;
        }
        if expanded.contains(&child_id) {
            push_node(Some("repeat"), &mut arena, &mut roots);
            continue;
        }
        expanded.insert(child_id.clone());
        if graph.nodes[child_index].state != "resolved" {
            push_node(None, &mut arena, &mut roots);
            continue;
        }
        branch.insert(child_id.clone());
        let arena_index = push_node(None, &mut arena, &mut roots);
        let next_children: Vec<String> = children
            .get(child_id.as_str())
            .map(|list| list.iter().map(|id| (*id).to_string()).collect())
            .unwrap_or_default();
        stack.push(TreeFrame {
            id: child_id,
            child_ids: next_children,
            position: 0,
            target: TreeTarget::Node(arena_index),
        });
    }
    (arena, roots)
}

fn graph_node_label(node: &GraphNodeData) -> String {
    if node.state != "resolved" {
        let reason = if node.state == "ambiguous" {
            "ambiguous task ID"
        } else {
            "unknown task ID"
        };
        return format!("{} - {reason}", node.id);
    }
    let state = if node.completed {
        "completed".to_string()
    } else {
        node.status.clone().unwrap_or_default()
    };
    let suffix = if state.is_empty() {
        String::new()
    } else {
        format!(" [{state}]")
    };
    let title = node.title.as_deref().map(str::trim).unwrap_or("");
    if title.is_empty() {
        format!("{}{suffix}", node.id)
    } else {
        format!("{} - {title}{suffix}", node.id)
    }
}

fn render_dependency_tree_lines(
    graph: &DependencyGraphData,
    direction: GraphDirection,
    lines: &mut Vec<String>,
) {
    let (arena, roots) = build_dependency_tree(graph, direction);
    struct RenderFrame {
        children: Vec<usize>,
        position: usize,
        prefix: String,
    }
    let mut stack: Vec<RenderFrame> = vec![RenderFrame {
        children: roots,
        position: 0,
        prefix: String::new(),
    }];
    loop {
        let Some(frame) = stack.last_mut() else {
            break;
        };
        if frame.position >= frame.children.len() {
            stack.pop();
            continue;
        }
        let child_index = frame.children[frame.position];
        frame.position += 1;
        let last = frame.position == frame.children.len();
        let prefix = frame.prefix.clone();
        let node = &arena[child_index];
        let label = graph_node_label(&graph.nodes[node.node_index]);
        let suffix = match node.repeat {
            Some("cycle") => " (cycle)",
            Some("repeat") => " (shown above)",
            _ => "",
        };
        lines.push(format!(
            "{prefix}{}{label}{suffix}",
            if last { "└─ " } else { "├─ " }
        ));
        if !node.children.is_empty() {
            let child_prefix = format!("{prefix}{}", if last { "   " } else { "│  " });
            stack.push(RenderFrame {
                children: node.children.clone(),
                position: 0,
                prefix: child_prefix,
            });
        }
    }
}

fn dependency_graph_plain_lines(graph: &DependencyGraphData) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for (direction, heading) in [
        (GraphDirection::Dependencies, "Depends on"),
        (GraphDirection::Dependents, "Dependents"),
    ] {
        let reached: Vec<&GraphNodeData> = graph
            .nodes
            .iter()
            .filter(|node| {
                let depth = match direction {
                    GraphDirection::Dependencies => node.dependency_depth,
                    GraphDirection::Dependents => node.dependent_depth,
                };
                depth.is_some_and(|value| value > 0)
            })
            .collect();
        if reached.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        let direct = reached
            .iter()
            .filter(|node| {
                let depth = match direction {
                    GraphDirection::Dependencies => node.dependency_depth,
                    GraphDirection::Dependents => node.dependent_depth,
                };
                depth == Some(1)
            })
            .count();
        lines.push(format!(
            "{heading} ({direct} direct, {} total):",
            reached.len()
        ));
        render_dependency_tree_lines(graph, direction, &mut lines);
    }
    lines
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

const STATUS_ICON_IN_PROGRESS: &str = "◒";
const STATUS_ICON_BLOCKED: &str = "●";
const STATUS_ICON_TODO: &str = "○";
const STATUS_ICON_REVIEW: &str = "◆";
const STATUS_ICON_TESTING: &str = "▣";
const STATUS_ICON_DONE: &str = "✔";

fn status_icon(status: &str, completed: bool) -> String {
    if completed {
        return STATUS_ICON_DONE.to_string();
    }
    match status.trim().to_lowercase().as_str() {
        "in progress" => STATUS_ICON_IN_PROGRESS.to_string(),
        "blocked" => STATUS_ICON_BLOCKED.to_string(),
        "review" => STATUS_ICON_REVIEW.to_string(),
        "testing" => STATUS_ICON_TESTING.to_string(),
        _ => STATUS_ICON_TODO.to_string(),
    }
}

fn format_priority_label(value: Option<&str>) -> Option<String> {
    let normalized = value?
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized.is_empty() {
        return None;
    }
    match normalized.as_str() {
        "high" => Some("High".to_string()),
        "medium" => Some("Medium".to_string()),
        "low" => Some("Low".to_string()),
        other => Some(
            other
                .split(' ')
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        ),
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let adjustment = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * adjustment + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

fn format_entry_header(label: &str, created_date: Option<&str>, author: Option<&str>) -> String {
    let mut parts = vec![label.to_string()];
    if let Some(author) = author.filter(|value| !value.is_empty()) {
        parts.push(author.to_string());
    }
    if let Some(date) = created_date.filter(|value| !value.is_empty()) {
        parts.push(format_display_date(Some(date), true));
    }
    parts.join(" - ")
}

fn format_display_date(date: Option<&str>, append_utc: bool) -> String {
    let Some(raw) = date else {
        return String::new();
    };
    let value = raw.trim();
    if value.is_empty() {
        return String::new();
    }
    let mut display = value.to_string();
    let explicit = value.split(['T', ' ']).nth(1).map(|time| {
        let time = time.trim();
        (time, true)
    });
    let bytes = value.as_bytes();
    let date_only = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit());
    if date_only {
        display = value.to_string();
    } else if let Some((time_part, _)) = explicit {
        let (time_core, timezone) = split_timezone(time_part);
        let time_without_fraction = time_core.split('.').next().unwrap_or(time_core);
        let parts: Vec<&str> = time_without_fraction.split(':').collect();
        if (parts.len() == 2 || parts.len() == 3)
            && parts[0].len() == 2
            && parts[1].len() == 2
            && parts
                .iter()
                .all(|part| part.chars().all(|ch| ch.is_ascii_digit()))
        {
            let hours: i64 = parts[0].parse().unwrap_or(0);
            let minutes: i64 = parts[1].parse().unwrap_or(0);
            let date = &value[..value.len() - time_part.len() - 1];
            let date_parts: Vec<i64> = date
                .split('-')
                .filter_map(|part| part.parse().ok())
                .collect();
            if date_parts.len() == 3 {
                if let Some(offset_minutes) = timezone {
                    let total = hours * 60 + minutes - offset_minutes;
                    let days = total.div_euclid(1440);
                    let remainder = total.rem_euclid(1440);
                    let base_days = days_from_civil(date_parts[0], date_parts[1], date_parts[2]);
                    let (year, month, day) = civil_from_days(base_days + days);
                    display = format!(
                        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
                        remainder / 60,
                        remainder % 60
                    );
                } else {
                    display = format!("{date} {:02}:{:02}", hours, minutes);
                }
            }
        }
    }
    if append_utc {
        format!("{display} (UTC)")
    } else {
        display
    }
}

fn split_timezone(time: &str) -> (&str, Option<i64>) {
    let trimmed = time.trim();
    if let Some(core) = trimmed.strip_suffix(['Z', 'z']) {
        return (core, Some(0));
    }
    if trimmed.len() >= 6 {
        let tail = &trimmed[trimmed.len() - 6..];
        let sign = tail.as_bytes()[0];
        if sign == b'+' || sign == b'-' {
            let rest = &tail[1..];
            let digits: String = rest.chars().filter(|ch| ch.is_ascii_digit()).collect();
            if digits.len() == 4 || digits.len() == 4 {
                let hours: i64 = digits[..2].parse().unwrap_or(0);
                let minutes: i64 = digits[2..].parse().unwrap_or(0);
                let total = (hours * 60 + minutes) * if sign == b'-' { -1 } else { 1 };
                return (&trimmed[..trimmed.len() - 6], Some(total));
            }
        }
    }
    if trimmed.len() >= 5 {
        let tail = &trimmed[trimmed.len() - 5..];
        if tail.starts_with('+') || tail.starts_with('-') {
            let rest = &tail[1..];
            let digits: String = rest.chars().filter(|ch| ch.is_ascii_digit()).collect();
            if digits.len() == 4 {
                let hours: i64 = digits[..2].parse().unwrap_or(0);
                let minutes: i64 = digits[2..].parse().unwrap_or(0);
                let total = (hours * 60 + minutes) * if tail.starts_with('-') { -1 } else { 1 };
                return (&trimmed[..trimmed.len() - 5], Some(total));
            }
        }
    }
    (trimmed, None)
}

/// Formats a stored date for display, normalizing an explicit timezone to UTC.
///
/// Date-only values stay as they are; a value with a time renders as
/// `YYYY-MM-DD HH:MM`, with an optional trailing ` (UTC)` label.
#[must_use]
pub fn format_utc_date_for_display(date: &str, append_utc: bool) -> String {
    format_display_date(Some(date), append_utc)
}

fn format_acceptance_suffix(task: &Task) -> String {
    if task.acceptance_criteria_items.is_empty() {
        return String::new();
    }
    let checked = task
        .acceptance_criteria_items
        .iter()
        .filter(|item| item.checked)
        .count();
    format!(" (ac: {checked}/{})", task.acceptance_criteria_items.len())
}

fn format_plain_row(task: &Task, include_status: bool) -> String {
    let priority = task
        .priority
        .as_ref()
        .map(|value| format!("[{}] ", value.to_uppercase()))
        .unwrap_or_default();
    let task_type = task
        .task_type
        .as_ref()
        .map(|value| format!("[{value}] "))
        .unwrap_or_default();
    let status = if include_status && !task.status.is_empty() {
        format!(" ({})", task.status)
    } else {
        String::new()
    };
    let acceptance = format_acceptance_suffix(task);
    let due = task
        .due_date
        .as_ref()
        .map(|date| format!(" (due {})", format_display_date(Some(date.as_str()), false)))
        .unwrap_or_default();
    format!(
        "  {priority}{task_type}{} - {}{status}{acceptance}{due}",
        task.id, task.title
    )
}

/// Formats one task summary line the way the MCP surface prints lists and searches.
#[must_use]
pub fn format_task_summary_line(task: &Task, include_status: bool) -> String {
    let priority = task
        .priority
        .as_ref()
        .map(|value| format!("[{}] ", value.to_uppercase()))
        .unwrap_or_default();
    let task_type = task
        .task_type
        .as_ref()
        .map(|value| format!("[{value}] "))
        .unwrap_or_default();
    let project = task
        .project
        .as_ref()
        .map(|value| format!("[{value}] "))
        .unwrap_or_default();
    let status = if include_status {
        let mut parts: Vec<&str> = Vec::new();
        if !task.status.trim().is_empty() {
            parts.push(task.status.as_str());
        }
        if task.archived {
            parts.push("archived");
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join(", "))
        }
    } else {
        String::new()
    };
    let acceptance = format_acceptance_suffix(task);
    let due = task
        .due_date
        .as_ref()
        .map(|date| format!(" (due {})", format_display_date(Some(date.as_str()), false)))
        .unwrap_or_default();
    format!(
        "  {priority}{task_type}{project}{} - {}{status}{acceptance}{due}",
        task.id, task.title
    )
}

/// Renders the plain task list exactly as the oracle groups it.
#[must_use]
pub fn render_task_list_plain(
    tasks: &[Task],
    sort_field: Option<&str>,
    config: &BacklogConfig,
) -> String {
    if tasks.is_empty() {
        return "No tasks found.\n".to_string();
    }
    let mut output = String::new();
    for (status, bucket) in section_tasks(tasks, sort_field, &config.statuses) {
        match status {
            None => {
                output.push_str("Tasks (sorted by priority):\n");
                for task in &bucket {
                    output.push_str(&format_plain_row(task, true));
                    output.push('\n');
                }
            }
            Some(status) => {
                let title = if status.is_empty() {
                    "No Status"
                } else {
                    status.as_str()
                };
                output.push_str(&format!("{title}:\n"));
                for task in &bucket {
                    output.push_str(&format_plain_row(task, false));
                    output.push('\n');
                }
                output.push('\n');
            }
        }
    }
    output
}

/// Renders the plain task view matching the oracle's section layout.
#[must_use]
pub fn render_task_view_plain(
    task: &Task,
    all_tasks: &[Task],
    config: &BacklogConfig,
    project_root: &Path,
    include_relations: bool,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(path) = &task.file_path {
        let absolute = if path.is_absolute() {
            path.clone()
        } else {
            project_root.join(path)
        };
        lines.push(format!("File: {}", absolute.display()));
        lines.push(String::new());
    }
    lines.push(format!("Task {} - {}", task.id, task.title));
    lines.push("=".repeat(50));
    lines.push(String::new());
    let completed = is_terminal_status(&task.status, config);
    let archived_suffix = if task.archived { " (archived)" } else { "" };
    lines.push(format!(
        "Status: {} {}{}",
        status_icon(&task.status, completed),
        task.status,
        archived_suffix
    ));
    if let Some(priority) = format_priority_label(task.priority.as_deref()) {
        lines.push(format!("Priority: {priority}"));
    }
    if let Some(task_type) = &task.task_type {
        lines.push(format!("Type: {task_type}"));
    }
    if let Some(project) = &task.project {
        lines.push(format!("Project: {project}"));
    }
    if let Some(ordinal) = task.ordinal {
        lines.push(format!("Ordinal: {ordinal}"));
    }
    if !task.assignee.is_empty() {
        let rendered: Vec<String> = task
            .assignee
            .iter()
            .map(|assignee| {
                if assignee.starts_with('@') {
                    assignee.clone()
                } else {
                    format!("@{assignee}")
                }
            })
            .collect();
        lines.push(format!("Assignee: {}", rendered.join(", ")));
    }
    if let Some(reporter) = &task.reporter {
        let rendered = if reporter.starts_with('@') {
            reporter.clone()
        } else {
            format!("@{reporter}")
        };
        lines.push(format!("Reporter: {rendered}"));
    }
    lines.push(format!(
        "Created: {}",
        format_display_date(Some(task.created_date.as_str()), true)
    ));
    if let Some(updated) = &task.updated_date {
        lines.push(format!(
            "Updated: {}",
            format_display_date(Some(updated.as_str()), true)
        ));
    }
    if let Some(due) = &task.due_date {
        lines.push(format!(
            "Due: {}",
            format_display_date(Some(due.as_str()), false)
        ));
    }
    if !task.labels.is_empty() {
        lines.push(format!("Labels: {}", task.labels.join(", ")));
    }
    if let Some(milestone) = &task.milestone {
        lines.push(format!("Milestone: {milestone}"));
    }
    let prefix = default_task_prefix(config);
    if let Some(parent) = &task.parent_task_id {
        let parent_title = if include_relations {
            all_tasks
                .iter()
                .filter(|candidate| !candidate.archived)
                .find(|candidate| task_ids_equal(&candidate.id, parent, prefix))
                .map(|candidate| candidate.title.as_str())
        } else {
            None
        };
        match parent_title {
            Some(title) if !title.is_empty() => {
                lines.push(format!("Parent: {parent} - {title}"));
            }
            _ => lines.push(format!("Parent: {parent}")),
        }
    }
    let subtasks = if include_relations {
        direct_subtask_tasks(task, all_tasks, prefix)
    } else {
        Vec::new()
    };
    if !subtasks.is_empty() {
        lines.push(format!("Subtasks ({}):", subtasks.len()));
        for subtask in subtasks {
            lines.push(format!("- {} - {}", subtask.id, subtask.title));
        }
    } else if !task.subtasks.is_empty() {
        lines.push(format!("Subtasks: {}", task.subtasks.len()));
    }
    if !task.references.is_empty() {
        lines.push(format!("References: {}", task.references.join(", ")));
    }
    if !task.documentation.is_empty() {
        lines.push(format!("Documentation: {}", task.documentation.join(", ")));
    }
    let graph = build_dependency_graph_data(task, all_tasks, config);
    let graph_lines = dependency_graph_plain_lines(&graph);
    if !graph_lines.is_empty() {
        lines.push(String::new());
        lines.push("Dependency Graph:".to_string());
        lines.push("-".repeat(50));
        lines.extend(graph_lines);
    }
    lines.push(String::new());
    lines.push("Description:".to_string());
    lines.push("-".repeat(50));
    let description = task.description.trim();
    lines.push(if description.is_empty() {
        "No description provided".to_string()
    } else {
        description.to_string()
    });
    lines.push(String::new());
    lines.push("Acceptance Criteria:".to_string());
    lines.push("-".repeat(50));
    if task.acceptance_criteria_items.is_empty() {
        lines.push("No acceptance criteria defined".to_string());
    } else {
        let mut items = task.acceptance_criteria_items.clone();
        items.sort_by_key(|item| item.index);
        for (position, item) in items.iter().enumerate() {
            let mark = if item.checked { "x" } else { " " };
            lines.push(format!("- [{mark}] #{} {}", position + 1, item.text));
        }
    }
    lines.push(String::new());
    lines.push("Definition of Done:".to_string());
    lines.push("-".repeat(50));
    if task.definition_of_done_items.is_empty() {
        lines.push("No Definition of Done items defined".to_string());
    } else {
        let mut items = task.definition_of_done_items.clone();
        items.sort_by_key(|item| item.index);
        for (position, item) in items.iter().enumerate() {
            let mark = if item.checked { "x" } else { " " };
            lines.push(format!("- [{mark}] #{} {}", position + 1, item.text));
        }
    }
    lines.push(String::new());
    if let Some(plan) = task
        .implementation_plan
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        lines.push("Implementation Plan:".to_string());
        lines.push("-".repeat(50));
        lines.push(plan.to_string());
        lines.push(String::new());
    }
    if let Some(notes) = task
        .implementation_notes
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        lines.push("Implementation Notes:".to_string());
        lines.push("-".repeat(50));
        lines.push(notes.to_string());
        lines.push(String::new());
    }
    if !task.modified_files.is_empty() {
        lines.push(format!(
            "Modified files: {}",
            task.modified_files.join(", ")
        ));
        lines.push(String::new());
    }
    if !task.questions.is_empty() {
        lines.push("Questions and answers:".to_string());
        lines.push("-".repeat(50));
        for question in &task.questions {
            lines.push(format_entry_header(
                &format!("Q{}", question.index),
                Some(question.created_date.as_str()),
                question.author.as_deref(),
            ));
            lines.push(question.body.clone());
            if let Some(answer) = &question.answer {
                lines.push(format_entry_header(
                    "Answer",
                    Some(answer.created_date.as_str()),
                    answer.author.as_deref(),
                ));
                lines.push(answer.body.clone());
                if question.decision_id.is_some() {
                    match task.question_decision_links.get(&question.index) {
                        Some(link) => lines.push(format!("Project decision: {link}")),
                        None => lines.push("Project decision unavailable".to_string()),
                    }
                }
            } else {
                lines.push("Unanswered".to_string());
            }
            lines.push(String::new());
        }
    }
    let comments: Vec<&crate::structured::TaskComment> = task
        .comments
        .iter()
        .filter(|comment| !comment.body.trim().is_empty())
        .collect();
    if !comments.is_empty() {
        lines.push("Comments:".to_string());
        lines.push("-".repeat(50));
        for comment in comments {
            let mut parts = vec![format!("#{}", comment.index)];
            if let Some(author) = comment.author.as_deref() {
                if !author.is_empty() {
                    parts.push(author.to_string());
                }
            }
            if !comment.created_date.is_empty() {
                parts.push(format_display_date(
                    Some(comment.created_date.as_str()),
                    true,
                ));
            }
            lines.push(parts.join(" - "));
            lines.push(comment.body.trim().to_string());
            lines.push(String::new());
        }
    }
    if let Some(summary) = task
        .final_summary
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        lines.push("Final Summary:".to_string());
        lines.push("-".repeat(50));
        lines.push(summary.to_string());
        lines.push(String::new());
    }
    let _ = all_tasks;
    lines.join("\n")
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
