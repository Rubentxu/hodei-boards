//! Rehearsal revert (HDB-191): removing placed files whose
//! bytes still match the plan and preserving every later
//! write. Extracted verbatim from `rehearsal`; tree
//! observation lives in [`super::inventory`], applying in
//! [`super::apply`] and comparison in [`super::compare`].

use std::path::Path;

use crate::journal::{
    ConfirmOperation, ObservedOutcome, OperationState, OperationStore, PrepareOperation,
    SourceProfile,
};

use super::inventory::{file_fingerprint, join_relative};
use super::{
    acquire_rehearsal_lease, io_at, plan_describe, rehearsal_authority, RehearsalElement,
    RehearsalError, RehearsalPlan, REHEARSAL_MARKER_FILE,
};

/// Journal ref under which revert operations for one rehearsal are
/// chained: `rehearsal/<rehearsalId>/revert`.
#[must_use]
pub fn rehearsal_revert_ref(rehearsal_id: &str) -> String {
    format!("rehearsal/{rehearsal_id}/revert")
}

/// Deterministic idempotency key of the revert operation for one
/// plan element: `rehearsal:<id>:revert:<index>:<fingerprint[:12]>`.
#[must_use]
pub fn rehearsal_revert_key(rehearsal_id: &str, index: usize, fingerprint: &str) -> String {
    format!(
        "rehearsal:{rehearsal_id}:revert:{index:04}:{}",
        &fingerprint[..fingerprint.len().min(12)]
    )
}

fn revert_payload(plan: &RehearsalPlan, element: &RehearsalElement) -> Vec<u8> {
    format!(
        "revert\n{}\n{}\n{}",
        element.path, element.fingerprint, plan.preview_fingerprint
    )
    .into_bytes()
}

/// How one element was settled by a revert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevertOutcome {
    /// The placed file still matched the plan and was removed.
    Removed,
    /// The file was written after applying (test write): preserved
    /// byte for byte and never deleted by the revert.
    PreservedModified,
    /// No file remained at the planned path.
    AlreadyAbsent,
}

impl RevertOutcome {
    /// Stable machine-readable name of this outcome.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::PreservedModified => "preserved-modified",
            Self::AlreadyAbsent => "already-absent",
        }
    }
}

/// Per-element outcome of a revert, in plan order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertEntry {
    /// Plan-relative element path.
    pub path: String,
    /// Observed outcome.
    pub outcome: RevertOutcome,
}

/// Outcome of one [`revert_rehearsal`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertReport {
    /// Rehearsal identity reverted.
    pub rehearsal_id: String,
    /// Per-element outcomes in plan order.
    pub entries: Vec<RevertEntry>,
    /// Whether the destination marker was removed, leaving the
    /// source as the single active authority.
    pub marker_removed: bool,
}

impl RevertReport {
    /// Deterministic plain-text form of this report.
    #[must_use]
    pub fn render_plain(&self) -> String {
        let mut text = format!(
            "Rehearsal {} reverted (marker {})\n",
            self.rehearsal_id,
            if self.marker_removed {
                "removed"
            } else {
                "kept"
            }
        );
        for entry in &self.entries {
            text.push_str(&format!("  {} {}\n", entry.path, entry.outcome.as_str()));
        }
        text
    }
}

/// Removes one placed file and prunes now-empty parent directories
/// up to (but never including) the destination root.
fn remove_placed_file(destination_root: &Path, path: &Path) -> Result<(), RehearsalError> {
    std::fs::remove_file(path).map_err(|error| io_at(path, &error))?;
    let mut parent = path.parent().map(Path::to_path_buf);
    while let Some(directory) = parent {
        if directory == destination_root || !directory.starts_with(destination_root) {
            break;
        }
        if std::fs::remove_dir(&directory).is_err() {
            break;
        }
        parent = directory.parent().map(Path::to_path_buf);
    }
    Ok(())
}

