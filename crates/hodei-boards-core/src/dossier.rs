//! Work dossier composition (HDB-42 / UX-04): one read projection
//! over the native task, the observed execution/coordination and
//! the criterion evidence, with a material chronology, an
//! intervention tray and a handoff summary.
//!
//! This module owns no state. Every plane arrives already
//! authorized and already derived by its own service — the native
//! task as written, delivery projections over INT-01 receipts,
//! the AG-03 evidence report, the AG-01 claim record as a mere
//! reference, task questions and linked project decisions, and
//! the AG-02 capsule verbatim where the adapter could build it.
//! The builder only separates the three planes, binds each entry
//! to its source and revision, derives per-criterion gaps from
//! the shared evidence states, projects material changes into a
//! chronology, and names the interventions and controls the
//! observed state actually supports. It never writes a task, an
//! evidence record, a receipt or a claim, never invents an
//! approval, never reopens a task and never re-emits work.
//!
//! Honesty rules enforced here:
//! - A natively `Done` task stays visible as `Done` even when no
//!   acceptance receipt confirms it; the evidence plane reports
//!   the absence instead of filling it (AC1).
//! - Criterion identity is the observed-text hash (HDB-31):
//!   renumbering keeps the group, editing the text moves the old
//!   evidence to history and accredits nothing new (AC2).
//! - Intervention identity is a digest of cause, reference and
//!   observed revision, so rebuilding over unchanged sources
//!   reproduces the same tray without duplicates (AC3).
//! - Controls exist only where the reference adapter and the
//!   caller's permission offer them; pause, cancel and adopt are
//!   declared unavailable in this base, and an unknown result
//!   blocks retry until reconciliation through lookup (AC4).
//! - Handoff consumes the capsule checkpoint and the observed
//!   receipts; it creates no reservation and re-executes nothing
//!   (AC5).
//! - External findings (HDB-48 / A06) are read-only references in
//!   the observed plane: producer, producer finding identity,
//!   anchor (file, line, symbol, content hash) and the producer
//!   declared status (`vigencia`) are carried verbatim, never
//!   re-derived, and no producer body or message is copied. A
//!   finding never creates a task, never blocks closure, never
//!   feeds gaps, interventions or fulfillment, and its authority
//!   stays with its producer; Boards only references it. When a
//!   finding names an evidence record of this dossier, the
//!   reference resolves inside the same already-authorized view;
//!   otherwise it stays an external reference whose content is
//!   never fetched (AC1-AC3).
//! - Operational cost (HDB-51 / A10) is a read-time derivation
//!   over this same dossier, never a store: the INT-01 execution
//!   journal (requests, receipts, delivery attempts), the AG-03
//!   evidence store and the claim record contribute only the
//!   instants and counts they actually recorded. Wall-clock
//!   spans (first to last observed instant), waiting (request to
//!   first receipt) and accumulated observed execution
//!   (admitted to result, summed over result-bearing executions)
//!   are distinct labeled metrics and are never merged into one
//!   number (AC2). What no source recorded — executed process
//!   duration, evidence run duration, operation-journal times,
//!   claim held time — is declared `unknown` with its cause,
//!   never zero and never estimated (AC1). A source the caller
//!   is not authorized for is declared `not-visible` and
//!   contributes no count, instant or identifier at all (AC3).
//!   Nothing is persisted: there is no cost file or table, and
//!   `creates_cost_ledger` stays false (AC4).
//! - Push publication (HDB-81 / DIST-GIT3) is a pure per-ref
//!   derivation over captured intentions and verified evidence:
//!   a pre-push hook records only that a push was requested,
//!   never that it published. Confirmation requires the remote
//!   reference observed at the expected commit or an
//!   authenticated provider event; integration requires a
//!   recorded merge (HDB-80) and is never inferred from a push,
//!   and no push state ever closes a task. A proven rejection
//!   and an unknown outcome (disconnect, timeout) stay distinct
//!   states, and a timeout is never a success.
//! - Field history, batch selection and recoverable drafts
//!   (HDB-100 / DIST-HIS1) are pure derivations over already
//!   recorded operations, never a new store: each recorded
//!   operation arrives with its operation identity, receipt
//!   when confirmed, and the revisions before/after, and the
//!   builder attributes every criterion (or field) change to
//!   that operation and revision only inside the caller's
//!   authorized scopes — an out-of-scope operation contributes
//!   an anonymous withheld count and no identifier, text or
//!   hash at all. Selecting a batch plans publication of
//!   exactly the chosen operations, leaves every other pending
//!   operation independent and intact, and warns before
//!   publishing when a chosen operation depends on one outside
//!   the lot (and not already published). A saved draft is a
//!   digest-bound base/edit pair: restoring it after a remote
//!   change recomputes the three-way diff against the new
//!   revision through the shared merge rules, shows the
//!   conflicts, and overwrites neither the remote nor the
//!   draft in silence.
//!
//! # Layering (HDB-150)
//!
//! - [`inputs`] — adapter-assembled input DTOs.
//! - [`evidence`] — per-criterion candidates, gaps and review
//!   decisions over each stable identity.
//! - [`chronology`] — the material chronology projection.
//! - [`interventions`] — intervention tray and adapter controls.
//! - [`handoff`] — capsule reference, transfer briefing,
//!   adoption assessment and resume outcome.
//!
//! This facade keeps the view types, the `build_dossier`
//! orchestrator, the operational-cost projection, push
//! publication and the field-history/batch/draft rules; each
//! is a separate responsibility with its own history (HDB-51,
//! HDB-81, HDB-100) and stays here until its own extraction.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::claims::ClaimRecord;
use crate::context::ContextCapsule;
use crate::evidence::{criterion_identity, sha256_hex, EvidenceReport, SupportDerivedState};
use crate::execution::{
    derive_delivery_state, DeliveryState, ExecutionReceipt, ExecutionRequest, ReceiptKind,
};
use crate::experience::{eq_ci, DeepLink};
use crate::merge::{diff_fields, merge_tasks, FieldConflict, FieldDiff, MergeOutcome, MergeTask};

mod chronology;
mod evidence;
mod handoff;
mod inputs;
mod interventions;

pub use chronology::DossierChronologyEntry;
pub use evidence::{DossierCandidate, DossierCriterion, DossierGap, DossierReviewDecision};
pub use handoff::{
    assess_adoption, build_transfer_briefing, build_transfer_resume, classify_resume_mode,
    AdoptionAssessment, DossierCapsuleRef, DossierHandoff, TransferBriefing, TransferCheckpointRef,
    TransferFailedTest, TransferObjective, TransferOpenQuestion, TransferReservation,
    TransferResume, TransferUnfulfilledCriterion, ADOPTION_HOLDER_CONFIRMED,
    ADOPTION_NOT_REQUESTED, ADOPTION_REFUSED, RESUME_MODE_DELTA, RESUME_MODE_FULL,
    RESUME_MODE_RESYNC_FULL, RESUME_MODE_UNKNOWN, TRANSFER_SCHEMA_VERSION,
};
pub use inputs::{
    CostAccessInput, CostSourceAccess, DossierCriterionInput, DossierDecisionInput,
    DossierExecutionInput, DossierInput, DossierQuestionInput, DossierReceiptInput,
    DossierTaskInput, ExternalFindingInput,
};
pub use interventions::{
    dossier_intervention_id, DossierControl, DossierIntervention, CONTROL_AVAILABLE,
    CONTROL_BLOCKED_UNKNOWN, CONTROL_UNAVAILABLE, INTERVENTION_CONFLICT,
    INTERVENTION_EVIDENCE_PENDING, INTERVENTION_EVIDENCE_STALE, INTERVENTION_QUESTION_OPEN,
    INTERVENTION_UNKNOWN_RESULT,
};

use chronology::build_chronology;
use evidence::{criterion_dossiers, evidence_record_ids};
use interventions::{build_controls, build_interventions};

#[cfg(test)]
mod tests;

/// DTO schema version emitted by the dossier rules.
pub const DOSSIER_SCHEMA_VERSION: u32 = 1;

/// Native-plane status class: configured terminal status reached.
pub const NATIVE_COMPLETED: &str = "completed";
/// Native-plane status class: configured non-terminal status.
pub const NATIVE_PENDING: &str = "pending";
/// Native-plane status class: unconfigured status (shown verbatim).
pub const NATIVE_UNCONFIGURED: &str = "unconfigured";

/// Observed execution phase: request issued, nothing observed back.
pub const PHASE_REGISTERED: &str = "registered";
/// Observed execution phase: the consumer acknowledged (admitted).
pub const PHASE_ACKNOWLEDGED: &str = "acknowledged";
/// Observed execution phase: a result receipt was observed.
pub const PHASE_OBSERVED_RESULT: &str = "observed-result";
/// Observed execution phase: the consumer rejected the request.
pub const PHASE_REJECTED: &str = "rejected";
/// Observed execution phase: delivered, response not reconciled.
pub const PHASE_UNKNOWN_RESULT: &str = "unknown-result";

/// Resolution of one external finding reference: it names an
/// evidence record of this same dossier (`internal`, navigable
/// through the evidence plane and semantic references) or it
/// points outside Boards (`external`, shown as a reference only;
/// its producer content is never fetched).
pub const FINDING_RESOLUTION_INTERNAL: &str = "internal";
/// External finding resolution: outside the Boards store.
pub const FINDING_RESOLUTION_EXTERNAL: &str = "external";

/// Source and revision of the native plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierSourceRef {
    /// Verified account / tenant boundary.
    pub account: String,
    /// Stable source identifier inside the account.
    pub source_id: String,
    /// Project identifier, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Persisted incarnation, when the origin carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<String>,
    /// Canonical HRN work-item identity, when it resolves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_hrn: Option<String>,
    /// SHA-256 hex of the canonical task file bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_revision: Option<String>,
}

/// One criterion in the native plane, with its stable identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierNativeCriterion {
    /// Presentation number (lookup only, never identity).
    pub index: u32,
    /// Stable identity: SHA-256 of normalized observed text.
    pub hash: String,
    /// Observed criterion text, verbatim.
    pub text: String,
    /// Checkbox state as written.
    pub checked: bool,
}

/// Plane (a): native state of the work, exactly as written.
/// The dossier never edits this plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierNativePlane {
    /// Owning source and current file revision.
    pub source: DossierSourceRef,
    /// Stable deep link of the task (`boards://...`).
    pub deep_link: String,
    /// Visible task identifier.
    pub task_id: String,
    /// Task title as written.
    pub title: String,
    /// Task status as written, terminal included.
    pub status: String,
    /// `completed`, `pending` or `unconfigured` under the owning
    /// project's configured terminal status.
    pub status_class: String,
    /// Criteria of the current text with stable identities.
    pub criteria: Vec<DossierNativeCriterion>,
    /// Creation date label as stored.
    pub created_date: String,
    /// Update date label as stored, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_date: Option<String>,
    /// Dependency references as written.
    pub dependencies: Vec<String>,
}

/// One observed receipt reference inside an observed execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierObservedReceipt {
    /// Receipt identity.
    pub receipt_id: String,
    /// Consumer sequence.
    pub sequence: u64,
    /// `admitted`, `rejected` or `result`.
    pub kind: String,
    /// Verdict against the current binding (`current`,
    /// `historical` or `unverifiable`).
    pub verdict: String,
    /// Execution outcome; result receipts only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// Runtime run identity behind the receipt, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Work-order identity behind the receipt, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_order_id: Option<String>,
    /// Task revision the receipt echoes.
    pub task_revision: String,
    /// Issuance instant declared by the issuer, Unix seconds.
    pub issued_at_unix: i64,
}

/// One observed execution: solicitud registrada, acuse and
/// estado observado kept as distinct typed facts (AC4). A
/// requested pause or an expired lease never appears here as a
/// stopped process, because no such state is observed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierObservedExecution {
    /// Request identity.
    pub request_id: String,
    /// Criterion identity the request binds.
    pub criterion_hash: String,
    /// Criterion presentation number at issuance, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion_index: Option<u32>,
    /// Single destination route (`reference-harness`, `factory`
    /// or `external-runner`), as issued.
    pub route: String,
    /// Destination locator as issued.
    pub destination: String,
    /// Who asked, as a reference (subject only).
    pub requester_subject: String,
    /// Effective actor the receipts must claim, as a reference.
    pub effective_actor_subject: String,
    /// Factory work order linked at issuance, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_order_id: Option<String>,
    /// Task revision bound at issuance.
    pub task_revision: String,
    /// Issuance instant, Unix seconds.
    pub issued_at_unix: i64,
    /// `registered`, `acknowledged`, `observed-result`,
    /// `rejected` or `unknown-result`.
    pub phase: String,
    /// Receipt-derived delivery state (`pending`, `admitted`
    /// or `rejected`); unknown-result stays an overlay above it.
    pub delivery_state: String,
    /// Whether a delivery happened but no receipt is observed.
    pub unknown_result: bool,
    /// Journaled delivery attempts.
    pub delivery_attempts: u32,
    /// Maximum deliveries the request authorizes.
    pub max_deliveries: u32,
    /// Stored receipts in sequence order, with verdicts.
    pub receipts: Vec<DossierObservedReceipt>,
    /// Latest still-current result receipt id, when one associates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_result_receipt_id: Option<String>,
}

