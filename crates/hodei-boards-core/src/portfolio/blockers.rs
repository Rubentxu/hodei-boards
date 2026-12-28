//! Dependency resolution and transitive blockers (HDB-156):
//! direct references resolve inside the owning source or
//! against their named owner, and the transitive closure
//! counts a shared descendant once.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::experience::{eq_ci, WorkTaskInput};

use super::scope::{GlobalReference, PortfolioKey, PortfolioSourceInput, PortfolioSourceState};

/// Dependency state: resolved and completed in its owner source.
pub const DEP_RESOLVED_COMPLETED: &str = "resolved-completed";
/// Dependency state: resolved but not completed in its owner.
pub const DEP_RESOLVED_NOT_COMPLETED: &str = "resolved-not-completed";
/// Dependency state: absent, withheld or ambiguous in the
/// authorized slice (one uniform absence, never an oracle).
pub const DEP_NOT_IN_SLICE: &str = "not-in-authorized-slice";
/// Dependency state: the owning source is known to the portfolio
/// but could not be read fresh (down, denied, limited or stale),
/// so its state cannot be known and never counts as resolved.
pub const DEP_UNKNOWN_SOURCE: &str = "unknown-source";

/// One direct dependency of a portfolio entry, resolved against
/// the authorized slice. Bare references resolve only inside the
/// owning source; global references resolve only against their
/// named owner. `not-in-authorized-slice` covers absent,
/// withheld and ambiguous uniformly; `unknown-source` declares
/// the owning source unreadable or stale, so the dependency is
/// never presented as resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioDependencyRef {
    /// Dependency reference as written on the task.
    pub written: String,
    /// Canonical portfolio key when resolved, else `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_key: Option<String>,
    /// Visible task id of the resolved target, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_task_id: Option<String>,
    /// `resolved-completed`, `resolved-not-completed`,
    /// `not-in-authorized-slice` or `unknown-source`.
    pub state: String,
}

pub(super) fn effective_state(
    input: &PortfolioSourceInput,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> (PortfolioSourceState, bool, Option<u64>) {
    let age = input.observed_at_unix.map(|seen| {
        let delta = now_unix.saturating_sub(seen);
        if delta <= 0 {
            0
        } else {
            delta as u64
        }
    });
    let stale_by_age = matches!(input.state, PortfolioSourceState::Ok)
        && max_age_seconds.is_some_and(|max| age.is_some_and(|value| value > max));
    let stale = matches!(input.state, PortfolioSourceState::Stale) || stale_by_age;
    let state = if stale_by_age {
        PortfolioSourceState::Stale
    } else {
        input.state
    };
    (state, stale, age)
}

pub(super) fn status_class_of(
    status: &str,
    configured: &[String],
    terminal: Option<&str>,
) -> &'static str {
    if terminal.is_some_and(|terminal| eq_ci(status, terminal)) {
        "completed"
    } else if configured.iter().any(|value| eq_ci(value, status)) {
        "pending"
    } else {
        "unconfigured"
    }
}

/// Internal resolved node before public projection.
pub(super) struct RawNode {
    pub(super) key: PortfolioKey,
    pub(super) canonical: String,
    pub(super) task: WorkTaskInput,
    pub(super) file_revision: Option<String>,
    pub(super) source_index: usize,
    pub(super) status_class: &'static str,
}

