//! Handoff and transfer derivations (HDB-150): the capsule
//! checkpoint reference, the transfer briefing a successor
//! recovers, the adoption assessment and the resume outcome.
//! Every derivation is read-only over one dossier view.

use serde::{Deserialize, Serialize};

use crate::context::{ContextCapsule, ContextDelta, ContextResync};
use crate::evidence::ExecutionResult;

use super::{
    DossierClaimRef, DossierCoverage, DossierDecisionRef, DossierGap, DossierIntervention,
    DossierNativeCriterion, DossierView,
};

/// Capsule reference for handoff: the checkpoint a successor
/// resumes from, without copying capsule content (AC5/AC6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierCapsuleRef {
    /// Deterministic capsule identifier.
    pub capsule_id: String,
    /// Digest of the per-source manifest.
    pub manifest_digest: String,
    /// Checkpoint issuance instant, Unix seconds.
    pub checkpoint_issued_at: i64,
    /// Manifest digest the checkpoint binds.
    pub checkpoint_manifest_digest: String,
}

/// Handoff summary (AC5): what a successor resumes from —
/// candidates, pending operations, evidence identity and the
/// next check — reconciled before any successor attempt. The
/// dossier creates no reservation and re-executes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierHandoff {
    /// Capsule checkpoint reference, when a capsule was built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule: Option<DossierCapsuleRef>,
    /// Still-current execution result receipt ids, in order.
    pub candidate_receipt_ids: Vec<String>,
    /// Verified support record ids currently fulfilling, in order.
    pub fulfilling_record_ids: Vec<String>,
    /// Requests still pending registration observation.
    pub pending_request_ids: Vec<String>,
    /// Requests whose result is unknown until reconciliation.
    pub unknown_result_request_ids: Vec<String>,
    /// Concrete next check (first material intervention), when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
    /// Whether a successor must reconcile before any new attempt.
    pub reconcile_before_successor: bool,
    /// Whether succession is blocked (claim quarantine or an
    /// unexpired lease held by another holder is not judged here;
    /// quarantine/unresolved operations are).
    pub succession_blocked: bool,
    /// Always false: reading a dossier reserves nothing.
    pub creates_reservation: bool,
    /// Always false: reading a dossier re-executes nothing.
    pub reexecutes_work: bool,
}

/// DTO schema version emitted by the transfer derivation (HDB-88).
pub const TRANSFER_SCHEMA_VERSION: &str = "hodei-boards/task-transfer@1";

/// Resume mode: a valid in-scope checkpoint anchored an incremental
/// delta against the head snapshot.
pub const RESUME_MODE_DELTA: &str = "delta";

/// Resume mode: no checkpoint was supplied (or a valid one anchored
/// but its delta block was omitted by budget); the capsule carries
/// the full authorized snapshot and no delta is claimed.
pub const RESUME_MODE_FULL: &str = "full-capsule";

/// Resume mode: the checkpoint base is no longer usable (the pure
/// builder's too-old resync), so the outcome offers the complete
/// authorized capsule with its explicit resync marker instead of
/// any invented partial delta.
pub const RESUME_MODE_RESYNC_FULL: &str = "resync-full-capsule";

/// Resume mode: no capsule was built for this view (declared
/// unknown in coverage); nothing about a delta is asserted.
pub const RESUME_MODE_UNKNOWN: &str = "capsule-unknown";

/// Adoption verdict: no actor was presented, so no adoption was
/// evaluated and nothing was transferred.
pub const ADOPTION_NOT_REQUESTED: &str = "not-requested";

/// Adoption verdict: the presented actor is the current holder,
/// the lease is active, no operation is unresolved and the
/// observed revision has not moved. Continuation still requires
/// the ordinary confirmation check before any effect.
pub const ADOPTION_HOLDER_CONFIRMED: &str = "holder-confirmed";

/// Adoption verdict: the presented actor may not continue live
/// operations; `reason` states the stable cause.
pub const ADOPTION_REFUSED: &str = "refused";

/// Objective a successor recovers from the native plane alone
/// (HDB-88): title, status and criteria with stable identities,
/// exactly as written. No conversational history is involved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferObjective {
    /// Visible task identifier.
    pub task_id: String,
    /// Task title as written.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// `completed`, `pending` or `unconfigured` (native class).
    pub status_class: String,
    /// Stable deep link of the task.
    pub deep_link: String,
    /// SHA-256 hex of the canonical task file bytes, when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_revision: Option<String>,
    /// Criteria of the current text with stable identities.
    pub criteria: Vec<DossierNativeCriterion>,
    /// Dependency references as written.
    pub dependencies: Vec<String>,
}

