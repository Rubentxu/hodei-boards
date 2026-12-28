//! Incremental checkpoints and snapshot deltas (HDB-154).
//!
//! A checkpoint is bound to account, source, task and incarnation
//! and carries the manifest and snapshot it observed. Validation
//! rejects a checkpoint from another scope or with a tampered
//! manifest/snapshot digest, yields an explicit resync for a
//! checkpoint older than the declared maximum age, and otherwise
//! explains the delta between exactly the checkpoint snapshot
//! and the head snapshot. This module never widens visibility:
//! authorized references on rejection come from the facade, and
//! no content crosses scope.

use serde::{Deserialize, Serialize};

use crate::evidence::sha256_hex;
use crate::extension::TaskIdentity;

use super::budget::{BUDGET_COUNTER, BUDGET_UNIT};
use super::{
    authorized_references, CheckpointRejection, ContextBuildError, ContextBuildOptions,
    ContextCriterion, ContextDependency, ContextEvidenceRef, ContextManifest, ContextSource,
    ContextTaskData,
};

/// Schema identifier of the incremental context checkpoint.
pub const CONTEXT_CHECKPOINT_SCHEMA_VERSION: &str = "hodei-boards/context-checkpoint@1";

/// Default maximum accepted checkpoint age, in seconds.
pub const DEFAULT_CHECKPOINT_MAX_AGE_SECS: i64 = 3_600;

/// A criterion modified between the checkpoint snapshot and the head snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CriterionModification {
    /// Presentation index of the criterion in the current snapshot.
    pub index: u32,
    /// Previous criterion hash.
    pub previous_hash: String,
    /// Previous criterion text.
    pub previous_text: String,
    /// Current criterion hash.
    pub current_hash: String,
    /// Current criterion text.
    pub current_text: String,
}

/// A criterion whose identity survived but whose presentation index moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CriterionMove {
    /// Criterion identity.
    pub hash: String,
    /// Previous presentation index.
    pub previous_index: u32,
    /// Current presentation index.
    pub current_index: u32,
}

/// Criterion changes explained between two snapshots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CriteriaDelta {
    /// Criteria modified in place.
    pub modified: Vec<CriterionModification>,
    /// New criteria.
    pub added: Vec<ContextCriterion>,
    /// Removed criteria.
    pub removed: Vec<ContextCriterion>,
    /// Criteria that kept their identity and changed index.
    pub moved: Vec<CriterionMove>,
}

/// A dependency whose status or revision changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyChange {
    /// Dependency identifier.
    pub id: String,
    /// Previous status.
    pub previous_status: String,
    /// Current status.
    pub current_status: String,
    /// Previous revision.
    pub previous_revision: String,
    /// Current revision.
    pub current_revision: String,
}

/// Dependency changes explained between two snapshots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyDelta {
    /// Dependencies introduced after the base snapshot.
    pub added: Vec<ContextDependency>,
    /// Dependencies removed after the base snapshot.
    pub removed: Vec<ContextDependency>,
    /// Dependencies whose status or revision changed.
    pub changed: Vec<DependencyChange>,
}

/// Evidence changes explained between two snapshots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceDelta {
    /// Evidence records added after the base snapshot.
    pub added: Vec<ContextEvidenceRef>,
    /// Evidence records retired (absent from the head snapshot).
    pub retired: Vec<ContextEvidenceRef>,
}

/// Incremental delta over two explicit snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDelta {
    /// Manifest digest of the base snapshot.
    pub base_manifest_digest: String,
    /// Manifest digest of the head snapshot.
    pub head_manifest_digest: String,
    /// Criterion changes.
    pub criteria: CriteriaDelta,
    /// Dependency changes.
    pub dependencies: DependencyDelta,
    /// Evidence changes.
    pub evidence: EvidenceDelta,
    /// Whether any criterion changed, moved or changed checkbox state.
    pub criteria_changed: bool,
    /// Whether any dependency changed.
    pub dependencies_changed: bool,
    /// Whether any evidence was added or retired.
    pub evidence_changed: bool,
}

/// Explicit resync marker carried by a full capsule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextResync {
    /// Stable reason (checkpoint-too-old).
    pub reason: String,
    /// Whether the capsule carries a full snapshot.
    pub full_snapshot: bool,
}

/// Snapshotted state used to compute an incremental delta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshot {
    /// Criteria at snapshot time.
    pub criteria: Vec<ContextCriterion>,
    /// Visible authorized dependencies at snapshot time.
    pub dependencies: Vec<ContextDependency>,
    /// Visible evidence references at snapshot time.
    pub evidence: Vec<ContextEvidenceRef>,
}

