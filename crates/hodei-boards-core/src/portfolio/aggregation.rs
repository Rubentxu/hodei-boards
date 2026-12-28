//! Portfolio aggregation (HDB-156): the read view over
//! authorized sources, per-source coverage and the listed
//! entries; direct resolution and transitive closure stay
//! in `blockers`, shared by the full authorized slice.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::experience::{eq_ci, WorkFilter};
use crate::federation::CoverageStatus;

use super::blockers::{
    effective_state, resolve_reference, status_class_of, transitive_blockers,
    PortfolioDependencyRef, RawNode, DEP_RESOLVED_NOT_COMPLETED,
};
use super::scope::{
    declared_revision, GlobalReference, PortfolioError, PortfolioKey, PortfolioRevisionRef,
    PortfolioSourceInput, PortfolioSourceState,
};
use super::PORTFOLIO_SCHEMA_VERSION;

/// Entry state: configured terminal status reached.
pub const ENTRY_COMPLETED: &str = "completed";
/// Entry state: no visible blockers and no unknowns.
pub const ENTRY_OPEN: &str = "open";
/// Entry state: at least one visible unfinished blocker.
pub const ENTRY_BLOCKED: &str = "blocked";
/// Entry state: visible blockers plus unknown dependency state.
pub const ENTRY_BLOCKED_UNKNOWN: &str = "blocked-unknown";
/// Entry state: no visible blockers, but dependency state unknown.
pub const ENTRY_UNKNOWN: &str = "unknown";

/// One authorized task in the portfolio, keyed by its complete
/// global key. Hierarchy (parent) stays apart from dependencies:
/// a parent is never a blocker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioEntry {
    /// Complete global identity (never the bare task id).
    pub key: PortfolioKey,
    /// Canonical wire form of the key (the portable portfolio link).
    pub canonical_key: String,
    /// Stable deep link (`boards://account/source/TASK[@inc]`).
    pub deep_link: String,
    /// Visible task identifier inside its project.
    pub task_id: String,
    /// Task title as stored in the owning source.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// `completed`, `pending` or `unconfigured` under the owning
    /// project's configured statuses.
    pub status_class: String,
    /// Owning account.
    pub account: String,
    /// Owning source identifier.
    pub source_id: String,
    /// Owning project identifier, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Canonical source HRN, when registry-bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hrn: Option<String>,
    /// Revision served by the owning source, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<PortfolioRevisionRef>,
    /// SHA-256 of the canonical task file bytes, when read: the
    /// expected revision an edit through the portfolio must
    /// present to the owning source service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_revision: Option<String>,
    /// Optional planning team (UX-02), when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Optional planning work type, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    /// Optional planning iteration, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<String>,
    /// Planning extension state (`absent`, `known`,
    /// `unknown-version`, `unparseable`).
    pub planning_state: String,
    /// Resolved native parent canonical key, when the parent is
    /// visible in the same source. Hierarchy, not a blocker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_key: Option<String>,
    /// Direct dependencies resolved against the authorized slice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<PortfolioDependencyRef>,
    /// Unique canonical keys of visible unfinished transitive
    /// dependencies (a descendant reached by several paths or
    /// projects appears once), sorted.
    pub transitive_blocker_keys: Vec<String>,
    /// Number of distinct unresolved dependency references in
    /// the transitive closure (withheld, absent or unreadable).
    pub transitive_unknown_count: usize,
    /// `completed`, `open`, `blocked`, `blocked-unknown` or
    /// `unknown`. Unknown is never presented as unblocked.
    pub state: String,
    /// Whether every dependency is resolved-completed (false
    /// whenever any blocker or unknown exists).
    pub unblocked: bool,
    /// Whether the task can start now: unblocked, not completed
    /// and in the owning project's initial status.
    pub ready: bool,
    /// Canonical keys of direct dependents that completing this
    /// task alone would unblock (sole remaining visible blocker,
    /// no unknown dependency state).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlocks: Vec<String>,
}

