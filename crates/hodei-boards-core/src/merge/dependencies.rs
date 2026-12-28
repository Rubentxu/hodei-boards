//! Dependency-cycle detection over an already-merged graph
//! (HDB-188): reports only the tasks inside a cycle so the
//! caller can retain exactly those while independent tasks keep
//! advancing. Field merging never calls this; the caller
//! coordinates both steps.

use std::collections::{BTreeMap, BTreeSet};

/// Tasks inside a dependency cycle of an already-merged graph.
/// `graph` maps each task ID to the dependency IDs it points at;
/// edges to IDs outside the graph cannot close a cycle here.
/// Deterministic: traversal follows the map's sorted order.
#[must_use]
pub fn cyclic_dependencies(graph: &BTreeMap<String, Vec<String>>) -> BTreeSet<String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mark {
        Visiting,
        Done,
    }
    fn visit(
        node: &str,
        graph: &BTreeMap<String, Vec<String>>,
        marks: &mut BTreeMap<String, Mark>,
        stack: &mut Vec<String>,
        cyclic: &mut BTreeSet<String>,
    ) {
        marks.insert(node.to_string(), Mark::Visiting);
        stack.push(node.to_string());
        if let Some(edges) = graph.get(node) {
            for next in edges.clone() {
                if !graph.contains_key(&next) {
                    continue;
                }
                match marks.get(&next) {
                    Some(Mark::Visiting) => {
                        if let Some(position) = stack.iter().position(|entry| entry == &next) {
                            cyclic.extend(stack[position..].iter().cloned());
                        }
                    }
                    Some(Mark::Done) => {}
                    None => visit(&next, graph, marks, stack, cyclic),
                }
            }
        }
        stack.pop();
        marks.insert(node.to_string(), Mark::Done);
    }
    let mut marks: BTreeMap<String, Mark> = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut cyclic: BTreeSet<String> = BTreeSet::new();
    for node in graph.keys() {
        if !marks.contains_key(node) {
            visit(node, graph, &mut marks, &mut stack, &mut cyclic);
        }
    }
    cyclic
}