/// Observed claim reference (AG-01): holder, generation and lease
/// as coordination data only. Holding or losing a claim never
/// changes the native status, and an expired lease never reads
/// as a stopped process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierClaimRef {
    /// Holder subject, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_subject: Option<String>,
    /// Effective provider (`compatible-file` or `hosted-sql`).
    pub provider: String,
    /// Record status (`active` or `released`).
    pub status: String,
    /// Fencing generation.
    pub generation: u64,
    /// Lease expiry, Unix seconds.
    pub lease_expires_at_unix: i64,
    /// `active`, `expired` or `released` at observation time.
    pub lease_state: String,
    /// True while the record blocks succession (quarantine,
    /// unresolved operations or an unexpired lease).
    pub blocks_succession: bool,
    /// Unresolved operations count from the record.
    pub unresolved_operations: u64,
    /// Canonical revision observed when the claim was granted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_revision: Option<String>,
    /// Whether the granted revision no longer matches the
    /// current native revision (an external writer intervened).
    pub revision_moved: bool,
}

/// Plane (b): observed execution/coordination as references.
/// Nothing here is Boards-owned task state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierObservedPlane {
    /// Executions bound to this task, in issuance order.
    pub executions: Vec<DossierObservedExecution>,
    /// Executions withheld by the identity guard (anonymous count).
    pub withheld_executions: usize,
    /// Explicitly requested ids not found (count only).
    pub missing_request_count: usize,
    /// Whether the execution journal was readable.
    pub executions_known: bool,
    /// Observed claim reference, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<DossierClaimRef>,
    /// Whether the claim store was actually read.
    pub claim_known: bool,
    /// Task questions with answer state (bodies stay native).
    pub questions: Vec<DossierQuestionRef>,
    /// Project decisions linked to those questions.
    pub decisions: Vec<DossierDecisionRef>,
    /// Whether the decision store was actually read.
    pub decisions_known: bool,
    /// External finding references (HDB-48): producer, anchor
    /// and declared status only. Advisory by construction: a
    /// finding creates no task and blocks no closure (AC1).
    #[serde(default)]
    pub external_findings: Vec<DossierExternalFinding>,
}

/// One external finding projected into the dossier (HDB-48 /
/// A06). Producer, anchor and status are verbatim from the
/// producer document (AC2); the reference identity digests
/// producer + finding + anchor, so rebuilding over the same
/// document reproduces the same projection without duplicates.
/// `creates_task` and `blocks_closure` are always false: the
/// authority of the finding stays with its producer and Boards
/// only references it (AC1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierExternalFinding {
    /// Deterministic projection identity (`ext-…` digest).
    pub reference_id: String,
    /// Producer identifier, verbatim.
    pub producer: String,
    /// Producer finding identity, verbatim.
    pub finding_id: String,
    /// Anchor file as declared by the producer, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_file: Option<String>,
    /// Anchor line as declared by the producer, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_line: Option<u32>,
    /// Anchor symbol as declared by the producer, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_symbol: Option<String>,
    /// Anchor content hash as declared by the producer, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_hash: Option<String>,
    /// Producer declared status (`vigencia`), verbatim.
    pub status: String,
    /// Observation instant declared by the producer, Unix
    /// seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_unix: Option<i64>,
    /// Boards evidence record named by the caller, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_record_id: Option<String>,
    /// `internal` when the named record exists in this dossier
    /// evidence plane (navigable through the existing evidence
    /// and semantic references), else `external`.
    pub resolution: String,
    /// Evidence record id the finding resolves to, internal
    /// resolutions only; the navigation target inside the
    /// already-authorized view (AC3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolves_to: Option<String>,
    /// Always false: a finding never creates a task (AC1).
    pub creates_task: bool,
    /// Always false: a finding never blocks closure (AC1).
    pub blocks_closure: bool,
}

/// One question reference in the observed plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierQuestionRef {
    /// Question number inside the task.
    pub index: u32,
    /// Stored creation date label.
    pub created_date: String,
    /// Whether an answer is recorded.
    pub answered: bool,
    /// Linked project decision, when promoted and validated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
}

/// One linked project decision reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierDecisionRef {
    /// Decision identifier.
    pub id: String,
    /// Decision title.
    pub title: String,
    /// Decision status as written.
    pub status: String,
    /// Decision date label as stored.
    pub date: String,
    /// Originating question number, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_index: Option<u32>,
}

/// Per-plane coverage declarations. `unknown` never reads as
/// absent: a dimension that could not be read says so (AC6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierCoverage {
    /// `present` or `unknown` (capsule built or not).
    pub capsule_status: String,
    /// `present` or `unknown`.
    pub evidence_status: String,
    /// `present`, `absent` or `unknown`.
    pub executions_status: String,
    /// `present` or `unknown`.
    pub claims_status: String,
    /// `present` or `unknown`.
    pub decisions_status: String,
    /// `present`, `absent` or `unknown` (findings document read).
    #[serde(default = "coverage_unknown")]
    pub external_findings_status: String,
    /// `present`, `not-visible` or `unknown` (HDB-51: at least
    /// one cost source projected, every cost source withheld,
    /// or no cost source readable).
    #[serde(default = "coverage_unknown")]
    pub operational_cost_status: String,
    /// Anonymous count of executions withheld by identity guard.
    pub withheld_executions: usize,
}

fn coverage_unknown() -> String {
    "unknown".to_string()
}

/// Cost metric state: a value derived from recorded instants,
/// or an explicit declaration of why none exists (AC1).
pub const COST_KNOWN: &str = "known";
/// Cost metric state: the source recorded nothing to derive
/// this value from; the cause says what is missing.
pub const COST_UNKNOWN: &str = "unknown";
/// Cost metric state: the source was read and holds nothing.
pub const COST_ABSENT: &str = "absent";
/// Cost metric state: the caller is not authorized for the
/// source; nothing from it is projected (AC3).
pub const COST_NOT_VISIBLE: &str = "not-visible";

/// One labeled operational-cost quantity (HDB-51 / A10): seconds
/// derived only from instants the source actually recorded, or
/// an `unknown`/`absent`/`not-visible` declaration with its
/// cause. `seconds` is present only under `known`; an unknown
/// value is never rendered as zero and never estimated (AC1).
/// Wall-clock spans, waiting and accumulated observed execution
/// are separate metrics and are never fused into one number
/// (AC2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostMetric {
    /// `known`, `unknown`, `absent` or `not-visible`.
    pub status: String,
    /// Derived seconds; `known` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<i64>,
    /// Why no value exists, whenever not `known`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl CostMetric {
    fn known(seconds: i64) -> Self {
        Self {
            status: COST_KNOWN.to_string(),
            seconds: Some(seconds),
            cause: None,
        }
    }

    fn unknown(cause: &str) -> Self {
        Self {
            status: COST_UNKNOWN.to_string(),
            seconds: None,
            cause: Some(cause.to_string()),
        }
    }

    fn not_visible() -> Self {
        Self {
            status: COST_NOT_VISIBLE.to_string(),
            seconds: None,
            cause: Some(
                "caller is not authorized for this source in this view; nothing from it is projected"
                    .to_string(),
            ),
        }
    }
}

/// Sum of a per-execution metric over the executions that carry
/// a bounded value, with the basis stated as counts (HDB-51):
/// `included` executions contributed a recorded span, `excluded`
/// executions did not (no receipt, no result, or out-of-order
/// issuer instants) and contribute nothing — they are counted,
/// never silently dropped and never filled in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostSum {
    /// The summed metric (`known` only when at least one
    /// execution carries a bounded value).
    pub metric: CostMetric,
    /// Executions included in the sum.
    pub included: usize,
    /// Executions excluded for lack of a bounded value.
    pub excluded: usize,
}

impl Default for CostSum {
    fn default() -> Self {
        Self {
            metric: CostMetric::unknown("no bounded values observed"),
            included: 0,
            excluded: 0,
        }
    }
}

/// Per-execution operational cost (HDB-51): waiting and spans
/// derived from the request and receipt instants already in the
/// observed plane. `observed_execution_seconds` is the
/// admitted-to-result span between issuer instants; the
/// runtime's internal executed duration is recorded by no
/// source in this base and is declared unknown at block level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionCostEntry {
    /// Request identity (visible executions only).
    pub request_id: String,
    /// Journaled delivery attempts for this request.
    pub delivery_attempts: u32,
    /// Stored receipts observed for this request.
    pub receipt_count: usize,
    /// Request issuance to first receipt issuance (waiting).
    pub waiting_seconds: CostMetric,
    /// Admitted receipt issuance to latest result receipt
    /// issuance (observed execution span).
    pub observed_execution_seconds: CostMetric,
    /// Request issuance to last receipt issuance (this
    /// execution's own wall-clock span).
    pub wall_span_seconds: CostMetric,
    /// Observation age while no result is observed
    /// (`now - issued`); labeled as age, never as a completed
    /// duration or as waiting already elapsed in full.
    pub open_age_seconds: CostMetric,
}

/// Operational cost of the INT-01 execution journal (HDB-51):
/// attempts, waits and spans aggregated at read time over the
/// identity-guarded visible executions. `recorded_duration_seconds`
/// is always unknown in this base — receipts carry issuance
/// instants only — and says so instead of borrowing a span as
/// an executed duration (AC1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionCost {
    /// `present`, `absent`, `unknown` or `not-visible`.
    pub status: String,
    /// Declaration cause for non-`present` states.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// Visible executions considered; absent when the source
    /// was not projected (never a borrowed zero).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_count: Option<usize>,
    /// Anonymous count of identity-guarded withheld executions,
    /// mirroring the observed plane (never named here either).
    pub withheld_executions: usize,
    /// Per-execution derivations, issuance order.
    #[serde(default)]
    pub entries: Vec<ExecutionCostEntry>,
    /// First to last timed execution event (requests and
    /// receipts) across the visible executions.
    pub wall_clock_seconds: CostMetric,
    /// Sum of request-to-first-receipt waiting over executions
    /// with an observed receipt.
    pub waiting_seconds: CostSum,
    /// Sum of admitted-to-result spans over executions with an
    /// observed result. Distinct from wall-clock: it excludes
    /// queue waiting and gaps between executions (AC2).
    pub accumulated_observed_seconds: CostSum,
    /// Executed process duration as recorded by a source: no
    /// source records it in this base, so it is unknown, never
    /// a span re-labelled as duration (AC1).
    pub recorded_duration_seconds: CostMetric,
}

/// Operational cost of the AG-03 evidence store (HDB-51):
/// record counts by role and the recorded-at wall span. Evidence
/// records carry a single `recorded_at` instant and no executed
/// duration, so accumulated evidence work is unknown (AC1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceCost {
    /// `present`, `absent`, `unknown` or `not-visible`.
    pub status: String,
    /// Declaration cause for non-`present` states.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// Support records observed; absent when not projected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_count: Option<usize>,
    /// Evaluation records observed; absent when not projected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation_count: Option<usize>,
    /// Acceptance records observed; absent when not projected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance_count: Option<usize>,
    /// Claim records observed; absent when not projected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_count: Option<usize>,
    /// First to last `recorded_at` across observed records. A
    /// single observed instant yields a derived zero span
    /// (first equals last); no records yields unknown, never a
    /// borrowed zero (AC1).
    pub wall_clock_seconds: CostMetric,
    /// Accumulated executed evidence duration: not recorded by
    /// any evidence source in this base (AC1).
    pub accumulated_seconds: CostMetric,
}