/// One unlockable result: completing the blocker key is the sole
/// remaining step that unblocks the dependent key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioUnlock {
    /// Canonical key of the blocking task.
    pub blocker_key: String,
    /// Canonical key of the task it would unblock.
    pub dependent_key: String,
}

/// Per-source coverage of a portfolio view, with the revision
/// actually served. A denied source is redacted (no id, HRN or
/// revision), mirroring the federation contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioSourceCoverage {
    /// Source identifier, `None` when the source is denied.
    pub source_id: Option<String>,
    /// Project identifier, when bound and readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Canonical source HRN, when registry-bound and readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hrn: Option<String>,
    /// Effective read state (`ok`, `unavailable`,
    /// `permission-denied`, `limit-exhausted`, `stale`).
    pub state: String,
    /// Revision served by the source, when known (kept even for
    /// a stale or down source that served it earlier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<PortfolioRevisionRef>,
    /// Observation instant (Unix seconds), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_unix: Option<i64>,
    /// Age of the observation at view time, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_seconds: Option<u64>,
    /// Whether the observation exceeds the accepted maximum age.
    pub stale: bool,
    /// Whether the served working tree differs from the
    /// declared revision (see `PortfolioRevisionRef::dirty`):
    /// coverage is partial while the tasks remain served.
    pub dirty: bool,
    /// Visible items this source contributed to the view.
    pub visible_items: usize,
    /// Anonymous withheld items inside the source.
    pub withheld_items: usize,
}

/// Multi-project portfolio view: a read-only list/table over
/// authorized sources. There is no atomic cross-source snapshot;
/// `coverage_status` and per-source revisions say exactly what
/// was served. `partial`/`unknown` never claim completeness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioView {
    /// DTO schema version.
    pub schema_version: u32,
    /// `complete`, `partial` or `unknown`.
    pub coverage_status: String,
    /// Whether coverage is less than complete.
    pub partial: bool,
    /// Per-source coverage in input order.
    pub sources: Vec<PortfolioSourceCoverage>,
    /// Sources that failed to be read (down or limited).
    pub failed_sources: usize,
    /// Sources the principal cannot read (anonymous).
    pub withheld_sources: usize,
    /// Listed entries sorted by canonical key.
    pub entries: Vec<PortfolioEntry>,
    /// Number of listed entries.
    pub total_items: usize,
    /// Listed entries with visible unfinished blockers.
    pub blocked_count: usize,
    /// Listed entries whose dependency state is (partly) unknown.
    pub blocked_unknown_count: usize,
    /// Listed entries whose state is `open`.
    pub open_count: usize,
    /// Listed entries ready to start now.
    pub ready_count: usize,
    /// Listed completed entries.
    pub completed_count: usize,
    /// Distinct transitive blocker keys across listed entries:
    /// a shared descendant is counted once, however many paths
    /// or projects reach it.
    pub unique_blocker_count: usize,
    /// Unlockable results (sole remaining blocker per dependent).
    pub unlockable: Vec<PortfolioUnlock>,
    /// Distinct dependents in `unlockable`.
    pub unlockable_count: usize,
}