/// One still-open task question a successor must answer or
/// escalate (HDB-88), projected from the observed plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferOpenQuestion {
    /// Question number inside the task.
    pub index: u32,
    /// Stored creation date label.
    pub created_date: String,
    /// Linked project decision, when promoted and validated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
}

/// One current criterion that no verified support fulfills yet,
/// with the gaps a successor must close (HDB-88).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferUnfulfilledCriterion {
    /// Stable criterion identity (SHA-256 of normalized text).
    pub criterion_hash: String,
    /// Observed criterion text.
    pub criterion_text: String,
    /// Why the pertinent evidence does not fulfill now.
    pub gaps: Vec<DossierGap>,
}

/// One support that really ran and failed (HDB-88): the failed
/// tests a successor must fix or supersede, never re-read as a
/// pass. Historical identities stay flagged as history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferFailedTest {
    /// Evidence record identity.
    pub record_id: String,
    /// Stable criterion identity the support binds.
    pub criterion_hash: String,
    /// Criterion text snapshot bound to the record.
    pub criterion_text: String,
    /// Whether the criterion identity left the current text.
    pub historical: bool,
    /// Producer string as recorded.
    pub producer: String,
    /// Method string as recorded.
    pub method: String,
    /// Declared execution result (`fail`).
    pub result: String,
    /// Derived state against the current text.
    pub derived_state: String,
    /// Task revision recorded with the support, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
    /// Recorded references, verbatim.
    pub references: Vec<String>,
    /// Recorded artifacts, verbatim.
    pub artifacts: Vec<String>,
}

/// Confirmed-point reference a successor resumes from (HDB-88):
/// the checkpoint of the capsule built for this view, without
/// copying capsule content. Absent fields declare the capsule
/// dimension unknown instead of inventing a base.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferCheckpointRef {
    /// Deterministic capsule identifier, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule_id: Option<String>,
    /// Digest of the head per-source manifest, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_digest: Option<String>,
    /// Manifest digest the checkpoint binds, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_manifest_digest: Option<String>,
    /// Digest of the checkpoint snapshot content, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_snapshot_digest: Option<String>,
    /// Checkpoint issuance instant, Unix seconds, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_issued_at: Option<i64>,
}

/// Reservation state at transfer time (HDB-88): who holds the
/// task, at which generation. Reading or recovering context
/// never moves it: `transferred` is always false and any
/// continuation must revalidate holder and generation first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferReservation {
    /// Holder subject, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_subject: Option<String>,
    /// Effective provider, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Record status (`active` or `released`), when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Fencing generation, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// `active`, `expired` or `released` at observation time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_state: Option<String>,
    /// Lease expiry, Unix seconds, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at_unix: Option<i64>,
    /// Whether the record blocks succession at observation time.
    pub blocks_succession: bool,
    /// Unresolved operations count from the record.
    pub unresolved_operations: u64,
    /// Whether the granted revision no longer matches the
    /// current native revision.
    pub revision_moved: bool,
    /// Always false: transfer never moves the reservation.
    pub transferred: bool,
    /// Always true: adopting resources or continuing live
    /// operations requires revalidating authority and
    /// generation at the confirmation point.
    pub requires_revalidation_before_effect: bool,
}

/// Transfer briefing (HDB-88 / DIST-AG3): what a second agent
/// recovers without any conversational history — objective,
/// linked decisions, open questions, pending interventions,
/// unfulfilled criteria, failed tests, the confirmed-point
/// checkpoint reference and the untouched reservation state.
/// Every field derives from the already-authorized dossier
/// planes; no second knowledge registry is created and no
/// claim is created, moved or re-executed by reading it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferBriefing {
    /// DTO schema version.
    pub schema_version: String,
    /// Visible task identifier.
    pub task_id: String,
    /// Objective recovered from the native plane.
    pub objective: TransferObjective,
    /// Project decisions linked to this task's answered questions.
    pub decisions: Vec<DossierDecisionRef>,
    /// Questions still awaiting an answer.
    pub open_questions: Vec<TransferOpenQuestion>,
    /// Material interventions with cause and next action.
    pub pending_interventions: Vec<DossierIntervention>,
    /// Current criteria no verified support fulfills yet.
    pub unfulfilled_criteria: Vec<TransferUnfulfilledCriterion>,
    /// Supports that really ran and failed.
    pub failed_tests: Vec<TransferFailedTest>,
    /// Still-current execution result receipt ids, in order.
    pub candidate_receipt_ids: Vec<String>,
    /// Verified support record ids currently fulfilling, in order.
    pub fulfilling_record_ids: Vec<String>,
    /// Requests still pending registration observation.
    pub pending_request_ids: Vec<String>,
    /// Requests whose result is unknown until reconciliation.
    pub unknown_result_request_ids: Vec<String>,
    /// Concrete next check (first material intervention), when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
    /// Whether a successor must reconcile before any new attempt.
    pub reconcile_before_successor: bool,
    /// Whether unresolved operations block succession.
    pub succession_blocked: bool,
    /// Confirmed point a successor resumes from, when built.
    pub checkpoint: TransferCheckpointRef,
    /// Reservation state, never transferred by this briefing.
    pub reservation: TransferReservation,
    /// Per-plane coverage declarations, verbatim from the dossier.
    pub coverage: DossierCoverage,
    /// Always true: the briefing is a read projection.
    pub read_only_projection: bool,
    /// Always false: reading a briefing reserves nothing.
    pub creates_reservation: bool,
    /// Always false: reading a briefing re-executes nothing.
    pub reexecutes_work: bool,
}