/// Operational cost of the HST-02 operation journal (HDB-51).
/// Consumed honestly as a non-source in this base:
/// `OperationRecord` and audit outbox events carry no instants,
/// and the dossier adapter lists no operations by task, so no
/// operation time is derived and none is estimated (AC1). The
/// INT-01 execution journal above is the journal this
/// projection actually reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationJournalCost {
    /// Always `unknown` in this base.
    pub status: String,
    /// Why no operation time exists here.
    pub cause: String,
    /// Operation wall-clock: unknown (no instants recorded).
    pub wall_clock_seconds: CostMetric,
    /// Accumulated operation work: unknown (no durations or
    /// instants recorded).
    pub accumulated_seconds: CostMetric,
}

/// Operational cost of the work-experience claim record
/// (HDB-51): the claim store records lease expiry without a
/// grant instant, so held time is not derivable and is never
/// estimated backwards from expiry (AC1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkExperienceCost {
    /// `present`, `absent`, `unknown` or `not-visible`.
    pub status: String,
    /// Declaration cause for non-`present` states.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// Claim-held duration: unknown in this base.
    pub held_seconds: CostMetric,
}

/// Complete operational-cost projection (HDB-51 / A10): a
/// read-time aggregation over the sources above, per source
/// authorized and per source declared. `wall_clock_seconds`
/// spans the union of timed events of the contributing visible
/// sources and is known only when every contributing source
/// was actually read and authorized; the operation journal and
/// the claim record contribute no instants in this base and are
/// excluded by that recorded fact, not by omission. There is no
/// dossier-wide accumulated total: only the execution journal
/// yields bounded observed spans today, and presenting its sum
/// as a grand total would mislabel a subset as the whole (AC2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationalCost {
    /// INT-01 execution journal cost.
    pub executions: ExecutionCost,
    /// AG-03 evidence store cost.
    pub evidence: EvidenceCost,
    /// HST-02 operation journal cost (declared non-source).
    pub operation_journal: OperationJournalCost,
    /// Claim-record (work experience) cost.
    pub work_experience: WorkExperienceCost,
    /// Union wall-clock span over timed events of the
    /// contributing visible sources, when fully derivable.
    pub wall_clock_seconds: CostMetric,
    /// Always false: cost is aggregated in memory at read time;
    /// no cost file, table or ledger is created (AC4).
    pub creates_cost_ledger: bool,
}

impl Default for OperationalCost {
    fn default() -> Self {
        let journal_cause = "operation journal records carry no instants and operations are not listed by task for this projection; no operation time is derived";
        Self {
            executions: ExecutionCost {
                status: COST_UNKNOWN.to_string(),
                cause: Some("operational cost was not projected".to_string()),
                execution_count: None,
                withheld_executions: 0,
                entries: Vec::new(),
                wall_clock_seconds: CostMetric::unknown("operational cost was not projected"),
                waiting_seconds: CostSum::default(),
                accumulated_observed_seconds: CostSum::default(),
                recorded_duration_seconds: CostMetric::unknown(
                    "execution receipts record issuance instants only; no executed duration is recorded",
                ),
            },
            evidence: EvidenceCost {
                status: COST_UNKNOWN.to_string(),
                cause: Some("operational cost was not projected".to_string()),
                support_count: None,
                evaluation_count: None,
                acceptance_count: None,
                claim_count: None,
                wall_clock_seconds: CostMetric::unknown("operational cost was not projected"),
                accumulated_seconds: CostMetric::unknown(
                    "evidence records store a single recorded_at instant and no executed duration",
                ),
            },
            operation_journal: OperationJournalCost {
                status: COST_UNKNOWN.to_string(),
                cause: journal_cause.to_string(),
                wall_clock_seconds: CostMetric::unknown(journal_cause),
                accumulated_seconds: CostMetric::unknown(journal_cause),
            },
            work_experience: WorkExperienceCost {
                status: COST_UNKNOWN.to_string(),
                cause: Some("operational cost was not projected".to_string()),
                held_seconds: CostMetric::unknown(
                    "claim record stores lease expiry without a grant instant; held duration is not derivable",
                ),
            },
            wall_clock_seconds: CostMetric::unknown("operational cost was not projected"),
            creates_cost_ledger: false,
        }
    }
}

/// The complete work dossier: three distinguished planes, each
/// with source and revision, plus chronology, interventions,
/// controls and handoff derivations over them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierView {
    /// DTO schema version.
    pub schema_version: u32,
    /// Visible task identifier.
    pub task_id: String,
    /// Plane (a): native state as written.
    pub native: DossierNativePlane,
    /// Plane (b): observed execution/coordination references.
    pub observed: DossierObservedPlane,
    /// Plane (c): shared AG-03 evidence report, verbatim.
    pub evidence: EvidenceReport,
    /// Per-criterion candidates, gaps and review decisions.
    pub criteria: Vec<DossierCriterion>,
    /// Material chronology projected from the sources.
    pub chronology: Vec<DossierChronologyEntry>,
    /// Intervention tray with causes and next actions.
    pub interventions: Vec<DossierIntervention>,
    /// Adapter control declarations for this base.
    pub controls: Vec<DossierControl>,
    /// Handoff summary over checkpoint and receipts.
    pub handoff: DossierHandoff,
    /// Shared AG-02 capsule verbatim, where built (AC6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule: Option<ContextCapsule>,
    /// Operational-cost projection derived at read time from
    /// the planes above (HDB-51); never persisted (AC4).
    #[serde(default)]
    pub operational_cost: OperationalCost,
    /// Per-plane coverage.
    pub coverage: DossierCoverage,
    /// Always true: the dossier is a read projection.
    pub read_only_projection: bool,
}

/// Deduplication identity of one external finding projection:
/// digest of producer, finding identity and anchor (file, line,
/// symbol, hash). Rebuilding over the same producer document
/// reproduces the same id; a moved anchor mints a new one,
/// while the producer declared status stays verbatim beside it
/// (AC2).
#[must_use]
pub fn external_finding_reference_id(input: &ExternalFindingInput) -> String {
    let seed = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        input.producer,
        input.finding_id,
        input.anchor_file.as_deref().unwrap_or(""),
        input.anchor_line.unwrap_or_default(),
        input.anchor_symbol.as_deref().unwrap_or(""),
        input.anchor_hash.as_deref().unwrap_or("")
    );
    format!(
        "ext-{}",
        &crate::evidence::sha256_hex(seed.as_bytes())[..24]
    )
}

/// Projects already-read finding references into the observed
/// plane (HDB-48): verbatim producer/anchor/status, deterministic
/// identity, deduplicated and sorted. Findings never enter
/// gaps, interventions or fulfillment, and both authority flags
/// stay false (AC1).
fn project_external_findings(input: &DossierInput) -> Vec<DossierExternalFinding> {
    let known_ids = evidence_record_ids(&input.evidence);
    let mut projected: Vec<DossierExternalFinding> = input
        .external_findings
        .iter()
        .map(|finding| {
            let resolves_to = finding
                .evidence_record_id
                .as_ref()
                .filter(|record_id| known_ids.contains(*record_id))
                .cloned();
            DossierExternalFinding {
                reference_id: external_finding_reference_id(finding),
                producer: finding.producer.clone(),
                finding_id: finding.finding_id.clone(),
                anchor_file: finding.anchor_file.clone(),
                anchor_line: finding.anchor_line,
                anchor_symbol: finding.anchor_symbol.clone(),
                anchor_hash: finding.anchor_hash.clone(),
                status: finding.status.clone(),
                observed_at_unix: finding.observed_at_unix,
                evidence_record_id: finding.evidence_record_id.clone(),
                resolution: if resolves_to.is_some() {
                    FINDING_RESOLUTION_INTERNAL.to_string()
                } else {
                    FINDING_RESOLUTION_EXTERNAL.to_string()
                },
                resolves_to,
                creates_task: false,
                blocks_closure: false,
            }
        })
        .collect();
    projected.sort_by(|left, right| {
        left.producer
            .cmp(&right.producer)
            .then_with(|| left.finding_id.cmp(&right.finding_id))
            .then_with(|| left.reference_id.cmp(&right.reference_id))
    });
    projected.dedup_by(|left, right| left.reference_id == right.reference_id);
    projected
}

fn status_class_of(status: &str, terminal: Option<&str>) -> &'static str {
    match terminal {
        Some(terminal) if eq_ci(status, terminal) => NATIVE_COMPLETED,
        Some(_) => NATIVE_PENDING,
        None => NATIVE_UNCONFIGURED,
    }
}

/// Identity guard (AC6): an execution joins the observed plane
/// only when its request identity names this very task incarnation
/// inside the same account/source. Anything else is withheld
/// anonymously — never named, never resolved against.
fn execution_belongs(input: &DossierTaskInput, request: &ExecutionRequest) -> bool {
    let identity = &request.identity;
    identity.account == input.identity.account
        && identity.source_id == input.identity.source_id
        && eq_ci(&identity.task_id, &input.identity.task_id)
        && identity.incarnation == input.identity.incarnation
}

fn phase_of(input: &DossierExecutionInput) -> String {
    if input.unknown_result {
        return PHASE_UNKNOWN_RESULT.to_string();
    }
    let receipts: Vec<ExecutionReceipt> = input
        .receipts
        .iter()
        .map(|projected| projected.receipt.clone())
        .collect();
    match derive_delivery_state(&receipts) {
        DeliveryState::Rejected => PHASE_REJECTED.to_string(),
        DeliveryState::Admitted => {
            if receipts
                .iter()
                .any(|receipt| receipt.kind == ReceiptKind::Result)
            {
                PHASE_OBSERVED_RESULT.to_string()
            } else {
                PHASE_ACKNOWLEDGED.to_string()
            }
        }
        DeliveryState::Pending => PHASE_REGISTERED.to_string(),
    }
}

fn observed_execution(input: &DossierExecutionInput) -> DossierObservedExecution {
    let request = &input.request;
    let receipts: Vec<ExecutionReceipt> = input
        .receipts
        .iter()
        .map(|projected| projected.receipt.clone())
        .collect();
    let current_result_receipt_id = input
        .receipts
        .iter()
        .filter(|projected| projected.verdict == "current")
        .filter(|projected| projected.receipt.kind == ReceiptKind::Result)
        .max_by_key(|projected| projected.receipt.sequence)
        .map(|projected| projected.receipt.receipt_id.clone());
    DossierObservedExecution {
        request_id: request.request_id.clone(),
        criterion_hash: request.criterion.criterion_hash.clone(),
        criterion_index: request.criterion.criterion_index,
        route: request.route.as_str().to_string(),
        destination: request.destination.clone(),
        requester_subject: request.requester.subject.clone(),
        effective_actor_subject: request.effective_actor.subject.clone(),
        work_order_id: request
            .work_order_ref
            .as_ref()
            .map(|reference| reference.ref_id.clone()),
        task_revision: request.task_revision.clone(),
        issued_at_unix: request.issued_at_unix,
        phase: phase_of(input),
        delivery_state: derive_delivery_state(&receipts).as_str().to_string(),
        unknown_result: input.unknown_result,
        delivery_attempts: input.delivery_attempts,
        max_deliveries: request.limits.max_deliveries,
        receipts: input
            .receipts
            .iter()
            .map(|projected| DossierObservedReceipt {
                receipt_id: projected.receipt.receipt_id.clone(),
                sequence: projected.receipt.sequence,
                kind: projected.receipt.kind.as_str().to_string(),
                verdict: projected.verdict.clone(),
                result: projected
                    .receipt
                    .result
                    .map(|result| result.as_str().to_string()),
                run_id: projected
                    .receipt
                    .run_ref
                    .as_ref()
                    .map(|run| run.run_id.clone()),
                work_order_id: projected
                    .receipt
                    .work_order_ref
                    .as_ref()
                    .map(|reference| reference.ref_id.clone()),
                task_revision: projected.receipt.task_revision.clone(),
                issued_at_unix: projected.receipt.issued_at_unix,
            })
            .collect(),
        current_result_receipt_id,
    }
}

fn claim_ref(claim: &ClaimRecord, file_revision: Option<&str>, now_unix: i64) -> DossierClaimRef {
    let lease_state = if claim.status == "released" {
        "released"
    } else if claim.is_active_at(now_unix) {
        "active"
    } else {
        "expired"
    };
    DossierClaimRef {
        holder_subject: claim.holder_subject.clone(),
        provider: claim.provider.clone(),
        status: claim.status.clone(),
        generation: claim.generation,
        lease_expires_at_unix: claim.lease_expires_at_unix,
        lease_state: lease_state.to_string(),
        blocks_succession: claim.blocks_succession_at(now_unix),
        unresolved_operations: claim.unresolved_operations,
        observed_revision: claim.observed_revision.clone(),
        revision_moved: match (&claim.observed_revision, file_revision) {
            (Some(granted), Some(current)) => granted != current,
            _ => false,
        },
    }
}

