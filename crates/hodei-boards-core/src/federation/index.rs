//! Local index (HDB-158): indexed and observed entries, the
//! incremental refresh plan and ranked hot reads over the
//! built map. Freshness itself is decided in
//! [`super::freshness`]; this module only applies it.

use std::collections::{BTreeMap, BTreeSet};

use super::coverage::SelectiveTaskNode;
use super::freshness::{index_decision, IndexDecision};
use super::identity::{GlobalWorkItemId, SourceRevision};
use super::FederationModelError;

/// One entry of the incremental local index: the indexed revision
/// and digest of a task plus the facts a ranked read needs. The
/// permission fact (`readable`) is stored with the entry, so a hot
/// read never re-derives visibility differently from the build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalIndexEntry {
    id: GlobalWorkItemId,
    revision: SourceRevision,
    content_digest: Option<String>,
    rank: u64,
    readable: bool,
}

impl LocalIndexEntry {
    /// Builds one index entry from observed facts.
    #[must_use]
    pub fn new(
        id: GlobalWorkItemId,
        revision: SourceRevision,
        content_digest: Option<String>,
        rank: u64,
        readable: bool,
    ) -> Self {
        Self {
            id,
            revision,
            content_digest,
            rank,
            readable,
        }
    }

    /// Global identity of the indexed task.
    #[must_use]
    pub fn id(&self) -> &GlobalWorkItemId {
        &self.id
    }

    /// Revision the entry was indexed at.
    #[must_use]
    pub fn revision(&self) -> &SourceRevision {
        &self.revision
    }

    /// Content digest the entry was indexed with, when known.
    #[must_use]
    pub fn content_digest(&self) -> Option<&str> {
        self.content_digest.as_deref()
    }

    /// Rank key of the task (higher ranks first).
    #[must_use]
    pub const fn rank(&self) -> u64 {
        self.rank
    }

    /// Whether the reader may see this task.
    #[must_use]
    pub const fn readable(&self) -> bool {
        self.readable
    }
}

/// One task as observed at the origin during an index refresh,
/// without rank or permission facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedIndexTask {
    id: GlobalWorkItemId,
    revision: SourceRevision,
    content_digest: Option<String>,
}

impl ObservedIndexTask {
    /// Records one origin observation for the refresh comparison.
    #[must_use]
    pub fn new(
        id: GlobalWorkItemId,
        revision: SourceRevision,
        content_digest: Option<String>,
    ) -> Self {
        Self {
            id,
            revision,
            content_digest,
        }
    }

    /// Global identity of the observed task.
    #[must_use]
    pub fn id(&self) -> &GlobalWorkItemId {
        &self.id
    }

    /// Revision observed at the origin now.
    #[must_use]
    pub fn revision(&self) -> &SourceRevision {
        &self.revision
    }

    /// Content digest observed at the origin now, when known.
    #[must_use]
    pub fn content_digest(&self) -> Option<&str> {
        self.content_digest.as_deref()
    }
}

/// Per-record outcome of refreshing the local index against fresh
/// origin observations. Only records whose revision or digest moved
/// are invalidated; every other entry stays fresh and reusable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRefreshPlan {
    fresh: Vec<GlobalWorkItemId>,
    invalidated: Vec<GlobalWorkItemId>,
    added: Vec<GlobalWorkItemId>,
    missing: Vec<GlobalWorkItemId>,
}

impl IndexRefreshPlan {
    /// Indexed records still current at the origin.
    #[must_use]
    pub fn fresh(&self) -> &[GlobalWorkItemId] {
        &self.fresh
    }

    /// Indexed records whose origin moved, plus every indexed
    /// record that transitively depends on a moved or vanished
    /// record; only these rebuild.
    #[must_use]
    pub fn invalidated(&self) -> &[GlobalWorkItemId] {
        &self.invalidated
    }

    /// Observed tasks the index does not hold yet.
    #[must_use]
    pub fn added(&self) -> &[GlobalWorkItemId] {
        &self.added
    }

    /// Indexed records the origin no longer reports.
    #[must_use]
    pub fn missing(&self) -> &[GlobalWorkItemId] {
        &self.missing
    }
}

