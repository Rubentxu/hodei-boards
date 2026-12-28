//! Dependency graph data: traversal, node/edge ordering and the
//! arena tree behind both presentations. Plain-text and JSON
//! rendering of this data live in `super::plain` and `super::json`;
//! this module owns no presentation.

use std::collections::{HashMap, HashSet};

use crate::config::BacklogConfig;
use crate::task::{canonical_task_id, compare_task_ids, is_terminal_status, Task};

#[derive(Debug, Clone)]
pub(super) struct GraphNodeData {
    pub(super) key: String,
    pub(super) id: String,
    pub(super) title: Option<String>,
    pub(super) status: Option<String>,
    pub(super) state: &'static str,
    pub(super) completed: bool,
    pub(super) dependency_depth: Option<i64>,
    pub(super) dependent_depth: Option<i64>,
}

#[derive(Debug, Clone)]
pub(super) struct GraphEdgeData {
    pub(super) from: String,
    pub(super) to: String,
}

pub(super) struct DependencyGraphData {
    pub(super) root_id: String,
    pub(super) nodes: Vec<GraphNodeData>,
    pub(super) edges: Vec<GraphEdgeData>,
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
pub(super) enum GraphDirection {
    Dependencies,
    Dependents,
}

pub(super) fn build_dependency_graph_data(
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

pub(super) struct ArenaNode {
    pub(super) node_index: usize,
    pub(super) repeat: Option<&'static str>,
    pub(super) children: Vec<usize>,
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

pub(super) fn build_dependency_tree(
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