/// Span between two issuer instants, or an honest unknown:
/// a negative span (issuer clocks out of order) is declared
/// with its cause, never clamped to zero (HDB-51, AC1).
fn span_metric(from: i64, to: i64) -> CostMetric {
    match to.checked_sub(from) {
        Some(seconds) if seconds >= 0 => CostMetric::known(seconds),
        _ => CostMetric::unknown(
            "issuer instants are out of order (negative span); not clamped to zero",
        ),
    }
}

fn cost_sum(values: Vec<Option<i64>>, excluded_cause: &str) -> CostSum {
    let mut seconds: i64 = 0;
    let mut included = 0usize;
    let mut excluded = 0usize;
    for value in values {
        match value {
            Some(value) => {
                seconds = seconds.saturating_add(value);
                included += 1;
            }
            None => excluded += 1,
        }
    }
    let metric = if included > 0 {
        CostMetric::known(seconds)
    } else {
        CostMetric::unknown(excluded_cause)
    };
    CostSum {
        metric,
        included,
        excluded,
    }
}

/// Per-execution cost derivation (HDB-51) over one observed
/// execution of the already identity-guarded plane. Receipt
/// order follows consumer sequence; instants are the issuers'
/// declared `issued_at_unix` values, never the observation time.
fn execution_cost_entry(execution: &DossierObservedExecution, now_unix: i64) -> ExecutionCostEntry {
    let first_receipt = execution.receipts.iter().min_by_key(|r| r.sequence);
    let admitted = execution
        .receipts
        .iter()
        .filter(|r| r.kind == "admitted")
        .min_by_key(|r| r.sequence);
    let result = execution
        .receipts
        .iter()
        .filter(|r| r.kind == "result")
        .max_by_key(|r| r.sequence);
    let waiting_seconds = match first_receipt {
        Some(receipt) => span_metric(execution.issued_at_unix, receipt.issued_at_unix),
        None => CostMetric::unknown(
            "no receipt observed yet; waiting is open-ended and has no bounded value",
        ),
    };
    let observed_execution_seconds = match (admitted, result) {
        (Some(admitted), Some(result)) => {
            span_metric(admitted.issued_at_unix, result.issued_at_unix)
        }
        (None, Some(_)) => CostMetric::unknown(
            "result observed without any admitted receipt; observed execution span has no start instant",
        ),
        (Some(_), None) => CostMetric::unknown(
            "admitted without an observed result; observed execution span is open-ended",
        ),
        (None, None) => CostMetric::unknown(
            "no admitted and result receipts observed; observed execution span does not exist yet",
        ),
    };
    let wall_span_seconds = match execution.receipts.iter().map(|r| r.issued_at_unix).max() {
        Some(last) => span_metric(execution.issued_at_unix, last),
        None => CostMetric::unknown(
            "no receipt observed yet; this execution has no completed wall-clock span",
        ),
    };
    let open_age_seconds = if result.is_some() {
        CostMetric::unknown("a result is observed; open age does not apply")
    } else {
        span_metric(execution.issued_at_unix, now_unix)
    };
    ExecutionCostEntry {
        request_id: execution.request_id.clone(),
        delivery_attempts: execution.delivery_attempts,
        receipt_count: execution.receipts.len(),
        waiting_seconds,
        observed_execution_seconds,
        wall_span_seconds,
        open_age_seconds,
    }
}

/// Builds the operational-cost projection (HDB-51 / A10) from
/// the already-authorized dossier inputs. Pure read-time
/// aggregation: a source contributes only when the caller is
/// authorized for it (`cost_access`) and its store was actually
/// read (the `*_known` flags); otherwise the dimension declares
/// `not-visible` or `unknown` and no count, instant or
/// identifier from that source reaches the projection (AC3).
/// Every metric is derived from recorded instants or declared
/// unknown with cause (AC1); wall-clock, waiting and
/// accumulated observed execution stay separate labeled
/// quantities (AC2); nothing is persisted (AC4).
fn build_operational_cost(
    input: &DossierInput,
    executions: &[DossierObservedExecution],
    withheld_executions: usize,
    evidence_instants: &[i64],
) -> OperationalCost {
    let journal_cause = "operation journal records carry no instants and operations are not listed by task for this projection; no operation time is derived";
    let recorded_duration = || {
        CostMetric::unknown(
            "execution receipts record issuance instants only; no executed duration is recorded by any source in this base",
        )
    };
    // Execution journal (INT-01).
    let executions_cost = if input.cost_access.executions == CostSourceAccess::NotVisible {
        ExecutionCost {
            status: COST_NOT_VISIBLE.to_string(),
            cause: Some(
                "caller is not authorized for the execution journal in this view; nothing from it is projected"
                    .to_string(),
            ),
            execution_count: None,
            withheld_executions,
            entries: Vec::new(),
            wall_clock_seconds: CostMetric::not_visible(),
            waiting_seconds: CostSum {
                metric: CostMetric::not_visible(),
                included: 0,
                excluded: 0,
            },
            accumulated_observed_seconds: CostSum {
                metric: CostMetric::not_visible(),
                included: 0,
                excluded: 0,
            },
            recorded_duration_seconds: CostMetric::not_visible(),
        }
    } else if !input.executions_known {
        ExecutionCost {
            status: COST_UNKNOWN.to_string(),
            cause: Some(
                "execution journal could not be read for this dossier; cost is not derived from an unread source"
                    .to_string(),
            ),
            execution_count: None,
            withheld_executions,
            entries: Vec::new(),
            wall_clock_seconds: CostMetric::unknown(
                "execution journal unread; wall-clock cannot be derived",
            ),
            waiting_seconds: CostSum {
                metric: CostMetric::unknown("execution journal unread; waiting cannot be derived"),
                included: 0,
                excluded: 0,
            },
            accumulated_observed_seconds: CostSum {
                metric: CostMetric::unknown(
                    "execution journal unread; accumulated observed execution cannot be derived",
                ),
                included: 0,
                excluded: 0,
            },
            recorded_duration_seconds: recorded_duration(),
        }
    } else if executions.is_empty() {
        ExecutionCost {
            status: COST_ABSENT.to_string(),
            cause: Some("execution journal read; no execution bound to this task".to_string()),
            execution_count: Some(0),
            withheld_executions,
            entries: Vec::new(),
            wall_clock_seconds: CostMetric::unknown(
                "no execution events observed; a wall-clock span of an empty set does not exist",
            ),
            waiting_seconds: CostSum {
                metric: CostMetric::unknown("no executions observed; waiting does not exist"),
                included: 0,
                excluded: 0,
            },
            accumulated_observed_seconds: CostSum {
                metric: CostMetric::unknown(
                    "no executions observed; accumulated observed execution does not exist",
                ),
                included: 0,
                excluded: 0,
            },
            recorded_duration_seconds: recorded_duration(),
        }
    } else {
        let entries: Vec<ExecutionCostEntry> = executions
            .iter()
            .map(|execution| execution_cost_entry(execution, input.now_unix))
            .collect();
        let mut instants: Vec<i64> = Vec::new();
        for execution in executions {
            instants.push(execution.issued_at_unix);
            instants.extend(execution.receipts.iter().map(|r| r.issued_at_unix));
        }
        let wall_clock_seconds = match (instants.iter().min(), instants.iter().max()) {
            (Some(first), Some(last)) => span_metric(*first, *last),
            _ => CostMetric::unknown("no timed execution events observed"),
        };
        let waiting_seconds = cost_sum(
            entries
                .iter()
                .map(|entry| entry.waiting_seconds.seconds)
                .collect(),
            "no execution has a bounded request-to-first-receipt waiting value",
        );
        let accumulated_observed_seconds = cost_sum(
            entries
                .iter()
                .map(|entry| entry.observed_execution_seconds.seconds)
                .collect(),
            "no execution has both an admitted and a result receipt; accumulated observed execution does not exist yet",
        );
        ExecutionCost {
            status: "present".to_string(),
            cause: None,
            execution_count: Some(entries.len()),
            withheld_executions,
            entries,
            wall_clock_seconds,
            waiting_seconds,
            accumulated_observed_seconds,
            recorded_duration_seconds: recorded_duration(),
        }
    };
    // Evidence store (AG-03).
    let evidence_cost = if input.cost_access.evidence == CostSourceAccess::NotVisible {
        EvidenceCost {
            status: COST_NOT_VISIBLE.to_string(),
            cause: Some(
                "caller is not authorized for the evidence store in this view; nothing from it is projected"
                    .to_string(),
            ),
            support_count: None,
            evaluation_count: None,
            acceptance_count: None,
            claim_count: None,
            wall_clock_seconds: CostMetric::not_visible(),
            accumulated_seconds: CostMetric::not_visible(),
        }
    } else if !input.evidence_known {
        EvidenceCost {
            status: COST_UNKNOWN.to_string(),
            cause: Some(
                "evidence store could not be read for this dossier; cost is not derived from an unread source"
                    .to_string(),
            ),
            support_count: None,
            evaluation_count: None,
            acceptance_count: None,
            claim_count: None,
            wall_clock_seconds: CostMetric::unknown(
                "evidence store unread; wall-clock cannot be derived",
            ),
            accumulated_seconds: CostMetric::unknown(
                "evidence records store a single recorded_at instant and no executed duration",
            ),
        }
    } else {
        let (mut supports, mut evaluations, mut acceptances, mut claims) =
            (0usize, 0usize, 0usize, 0usize);
        for group in input
            .evidence
            .criteria
            .iter()
            .chain(input.evidence.historical.iter())
        {
            supports += group.supports.len();
            evaluations += group.evaluations.len();
            acceptances += group.acceptances.len();
            claims += group.claims.len();
        }
        let total = supports + evaluations + acceptances + claims;
        if total == 0 {
            EvidenceCost {
                status: COST_ABSENT.to_string(),
                cause: Some("evidence store read; no record bound to this task".to_string()),
                support_count: Some(0),
                evaluation_count: Some(0),
                acceptance_count: Some(0),
                claim_count: Some(0),
                wall_clock_seconds: CostMetric::unknown(
                    "no evidence records observed; a wall-clock span of an empty set does not exist",
                ),
                accumulated_seconds: CostMetric::unknown(
                    "evidence records store a single recorded_at instant and no executed duration",
                ),
            }
        } else {
            let wall_clock_seconds = match (
                evidence_instants.iter().min(),
                evidence_instants.iter().max(),
            ) {
                (Some(first), Some(last)) => span_metric(*first, *last),
                _ => CostMetric::unknown("no timed evidence events observed"),
            };
            EvidenceCost {
                status: "present".to_string(),
                cause: None,
                support_count: Some(supports),
                evaluation_count: Some(evaluations),
                acceptance_count: Some(acceptances),
                claim_count: Some(claims),
                wall_clock_seconds,
                accumulated_seconds: CostMetric::unknown(
                    "evidence records store a single recorded_at instant and no executed duration",
                ),
            }
        }
    };
    // Work experience (claim record).
    let work_experience = if input.cost_access.claim == CostSourceAccess::NotVisible {
        WorkExperienceCost {
            status: COST_NOT_VISIBLE.to_string(),
            cause: Some(
                "caller is not authorized for the claim record in this view; nothing from it is projected"
                    .to_string(),
            ),
            held_seconds: CostMetric::not_visible(),
        }
    } else if !input.claim_known {
        WorkExperienceCost {
            status: COST_UNKNOWN.to_string(),
            cause: Some("claim store could not be read for this dossier".to_string()),
            held_seconds: CostMetric::unknown(
                "claim record stores lease expiry without a grant instant; held duration is not derivable",
            ),
        }
    } else if input.claim.is_none() {
        WorkExperienceCost {
            status: COST_ABSENT.to_string(),
            cause: Some("claim store read; no claim record for this task".to_string()),
            held_seconds: CostMetric::unknown(
                "no claim record observed; held duration does not exist",
            ),
        }
    } else {
        WorkExperienceCost {
            status: "present".to_string(),
            cause: None,
            held_seconds: CostMetric::unknown(
                "claim record stores lease expiry without a grant instant; held duration is not derivable and is never estimated from expiry",
            ),
        }
    };
    // Union wall-clock over the contributing timed sources.
    let contributing_readable = input.cost_access.executions == CostSourceAccess::Visible
        && input.executions_known
        && input.cost_access.evidence == CostSourceAccess::Visible
        && input.evidence_known;
    let wall_clock_seconds = if !contributing_readable {
        CostMetric::unknown(
            "a contributing source is unknown or not visible; the union wall-clock span is not derived from a subset",
        )
    } else {
        let mut union: Vec<i64> = evidence_instants.to_vec();
        for execution in executions {
            union.push(execution.issued_at_unix);
            union.extend(execution.receipts.iter().map(|r| r.issued_at_unix));
        }
        match (union.iter().min(), union.iter().max()) {
            (Some(first), Some(last)) => span_metric(*first, *last),
            _ => CostMetric::unknown(
                "no timed events observed in any visible source; union wall-clock span does not exist",
            ),
        }
    };
    OperationalCost {
        executions: executions_cost,
        evidence: evidence_cost,
        operation_journal: OperationJournalCost {
            status: COST_UNKNOWN.to_string(),
            cause: journal_cause.to_string(),
            wall_clock_seconds: CostMetric::unknown(journal_cause),
            accumulated_seconds: CostMetric::unknown(journal_cause),
        },
        work_experience,
        wall_clock_seconds,
        creates_cost_ledger: false,
    }
}