/// Adoption assessment for a presenting actor (HDB-88): whether
/// that actor may continue live operations or adopt resources.
/// `holder-confirmed` never itself authorizes an effect; the
/// confirmation point still revalidates generation, lease,
/// quarantine and revision before any mutation proceeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdoptionAssessment {
    /// Presenting actor, when one was supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// `not-requested`, `holder-confirmed` or `refused`.
    pub verdict: String,
    /// Stable refusal reason (`wrong-holder`, `no-holder`,
    /// `lease-expired`, `lease-released`, `quarantined`,
    /// `revision-moved`, `actor-required`), refused only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Recorded holder subject, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_subject: Option<String>,
    /// Recorded fencing generation, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// Always false: assessing adoption transfers nothing.
    pub transferred: bool,
    /// Always true: continuation requires revalidation of
    /// authority and generation before any effect.
    pub requires_revalidation_before_effect: bool,
}

/// Resume outcome (HDB-88): the transfer briefing plus what
/// changed since the confirmed point. A foreign or invalid
/// checkpoint never reaches this type (the capsule builder
/// rejects it first); a base that no longer anchors a delta
/// yields `resync-full-capsule` with the complete authorized
/// capsule in the briefing, never an invented partial delta.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferResume {
    /// DTO schema version.
    pub schema_version: String,
    /// Visible task identifier.
    pub task_id: String,
    /// `delta`, `full-capsule`, `resync-full-capsule` or
    /// `capsule-unknown`.
    pub mode: String,
    /// Transfer briefing recovered for this task.
    pub briefing: TransferBriefing,
    /// Incremental delta, delta mode only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<ContextDelta>,
    /// Explicit resync marker, resync mode only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resync: Option<ContextResync>,
    /// Whether a supplied checkpoint anchored but its delta
    /// block was omitted by the requested budget.
    pub delta_omitted_by_budget: bool,
    /// Manifest digest of the supplied base checkpoint, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_checkpoint_manifest_digest: Option<String>,
    /// Adoption assessment for the presenting actor.
    pub adoption: AdoptionAssessment,
}

fn failed_tests_of(view: &DossierView) -> Vec<TransferFailedTest> {
    let mut failed = Vec::new();
    for (groups, historical) in [
        (&view.evidence.criteria, false),
        (&view.evidence.historical, true),
    ] {
        for group in groups {
            for support in &group.supports {
                if support.record.result == Some(ExecutionResult::Fail) {
                    failed.push(TransferFailedTest {
                        record_id: support.record.id.clone(),
                        criterion_hash: group.criterion_hash.clone(),
                        criterion_text: group.criterion_text.clone(),
                        historical,
                        producer: support.record.producer.clone(),
                        method: support.record.method.clone(),
                        result: ExecutionResult::Fail.as_str().to_string(),
                        derived_state: support.derived_state.as_str().to_string(),
                        task_revision: support.record.task_revision.clone(),
                        references: support.record.references.clone(),
                        artifacts: support.record.artifacts.clone(),
                    });
                }
            }
        }
    }
    failed
}

