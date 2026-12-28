//! Rehearsal apply (HDB-191): claiming a destination with
//! the marker and copying the pinned plan into it under the
//! journal. Extracted verbatim from `rehearsal`; tree
//! observation lives in [`super::inventory`], the plan
//! comparison in [`super::compare`] and the reversal in
//! [`super::revert`].

use std::path::Path;

use crate::journal::{
    payload_hash, ConfirmOperation, ObservedOutcome, OperationState, OperationStore,
    PrepareOperation, SourceProfile,
};

use super::inventory::{ensure_trees_disjoint, file_fingerprint, join_relative};
use super::{
    acquire_rehearsal_lease, invalid, io_at, plan_describe, rehearsal_authority, RehearsalElement,
    RehearsalError, RehearsalMarker, RehearsalPlan, REHEARSAL_MARKER_FILE,
    REHEARSAL_SCHEMA_VERSION,
};

/// Scratch suffix for the sibling temporary file a copy lands on
/// before its atomic rename into place.
const REHEARSAL_TMP_SUFFIX: &str = ".hodei-rehearsal-tmp";

/// Journal ref under which apply operations for one rehearsal are
/// chained: `rehearsal/<rehearsalId>`. Each apply confirmation
/// advances the ref to the element fingerprint, so the confirmed
/// head always names the last applied element.
#[must_use]
pub fn rehearsal_apply_ref(rehearsal_id: &str) -> String {
    format!("rehearsal/{rehearsal_id}")
}

/// Deterministic idempotency key of the apply operation for one
/// plan element: `rehearsal:<id>:apply:<index>:<fingerprint[:12]>`.
/// Operators consult the journal by this key after an interruption.
#[must_use]
pub fn rehearsal_apply_key(rehearsal_id: &str, index: usize, fingerprint: &str) -> String {
    format!(
        "rehearsal:{rehearsal_id}:apply:{index:04}:{}",
        &fingerprint[..fingerprint.len().min(12)]
    )
}

fn apply_payload(plan: &RehearsalPlan, element: &RehearsalElement) -> Vec<u8> {
    format!(
        "apply\n{}\n{}\n{}",
        element.path, element.fingerprint, plan.preview_fingerprint
    )
    .into_bytes()
}

/// Ensures the destination marker names this plan, writing it when
/// the rehearsal claims the destination for the first time.
fn ensure_marker(destination_root: &Path, plan: &RehearsalPlan) -> Result<(), RehearsalError> {
    match rehearsal_authority(destination_root)? {
        Some(marker) if marker.matches_plan(plan) => Ok(()),
        Some(marker) => Err(RehearsalError::MarkerMismatch {
            expected: plan_describe(plan),
            actual: marker.describe(),
        }),
        None => {
            let marker = RehearsalMarker {
                schema_version: REHEARSAL_SCHEMA_VERSION,
                rehearsal_id: plan.rehearsal_id.clone(),
                preview_fingerprint: plan.preview_fingerprint.clone(),
            };
            let path = destination_root.join(REHEARSAL_MARKER_FILE);
            std::fs::write(&path, marker.render_json()).map_err(|error| io_at(&path, &error))
        }
    }
}

/// Copies one element from source to destination through a sibling
/// temporary file and rename, verifying the pinned fingerprint of
/// the source bytes before anything is written and of the placed
/// bytes afterwards.
fn copy_element(
    source_root: &Path,
    destination_root: &Path,
    element: &RehearsalElement,
) -> Result<(), RehearsalError> {
    let source_path = join_relative(source_root, &element.path);
    let bytes = std::fs::read(&source_path).map_err(|error| io_at(&source_path, &error))?;
    if payload_hash(&bytes) != element.fingerprint {
        return Err(RehearsalError::SourceDrift {
            path: element.path.clone(),
        });
    }
    let destination_path = join_relative(destination_root, &element.path);
    if let Some(parent) = destination_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| io_at(parent, &error))?;
    }
    let mut tmp_name = destination_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    tmp_name.push_str(REHEARSAL_TMP_SUFFIX);
    let tmp_path = destination_path.with_file_name(tmp_name);
    let placed = std::fs::write(&tmp_path, &bytes)
        .and_then(|()| std::fs::rename(&tmp_path, &destination_path));
    if let Err(error) = placed {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(io_at(&destination_path, &error));
    }
    if file_fingerprint(&destination_path)?.as_deref() != Some(element.fingerprint.as_str()) {
        return Err(RehearsalError::ElementConflict {
            path: element.path.clone(),
        });
    }
    Ok(())
}