/// Plans an incremental index refresh record by record, reusing
/// [`index_decision`] per entry, then propagates invalidation over
/// `graph`: a record that transitively depends on an edited or
/// vanished record rebuilds too, even when its own indexed revision
/// still matches the origin, while unrelated records stay fresh.
/// Propagation walks the full graph (cycles terminate on the visited
/// set) but only reports indexed records. All output lists are
/// sorted by canonical identity.
pub fn plan_index_refresh(
    indexed: &[LocalIndexEntry],
    observed: &[ObservedIndexTask],
    graph: &[SelectiveTaskNode],
) -> Result<IndexRefreshPlan, FederationModelError> {
    let mut observed_by_id: BTreeMap<String, &ObservedIndexTask> = BTreeMap::new();
    for task in observed {
        if observed_by_id.insert(task.id.canonical(), task).is_some() {
            return Err(FederationModelError::InvalidIndex("duplicateObserved"));
        }
    }
    // Reverse adjacency: dependency key -> dependent keys.
    let mut dependents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut graph_seen: BTreeSet<String> = BTreeSet::new();
    for node in graph {
        if !graph_seen.insert(node.id.canonical()) {
            return Err(FederationModelError::InvalidIndex("duplicateGraphTask"));
        }
        for dependency in &node.dependencies {
            dependents
                .entry(dependency.canonical())
                .or_default()
                .insert(node.id.canonical());
        }
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut directly_invalidated: BTreeSet<String> = BTreeSet::new();
    let mut missing: Vec<GlobalWorkItemId> = Vec::new();
    for entry in indexed {
        let key = entry.id.canonical();
        if !seen.insert(key.clone()) {
            return Err(FederationModelError::InvalidIndex("duplicateTask"));
        }
        match observed_by_id.get(&key) {
            Some(task) => {
                let decision = index_decision(
                    Some((&entry.revision, entry.content_digest.as_deref())),
                    &task.revision,
                    task.content_digest.as_deref(),
                );
                if matches!(decision, IndexDecision::Invalidated) {
                    directly_invalidated.insert(key);
                }
            }
            None => missing.push(entry.id.clone()),
        }
    }
    // Affected set: direct seeds (edited or vanished records) plus
    // every transitive dependent reachable over the reverse graph.
    let mut affected: BTreeSet<String> = directly_invalidated.clone();
    for id in &missing {
        affected.insert(id.canonical());
    }
    let mut queue: Vec<String> = affected.iter().cloned().collect();
    while let Some(current) = queue.pop() {
        if let Some(dependents_of) = dependents.get(&current) {
            for dependent in dependents_of {
                if affected.insert(dependent.clone()) {
                    queue.push(dependent.clone());
                }
            }
        }
    }
    let mut fresh: Vec<GlobalWorkItemId> = Vec::new();
    let mut invalidated: Vec<GlobalWorkItemId> = Vec::new();
    for entry in indexed {
        let key = entry.id.canonical();
        if !observed_by_id.contains_key(&key) {
            continue; // Already reported under missing.
        }
        if affected.contains(&key) {
            invalidated.push(entry.id.clone());
        } else {
            fresh.push(entry.id.clone());
        }
    }
    let mut added: Vec<GlobalWorkItemId> = observed
        .iter()
        .filter(|task| !seen.contains(&task.id.canonical()))
        .map(|task| task.id.clone())
        .collect();
    let by_key = |a: &GlobalWorkItemId, b: &GlobalWorkItemId| a.canonical().cmp(&b.canonical());
    fresh.sort_by(by_key);
    invalidated.sort_by(by_key);
    missing.sort_by(by_key);
    added.sort_by(by_key);
    Ok(IndexRefreshPlan {
        fresh,
        invalidated,
        added,
        missing,
    })
}

/// Incremental local index over task entries, keyed by canonical
/// identity. Built once (cold) from observed facts; ranked reads
/// (hot) iterate the built map and never rebuild it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTaskIndex {
    entries: BTreeMap<String, LocalIndexEntry>,
}

impl LocalTaskIndex {
    /// Builds the index (cold path). Duplicate identities fail.
    pub fn build(entries: Vec<LocalIndexEntry>) -> Result<Self, FederationModelError> {
        let mut map: BTreeMap<String, LocalIndexEntry> = BTreeMap::new();
        for entry in entries {
            if map.insert(entry.id.canonical(), entry).is_some() {
                return Err(FederationModelError::InvalidIndex("duplicateTask"));
            }
        }
        Ok(Self { entries: map })
    }

    /// Number of indexed entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the index holds no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Entry by global identity, when indexed.
    #[must_use]
    pub fn get(&self, id: &GlobalWorkItemId) -> Option<&LocalIndexEntry> {
        self.entries.get(&id.canonical())
    }

    /// Ranked read over the built index (hot path): readable
    /// entries only, rank descending, canonical identity ascending
    /// as tie-break. A direct read must produce the same order.
    #[must_use]
    pub fn read_ranked(&self) -> Vec<GlobalWorkItemId> {
        let mut readable: Vec<&LocalIndexEntry> = self
            .entries
            .values()
            .filter(|entry| entry.readable)
            .collect();
        readable.sort_by(|a, b| {
            b.rank
                .cmp(&a.rank)
                .then_with(|| a.id.canonical().cmp(&b.id.canonical()))
        });
        readable.iter().map(|entry| entry.id.clone()).collect()
    }
}