/// Incremental checkpoint bound to one identity and manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextCheckpoint {
    /// Schema identifier of the checkpoint.
    pub schema_version: String,
    /// Verified or declared account boundary.
    pub account: String,
    /// Source identifier.
    pub source_id: String,
    /// Visible task identifier.
    pub task_id: String,
    /// Persisted incarnation when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<String>,
    /// Manifest observed when the checkpoint was issued.
    pub manifest: ContextManifest,
    /// Digest of the manifest above.
    pub manifest_digest: String,
    /// Snapshot content used to compute deltas.
    pub snapshot: ContextSnapshot,
    /// Digest of the snapshot above; a snapshot altered without
    /// updating it is rejected like a tampered manifest.
    pub snapshot_digest: String,
    /// Issuing instant, Unix seconds.
    pub issued_at: i64,
}

fn compute_criteria_delta(base: &[ContextCriterion], head: &[ContextCriterion]) -> CriteriaDelta {
    use std::collections::{BTreeMap, BTreeSet};
    let base_hashes: BTreeMap<&str, &ContextCriterion> =
        base.iter().map(|c| (c.hash.as_str(), c)).collect();
    let head_hashes: BTreeMap<&str, &ContextCriterion> =
        head.iter().map(|c| (c.hash.as_str(), c)).collect();
    let mut delta = CriteriaDelta::default();
    let mut explained_base: BTreeSet<String> = BTreeSet::new();
    let mut explained_head: BTreeSet<String> = BTreeSet::new();
    for index in 0..base.len().min(head.len()) {
        let previous = &base[index];
        let current = &head[index];
        if previous.hash == current.hash {
            if previous.checked != current.checked {
                delta.modified.push(CriterionModification {
                    index: current.index,
                    previous_hash: previous.hash.clone(),
                    previous_text: previous.text.clone(),
                    current_hash: current.hash.clone(),
                    current_text: current.text.clone(),
                });
                explained_base.insert(previous.hash.clone());
                explained_head.insert(current.hash.clone());
            }
            continue;
        }
        if !head_hashes.contains_key(previous.hash.as_str())
            && !base_hashes.contains_key(current.hash.as_str())
        {
            delta.modified.push(CriterionModification {
                index: current.index,
                previous_hash: previous.hash.clone(),
                previous_text: previous.text.clone(),
                current_hash: current.hash.clone(),
                current_text: current.text.clone(),
            });
            explained_base.insert(previous.hash.clone());
            explained_head.insert(current.hash.clone());
        }
    }
    for criterion in head {
        if !base_hashes.contains_key(criterion.hash.as_str())
            && !explained_head.contains(&criterion.hash)
        {
            delta.added.push(criterion.clone());
        }
    }
    for criterion in base {
        if !head_hashes.contains_key(criterion.hash.as_str())
            && !explained_base.contains(&criterion.hash)
        {
            delta.removed.push(criterion.clone());
        }
    }
    for (hash, previous) in &base_hashes {
        if let Some(current) = head_hashes.get(hash) {
            if previous.index != current.index {
                delta.moved.push(CriterionMove {
                    hash: (*hash).to_string(),
                    previous_index: previous.index,
                    current_index: current.index,
                });
            }
        }
    }
    delta
}

fn compute_dependencies_delta(
    base: &[ContextDependency],
    head: &[ContextDependency],
) -> DependencyDelta {
    use std::collections::BTreeMap;
    let base_map: BTreeMap<&str, &ContextDependency> =
        base.iter().map(|dep| (dep.id.as_str(), dep)).collect();
    let head_map: BTreeMap<&str, &ContextDependency> =
        head.iter().map(|dep| (dep.id.as_str(), dep)).collect();
    let mut delta = DependencyDelta::default();
    for (id, current) in &head_map {
        match base_map.get(id) {
            None => delta.added.push((*current).clone()),
            Some(previous) => {
                if previous.status != current.status
                    || previous.revision != current.revision
                    || previous.decisive != current.decisive
                {
                    delta.changed.push(DependencyChange {
                        id: (*id).to_string(),
                        previous_status: previous.status.clone(),
                        current_status: current.status.clone(),
                        previous_revision: previous.revision.clone(),
                        current_revision: current.revision.clone(),
                    });
                }
            }
        }
    }
    for (id, previous) in &base_map {
        if !head_map.contains_key(id) {
            delta.removed.push((*previous).clone());
        }
    }
    delta
}

fn compute_evidence_delta(
    base: &[ContextEvidenceRef],
    head: &[ContextEvidenceRef],
) -> EvidenceDelta {
    use std::collections::BTreeMap;
    let base_map: BTreeMap<&str, &ContextEvidenceRef> = base
        .iter()
        .map(|record| (record.id.as_str(), record))
        .collect();
    let head_map: BTreeMap<&str, &ContextEvidenceRef> = head
        .iter()
        .map(|record| (record.id.as_str(), record))
        .collect();
    let mut delta = EvidenceDelta::default();
    for (id, current) in &head_map {
        if !base_map.contains_key(id) {
            delta.added.push((*current).clone());
        }
    }
    for (id, previous) in &base_map {
        if !head_map.contains_key(id) {
            delta.retired.push((*previous).clone());
        }
    }
    delta
}