/// Options for one [`apply_rehearsal`] call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApplyOptions {
    /// Rehearsal interruption seam: stop after this many *newly*
    /// confirmed elements in this call and report the remainder as
    /// pending, exactly as a crash between elements would leave
    /// them. `None` (the default) runs to completion. This exists
    /// so an interruption can be rehearsed and resumed on purpose;
    /// a real crash at any point between elements lands in the same
    /// resumable state.
    pub interrupt_after_new: Option<usize>,
}

/// How one element was settled by an apply call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyEntryStatus {
    /// Copied and confirmed by this call.
    Applied,
    /// Already confirmed by an earlier call; replayed, not recopied.
    AlreadyConfirmed,
    /// Left prepared/indeterminate by an earlier interruption and
    /// reconciled against the destination bytes by this call.
    Reconciled,
}

impl ApplyEntryStatus {
    /// Stable machine-readable name of this status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::AlreadyConfirmed => "already-confirmed",
            Self::Reconciled => "reconciled",
        }
    }
}

/// Per-element outcome of an apply call, in plan order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyEntry {
    /// Plan-relative element path.
    pub path: String,
    /// How the element was settled.
    pub status: ApplyEntryStatus,
}

/// Outcome of one [`apply_rehearsal`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// Rehearsal identity applied.
    pub rehearsal_id: String,
    /// Preview fingerprint the plan was taken from.
    pub preview_fingerprint: String,
    /// Elements settled by this call, in plan order. Empty past the
    /// interruption point.
    pub entries: Vec<ApplyEntry>,
    /// Whether this call stopped early at the interruption seam.
    pub interrupted: bool,
    /// Elements not yet settled when the call stopped.
    pub remaining: usize,
}

impl ApplyReport {
    /// Whether every planned element is confirmed applied.
    #[must_use]
    pub fn completed(&self) -> bool {
        self.remaining == 0 && !self.interrupted
    }

    /// Deterministic plain-text form of this report.
    #[must_use]
    pub fn render_plain(&self) -> String {
        let mut text = format!(
            "Rehearsal {}@{}: {} settled, {} remaining{}\n",
            self.rehearsal_id,
            self.preview_fingerprint,
            self.entries.len(),
            self.remaining,
            if self.interrupted {
                " (interrupted)"
            } else {
                ""
            }
        );
        for entry in &self.entries {
            text.push_str(&format!("  {} {}\n", entry.path, entry.status.as_str()));
        }
        text
    }
}