/// Resolves one written reference from the node in source
/// `owner_source_index` against the servable slice. Bare ids
/// resolve only inside that physical source (their project
/// corpus), whatever portable account/source labels the
/// resolved nodes' keys carry.
pub(super) fn resolve_reference(
    written: &str,
    owner_source_index: usize,
    nodes: &[RawNode],
    sources: &[PortfolioSourceInput],
    effective: &[PortfolioSourceState],
) -> PortfolioDependencyRef {
    let unresolved = |state: &str| PortfolioDependencyRef {
        written: written.to_string(),
        resolved_key: None,
        target_task_id: None,
        state: state.to_string(),
    };
    let resolved_ref = |node: &RawNode| PortfolioDependencyRef {
        written: written.to_string(),
        resolved_key: Some(node.canonical.clone()),
        target_task_id: Some(node.task.id.clone()),
        state: if node.status_class == "completed" {
            DEP_RESOLVED_COMPLETED.to_string()
        } else {
            DEP_RESOLVED_NOT_COMPLETED.to_string()
        },
    };
    if let Some(reference) = GlobalReference::parse(written.trim()) {
        // A known but unservable owning source: state unknown,
        // never resolved. Unknown sources answer uniformly.
        let known_unservable = sources.iter().zip(effective).any(|(input, state)| {
            input.account == reference.account
                && input.source_id == reference.source_id
                && !state.is_servable()
        });
        let mut candidates: Vec<&RawNode> = nodes
            .iter()
            .filter(|node| {
                node.key.account == reference.account
                    && node.key.source_id == reference.source_id
                    && reference
                        .project_id
                        .as_ref()
                        .is_none_or(|project| node.key.project_id.as_deref() == Some(project))
                    && reference
                        .incarnation
                        .as_ref()
                        .is_none_or(|inc| node.key.incarnation.as_deref() == Some(inc))
                    && eq_ci(&node.key.task_id, &reference.task_id)
            })
            .collect();
        candidates.sort_by(|left, right| left.canonical.cmp(&right.canonical));
        candidates.dedup_by(|left, right| left.canonical == right.canonical);
        if candidates.len() == 1 {
            return resolved_ref(candidates[0]);
        }
        if known_unservable && candidates.is_empty() {
            return unresolved(DEP_UNKNOWN_SOURCE);
        }
        if known_unservable && reference.incarnation.is_some() {
            // Named incarnation in an unreadable source: the
            // reference itself distinguishes nothing more.
            return unresolved(DEP_UNKNOWN_SOURCE);
        }
        return unresolved(DEP_NOT_IN_SLICE);
    }
    // Bare reference: resolves only inside the owning source,
    // against exactly one visible task (readiness semantics).
    let mut candidates: Vec<&RawNode> = nodes
        .iter()
        .filter(|node| {
            node.source_index == owner_source_index && eq_ci(&node.key.task_id, written.trim())
        })
        .collect();
    candidates.sort_by(|left, right| left.canonical.cmp(&right.canonical));
    candidates.dedup_by(|left, right| left.canonical == right.canonical);
    if candidates.len() == 1 {
        resolved_ref(candidates[0])
    } else {
        unresolved(DEP_NOT_IN_SLICE)
    }
}

/// Transitive closure per node over resolved-not-completed
/// targets; completed targets stop the walk. Unknown refs are
/// collected distinctly by (owner canonical, written). The
/// root is never its own blocker: in a dependency cycle (or a
/// self-dependency) the walk still terminates on the visited
/// set and the entry stays blocked, but the root never
/// appears in its own transitive blocker list and is never
/// counted in `unique_blocker_count` for itself.
pub(super) fn transitive_blockers(
    position: usize,
    nodes: &[RawNode],
    direct_refs: &[Vec<PortfolioDependencyRef>],
    index_by_canonical: &BTreeMap<String, usize>,
) -> (BTreeSet<String>, BTreeSet<String>, bool) {
    let node = &nodes[position];
    let mut blockers: BTreeSet<String> = BTreeSet::new();
    let mut unknowns: BTreeSet<String> = BTreeSet::new();
    let mut saw_unfinished_edge_to_root = false;
    if node.status_class != "completed" {
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut stack: Vec<usize> = vec![position];
        while let Some(current) = stack.pop() {
            let current_node = &nodes[current];
            if !visited.insert(current_node.canonical.clone()) {
                continue;
            }
            for dep in &direct_refs[current] {
                match &dep.resolved_key {
                    Some(target_key) => {
                        if let Some(&target_pos) = index_by_canonical.get(target_key) {
                            if nodes[target_pos].status_class != "completed" {
                                if target_key == &node.canonical {
                                    saw_unfinished_edge_to_root = true;
                                } else {
                                    blockers.insert(target_key.clone());
                                }
                                stack.push(target_pos);
                            }
                        }
                    }
                    None => {
                        unknowns.insert(format!("{}::{}", current_node.canonical, dep.written));
                    }
                }
            }
        }
    }
    (blockers, unknowns, saw_unfinished_edge_to_root)
}