/// Reverts a rehearsal from `destination_root`, preserving every
/// write made after applying.
///
/// The destination must carry this plan's marker; without one the
/// call fails with [`RehearsalError::DestinationNotRehearsal`], so
/// a second revert (or a revert of a tree that never was a trial)
/// cannot delete anything. Each planned element is journaled under
/// its revert key, then settled by observation: a file that still
/// hashes to the plan is removed (and its empty parents pruned), a
/// file written after applying is preserved byte for byte, and a
/// missing file is already absent. Files the plan does not name —
/// test writes included — are never touched. Once every element is
/// settled the marker is removed, leaving exactly one active
/// authority (the untouched source). A revert interrupted midway
/// keeps its marker, so re-running it resumes where it stopped;
/// already-confirmed revert entries are reported from observation
/// and never re-delete anything.
///
/// # Errors
///
/// Returns a typed [`RehearsalError`] for invalid plans, missing or
/// mismatched markers, filesystem failures and journal refusals.
pub async fn revert_rehearsal<S>(
    store: &S,
    plan: &RehearsalPlan,
    destination_root: &Path,
) -> Result<RevertReport, RehearsalError>
where
    S: OperationStore + ?Sized,
{
    plan.validate()?;
    let marker =
        rehearsal_authority(destination_root)?.ok_or(RehearsalError::DestinationNotRehearsal)?;
    if !marker.matches_plan(plan) {
        return Err(RehearsalError::MarkerMismatch {
            expected: plan_describe(plan),
            actual: marker.describe(),
        });
    }
    let ref_name = rehearsal_revert_ref(&plan.rehearsal_id);
    let lease = acquire_rehearsal_lease(store, plan, &ref_name).await?;
    let mut entries: Vec<RevertEntry> = Vec::with_capacity(plan.elements.len());
    for (index, element) in plan.elements.iter().enumerate() {
        let key = rehearsal_revert_key(&plan.rehearsal_id, index, &element.fingerprint);
        let destination_path = join_relative(destination_root, &element.path);
        let existing = store.get(&key).await?;
        let state = existing.as_ref().map(|record| record.state);
        let observed = file_fingerprint(&destination_path)?;
        let still_planned = observed.as_deref() == Some(element.fingerprint.as_str());
        let outcome = match state {
            // Replay of a settled revert never deletes again: what
            // is there now is either gone or a later write.
            Some(OperationState::Confirmed) | Some(OperationState::Failed) => {
                if observed.is_none() {
                    RevertOutcome::AlreadyAbsent
                } else {
                    RevertOutcome::PreservedModified
                }
            }
            _ => {
                let expected_old = match &existing {
                    Some(record) => record.expected_old_ref_value.clone(),
                    None => {
                        let head = store.confirmed_head(&plan.source_key, &ref_name).await?;
                        store
                            .prepare_and_enqueue_audit(
                                PrepareOperation {
                                    idempotency_key: key.clone(),
                                    source_key: plan.source_key.clone(),
                                    ref_name: ref_name.clone(),
                                    payload: revert_payload(plan, element),
                                    profile: SourceProfile::ServiceManaged,
                                    expected_old_ref_value: head.clone(),
                                    writer_id: plan.writer_id.clone(),
                                    generation: lease.generation,
                                },
                                None,
                            )
                            .await?;
                        head
                    }
                };
                let outcome = if observed.is_none() {
                    RevertOutcome::AlreadyAbsent
                } else if still_planned {
                    remove_placed_file(destination_root, &destination_path)?;
                    RevertOutcome::Removed
                } else {
                    RevertOutcome::PreservedModified
                };
                let reverted_ref = format!("reverted-{}", element.fingerprint);
                if state == Some(OperationState::Indeterminate) {
                    match outcome {
                        RevertOutcome::AlreadyAbsent => {
                            store.reconcile(&key, ObservedOutcome::Absent).await?;
                        }
                        _ => {
                            store
                                .reconcile(
                                    &key,
                                    ObservedOutcome::Present {
                                        confirmed_commit: element.fingerprint.clone(),
                                        confirmed_ref_value: reverted_ref.clone(),
                                    },
                                )
                                .await?;
                        }
                    }
                } else {
                    store
                        .confirm_and_enqueue_audit(
                            ConfirmOperation {
                                idempotency_key: key.clone(),
                                writer_id: plan.writer_id.clone(),
                                generation: lease.generation,
                                confirmed_commit: element.fingerprint.clone(),
                                confirmed_ref_value: reverted_ref,
                                expected_old_ref_value: expected_old,
                            },
                            None,
                        )
                        .await?;
                }
                outcome
            }
        };
        entries.push(RevertEntry {
            path: element.path.clone(),
            outcome,
        });
    }
    let marker_path = destination_root.join(REHEARSAL_MARKER_FILE);
    std::fs::remove_file(&marker_path).map_err(|error| io_at(&marker_path, &error))?;
    Ok(RevertReport {
        rehearsal_id: plan.rehearsal_id.clone(),
        entries,
        marker_removed: true,
    })
}