/// Coverage status of the cost projection (HDB-51):
/// `present` when at least one timed source was projected,
/// `not-visible` when every timed source was withheld from
/// this caller, else `unknown`.
fn operational_cost_status(cost: &OperationalCost) -> String {
    let timed = [&cost.executions.status, &cost.evidence.status];
    if timed
        .iter()
        .any(|status| *status == "present" || *status == "absent")
    {
        "present".to_string()
    } else if timed.iter().all(|status| *status == COST_NOT_VISIBLE) {
        COST_NOT_VISIBLE.to_string()
    } else {
        COST_UNKNOWN.to_string()
    }
}

/// Evidence `recorded_at` instants of one report, in report
/// order (supports, claims, evaluations, acceptances of every
/// group). Only used when the evidence source is projected.
fn evidence_recorded_instants(report: &EvidenceReport) -> Vec<i64> {
    let mut instants = Vec::new();
    for group in report.criteria.iter().chain(report.historical.iter()) {
        for support in &group.supports {
            instants.push(support.record.recorded_at);
        }
        for record in group.claims.iter().chain(group.evaluations.iter()) {
            instants.push(record.recorded_at);
        }
        for acceptance in &group.acceptances {
            instants.push(acceptance.record.recorded_at);
        }
    }
    instants
}

/// Builds the complete dossier from already-authorized inputs.
/// Pure and read-only: it writes nothing and executes nothing.
#[must_use]
pub fn build_dossier(input: DossierInput) -> DossierView {
    let task = &input.task;
    let deep_link = DeepLink::from_identity(&task.identity)
        .map(|link| link.format())
        .unwrap_or_else(|| match &task.identity.incarnation {
            Some(incarnation) => format!(
                "boards://{}/{}/{}@{incarnation}",
                task.identity.account, task.identity.source_id, task.identity.task_id
            ),
            None => format!(
                "boards://{}/{}/{}",
                task.identity.account, task.identity.source_id, task.identity.task_id
            ),
        });
    let native = DossierNativePlane {
        source: DossierSourceRef {
            account: task.identity.account.clone(),
            source_id: task.identity.source_id.clone(),
            project_id: task.project_id.clone(),
            incarnation: task.identity.incarnation.clone(),
            task_hrn: crate::context::context_hrn(
                &task.identity.account,
                "WorkItem",
                &task.identity.task_id,
            ),
            file_revision: task.file_revision.clone(),
        },
        deep_link,
        task_id: task.identity.task_id.clone(),
        title: task.title.clone(),
        status: task.status.clone(),
        status_class: status_class_of(&task.status, task.terminal_status.as_deref()).to_string(),
        criteria: task
            .criteria
            .iter()
            .map(|criterion| DossierNativeCriterion {
                index: criterion.index,
                hash: criterion_identity(&criterion.text),
                text: criterion.text.clone(),
                checked: criterion.checked,
            })
            .collect(),
        created_date: task.created_date.clone(),
        updated_date: task.updated_date.clone(),
        dependencies: task.dependencies.clone(),
    };
    let mut executions: Vec<DossierObservedExecution> = Vec::new();
    let mut withheld_executions = 0usize;
    for execution in &input.executions {
        if execution_belongs(task, &execution.request) {
            executions.push(observed_execution(execution));
        } else {
            withheld_executions += 1;
        }
    }
    executions.sort_by(|left, right| {
        left.issued_at_unix
            .cmp(&right.issued_at_unix)
            .then_with(|| left.request_id.cmp(&right.request_id))
    });
    let claim = input
        .claim
        .as_ref()
        .map(|record| claim_ref(record, task.file_revision.as_deref(), input.now_unix));
    let observed = DossierObservedPlane {
        executions: executions.clone(),
        withheld_executions,
        missing_request_count: input.missing_request_count,
        executions_known: input.executions_known,
        claim: claim.clone(),
        claim_known: input.claim_known,
        questions: input
            .questions
            .iter()
            .map(|question| DossierQuestionRef {
                index: question.index,
                created_date: question.created_date.clone(),
                answered: question.answered,
                decision_id: question.decision_id.clone(),
            })
            .collect(),
        decisions: input
            .decisions
            .iter()
            .map(|decision| DossierDecisionRef {
                id: decision.id.clone(),
                title: decision.title.clone(),
                status: decision.status.clone(),
                date: decision.date.clone(),
                source_index: decision.source_index,
            })
            .collect(),
        decisions_known: input.decisions_known,
        external_findings: project_external_findings(&input),
    };
    let mut criteria = criterion_dossiers(
        input.evidence_known,
        &input.evidence.criteria,
        false,
        &executions,
    );
    criteria.extend(criterion_dossiers(
        input.evidence_known,
        &input.evidence.historical,
        true,
        &executions,
    ));
    let chronology = build_chronology(&input, &executions, &observed.external_findings);
    let interventions = build_interventions(&input, &executions, &claim, &criteria);
    let controls = build_controls(&input, &executions);
    let capsule_ref = input.capsule.as_ref().map(|capsule| DossierCapsuleRef {
        capsule_id: capsule.capsule_id.clone(),
        manifest_digest: capsule.provenance.manifest_digest.clone(),
        checkpoint_issued_at: capsule.checkpoint.issued_at,
        checkpoint_manifest_digest: capsule.checkpoint.manifest_digest.clone(),
    });
    let succession_blocked = claim
        .as_ref()
        .is_some_and(|reference| reference.unresolved_operations > 0);
    let pending_request_ids: Vec<String> = executions
        .iter()
        .filter(|execution| execution.phase == PHASE_REGISTERED)
        .map(|execution| execution.request_id.clone())
        .collect();
    let unknown_result_request_ids: Vec<String> = executions
        .iter()
        .filter(|execution| execution.unknown_result)
        .map(|execution| execution.request_id.clone())
        .collect();
    let handoff = DossierHandoff {
        candidate_receipt_ids: executions
            .iter()
            .filter_map(|execution| execution.current_result_receipt_id.clone())
            .collect(),
        fulfilling_record_ids: input
            .evidence
            .criteria
            .iter()
            .filter(|group| group.fulfilled_by_verified_support)
            .flat_map(|group| {
                group
                    .supports
                    .iter()
                    .filter(|support| support.derived_state == SupportDerivedState::Verified)
                    .map(|support| support.record.id.clone())
                    .collect::<Vec<_>>()
            })
            .collect(),
        next_check: interventions
            .first()
            .map(|intervention| intervention.next_action.clone()),
        reconcile_before_successor: succession_blocked
            || !pending_request_ids.is_empty()
            || !unknown_result_request_ids.is_empty(),
        succession_blocked,
        creates_reservation: false,
        reexecutes_work: false,
        pending_request_ids,
        unknown_result_request_ids,
        capsule: capsule_ref,
    };
    let coverage = DossierCoverage {
        capsule_status: if input.capsule.is_some() {
            "present".to_string()
        } else {
            "unknown".to_string()
        },
        evidence_status: if input.evidence_known {
            "present".to_string()
        } else {
            "unknown".to_string()
        },
        executions_status: if !input.executions_known {
            "unknown".to_string()
        } else if executions.is_empty() {
            "absent".to_string()
        } else {
            "present".to_string()
        },
        claims_status: if input.claim_known {
            "present".to_string()
        } else {
            "unknown".to_string()
        },
        decisions_status: if input.decisions_known {
            "present".to_string()
        } else {
            "unknown".to_string()
        },
        external_findings_status: if !input.external_findings_known {
            "unknown".to_string()
        } else if input.external_findings.is_empty() {
            "absent".to_string()
        } else {
            "present".to_string()
        },
        operational_cost_status: "unknown".to_string(),
        withheld_executions,
    };
    let evidence_instants = evidence_recorded_instants(&input.evidence);
    let operational_cost =
        build_operational_cost(&input, &executions, withheld_executions, &evidence_instants);
    let mut coverage = coverage;
    coverage.operational_cost_status = operational_cost_status(&operational_cost);
    DossierView {
        schema_version: DOSSIER_SCHEMA_VERSION,
        task_id: task.identity.task_id.clone(),
        native,
        observed,
        evidence: input.evidence.clone(),
        criteria,
        chronology,
        interventions,
        controls,
        handoff,
        capsule: input.capsule.clone(),
        operational_cost,
        coverage,
        read_only_projection: true,
    }
}

/// DTO schema version emitted by the push-publication derivation (HDB-81).
pub const PUSH_PUBLICATION_SCHEMA_VERSION: &str = "hodei-boards/push-publication@1";

/// Confirmation provenance: explicit remote-reference query
/// (`ls-remote` or equivalent) observed the expected commit.
pub const PUSH_CONFIRMED_BY_REMOTE_REFERENCE: &str = "remote-reference";
/// Confirmation provenance: an authenticated provider push event.
pub const PUSH_CONFIRMED_BY_PROVIDER_EVENT: &str = "provider-event";
/// Confirmation provenance: a recorded integrated merge (HDB-80).
pub const PUSH_CONFIRMED_BY_MERGE: &str = "merge";

/// Per-ref publication state of one pushed reference (HDB-81).
///
/// The lifecycle is `requested -> confirmed -> integrated`, with
/// `rejected` (the remote proved the ref was not published) and
/// `unknown` (disconnect, timeout or an inconclusive
/// observation) as distinct side states. Requested records the
/// pre-push intention only; it never reads as published.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PushRefState {
    /// A pre-push hook captured the intention; nothing verified.
    Requested,
    /// The remote reference was observed at the expected commit,
    /// or an authenticated provider event reported it.
    Confirmed,
    /// A merge of the published commit is recorded as integrated
    /// (HDB-80). Reachable only from confirmed.
    Integrated,
    /// The remote proved this ref was not published: it answered
    /// with a rejection, or a definitive query still shows the
    /// previous commit.
    Rejected,
    /// The outcome is unknown: disconnect, timeout or an
    /// inconclusive observation. Never a success.
    Unknown,
}

impl Default for PushRefState {
    fn default() -> Self {
        Self::Requested
    }
}

impl PushRefState {
    /// Stable wire label of the state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Confirmed => "confirmed",
            Self::Integrated => "integrated",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
        }
    }
}

/// One requested ref update parsed from a pre-push intention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushRefRequest {
    /// Local ref being pushed (`HEAD`, a branch, a tag).
    pub local_ref: String,
    /// Commit the local ref points at (all-zero for a deletion).
    pub local_commit: String,
    /// Remote ref the update targets.
    pub remote_ref: String,
    /// Remote commit before the push (all-zero when absent).
    pub previous_remote_commit: String,
}

/// One ref with its publication state inside a push attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushRefPublication {
    /// Local ref as requested.
    pub local_ref: String,
    /// Remote ref as requested.
    pub remote_ref: String,
    /// Commit expected on the remote ref after the push
    /// (all-zero for a deletion).
    pub expected_commit: String,
    /// Remote commit before the push (all-zero when absent).
    pub previous_remote_commit: String,
    /// Current publication state of this ref.
    #[serde(default)]
    pub state: PushRefState,
    /// Evidence that reached the current state (`remote-reference`,
    /// `provider-event` or `merge`), when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_by: Option<String>,
    /// Authenticated provider event identities already applied,
    /// so a repeated webhook delivery is a no-op.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_event_ids: Vec<String>,
    /// Recoverable diagnostics recorded on this ref.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
}