/// Builds the portfolio view over already-authorized sources.
///
/// Only servable (readable, fresh) sources contribute tasks and
/// resolvable blockers; every other source contributes coverage
/// (with its served revision) and makes references into it
/// unknown. Dependencies resolve over the full authorized slice
/// even when `filter` narrows the listed entries, like planning
/// resolves against the whole scope. Transitive blockers are a
/// visited set keyed by canonical key, so a shared descendant
/// reached by several paths or projects is counted once here and
/// once in `unique_blocker_count`.
#[must_use]
pub fn build_portfolio_view(
    sources: &[PortfolioSourceInput],
    filter: &WorkFilter,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> PortfolioView {
    let effective: Vec<PortfolioSourceState> = sources
        .iter()
        .map(|input| effective_state(input, now_unix, max_age_seconds).0)
        .collect();

    // Servable nodes, keyed by their complete global identity.
    let mut nodes: Vec<RawNode> = Vec::new();
    for (source_index, input) in sources.iter().enumerate() {
        if !effective[source_index].is_servable() {
            continue;
        }
        for item in &input.tasks {
            // The task scope carries its portable ownership
            // (account/source from the EXT-01 identity when one
            // was adapted, else the source scope); the engine
            // never adopts tasks from an unservable source.
            let Some(key) = PortfolioKey::new(
                item.task.scope.account.clone(),
                item.task.scope.source_id.clone(),
                item.task.scope.project_id.clone(),
                item.task.id.clone(),
                item.incarnation.clone(),
            ) else {
                continue;
            };
            let canonical = key.canonical();
            nodes.push(RawNode {
                status_class: status_class_of(
                    &item.task.status,
                    &input.configured_statuses,
                    input.terminal_status.as_deref(),
                ),
                key,
                canonical,
                task: item.task.clone(),
                file_revision: item.file_revision.clone(),
                source_index,
            });
        }
    }
    nodes.sort_by(|left, right| left.canonical.cmp(&right.canonical));

    let index_by_canonical: BTreeMap<String, usize> = nodes
        .iter()
        .enumerate()
        .map(|(position, node)| (node.canonical.clone(), position))
        .collect();

    // Direct dependency refs per node (full slice resolution).
    let direct_refs: Vec<Vec<PortfolioDependencyRef>> = nodes
        .iter()
        .map(|node| {
            node.task
                .dependencies
                .iter()
                .map(|written| {
                    resolve_reference(written, node.source_index, &nodes, sources, &effective)
                })
                .collect()
        })
        .collect();

    // Transitive closure per node over resolved-not-completed
    // targets; completed targets stop the walk. Unknown refs are
    // collected distinctly by (owner canonical, written). The
    // root is never its own blocker: in a dependency cycle (or a
    // self-dependency) the walk still terminates on the visited
    // set and the entry stays blocked, but the root never
    // appears in its own transitive blocker list and is never
    // counted in `unique_blocker_count` for itself.
    let mut all_entries: Vec<PortfolioEntry> = Vec::with_capacity(nodes.len());
    for (position, node) in nodes.iter().enumerate() {
        let completed = node.status_class == "completed";
        let (blockers, unknowns, saw_unfinished_edge_to_root) =
            transitive_blockers(position, &nodes, &direct_refs, &index_by_canonical);
        let has_blockers = !blockers.is_empty() || saw_unfinished_edge_to_root;
        let has_unknowns = !unknowns.is_empty();
        let state = if completed {
            ENTRY_COMPLETED
        } else if has_blockers && has_unknowns {
            ENTRY_BLOCKED_UNKNOWN
        } else if has_blockers {
            ENTRY_BLOCKED
        } else if has_unknowns {
            ENTRY_UNKNOWN
        } else {
            ENTRY_OPEN
        };
        let unblocked = state == ENTRY_OPEN;
        let source = &sources[node.source_index];
        let ready = unblocked
            && source
                .initial_status
                .as_deref()
                .is_some_and(|initial| eq_ci(&node.task.status, initial));
        // Native parent resolves inside the same source only and
        // is hierarchy, never a blocker.
        let parent_key = node.task.parent_task_id.as_deref().and_then(|parent| {
            let resolved =
                resolve_reference(parent, node.source_index, &nodes, sources, &effective);
            resolved.resolved_key
        });
        all_entries.push(PortfolioEntry {
            key: node.key.clone(),
            canonical_key: node.canonical.clone(),
            deep_link: node.key.deep_link(),
            task_id: node.task.id.clone(),
            title: node.task.title.clone(),
            status: node.task.status.clone(),
            status_class: node.status_class.to_string(),
            account: node.key.account.clone(),
            source_id: node.key.source_id.clone(),
            project_id: node.key.project_id.clone(),
            source_hrn: source.source_hrn.clone(),
            revision: source
                .revision
                .as_ref()
                .map(|revision| declared_revision(revision, source.working_tree_dirty)),
            file_revision: node.file_revision.clone(),
            team: node.task.team.clone(),
            work_type: node.task.work_type.clone(),
            iteration: node.task.iteration.clone(),
            planning_state: node.task.planning_state.clone(),
            parent_key,
            dependencies: direct_refs[position].clone(),
            transitive_blocker_keys: blockers.into_iter().collect(),
            transitive_unknown_count: unknowns.len(),
            state: state.to_string(),
            unblocked,
            ready,
            unlocks: Vec::new(),
        });
    }

    // Unlockable results over the full slice: a dependent whose
    // sole remaining visible blocker is B, with no unknowns.
    // A pair inside a dependency cycle is suppressed: when the
    // blocker itself depends transitively on the dependent (or
    // is the dependent, a self-dependency), completing the
    // blocker can never be the step that unblocks the dependent,
    // so nobody in a cycle is unlockable through the other.
    let mut transitive_by_canonical: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in &all_entries {
        transitive_by_canonical
            .entry(entry.canonical_key.clone())
            .or_default()
            .extend(entry.transitive_blocker_keys.iter().cloned());
    }
    let mut unlockable_all: Vec<PortfolioUnlock> = Vec::new();
    for entry in &all_entries {
        if entry.status_class == "completed" || entry.transitive_unknown_count > 0 {
            continue;
        }
        let remaining: Vec<&PortfolioDependencyRef> = entry
            .dependencies
            .iter()
            .filter(|dep| dep.state == DEP_RESOLVED_NOT_COMPLETED)
            .collect();
        if remaining.len() == 1 {
            if let Some(blocker) = &remaining[0].resolved_key {
                let cyclic = blocker == &entry.canonical_key
                    || transitive_by_canonical
                        .get(blocker.as_str())
                        .is_some_and(|deps| deps.contains(&entry.canonical_key));
                if !cyclic {
                    unlockable_all.push(PortfolioUnlock {
                        blocker_key: blocker.clone(),
                        dependent_key: entry.canonical_key.clone(),
                    });
                }
            }
        }
    }
    unlockable_all.sort_by(|left, right| {
        left.blocker_key
            .cmp(&right.blocker_key)
            .then_with(|| left.dependent_key.cmp(&right.dependent_key))
    });
    unlockable_all.dedup();

    // Filter narrows the listing only; resolution above used the
    // full authorized slice.
    let listed_canonical: BTreeSet<String> = all_entries
        .iter()
        .zip(nodes.iter())
        .filter(|(_, node)| filter.matches(&node.task))
        .map(|(entry, _)| entry.canonical_key.clone())
        .collect();
    let mut entries: Vec<PortfolioEntry> = all_entries
        .into_iter()
        .filter(|entry| listed_canonical.contains(&entry.canonical_key))
        .collect();
    for entry in &mut entries {
        entry.unlocks = unlockable_all
            .iter()
            .filter(|pair| {
                pair.blocker_key == entry.canonical_key
                    && listed_canonical.contains(&pair.dependent_key)
            })
            .map(|pair| pair.dependent_key.clone())
            .collect();
    }
    let unlockable: Vec<PortfolioUnlock> = unlockable_all
        .iter()
        .filter(|pair| listed_canonical.contains(&pair.dependent_key))
        .cloned()
        .collect();

    // Coverage and aggregates over the listed entries.
    let mut coverage_sources = Vec::with_capacity(sources.len());
    let mut failed_sources = 0usize;
    let mut withheld_sources = 0usize;
    let mut any_servable = false;
    let mut all_complete = !sources.is_empty();
    for (source_index, input) in sources.iter().enumerate() {
        let (state, stale, age) = effective_state(input, now_unix, max_age_seconds);
        if state.is_servable() {
            any_servable = true;
        }
        if matches!(
            state,
            PortfolioSourceState::Unavailable | PortfolioSourceState::LimitExhausted
        ) {
            failed_sources += 1;
        }
        if state == PortfolioSourceState::PermissionDenied {
            withheld_sources += 1;
        }
        if !state.is_servable() || input.withheld_items > 0 || input.working_tree_dirty {
            all_complete = false;
        }
        let denied = state == PortfolioSourceState::PermissionDenied;
        let visible_items = nodes
            .iter()
            .filter(|node| {
                node.source_index == source_index && listed_canonical.contains(&node.canonical)
            })
            .count();
        coverage_sources.push(PortfolioSourceCoverage {
            source_id: if denied {
                None
            } else {
                Some(input.source_id.clone())
            },
            project_id: if denied {
                None
            } else {
                input.project_id.clone()
            },
            source_hrn: if denied {
                None
            } else {
                input.source_hrn.clone()
            },
            state: state.as_str().to_string(),
            revision: if denied {
                None
            } else {
                input
                    .revision
                    .as_ref()
                    .map(|revision| declared_revision(revision, input.working_tree_dirty))
            },
            observed_at_unix: input.observed_at_unix,
            age_seconds: age,
            stale,
            dirty: !denied && input.working_tree_dirty,
            visible_items,
            withheld_items: input.withheld_items,
        });
    }
    let coverage_status = if sources.is_empty() || !any_servable {
        CoverageStatus::Unknown
    } else if all_complete {
        CoverageStatus::Complete
    } else {
        CoverageStatus::Partial
    };

    let unique_blockers: BTreeSet<String> = entries
        .iter()
        .flat_map(|entry| entry.transitive_blocker_keys.iter().cloned())
        .collect();
    let unlockable_dependents: BTreeSet<String> = unlockable
        .iter()
        .map(|pair| pair.dependent_key.clone())
        .collect();

    PortfolioView {
        schema_version: PORTFOLIO_SCHEMA_VERSION,
        coverage_status: coverage_status.as_str().to_string(),
        partial: coverage_status != CoverageStatus::Complete,
        sources: coverage_sources,
        failed_sources,
        withheld_sources,
        total_items: entries.len(),
        blocked_count: entries.iter().filter(|e| e.state == ENTRY_BLOCKED).count(),
        blocked_unknown_count: entries
            .iter()
            .filter(|e| e.state == ENTRY_BLOCKED_UNKNOWN || e.state == ENTRY_UNKNOWN)
            .count(),
        open_count: entries.iter().filter(|e| e.state == ENTRY_OPEN).count(),
        ready_count: entries.iter().filter(|e| e.ready).count(),
        completed_count: entries
            .iter()
            .filter(|e| e.state == ENTRY_COMPLETED)
            .count(),
        unique_blocker_count: unique_blockers.len(),
        unlockable_count: unlockable_dependents.len(),
        unlockable,
        entries,
    }
}

/// Opens a portable link against the authorized sources at open
/// time. Malformed input is `Invalid`; every other failure —
/// absent, withheld, ambiguous, wrong owner, wrong incarnation,
/// or an unservable source — is the same `NotFound`, so the link
/// never becomes an existence oracle across sources.
pub fn open_portable_link(
    sources: &[PortfolioSourceInput],
    link: &str,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> Result<PortfolioEntry, PortfolioError> {
    let Some(reference) = GlobalReference::parse(link) else {
        return Err(PortfolioError::Invalid);
    };
    let view = build_portfolio_view(sources, &WorkFilter::default(), now_unix, max_age_seconds);
    let mut candidates: Vec<&PortfolioEntry> = view
        .entries
        .iter()
        .filter(|entry| {
            entry.key.account == reference.account
                && entry.key.source_id == reference.source_id
                && reference
                    .project_id
                    .as_ref()
                    .is_none_or(|project| entry.key.project_id.as_deref() == Some(project))
                && reference
                    .incarnation
                    .as_ref()
                    .is_none_or(|inc| entry.key.incarnation.as_deref() == Some(inc))
                && eq_ci(&entry.key.task_id, &reference.task_id)
        })
        .collect();
    candidates.sort_by(|left, right| left.canonical_key.cmp(&right.canonical_key));
    // An exact duplicate key inside one source is ambiguous
    // (two files, same complete key): opening it answers the
    // same uniform NotFound as an absent task, never the
    // first entry in silence — aligned with edit, which
    // already refuses ambiguous identities without writing.
    if candidates.len() == 1 {
        Ok(candidates[0].clone())
    } else {
        Err(PortfolioError::NotFound)
    }
}