/// Applies `plan` from `source_root` to the rehearsal destination
/// `destination_root`, element by element through the journal.
///
/// The destination is created when absent and claimed with the
/// rehearsal marker; the source is only read. Each element is
/// prepared under its deterministic key, copied only after its
/// source bytes re-verify against the pinned fingerprint, and
/// confirmed with the element fingerprint advancing the rehearsal
/// ref. Re-running after an interruption (including after the
/// store was closed and reopened) replays confirmed elements
/// without copying them again, reconciles prepared ones against the
/// bytes actually present, and applies only what is missing, so no
/// element is ever duplicated. A confirmed element whose
/// destination bytes were altered afterwards fails closed with
/// [`RehearsalError::ElementConflict`] instead of being silently
/// overwritten; [`super::compare::compare_rehearsal`] names that drift and
/// [`super::revert::revert_rehearsal`] preserves it.
///
/// # Errors
///
/// Returns a typed [`RehearsalError`]: invalid plans, unsafe tree
/// nesting, marker mismatches, source drift, element conflicts,
/// filesystem failures and journal refusals (including a fenced
/// writer) are all reported, never panicked on.
pub async fn apply_rehearsal<S>(
    store: &S,
    plan: &RehearsalPlan,
    source_root: &Path,
    destination_root: &Path,
    options: &ApplyOptions,
) -> Result<ApplyReport, RehearsalError>
where
    S: OperationStore + ?Sized,
{
    plan.validate()?;
    if !source_root.is_dir() {
        return Err(invalid("source root must be an existing directory"));
    }
    ensure_trees_disjoint(source_root, destination_root)?;
    std::fs::create_dir_all(destination_root).map_err(|error| io_at(destination_root, &error))?;
    ensure_marker(destination_root, plan)?;
    let ref_name = rehearsal_apply_ref(&plan.rehearsal_id);
    let lease = acquire_rehearsal_lease(store, plan, &ref_name).await?;
    if options.interrupt_after_new == Some(0) {
        return Ok(ApplyReport {
            rehearsal_id: plan.rehearsal_id.clone(),
            preview_fingerprint: plan.preview_fingerprint.clone(),
            entries: Vec::new(),
            interrupted: true,
            remaining: plan.elements.len(),
        });
    }
    let mut entries: Vec<ApplyEntry> = Vec::new();
    let mut newly = 0usize;
    for (index, element) in plan.elements.iter().enumerate() {
        let key = rehearsal_apply_key(&plan.rehearsal_id, index, &element.fingerprint);
        let destination_path = join_relative(destination_root, &element.path);
        let existing = store.get(&key).await?;
        let status =
            match existing.as_ref().map(|record| record.state) {
                Some(OperationState::Confirmed) => {
                    if file_fingerprint(&destination_path)?.as_deref()
                        != Some(element.fingerprint.as_str())
                    {
                        return Err(RehearsalError::ElementConflict {
                            path: element.path.clone(),
                        });
                    }
                    ApplyEntryStatus::AlreadyConfirmed
                }
                Some(OperationState::Failed) => {
                    return Err(RehearsalError::ElementConflict {
                        path: element.path.clone(),
                    });
                }
                Some(OperationState::Prepared) | Some(OperationState::Indeterminate) => {
                    let was_prepared =
                        existing.map(|record| record.state) == Some(OperationState::Prepared);
                    if file_fingerprint(&destination_path)?.as_deref()
                        != Some(element.fingerprint.as_str())
                    {
                        copy_element(source_root, destination_root, element)?;
                    }
                    if was_prepared {
                        let record = store.get(&key).await?.ok_or_else(|| {
                            RehearsalError::ElementConflict {
                                path: element.path.clone(),
                            }
                        })?;
                        store
                            .confirm_and_enqueue_audit(
                                ConfirmOperation {
                                    idempotency_key: key.clone(),
                                    writer_id: plan.writer_id.clone(),
                                    generation: lease.generation,
                                    confirmed_commit: element.fingerprint.clone(),
                                    confirmed_ref_value: element.fingerprint.clone(),
                                    expected_old_ref_value: record.expected_old_ref_value.clone(),
                                },
                                None,
                            )
                            .await?;
                    } else {
                        store
                            .reconcile(
                                &key,
                                ObservedOutcome::Present {
                                    confirmed_commit: element.fingerprint.clone(),
                                    confirmed_ref_value: element.fingerprint.clone(),
                                },
                            )
                            .await?;
                    }
                    newly += 1;
                    ApplyEntryStatus::Reconciled
                }
                None => {
                    let source_path = join_relative(source_root, &element.path);
                    let source_bytes =
                        std::fs::read(&source_path).map_err(|error| io_at(&source_path, &error))?;
                    if payload_hash(&source_bytes) != element.fingerprint {
                        return Err(RehearsalError::SourceDrift {
                            path: element.path.clone(),
                        });
                    }
                    let expected_old = store.confirmed_head(&plan.source_key, &ref_name).await?;
                    store
                        .prepare_and_enqueue_audit(
                            PrepareOperation {
                                idempotency_key: key.clone(),
                                source_key: plan.source_key.clone(),
                                ref_name: ref_name.clone(),
                                payload: apply_payload(plan, element),
                                profile: SourceProfile::ServiceManaged,
                                expected_old_ref_value: expected_old.clone(),
                                writer_id: plan.writer_id.clone(),
                                generation: lease.generation,
                            },
                            None,
                        )
                        .await?;
                    copy_element(source_root, destination_root, element)?;
                    store
                        .confirm_and_enqueue_audit(
                            ConfirmOperation {
                                idempotency_key: key.clone(),
                                writer_id: plan.writer_id.clone(),
                                generation: lease.generation,
                                confirmed_commit: element.fingerprint.clone(),
                                confirmed_ref_value: element.fingerprint.clone(),
                                expected_old_ref_value: expected_old,
                            },
                            None,
                        )
                        .await?;
                    newly += 1;
                    ApplyEntryStatus::Applied
                }
            };
        entries.push(ApplyEntry {
            path: element.path.clone(),
            status,
        });
        if options.interrupt_after_new == Some(newly)
            && newly > 0
            && index + 1 < plan.elements.len()
        {
            return Ok(ApplyReport {
                rehearsal_id: plan.rehearsal_id.clone(),
                preview_fingerprint: plan.preview_fingerprint.clone(),
                entries,
                interrupted: true,
                remaining: plan.elements.len() - index - 1,
            });
        }
    }
    Ok(ApplyReport {
        rehearsal_id: plan.rehearsal_id.clone(),
        preview_fingerprint: plan.preview_fingerprint.clone(),
        entries,
        interrupted: false,
        remaining: 0,
    })
}