/// One push attempt: every ref requested together, each with its
/// own publication state (partial success stays partial).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushPublication {
    /// Stable attempt identity derived from the remote locator
    /// digest and each ref's expected commit, so the pre-push
    /// intention, a repeated webhook and a later query converge
    /// on this one record. A hook-derived attempt bound to one
    /// concrete occurrence (see `event_id`) derives its identity
    /// from this semantic identity plus that occurrence, so two
    /// genuine publications of the same commit stay distinguishable
    /// while reprocessing the same occurrence converges (HDB-106).
    pub id: String,
    /// Remote name as passed to the push, when it was a name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    /// Remote locator kept for later explicit queries, when it
    /// carries no credentials; `None` when withheld (the digest
    /// below still identifies the attempt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_locator: Option<String>,
    /// Digest of the raw remote name or locator, for matching
    /// provider events without persisting credentials.
    pub remote_locator_digest: String,
    /// Branch captured at intention time, when hook-derived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_branch: Option<String>,
    /// Worktree root captured at intention time, when hook-derived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<String>,
    /// Clone-common Git directory captured at intention time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub common_dir: Option<String>,
    /// Task bound through an exact task-worktree match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Tasks suggested by a branch-name coincidence only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_task_ids: Vec<String>,
    /// Per-ref publication records, in remote-ref order.
    pub refs: Vec<PushRefPublication>,
    /// Digest of the originating pre-push hook event, when any.
    /// For occurrence-carrying events this is the semantic
    /// idempotency key of the event (see `idempotency_key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_digest: Option<String>,
    /// Identity of the concrete hook occurrence that requested
    /// this attempt, when hook-derived with occurrence identity
    /// (HDB-106). Two attempts may share every semantic field
    /// yet carry different occurrence identities; reprocessing
    /// one occurrence never creates a second attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// Semantic idempotency key of the originating hook event:
    /// a digest of its content (hook, HEAD, arguments, stdin and
    /// captured checkout), shared by two genuine occurrences of
    /// equal content and distinct from the occurrence identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Recoverable diagnostics recorded on this attempt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
}

impl PushPublication {
    /// Publication state of one remote ref, when requested.
    #[must_use]
    pub fn state_of(&self, remote_ref: &str) -> Option<PushRefState> {
        self.refs
            .iter()
            .find(|record| record.remote_ref == remote_ref)
            .map(|record| record.state)
    }
}

/// Evidence presented to the pure push transitions (HDB-81).
///
/// Authentication of a provider event is decided by the caller
/// (signature verification needs the provider secret, which
/// never reaches this pure layer); an unauthenticated event is
/// ignored here as well, so no path can confirm from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushEvidence {
    /// An explicit query observed this commit on the remote ref
    /// (`None` when the ref is absent remotely).
    RemoteReferenceObserved {
        /// Commit currently on the remote ref, when present.
        observed_commit: Option<String>,
    },
    /// A provider push webhook reported this commit for the ref.
    ProviderPushEvent {
        /// Provider event identity (idempotency key).
        event_id: String,
        /// Commit the provider reports for the ref.
        commit: String,
        /// Whether the caller authenticated the event.
        authenticated: bool,
    },
    /// The remote answered that it refuses this ref update.
    RemoteRejection {
        /// Short detail from the refusal.
        detail: String,
    },
    /// The attempt or the verification query failed without a
    /// definitive remote answer (disconnect, timeout, refusal
    /// to connect). Never a success.
    TransportFailure {
        /// Short detail of the failure.
        detail: String,
    },
    /// A recorded merge (HDB-80) integrates the published commit.
    MergeObserved {
        /// Whether the merge stands integrated.
        integrated: bool,
    },
}

/// Result of parsing pre-push intention lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushRefsParse {
    /// Requested ref updates, in line order.
    pub refs: Vec<PushRefRequest>,
    /// Recoverable diagnostics for skipped malformed segments.
    pub diagnostics: Vec<String>,
}

/// Parses pre-push ref lines into requested updates (HDB-81).
///
/// Accepts the real hook stdin form (one
/// `local_ref local_sha remote_ref remote_sha` line per ref,
/// tab or space separated) and the flattened form the managed
/// hook script writes into the event log (lines joined with
/// `;`, tabs flattened to spaces). Malformed segments are
/// skipped with a diagnostic; nothing is invented for them.
#[must_use]
pub fn parse_pre_push_refs(stdin: &str) -> PushRefsParse {
    let mut parsed = PushRefsParse::default();
    for segment in stdin.split(['\n', ';']) {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let fields: Vec<&str> = segment.split_whitespace().collect();
        if fields.len() != 4 {
            parsed.diagnostics.push(format!(
                "skipping malformed pre-push ref segment {segment:?}: expected 4 fields, found {}",
                fields.len()
            ));
            continue;
        }
        parsed.refs.push(PushRefRequest {
            local_ref: fields[0].to_string(),
            local_commit: fields[1].to_string(),
            remote_ref: fields[2].to_string(),
            previous_remote_commit: fields[3].to_string(),
        });
    }
    parsed
}

/// Stable identity of one push attempt (HDB-81).
///
/// Derived from the remote locator digest and each requested
/// ref's expected commit only: the previous remote commit and
/// the local ref spelling are excluded so the pre-push
/// intention, an authenticated provider event and a later
/// explicit query for the same intended transition converge on
/// one attempt instead of duplicating it.
#[must_use]
pub fn push_attempt_id(remote_locator_digest: &str, refs: &[PushRefRequest]) -> String {
    let mut keys: Vec<(&str, &str)> = refs
        .iter()
        .map(|request| (request.remote_ref.as_str(), request.local_commit.as_str()))
        .collect();
    keys.sort();
    keys.dedup();
    let mut material = String::from("push\u{0}");
    material.push_str(remote_locator_digest);
    for (remote_ref, local_commit) in keys {
        material.push('\u{0}');
        material.push_str(remote_ref);
        material.push('\u{0}');
        material.push_str(local_commit);
    }
    sha256_hex(material.as_bytes())
}

/// Builds a freshly requested push attempt from a pre-push
/// intention (HDB-81). Every ref starts `requested`: the hook
/// proves somebody asked, never that the remote published.
#[must_use]
pub fn requested_push_publication(
    remote_name: Option<String>,
    remote_locator: Option<String>,
    remote_locator_digest: String,
    checkout_branch: Option<String>,
    worktree_root: Option<String>,
    common_dir: Option<String>,
    event_digest: Option<String>,
    mut requests: Vec<PushRefRequest>,
) -> PushPublication {
    requests.sort_by(|left, right| {
        left.remote_ref
            .cmp(&right.remote_ref)
            .then_with(|| left.local_commit.cmp(&right.local_commit))
    });
    requests.dedup();
    let id = push_attempt_id(&remote_locator_digest, &requests);
    PushPublication {
        id,
        remote_name,
        remote_locator,
        remote_locator_digest,
        checkout_branch,
        worktree_root,
        common_dir,
        task_id: None,
        suggested_task_ids: Vec::new(),
        refs: requests
            .into_iter()
            .map(|request| PushRefPublication {
                local_ref: request.local_ref,
                remote_ref: request.remote_ref,
                expected_commit: request.local_commit,
                previous_remote_commit: request.previous_remote_commit,
                state: PushRefState::Requested,
                confirmed_by: None,
                provider_event_ids: Vec::new(),
                diagnostics: Vec::new(),
            })
            .collect(),
        event_digest,
        event_id: None,
        idempotency_key: None,
        diagnostics: Vec::new(),
    }
}

fn is_zero_commit(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| ch == '0')
}

fn observed_matches(observed: &Option<String>, expected: &str) -> bool {
    if is_zero_commit(expected) {
        observed.is_none()
    } else {
        observed.as_deref() == Some(expected)
    }
}

fn push_ref_diagnostic(diagnostics: &mut Vec<String>, message: String) {
    if !diagnostics.contains(&message) {
        diagnostics.push(message);
    }
}

fn confirm_push_ref(record: &mut PushRefPublication, confirmed_by: &str) -> bool {
    match record.state {
        PushRefState::Confirmed | PushRefState::Integrated => false,
        PushRefState::Requested | PushRefState::Rejected | PushRefState::Unknown => {
            record.state = PushRefState::Confirmed;
            record.confirmed_by = Some(confirmed_by.to_string());
            true
        }
    }
}

/// Applies one evidence item to one ref record (HDB-81).
///
/// Returns whether the ref state changed. Rules:
/// - Only a remote reference observed at the expected commit or
///   an authenticated provider event confirms; a transport
///   failure, timeout or disconnect never confirms and never
///   downgrades a proven state.
/// - A definitive observation still showing the previous commit
///   proves the ref was not published (`rejected`); a proven
///   rejection is still overridden by later positive proof.
/// - Repeating the same evidence is a no-op: provider event
///   identities are recorded once and diagnostics never
///   duplicate.
/// - `integrated` is reached only from `confirmed` through
///   merge evidence; no push evidence integrates directly.
pub fn transition_push_ref(record: &mut PushRefPublication, evidence: &PushEvidence) -> bool {
    match evidence {
        PushEvidence::RemoteReferenceObserved { observed_commit } => {
            if observed_matches(observed_commit, &record.expected_commit) {
                return confirm_push_ref(record, PUSH_CONFIRMED_BY_REMOTE_REFERENCE);
            }
            if observed_matches(observed_commit, &record.previous_remote_commit) {
                return match record.state {
                    PushRefState::Confirmed | PushRefState::Integrated => {
                        push_ref_diagnostic(
                            &mut record.diagnostics,
                            "remote reference diverged from the confirmed commit; the confirmation stands".to_string(),
                        );
                        false
                    }
                    PushRefState::Rejected => false,
                    PushRefState::Requested | PushRefState::Unknown => {
                        record.state = PushRefState::Rejected;
                        push_ref_diagnostic(
                            &mut record.diagnostics,
                            "remote reference still at the previous commit after the push attempt; the ref was not published".to_string(),
                        );
                        true
                    }
                };
            }
            match record.state {
                PushRefState::Requested => {
                    record.state = PushRefState::Unknown;
                    push_ref_diagnostic(
                        &mut record.diagnostics,
                        "remote reference observed at an unexpected commit; publication is unknown"
                            .to_string(),
                    );
                    true
                }
                PushRefState::Unknown
                | PushRefState::Rejected
                | PushRefState::Confirmed
                | PushRefState::Integrated => {
                    push_ref_diagnostic(
                        &mut record.diagnostics,
                        "remote reference observed at an unexpected commit; publication is unknown"
                            .to_string(),
                    );
                    false
                }
            }
        }
        PushEvidence::ProviderPushEvent {
            event_id,
            commit,
            authenticated,
        } => {
            if !authenticated {
                push_ref_diagnostic(
                    &mut record.diagnostics,
                    format!("unverified provider push event {event_id} ignored; authentication is required"),
                );
                return false;
            }
            if record.provider_event_ids.iter().any(|id| id == event_id) {
                return false;
            }
            if commit != &record.expected_commit {
                push_ref_diagnostic(
                    &mut record.diagnostics,
                    format!("provider push event {event_id} reports a different commit; ignored for this ref"),
                );
                return false;
            }
            record.provider_event_ids.push(event_id.clone());
            confirm_push_ref(record, PUSH_CONFIRMED_BY_PROVIDER_EVENT)
        }
        PushEvidence::RemoteRejection { detail } => {
            match record.state {
                PushRefState::Requested | PushRefState::Unknown => {
                    record.state = PushRefState::Rejected;
                    push_ref_diagnostic(
                        &mut record.diagnostics,
                        format!("remote rejected the push: {detail}"),
                    );
                    true
                }
                PushRefState::Rejected => false,
                PushRefState::Confirmed | PushRefState::Integrated => {
                    push_ref_diagnostic(
                    &mut record.diagnostics,
                    format!("late rejection evidence ignored for an already confirmed ref: {detail}"),
                );
                    false
                }
            }
        }
        PushEvidence::TransportFailure { detail } => match record.state {
            PushRefState::Requested => {
                record.state = PushRefState::Unknown;
                push_ref_diagnostic(
                    &mut record.diagnostics,
                    format!("push outcome unknown: {detail}"),
                );
                true
            }
            PushRefState::Unknown => {
                push_ref_diagnostic(
                    &mut record.diagnostics,
                    format!("push outcome unknown: {detail}"),
                );
                false
            }
            PushRefState::Rejected | PushRefState::Confirmed | PushRefState::Integrated => false,
        },
        PushEvidence::MergeObserved { integrated } => {
            if *integrated && record.state == PushRefState::Confirmed {
                record.state = PushRefState::Integrated;
                record.confirmed_by = Some(PUSH_CONFIRMED_BY_MERGE.to_string());
                true
            } else {
                false
            }
        }
    }
}