/// Builds the transfer briefing of one dossier view (HDB-88).
/// Pure derivation over the already-authorized planes: objective
/// from the native plane, decisions and open questions from the
/// observed plane, pending work from interventions, unfulfilled
/// criteria and their gaps, failed tests from supports that
/// really ran and failed, the confirmed-point checkpoint
/// reference from the built capsule, and the reservation state
/// as a reference that this reading never moves.
#[must_use]
pub fn build_transfer_briefing(view: &DossierView) -> TransferBriefing {
    let native = &view.native;
    let checkpoint = match &view.capsule {
        Some(capsule) => TransferCheckpointRef {
            capsule_id: Some(capsule.capsule_id.clone()),
            manifest_digest: Some(capsule.provenance.manifest_digest.clone()),
            checkpoint_manifest_digest: Some(capsule.checkpoint.manifest_digest.clone()),
            checkpoint_snapshot_digest: Some(capsule.checkpoint.snapshot_digest.clone()),
            checkpoint_issued_at: Some(capsule.checkpoint.issued_at),
        },
        None => match &view.handoff.capsule {
            Some(reference) => TransferCheckpointRef {
                capsule_id: Some(reference.capsule_id.clone()),
                manifest_digest: Some(reference.manifest_digest.clone()),
                checkpoint_manifest_digest: Some(reference.checkpoint_manifest_digest.clone()),
                checkpoint_snapshot_digest: None,
                checkpoint_issued_at: Some(reference.checkpoint_issued_at),
            },
            None => TransferCheckpointRef {
                capsule_id: None,
                manifest_digest: None,
                checkpoint_manifest_digest: None,
                checkpoint_snapshot_digest: None,
                checkpoint_issued_at: None,
            },
        },
    };
    let reservation = match &view.observed.claim {
        Some(claim) => TransferReservation {
            holder_subject: claim.holder_subject.clone(),
            provider: Some(claim.provider.clone()),
            status: Some(claim.status.clone()),
            generation: Some(claim.generation),
            lease_state: Some(claim.lease_state.clone()),
            lease_expires_at_unix: Some(claim.lease_expires_at_unix),
            blocks_succession: claim.blocks_succession,
            unresolved_operations: claim.unresolved_operations,
            revision_moved: claim.revision_moved,
            transferred: false,
            requires_revalidation_before_effect: true,
        },
        None => TransferReservation {
            holder_subject: None,
            provider: None,
            status: None,
            generation: None,
            lease_state: None,
            lease_expires_at_unix: None,
            blocks_succession: false,
            unresolved_operations: 0,
            revision_moved: false,
            transferred: false,
            requires_revalidation_before_effect: true,
        },
    };
    TransferBriefing {
        schema_version: TRANSFER_SCHEMA_VERSION.to_string(),
        task_id: view.task_id.clone(),
        objective: TransferObjective {
            task_id: native.task_id.clone(),
            title: native.title.clone(),
            status: native.status.clone(),
            status_class: native.status_class.clone(),
            deep_link: native.deep_link.clone(),
            file_revision: native.source.file_revision.clone(),
            criteria: native.criteria.clone(),
            dependencies: native.dependencies.clone(),
        },
        decisions: view.observed.decisions.clone(),
        open_questions: view
            .observed
            .questions
            .iter()
            .filter(|question| !question.answered)
            .map(|question| TransferOpenQuestion {
                index: question.index,
                created_date: question.created_date.clone(),
                decision_id: question.decision_id.clone(),
            })
            .collect(),
        pending_interventions: view.interventions.clone(),
        unfulfilled_criteria: view
            .criteria
            .iter()
            .filter(|criterion| !criterion.historical && !criterion.fulfilled_by_verified_support)
            .map(|criterion| TransferUnfulfilledCriterion {
                criterion_hash: criterion.criterion_hash.clone(),
                criterion_text: criterion.criterion_text.clone(),
                gaps: criterion.gaps.clone(),
            })
            .collect(),
        failed_tests: failed_tests_of(view),
        candidate_receipt_ids: view.handoff.candidate_receipt_ids.clone(),
        fulfilling_record_ids: view.handoff.fulfilling_record_ids.clone(),
        pending_request_ids: view.handoff.pending_request_ids.clone(),
        unknown_result_request_ids: view.handoff.unknown_result_request_ids.clone(),
        next_check: view.handoff.next_check.clone(),
        reconcile_before_successor: view.handoff.reconcile_before_successor,
        succession_blocked: view.handoff.succession_blocked,
        checkpoint,
        reservation,
        coverage: view.coverage.clone(),
        read_only_projection: true,
        creates_reservation: false,
        reexecutes_work: false,
    }
}