fn compute_delta(
    base: &ContextSnapshot,
    head: &ContextSnapshot,
    base_manifest_digest: &str,
    head_manifest_digest: &str,
) -> ContextDelta {
    let criteria = compute_criteria_delta(&base.criteria, &head.criteria);
    let dependencies = compute_dependencies_delta(&base.dependencies, &head.dependencies);
    let evidence = compute_evidence_delta(&base.evidence, &head.evidence);
    let criteria_changed = !criteria.modified.is_empty()
        || !criteria.added.is_empty()
        || !criteria.removed.is_empty()
        || !criteria.moved.is_empty();
    let dependencies_changed = !dependencies.added.is_empty()
        || !dependencies.removed.is_empty()
        || !dependencies.changed.is_empty();
    let evidence_changed = !evidence.added.is_empty() || !evidence.retired.is_empty();
    ContextDelta {
        base_manifest_digest: base_manifest_digest.to_string(),
        head_manifest_digest: head_manifest_digest.to_string(),
        criteria,
        dependencies,
        evidence,
        criteria_changed,
        dependencies_changed,
        evidence_changed,
    }
}

pub(super) fn validate_checkpoint(
    checkpoint: &ContextCheckpoint,
    identity: &TaskIdentity,
    manifest: &ContextManifest,
    head_snapshot: &ContextSnapshot,
    options: &ContextBuildOptions,
    task_hrn: &str,
    source_hrn: &str,
) -> Result<Option<Result<ContextDelta, ContextResync>>, ContextBuildError> {
    let reject = |reason: &str| {
        ContextBuildError::CheckpointRejected(CheckpointRejection {
            reason: reason.to_string(),
            task_hrn: task_hrn.to_string(),
            authorized_references: authorized_references(task_hrn, source_hrn, identity),
        })
    };
    if checkpoint.schema_version != CONTEXT_CHECKPOINT_SCHEMA_VERSION {
        return Err(reject("schema-mismatch"));
    }
    if checkpoint.account != identity.account
        || checkpoint.source_id != identity.source_id
        || checkpoint.task_id != identity.task_id
        || checkpoint.incarnation != identity.incarnation
    {
        return Err(reject("scope-mismatch"));
    }
    if checkpoint.manifest.digest() != checkpoint.manifest_digest {
        return Err(reject("manifest-digest-mismatch"));
    }
    if snapshot_digest(&checkpoint.snapshot) != checkpoint.snapshot_digest {
        return Err(reject("snapshot-digest-mismatch"));
    }
    if checkpoint.issued_at > options.now_unix {
        return Err(reject("future-timestamp"));
    }
    let age = options.now_unix.saturating_sub(checkpoint.issued_at);
    if options.max_checkpoint_age_secs >= 0 && age > options.max_checkpoint_age_secs {
        return Ok(Some(Err(ContextResync {
            reason: "checkpoint-too-old".to_string(),
            full_snapshot: true,
        })));
    }
    Ok(Some(Ok(compute_delta(
        &checkpoint.snapshot,
        head_snapshot,
        &checkpoint.manifest_digest,
        &manifest.digest(),
    ))))
}

pub(super) fn snapshot_digest(snapshot: &ContextSnapshot) -> String {
    sha256_hex(&serde_json::to_vec(snapshot).unwrap_or_default())
}

pub(super) fn request_fingerprint(
    task_hrn: &str,
    budget: u32,
    checkpoint: Option<&ContextCheckpoint>,
) -> String {
    use serde_json::json;
    let checkpoint = checkpoint.map(|checkpoint| {
        let snapshot_digest =
            sha256_hex(&serde_json::to_vec(&checkpoint.snapshot).unwrap_or_default());
        json!({
            "manifestDigest": checkpoint.manifest_digest,
            "snapshotDigest": snapshot_digest
        })
    });
    let payload = json!({
        "taskHrn": task_hrn,
        "budget": budget,
        "unit": BUDGET_UNIT,
        "counter": BUDGET_COUNTER,
        "checkpoint": checkpoint
    });
    sha256_hex(&serde_json::to_vec(&payload).unwrap_or_default())
}

pub(super) fn snapshot_of(data: &ContextTaskData, source: &ContextSource) -> ContextSnapshot {
    ContextSnapshot {
        criteria: data.acceptance_criteria.clone(),
        dependencies: source.dependencies.clone(),
        evidence: source
            .evidence
            .iter()
            .map(|record| ContextEvidenceRef {
                id: record.id.clone(),
                kind: record.kind.clone(),
                criterion_hash: record.criterion_hash.clone(),
                revision: record.revision.clone(),
            })
            .collect(),
    }
}