/// DTO schema version emitted by the field-history derivation (HDB-100).
pub const HISTORY_SCHEMA_VERSION: &str = "hodei-boards/field-history@1";
/// DTO schema version emitted by the operation-batch plan (HDB-100).
pub const OPERATION_BATCH_SCHEMA_VERSION: &str = "hodei-boards/operation-batch@1";
/// DTO schema version emitted by recoverable drafts (HDB-100).
pub const RECOVERABLE_DRAFT_SCHEMA_VERSION: &str = "hodei-boards/recoverable-draft@1";

/// History status: at least one change is visible to the caller.
pub const HISTORY_PRESENT: &str = "present";
/// History status: the slice holds no recorded change at all.
pub const HISTORY_ABSENT: &str = "absent";
/// History status: recorded changes exist but none falls inside
/// the caller's authorized scopes; nothing from them is shown.
pub const HISTORY_NOT_VISIBLE: &str = "not-visible";

/// Batch plan status: the chosen lot may publish as planned.
pub const BATCH_READY: &str = "ready";
/// Batch plan status: a chosen operation depends on an operation
/// outside the lot (and not already published); the caller is
/// warned before anything publishes.
pub const BATCH_BLOCKED_MISSING_DEPENDENCY: &str = "blocked-missing-dependency";
/// Batch plan status: the chosen lot's dependencies cycle.
pub const BATCH_BLOCKED_DEPENDENCY_CYCLE: &str = "blocked-dependency-cycle";

/// Draft restore status: the remote revision is still the draft
/// base and the draft applies cleanly.
pub const DRAFT_RESTORE_CLEAN: &str = "clean";
/// Draft restore status: the remote moved, the diff was
/// recomputed against the new revision and everything converged.
pub const DRAFT_RESTORE_REBASED: &str = "rebased";
/// Draft restore status: at least one field conflicts against the
/// new remote revision; nothing was picked for it.
pub const DRAFT_RESTORE_CONFLICTS: &str = "conflicts";

/// Typed failures of the field-history, batch and draft rules
/// (HDB-100). Failures are returned to the caller, never panicked
/// on user input; messages never echo out-of-scope content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    /// A field does not satisfy its contract.
    InvalidField(&'static str),
    /// A selected operation is neither pending nor already published.
    UnknownOperation(String),
    /// The same operation identity appears twice in one pending set.
    DuplicateOperation(String),
    /// The batch plan is not publishable (missing dependency or
    /// cycle); applying it must warn instead of publishing.
    NotPublishable,
}

impl HistoryError {
    /// Stable failure code for surfaces.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidField(_) => "INVALID_INPUT",
            Self::UnknownOperation(_) => "UNKNOWN_OPERATION",
            Self::DuplicateOperation(_) => "DUPLICATE_OPERATION",
            Self::NotPublishable => "BATCH_NOT_PUBLISHABLE",
        }
    }
}

impl std::fmt::Display for HistoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidField(field) => write!(f, "invalid history field: {field}"),
            Self::UnknownOperation(id) => write!(f, "unknown operation: {id}"),
            Self::DuplicateOperation(id) => {
                write!(f, "duplicate pending operation: {id}")
            }
            Self::NotPublishable => {
                f.write_str("batch plan is not publishable; a dependency is missing or cyclic")
            }
        }
    }
}

impl std::error::Error for HistoryError {}

fn clean_history_field(label: &'static str, value: &str) -> Result<(), HistoryError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(char::is_control)
        || trimmed != value
    {
        return Err(HistoryError::InvalidField(label));
    }
    Ok(())
}

/// One already-recorded operation change, as translated by the
/// adapter from the owning journal (HDB-22 registry plus the
/// SYN2/SYN3 operation records and their receipts): the
/// operation identity, its receipt when confirmation exists,
/// the revisions before and after, and the field value before
/// and after. For a criterion change the texts are the
/// criterion texts and `field` names the criterion field; the
/// criterion hash is derived here from the normalized text,
/// never supplied by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryOperationInput {
    /// Recorded operation identity (journal operation key).
    pub operation_id: String,
    /// Receipt identity, when the operation was confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    /// Journal sequence of the operation (attribution order).
    pub sequence: u64,
    /// Authorization scope the adapter resolved for this change
    /// (tenant/source/project composite as admitted by CLA).
    pub scope: String,
    /// Field changed (for example `acceptance_criteria`).
    pub field: String,
    /// Revision before the operation.
    pub revision_before: String,
    /// Revision after the operation (resulting revision).
    pub revision_after: String,
    /// Field text before the operation; `None` when added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_text: Option<String>,
    /// Field text after the operation; `None` when removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_text: Option<String>,
    /// Checked state before, for checklist fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_checked: Option<bool>,
    /// Checked state after, for checklist fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_checked: Option<bool>,
}

/// One criterion/field change attributed to its operation and
/// revisions, inside the caller's authorized scope (HDB-100).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldProvenanceEntry {
    /// Recorded operation identity that made the change.
    pub operation_id: String,
    /// Receipt identity, when the operation was confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    /// Journal sequence of the operation.
    pub sequence: u64,
    /// Authorized scope of the change.
    pub scope: String,
    /// Field changed.
    pub field: String,
    /// Revision before the operation.
    pub revision_before: String,
    /// Revision after the operation.
    pub revision_after: String,
    /// Criterion identity before (normalized-text hash), when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_criterion_hash: Option<String>,
    /// Criterion identity after (normalized-text hash), when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_criterion_hash: Option<String>,
    /// Field text before the operation; absent when added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_text: Option<String>,
    /// Field text after the operation; absent when removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_text: Option<String>,
    /// Checked state before, for checklist fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_checked: Option<bool>,
    /// Checked state after, for checklist fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_checked: Option<bool>,
}

/// Field history visible to one session (HDB-100): the
/// attributed changes inside the caller's authorized scopes,
/// plus an anonymous count of withheld operations. A withheld
/// operation contributes no identifier, text, hash or revision
/// here — only the count — so a session never learns what
/// changed outside its scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldHistory {
    /// DTO schema version.
    pub schema_version: String,
    /// `present`, `absent` or `not-visible`.
    pub status: String,
    /// Attributed changes, journal-sequence order.
    pub entries: Vec<FieldProvenanceEntry>,
    /// Anonymous count of operations withheld by scope.
    pub withheld_operations: usize,
    /// The caller's own authorized scopes (sorted, deduplicated).
    pub authorized_scopes: Vec<String>,
}

impl FieldHistory {
    /// Changes that produced or replaced the criterion with this
    /// normalized-text hash, in journal order. Answers "which
    /// operation and revision changed this criterion" inside the
    /// scope this history was built for.
    #[must_use]
    pub fn entries_for_criterion_hash(&self, hash: &str) -> Vec<&FieldProvenanceEntry> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.current_criterion_hash.as_deref() == Some(hash)
                    || entry.previous_criterion_hash.as_deref() == Some(hash)
            })
            .collect()
    }

    /// Changes made by one recorded operation, in journal order.
    #[must_use]
    pub fn entries_for_operation(&self, operation_id: &str) -> Vec<&FieldProvenanceEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.operation_id == operation_id)
            .collect()
    }
}

/// Builds the field history one session may see (HDB-100, AC1).
///
/// `operations` is the already-recorded slice the adapter
/// assembled; `authorized_scopes` is the calling session's
/// authorized scope set. Only operations whose scope is in that
/// set are attributed, each to its operation, receipt when
/// present, and before/after revisions. Out-of-scope operations
/// are counted anonymously and contribute nothing else. Exact
/// replays of one change collapse to a single entry; entries
/// are ordered by journal sequence, then operation identity.
pub fn build_field_history(
    operations: &[HistoryOperationInput],
    authorized_scopes: &[String],
) -> Result<FieldHistory, HistoryError> {
    let mut scopes: Vec<String> = Vec::new();
    for scope in authorized_scopes {
        clean_history_field("authorizedScopes", scope)?;
        if !scopes.contains(scope) {
            scopes.push(scope.clone());
        }
    }
    scopes.sort();
    let authorized: BTreeSet<&str> = scopes.iter().map(String::as_str).collect();
    for operation in operations {
        clean_history_field("operationId", &operation.operation_id)?;
        if let Some(receipt_id) = &operation.receipt_id {
            clean_history_field("receiptId", receipt_id)?;
        }
        clean_history_field("scope", &operation.scope)?;
        clean_history_field("field", &operation.field)?;
        clean_history_field("revisionBefore", &operation.revision_before)?;
        clean_history_field("revisionAfter", &operation.revision_after)?;
        if operation.previous_text.is_none() && operation.current_text.is_none() {
            return Err(HistoryError::InvalidField("text"));
        }
        for text in [&operation.previous_text, &operation.current_text]
            .into_iter()
            .flatten()
        {
            if text.trim().is_empty() {
                return Err(HistoryError::InvalidField("text"));
            }
        }
    }
    let mut entries: Vec<FieldProvenanceEntry> = Vec::new();
    let mut withheld_operations = 0usize;
    for operation in operations {
        if !authorized.contains(operation.scope.as_str()) {
            withheld_operations += 1;
            continue;
        }
        entries.push(FieldProvenanceEntry {
            operation_id: operation.operation_id.clone(),
            receipt_id: operation.receipt_id.clone(),
            sequence: operation.sequence,
            scope: operation.scope.clone(),
            field: operation.field.clone(),
            revision_before: operation.revision_before.clone(),
            revision_after: operation.revision_after.clone(),
            previous_criterion_hash: operation.previous_text.as_deref().map(criterion_identity),
            current_criterion_hash: operation.current_text.as_deref().map(criterion_identity),
            previous_text: operation.previous_text.clone(),
            current_text: operation.current_text.clone(),
            previous_checked: operation.previous_checked,
            current_checked: operation.current_checked,
        });
    }
    entries.sort_by(|left, right| {
        left.sequence
            .cmp(&right.sequence)
            .then_with(|| left.operation_id.cmp(&right.operation_id))
            .then_with(|| left.field.cmp(&right.field))
            .then_with(|| left.revision_after.cmp(&right.revision_after))
    });
    entries.dedup();
    let status = if !entries.is_empty() {
        HISTORY_PRESENT
    } else if operations.is_empty() {
        HISTORY_ABSENT
    } else {
        HISTORY_NOT_VISIBLE
    };
    Ok(FieldHistory {
        schema_version: HISTORY_SCHEMA_VERSION.to_string(),
        status: status.to_string(),
        entries,
        withheld_operations,
        authorized_scopes: scopes,
    })
}

/// One pending (not yet published) operation a batch may select
/// (HDB-100, AC2). Dependencies name other operation identities
/// that must already be published before this one may publish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingOperationInput {
    /// Pending operation identity.
    pub operation_id: String,
    /// Operation identities this one depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
}

/// One dependency a selected operation needs but the chosen lot
/// does not contain (and which is not already published).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingDependency {
    /// Selected operation that needs the dependency.
    pub operation_id: String,
    /// Missing dependency identity.
    pub depends_on: String,
}

/// Plan for publishing exactly one chosen lot (HDB-100, AC2).
///
/// `publish` lists only the selected pending operations — in
/// dependency order when `publishable`, otherwise in pending
/// order as the intended lot the caller must fix first.
/// `remaining` lists every other pending operation, untouched:
/// planning or applying this lot never carries, mutates or
/// partially publishes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationBatchPlan {
    /// DTO schema version.
    pub schema_version: String,
    /// `ready`, `blocked-missing-dependency` or
    /// `blocked-dependency-cycle`.
    pub status: String,
    /// Whether the lot may publish now. False warns before
    /// publishing: a dependency is missing or cyclic.
    pub publishable: bool,
    /// Selected operations only, never any other pending one.
    pub publish: Vec<PendingOperationInput>,
    /// Direct dependencies absent from the lot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_dependencies: Vec<MissingDependency>,
    /// Selected operations inside a dependency cycle, when any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cycle_operation_ids: Vec<String>,
    /// Every non-selected pending operation, intact and in order.
    pub remaining: Vec<PendingOperationInput>,
    /// Selected identities already published (idempotent no-ops).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub already_selected_published: Vec<String>,
    /// Already-published identities the caller declared.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub already_published: Vec<String>,
}