/// Assesses whether a presenting actor may adopt resources or
/// continue live operations on a claimed task (HDB-88). Pure
/// over the observed claim reference: holder identity, lease
/// state, unresolved operations and revision movement are
/// revalidated here, at read time, before anything is adopted.
/// An expired lease never reads as released property and never
/// transfers the reservation; the recorded holder stands until
/// an ordinary claim, renewal or release moves it. The verdict
/// itself authorizes no effect: `transferred` stays false and
/// `requires_revalidation_before_effect` stays true in every
/// outcome, including `holder-confirmed`.
#[must_use]
pub fn assess_adoption(claim: Option<&DossierClaimRef>, actor: Option<&str>) -> AdoptionAssessment {
    let assessment = |actor: Option<String>,
                      verdict: &str,
                      reason: Option<&str>,
                      claim: Option<&DossierClaimRef>| {
        AdoptionAssessment {
            actor,
            verdict: verdict.to_string(),
            reason: reason.map(str::to_string),
            holder_subject: claim.and_then(|reference| reference.holder_subject.clone()),
            generation: claim.map(|reference| reference.generation),
            transferred: false,
            requires_revalidation_before_effect: true,
        }
    };
    let Some(actor) = actor else {
        return assessment(None, ADOPTION_NOT_REQUESTED, None, claim);
    };
    if actor.trim().is_empty() {
        return assessment(
            Some(actor.to_string()),
            ADOPTION_REFUSED,
            Some("actor-required"),
            claim,
        );
    }
    let Some(reference) = claim else {
        return assessment(
            Some(actor.to_string()),
            ADOPTION_REFUSED,
            Some("no-holder"),
            None,
        );
    };
    let refused = |reason: &str| {
        assessment(
            Some(actor.to_string()),
            ADOPTION_REFUSED,
            Some(reason),
            Some(reference),
        )
    };
    if reference.status == "released" || reference.lease_state == "released" {
        return refused("lease-released");
    }
    if reference.holder_subject.as_deref() != Some(actor) {
        return refused("wrong-holder");
    }
    if reference.unresolved_operations > 0 {
        return refused("quarantined");
    }
    if reference.lease_state == "expired" {
        return refused("lease-expired");
    }
    if reference.revision_moved {
        return refused("revision-moved");
    }
    assessment(
        Some(actor.to_string()),
        ADOPTION_HOLDER_CONFIRMED,
        None,
        Some(reference),
    )
}

/// Classifies the resume mode of one capsule (HDB-88) from the
/// pure builder's own outcome: a carried delta anchors
/// `delta`; a carried resync marker means the confirmed-point
/// base no longer anchors a delta, so the complete authorized
/// capsule is offered instead; a supplied checkpoint whose
/// delta block the budget omitted yields `full-capsule` with
/// the omission declared. Returns the mode and whether a
/// supplied checkpoint's delta was omitted by budget.
#[must_use]
pub fn classify_resume_mode(
    capsule: Option<&ContextCapsule>,
    checkpoint_supplied: bool,
) -> (String, bool) {
    let Some(capsule) = capsule else {
        return (RESUME_MODE_UNKNOWN.to_string(), false);
    };
    if capsule.resync.is_some() {
        return (RESUME_MODE_RESYNC_FULL.to_string(), false);
    }
    if capsule.delta.is_some() {
        return (RESUME_MODE_DELTA.to_string(), false);
    }
    let omitted = checkpoint_supplied
        && capsule
            .omissions
            .iter()
            .any(|omission| omission.field == "delta");
    (RESUME_MODE_FULL.to_string(), omitted)
}

/// Builds the resume outcome of one dossier view (HDB-88): the
/// transfer briefing plus the mode-classified delta or resync
/// from the capsule built with the supplied checkpoint, and
/// the adoption assessment for the presenting actor. Foreign
/// or invalid checkpoints never reach this function: the
/// capsule builder rejects them before any view exists.
#[must_use]
pub fn build_transfer_resume(
    view: &DossierView,
    checkpoint_supplied: bool,
    base_checkpoint_manifest_digest: Option<String>,
    actor: Option<&str>,
) -> TransferResume {
    let (mode, delta_omitted_by_budget) =
        classify_resume_mode(view.capsule.as_ref(), checkpoint_supplied);
    TransferResume {
        schema_version: TRANSFER_SCHEMA_VERSION.to_string(),
        task_id: view.task_id.clone(),
        mode,
        briefing: build_transfer_briefing(view),
        delta: view
            .capsule
            .as_ref()
            .and_then(|capsule| capsule.delta.clone()),
        resync: view
            .capsule
            .as_ref()
            .and_then(|capsule| capsule.resync.clone()),
        delta_omitted_by_budget,
        base_checkpoint_manifest_digest,
        adoption: assess_adoption(view.observed.claim.as_ref(), actor),
    }
}