/// Plans publication of exactly the selected lot (HDB-100, AC2).
///
/// An unknown selected identity fails closed as a typed error.
/// A selected operation whose dependency is neither in the lot
/// nor already published yields a `blocked-missing-dependency`
/// plan naming it — the warning happens here, before any
/// publish effect. Dependencies inside the lot publish first
/// (stable order by pending sequence); a cycle blocks the plan.
pub fn plan_operation_batch(
    pending: &[PendingOperationInput],
    selected_ids: &[String],
    already_published_ids: &[String],
) -> Result<OperationBatchPlan, HistoryError> {
    let mut pending_ids: BTreeSet<&str> = BTreeSet::new();
    for operation in pending {
        clean_history_field("operationId", &operation.operation_id)?;
        for dependency in &operation.depends_on {
            clean_history_field("dependsOn", dependency)?;
        }
        if !pending_ids.insert(operation.operation_id.as_str()) {
            return Err(HistoryError::DuplicateOperation(
                operation.operation_id.clone(),
            ));
        }
    }
    let mut already_published: Vec<String> = Vec::new();
    for id in already_published_ids {
        clean_history_field("alreadyPublished", id)?;
        if !already_published.contains(id) {
            already_published.push(id.clone());
        }
    }
    already_published.sort();
    let published_set: BTreeSet<&str> = already_published.iter().map(String::as_str).collect();
    let mut selected: BTreeSet<&str> = BTreeSet::new();
    let mut already_selected_published: Vec<String> = Vec::new();
    for id in selected_ids {
        clean_history_field("selected", id)?;
        if published_set.contains(id.as_str()) && !pending_ids.contains(id.as_str()) {
            if !already_selected_published.contains(id) {
                already_selected_published.push(id.clone());
            }
            continue;
        }
        if !pending_ids.contains(id.as_str()) {
            return Err(HistoryError::UnknownOperation(id.clone()));
        }
        selected.insert(id.as_str());
    }
    already_selected_published.sort();
    let publish_intended: Vec<PendingOperationInput> = pending
        .iter()
        .filter(|operation| selected.contains(operation.operation_id.as_str()))
        .cloned()
        .collect();
    let remaining: Vec<PendingOperationInput> = pending
        .iter()
        .filter(|operation| !selected.contains(operation.operation_id.as_str()))
        .cloned()
        .collect();
    let mut missing_dependencies: Vec<MissingDependency> = Vec::new();
    for operation in &publish_intended {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for dependency in &operation.depends_on {
            if !seen.insert(dependency.as_str()) {
                continue;
            }
            if !selected.contains(dependency.as_str())
                && !published_set.contains(dependency.as_str())
            {
                missing_dependencies.push(MissingDependency {
                    operation_id: operation.operation_id.clone(),
                    depends_on: dependency.clone(),
                });
            }
        }
    }
    let (status, publishable, publish, cycle_operation_ids) = if !missing_dependencies.is_empty() {
        (
            BATCH_BLOCKED_MISSING_DEPENDENCY,
            false,
            publish_intended.clone(),
            Vec::new(),
        )
    } else {
        // Stable topological order: repeatedly take, in
        // pending order, operations whose in-lot deps are
        // already placed (out-of-lot deps are published).
        let mut placed: BTreeSet<String> =
            published_set.iter().map(|id| (*id).to_string()).collect();
        let mut ordered: Vec<PendingOperationInput> = Vec::new();
        let mut leftover: Vec<PendingOperationInput> = publish_intended.clone();
        while !leftover.is_empty() {
            let Some(position) = leftover.iter().position(|operation| {
                operation.depends_on.iter().all(|dependency| {
                    !selected.contains(dependency.as_str()) || placed.contains(dependency.as_str())
                })
            }) else {
                break;
            };
            let operation = leftover.remove(position);
            placed.insert(operation.operation_id.clone());
            ordered.push(operation);
        }
        let cycle_ids: Vec<String> = publish_intended
            .iter()
            .filter(|operation| {
                ordered
                    .iter()
                    .all(|placed_op| placed_op.operation_id != operation.operation_id)
            })
            .map(|operation| operation.operation_id.clone())
            .collect();
        if cycle_ids.is_empty() {
            (BATCH_READY, true, ordered, Vec::new())
        } else {
            (
                BATCH_BLOCKED_DEPENDENCY_CYCLE,
                false,
                publish_intended.clone(),
                cycle_ids,
            )
        }
    };
    Ok(OperationBatchPlan {
        schema_version: OPERATION_BATCH_SCHEMA_VERSION.to_string(),
        status: status.to_string(),
        publishable,
        publish,
        missing_dependencies,
        cycle_operation_ids,
        remaining,
        already_selected_published,
        already_published,
    })
}

/// Applies a publishable batch plan to the pending set
/// (HDB-100, AC2): returns `(published, remaining)` where
/// `remaining` is exactly the pending operations outside the
/// lot, cloned intact and in pending order. A non-publishable
/// plan or a plan that does not partition `pending` fails as a
/// typed error; nothing publishes partially.
pub fn apply_operation_batch_plan(
    pending: &[PendingOperationInput],
    plan: &OperationBatchPlan,
) -> Result<(Vec<PendingOperationInput>, Vec<PendingOperationInput>), HistoryError> {
    if !plan.publishable {
        return Err(HistoryError::NotPublishable);
    }
    let pending_by_id: BTreeMap<&str, &PendingOperationInput> = pending
        .iter()
        .map(|operation| (operation.operation_id.as_str(), operation))
        .collect();
    if pending_by_id.len() != pending.len() {
        return Err(HistoryError::InvalidField("pending"));
    }
    let mut covered: BTreeSet<&str> = BTreeSet::new();
    let mut published: Vec<PendingOperationInput> = Vec::new();
    for operation in &plan.publish {
        let Some(original) = pending_by_id.get(operation.operation_id.as_str()) else {
            return Err(HistoryError::InvalidField("plan"));
        };
        if *original != operation || !covered.insert(operation.operation_id.as_str()) {
            return Err(HistoryError::InvalidField("plan"));
        }
        published.push((*original).clone());
    }
    let mut remaining: Vec<PendingOperationInput> = Vec::new();
    for operation in pending {
        if covered.contains(operation.operation_id.as_str()) {
            continue;
        }
        if !plan.remaining.iter().any(|entry| entry == operation) {
            return Err(HistoryError::InvalidField("plan"));
        }
        remaining.push(operation.clone());
    }
    if plan.remaining.len() != remaining.len() {
        return Err(HistoryError::InvalidField("plan"));
    }
    Ok((published, remaining))
}

/// Digest binding a draft to its identity, scope, base revision,
/// save instant and both snapshots (base and edited).
#[must_use]
pub fn recoverable_draft_digest(
    draft_id: &str,
    scope: &str,
    base_revision: &str,
    saved_at_unix: i64,
    base: &MergeTask,
    edited: &MergeTask,
) -> String {
    let material = format!(
        "{RECOVERABLE_DRAFT_SCHEMA_VERSION}\u{0}{draft_id}\u{0}{scope}\u{0}{base_revision}\u{0}{saved_at_unix}\u{0}{}\u{0}{}",
        serde_json::to_string(base).unwrap_or_default(),
        serde_json::to_string(edited).unwrap_or_default()
    );
    sha256_hex(material.as_bytes())
}

/// A saved, recoverable draft (HDB-100, AC3): the base snapshot
/// and revision it started from, the edited snapshot, and a
/// digest binding all of it. The adapter persists this value;
/// this module owns no draft store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverableDraft {
    /// DTO schema version.
    pub schema_version: String,
    /// Draft identity.
    pub draft_id: String,
    /// Scope the draft belongs to.
    pub scope: String,
    /// Revision the base snapshot was taken at.
    pub base_revision: String,
    /// Base snapshot as saved.
    pub base: MergeTask,
    /// Edited snapshot as saved.
    pub edited: MergeTask,
    /// Save instant, Unix seconds.
    pub saved_at_unix: i64,
    /// Digest over identity, scope, revisions and snapshots.
    pub digest: String,
}

/// Saves a draft value with its binding digest (HDB-100, AC3).
pub fn save_recoverable_draft(
    draft_id: &str,
    scope: &str,
    base_revision: &str,
    base: MergeTask,
    edited: MergeTask,
    saved_at_unix: i64,
) -> Result<RecoverableDraft, HistoryError> {
    clean_history_field("draftId", draft_id)?;
    clean_history_field("scope", scope)?;
    clean_history_field("baseRevision", base_revision)?;
    let digest = recoverable_draft_digest(
        draft_id,
        scope,
        base_revision,
        saved_at_unix,
        &base,
        &edited,
    );
    Ok(RecoverableDraft {
        schema_version: RECOVERABLE_DRAFT_SCHEMA_VERSION.to_string(),
        draft_id: draft_id.to_string(),
        scope: scope.to_string(),
        base_revision: base_revision.to_string(),
        base,
        edited,
        saved_at_unix,
        digest,
    })
}

/// Outcome of restoring a draft against a (possibly moved)
/// remote revision (HDB-100, AC3). The diff is always recomputed
/// against the new remote; conflicts are shown verbatim and
/// nothing is picked for them. `overwrites_remote` and
/// `overwrites_draft` are always false: restoring writes
/// neither side, and `retained_edited` echoes the draft's edit
/// unchanged for the caller to keep or resolve explicitly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftRestore {
    /// DTO schema version.
    pub schema_version: String,
    /// Draft identity restored.
    pub draft_id: String,
    /// Revision the draft was based on.
    pub base_revision: String,
    /// Remote revision the diff was recomputed against.
    pub remote_revision: String,
    /// `clean`, `rebased` or `conflicts`.
    pub status: String,
    /// Converged candidate, absent while any field conflicts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored: Option<MergeTask>,
    /// Conflicts against the new remote, with all three values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<FieldConflict>,
    /// Field-by-field diff recomputed against the new remote.
    pub diffs: Vec<FieldDiff>,
    /// The draft's edited snapshot, retained unchanged.
    pub retained_edited: MergeTask,
    /// Digest of the saved draft that was restored.
    pub draft_digest: String,
    /// Always false: restoring never overwrites the remote.
    pub overwrites_remote: bool,
    /// Always false: restoring never overwrites the draft.
    pub overwrites_draft: bool,
}

/// Restores a saved draft after a remote change (HDB-100, AC3).
///
/// The draft digest is revalidated first (a tampered draft is a
/// typed error, never a silent restore). The three-way diff and
/// merge then run over base / draft edit / current remote
/// through the shared merge rules, so a criterion the remote
/// edited while the draft checked or edited it surfaces as a
/// `CriterionModified` conflict instead of an overwrite.
pub fn restore_recoverable_draft(
    draft: &RecoverableDraft,
    remote: &MergeTask,
    remote_revision: &str,
) -> Result<DraftRestore, HistoryError> {
    clean_history_field("remoteRevision", remote_revision)?;
    let expected = recoverable_draft_digest(
        &draft.draft_id,
        &draft.scope,
        &draft.base_revision,
        draft.saved_at_unix,
        &draft.base,
        &draft.edited,
    );
    if expected != draft.digest {
        return Err(HistoryError::InvalidField("digest"));
    }
    let diffs = diff_fields(Some(&draft.base), &draft.edited, Some(remote));
    let (status, restored, conflicts) =
        match merge_tasks(Some(&draft.base), &draft.edited, Some(remote)) {
            MergeOutcome::Converged(task) => {
                let status = if remote_revision == draft.base_revision {
                    DRAFT_RESTORE_CLEAN
                } else {
                    DRAFT_RESTORE_REBASED
                };
                (status, task.map(|boxed| *boxed), Vec::new())
            }
            MergeOutcome::Conflicted(conflicts) => (DRAFT_RESTORE_CONFLICTS, None, conflicts),
        };
    Ok(DraftRestore {
        schema_version: RECOVERABLE_DRAFT_SCHEMA_VERSION.to_string(),
        draft_id: draft.draft_id.clone(),
        base_revision: draft.base_revision.clone(),
        remote_revision: remote_revision.to_string(),
        status: status.to_string(),
        restored,
        conflicts,
        diffs,
        retained_edited: draft.edited.clone(),
        draft_digest: draft.digest.clone(),
        overwrites_remote: false,
        overwrites_draft: false,
    })
}
