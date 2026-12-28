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

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::claims::ClaimRecord;
use crate::context::{ContextCapsule, ContextDelta, ContextResync};
use crate::evidence::{
    criterion_identity, sha256_hex, EvidenceReport, ExecutionResult, RecordKind,
    SupportDerivedState,
};
use crate::execution::{
    derive_delivery_state, DeliveryState, ExecutionReceipt, ExecutionRequest, ExecutionRoute,
    ReceiptKind,
};
use crate::experience::{eq_ci, DeepLink};
use crate::extension::TaskIdentity;
use crate::merge::{
    diff_fields, merge_tasks, FieldConflict, FieldDiff, MergeChecklistItem, MergeOutcome, MergeTask,
};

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

/// Intervention kinds by material cause.
pub const INTERVENTION_CONFLICT: &str = "conflict";
/// Intervention kind: current criterion evidence is pending.
pub const INTERVENTION_EVIDENCE_PENDING: &str = "evidence-pending";
/// Intervention kind: evidence no longer applies to current text.
pub const INTERVENTION_EVIDENCE_STALE: &str = "evidence-stale";
/// Intervention kind: an execution result is indeterminate.
pub const INTERVENTION_UNKNOWN_RESULT: &str = "unknown-result";
/// Intervention kind: an open task question awaits an answer.
pub const INTERVENTION_QUESTION_OPEN: &str = "question-open";

/// Control state: the operation is offered by adapter+permission.
pub const CONTROL_AVAILABLE: &str = "available";
/// Control state: not offered (adapter or permission), with reason.
pub const CONTROL_UNAVAILABLE: &str = "unavailable";
/// Control state: offered in general, blocked until reconciliation.
pub const CONTROL_BLOCKED_UNKNOWN: &str = "blocked-unknown-result";

/// One criterion of the native task as observed now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierCriterionInput {
    /// Presentation number in the current text (lookup only).
    pub index: u32,
    /// Observed criterion text, verbatim.
    pub text: String,
    /// Checkbox state as written.
    pub checked: bool,
}

/// Native task input: the task exactly as written, plus the
/// revision of its canonical bytes and its portable identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DossierTaskInput {
    /// Portable task identity resolved by the adapter.
    pub identity: TaskIdentity,
    /// Project identifier inside the source, when bound.
    pub project_id: Option<String>,
    /// Task title as written.
    pub title: String,
    /// Task status as written (never rewritten here).
    pub status: String,
    /// SHA-256 hex of the canonical task file bytes, when read.
    pub file_revision: Option<String>,
    /// Configured terminal status (last), when any.
    pub terminal_status: Option<String>,
    /// Criteria of the current text, in presentation order.
    pub criteria: Vec<DossierCriterionInput>,
    /// Creation date label as stored.
    pub created_date: String,
    /// Update date label as stored, when any.
    pub updated_date: Option<String>,
    /// Dependency references as written.
    pub dependencies: Vec<String>,
}

/// One stored receipt with its verdict against the current binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DossierReceiptInput {
    /// The receipt as stored by the INT-01 service.
    pub receipt: ExecutionReceipt,
    /// `current`, `historical` or `unverifiable`.
    pub verdict: String,
}

/// Observed execution input: one stored request plus the delivery
/// projection the INT-01 service derived over its receipts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DossierExecutionInput {
    /// The request as issued (solicitud registrada).
    pub request: ExecutionRequest,
    /// Stored receipts with verdicts, in sequence order.
    pub receipts: Vec<DossierReceiptInput>,
    /// Delivery attempts journaled by the service.
    pub delivery_attempts: u32,
    /// Whether a delivery happened but no receipt is observed yet.
    pub unknown_result: bool,
}

/// One task question projected for the dossier (answer state only;
/// bodies stay in the native task and capsule).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DossierQuestionInput {
    /// Question number inside the task.
    pub index: u32,
    /// Stored creation date label.
    pub created_date: String,
    /// Whether an answer is recorded.
    pub answered: bool,
    /// Linked project decision, when promoted and validated.
    pub decision_id: Option<String>,
}

/// One project decision linked to this task (by a promoted
/// question or an explicit question link), projected minimally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DossierDecisionInput {
    /// Decision identifier.
    pub id: String,
    /// Decision title.
    pub title: String,
    /// Decision status as written.
    pub status: String,
    /// Decision date label as stored.
    pub date: String,
    /// Originating question number, when the decision declares one.
    pub source_index: Option<u32>,
}

/// Resolution of one external finding reference: it names an
/// evidence record of this same dossier (`internal`, navigable
/// through the evidence plane and semantic references) or it
/// points outside Boards (`external`, shown as a reference only;
/// its producer content is never fetched).
pub const FINDING_RESOLUTION_INTERNAL: &str = "internal";
/// External finding resolution: outside the Boards store.
pub const FINDING_RESOLUTION_EXTERNAL: &str = "external";

/// One external finding reference as read by the adapter
/// (HDB-48 / A06): the producer, its own finding identity, the
/// anchor and its declared status (`vigencia`), verbatim.
/// Bodies, messages and severities of the producer are never
/// part of this input; the adapter drops them at parse time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalFindingInput {
    /// Producer identifier as declared by the source document
    /// (for example `cognicode-guard`, `agentchanges` or an
    /// independent review producer).
    pub producer: String,
    /// Producer finding identity: fingerprint, note id or the
    /// reference document identifier, verbatim.
    pub finding_id: String,
    /// Anchor file path as declared by the producer, when any.
    pub anchor_file: Option<String>,
    /// Anchor line as declared by the producer, when any.
    pub anchor_line: Option<u32>,
    /// Anchor symbol as declared by the producer, when any.
    pub anchor_symbol: Option<String>,
    /// Anchor content hash as declared by the producer, when any.
    pub anchor_hash: Option<String>,
    /// Producer declared status (`vigencia`), verbatim; Boards
    /// never re-derives it and never acts on it.
    pub status: String,
    /// Observation instant declared by the producer, Unix
    /// seconds, when the source document carries one.
    pub observed_at_unix: Option<i64>,
    /// Boards evidence record this finding points at, when the
    /// caller binds it inside the store; the only path that
    /// resolves internally (AC3).
    pub evidence_record_id: Option<String>,
}

/// Caller authorization over one operational-cost source
/// (HDB-51 / A10, AC3). The adapter declares it from the same
/// visibility gate that assembled the slice: a source the caller
/// may not see is `NotVisible`, and the builder then projects
/// neither its counts nor its instants nor its identifiers —
/// only the declaration that it was withheld. Store readability
/// stays in the per-plane `*_known` flags: readable but
/// unauthorized is `NotVisible`; authorized but unreadable is
/// the corresponding `known == false` (declared `unknown`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostSourceAccess {
    /// The caller is authorized for this source in this view.
    Visible,
    /// The caller is not authorized for this source here; its
    /// content must not reach the cost projection at all.
    NotVisible,
}

/// Per-source cost authorization declared by the adapter
/// (HDB-51). Defaults to fully visible, the local profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostAccessInput {
    /// INT-01 execution journal (requests and receipts).
    pub executions: CostSourceAccess,
    /// AG-03 evidence store.
    pub evidence: CostSourceAccess,
    /// AG-01 claim record (work experience).
    pub claim: CostSourceAccess,
}

impl Default for CostAccessInput {
    fn default() -> Self {
        Self {
            executions: CostSourceAccess::Visible,
            evidence: CostSourceAccess::Visible,
            claim: CostSourceAccess::Visible,
        }
    }
}

/// Everything the pure builder composes. The adapter assembles
/// each field from its owning service over an already-authorized
/// slice; nothing here is read from a dossier store (there is
/// none). `None`/`false` dimensions declare themselves unknown
/// in coverage instead of reading as absent.
#[derive(Debug, Clone)]
pub struct DossierInput {
    /// Native task as written.
    pub task: DossierTaskInput,
    /// Shared AG-02 capsule verbatim, when built for this request.
    pub capsule: Option<ContextCapsule>,
    /// Shared AG-03 evidence report for the task.
    pub evidence: EvidenceReport,
    /// Whether the evidence report was actually read.
    pub evidence_known: bool,
    /// Observed executions bound to this task identity.
    pub executions: Vec<DossierExecutionInput>,
    /// Whether the execution journal was readable.
    pub executions_known: bool,
    /// Explicitly requested execution ids that were not found.
    pub missing_request_count: usize,
    /// Current claim record as a coordination reference only.
    pub claim: Option<ClaimRecord>,
    /// Whether the claim store was actually read.
    pub claim_known: bool,
    /// Task questions (answer state and decision links).
    pub questions: Vec<DossierQuestionInput>,
    /// Project decisions linked to this task's questions.
    pub decisions: Vec<DossierDecisionInput>,
    /// Whether the project decision store was actually read.
    pub decisions_known: bool,
    /// External finding references already read from producer
    /// documents by the adapter (HDB-48); never a Boards store.
    pub external_findings: Vec<ExternalFindingInput>,
    /// Whether a findings document was actually read for this
    /// dossier; `false` declares the dimension unknown.
    pub external_findings_known: bool,
    /// Caller authorization over each operational-cost source
    /// (HDB-51); a `NotVisible` source contributes nothing to
    /// the cost projection, whatever slice was assembled.
    pub cost_access: CostAccessInput,
    /// Whether the caller may emit executions in this profile.
    pub may_request: bool,
    /// Whether the composed adapter offers delivery operations.
    pub adapter_offers_delivery: bool,
    /// Observation instant, Unix seconds.
    pub now_unix: i64,
}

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

/// Candidate behind one criterion: the latest still-current
/// execution result and/or the latest support record, kept
/// distinct because a receipt alone never accredits (AC2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierCandidate {
    /// `execution-result` or `evidence-support`.
    pub origin: String,
    /// Request identity behind an execution candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Receipt identity behind an execution candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    /// Runtime run identity behind the candidate, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Evidence record identity behind a support candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_id: Option<String>,
    /// Derived support state, support candidates only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_state: Option<String>,
    /// Task revision the candidate binds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
}

/// One explained gap of a criterion (AC2): why the pertinent
/// evidence does not fulfill now, with its concrete next check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierGap {
    /// Stable cause code (derived state, `missing`, ...).
    pub code: String,
    /// Record or criterion reference justifying the gap.
    pub reference_id: String,
    /// Plain explanation derived from the shared evidence state.
    pub explanation: String,
    /// Concrete next check, when determinable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
}

/// One review decision bound to a criterion identity:
/// an evaluation verdict or an acceptance presentation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierReviewDecision {
    /// Evidence record identity.
    pub record_id: String,
    /// `evaluation` or `acceptance`.
    pub kind: String,
    /// Producer string as recorded.
    pub producer: String,
    /// Evaluation verdict, evaluations only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// Acceptance confirmation presentation, acceptances only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
    /// Acceptor subject, acceptances only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptor_subject: Option<String>,
    /// Record ids this decision references.
    pub references: Vec<String>,
    /// Task revision recorded with the decision, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
    /// Recording instant, Unix seconds.
    pub recorded_at: i64,
}

/// Per-criterion dossier over one stable identity (AC2).
/// Historical identities keep their full group and gaps; they
/// never fulfill the current text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierCriterion {
    /// Stable criterion identity (SHA-256 of normalized text).
    pub criterion_hash: String,
    /// Criterion text observed (current or newest snapshot).
    pub criterion_text: String,
    /// Current presentation number; absent for historical groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_index: Option<u32>,
    /// Whether this identity left the current text.
    pub historical: bool,
    /// Latest execution candidate, when one still associates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_candidate: Option<DossierCandidate>,
    /// Latest support candidate, when any support exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_candidate: Option<DossierCandidate>,
    /// Support record ids bound to this identity, in order.
    pub support_record_ids: Vec<String>,
    /// True only when a verified pass support applies now
    /// (the shared AG-03 derivation, never re-decided here).
    pub fulfilled_by_verified_support: bool,
    /// Why evidence is missing, stale or not verifying.
    pub gaps: Vec<DossierGap>,
    /// Evaluations and acceptances of this revision/identity.
    pub review_decisions: Vec<DossierReviewDecision>,
}

/// One material chronology entry: a projection over the owning
/// sources (task revision, evidence records, request, receipts,
/// questions, decisions), never a new store of state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierChronologyEntry {
    /// Observation instant, Unix seconds, when the source knows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_unix: Option<i64>,
    /// Date label as stored, when the source carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_label: Option<String>,
    /// Entry kind (`task-revision`, `evidence-record`,
    /// `execution-request`, `execution-receipt`,
    /// `task-question`, `project-decision`,
    /// `external-finding`).
    pub kind: String,
    /// Owning source service identifier.
    pub source: String,
    /// Revision the entry binds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Referenced record identity.
    pub reference_id: String,
    /// Plain factual label (kind + reference; no narrative).
    pub summary: String,
}

/// One intervention-tray entry (AC3): a material cause with its
/// next action, linked to the existing resolution flow. Identity
/// digests cause + reference + observed revision, so the same
/// cause over the same revision never duplicates an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierIntervention {
    /// Stable deduplication identity.
    pub id: String,
    /// `conflict`, `evidence-pending`, `evidence-stale`,
    /// `unknown-result` or `question-open`.
    pub kind: String,
    /// Stable cause code justifying the entry.
    pub cause_code: String,
    /// Plain cause statement derived from the observed state.
    pub cause: String,
    /// Concrete next action inside the linked existing flow.
    pub next_action: String,
    /// Existing resolution flow that owns the action.
    pub resolution_flow: String,
    /// Criterion identity concerned, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion_hash: Option<String>,
    /// Execution request concerned, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Evidence record concerned, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_id: Option<String>,
    /// Observed revision the cause was derived over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Owning source service identifier.
    pub source: String,
}

/// One adapter control declaration (AC4). Unavailable controls
/// carry the honest reason; the dossier itself executes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierControl {
    /// `orient`, `request-execution`, `deliver`, `reconcile`,
    /// `retry`, `pause`, `cancel` or `adopt`.
    pub id: String,
    /// Whether adapter and permission offer the operation now.
    pub available: bool,
    /// `available`, `unavailable` or `blocked-unknown-result`.
    pub state: String,
    /// Plain reason, stated in every case.
    pub reason: String,
    /// Concrete next action when not directly available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
}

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

/// Deduplication identity of one intervention: digest of kind,
/// cause code, reference, criterion and observed revision.
/// Rebuilding over unchanged sources reproduces the same id;
/// a material change (new revision, new record, new cause)
/// mints a different one (AC3).
#[must_use]
pub fn dossier_intervention_id(
    kind: &str,
    cause_code: &str,
    reference: &str,
    criterion_hash: Option<&str>,
    revision: Option<&str>,
) -> String {
    let seed = format!(
        "{kind}\n{cause_code}\n{reference}\n{}\n{}",
        criterion_hash.unwrap_or(""),
        revision.unwrap_or("")
    );
    format!(
        "int-{}",
        &crate::evidence::sha256_hex(seed.as_bytes())[..24]
    )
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

/// Evidence record ids present in one report (supports, claims,
/// evaluations and acceptances of every group). Only these ids
/// can resolve an external finding internally (AC3).
fn evidence_record_ids(report: &EvidenceReport) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    for group in report.criteria.iter().chain(report.historical.iter()) {
        for support in &group.supports {
            ids.insert(support.record.id.clone());
        }
        for record in group.claims.iter().chain(group.evaluations.iter()) {
            ids.insert(record.id.clone());
        }
        for acceptance in &group.acceptances {
            ids.insert(acceptance.record.id.clone());
        }
    }
    ids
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

fn gap_for_state(
    criterion: &crate::evidence::CriterionGroup,
    reference_id: &str,
    state: SupportDerivedState,
) -> DossierGap {
    let (code, explanation, next_check) = match state {
        SupportDerivedState::Verified => (
            "verified",
            "verified pass support applies to this criterion identity now",
            None,
        ),
        SupportDerivedState::Stale => (
            "stale",
            "the criterion identity is absent from the current text; this evidence is history for its own hash and accredits nothing current",
            Some(format!(
                "record new evidence against the current criterion text (identity {}); the historical record stays attached to its own hash",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::StaleRevision => (
            "stale-revision",
            "the support was verified, but its recorded task or code revision differs from the current revision demanded for this view; it accredits nothing current under that demand",
            Some(format!(
                "re-run support {reference_id} against the current revisions and record new observed support for criterion identity {}",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::NeedsRevalidation => (
            "needs-revalidation",
            "the support was verified, but a captured amend/rebase rewrite superseded the exact code revision it ran against; it accredits nothing current until revalidated, and the record stays verbatim as history",
            Some(format!(
                "re-run support {reference_id} against the rewritten code revision and record new observed support for criterion identity {}",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::Declared => (
            "declared",
            "support is asserted but was not executed and checked here; a declaration alone never fulfills",
            Some(format!(
                "execute and record observed support for criterion identity {} before claiming fulfillment",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::Available => (
            "available",
            "support is asserted pass with resolving artifacts, but its execution was not verified here (for example imported); it never fulfills from the import alone",
            Some(format!(
                "re-execute or re-evaluate support {} locally so its execution is verified here",
                reference_id
            )),
        ),
        SupportDerivedState::NotAvailable => (
            "not-available",
            "a referenced artifact does not resolve now; availability is never presumed from a locator",
            Some(format!(
                "restore the missing artifact of support {reference_id} or record replacement support"
            )),
        ),
        SupportDerivedState::NotRun => (
            "not-run",
            "nothing was executed for this support",
            Some(format!(
                "run the pertinent check for criterion identity {} and record its observed result",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::Blocked => (
            "blocked",
            "execution of this support was blocked; it produced no pass",
            Some(format!(
                "unblock and re-run support {reference_id}, then record the observed result"
            )),
        ),
        SupportDerivedState::Failed => (
            "failed",
            "the support really ran and failed; it refutes rather than fulfills",
            Some(format!(
                "fix the cause of the failing support {reference_id} and record new observed support"
            )),
        ),
    };
    DossierGap {
        code: code.to_string(),
        reference_id: reference_id.to_string(),
        explanation: explanation.to_string(),
        next_check,
    }
}

/// ISO-8601 UTC label for a Unix instant (civil-from-days), used
/// only as a deterministic chronology sort key alongside stored
/// date labels.
fn iso_label(unix_seconds: i64) -> String {
    let days = unix_seconds.div_euclid(86_400);
    let seconds_of_day = unix_seconds.rem_euclid(86_400);
    let (hour, minute, second) = (
        seconds_of_day / 3_600,
        (seconds_of_day % 3_600) / 60,
        seconds_of_day % 60,
    );
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn criterion_dossiers(
    evidence_known: bool,
    groups: &[crate::evidence::CriterionGroup],
    historical: bool,
    executions: &[DossierObservedExecution],
) -> Vec<DossierCriterion> {
    let mut out = Vec::with_capacity(groups.len());
    for group in groups {
        let execution_candidate = executions
            .iter()
            .filter(|execution| execution.criterion_hash == group.criterion_hash)
            .filter_map(|execution| {
                let receipt_id = execution.current_result_receipt_id.as_ref()?;
                let receipt = execution
                    .receipts
                    .iter()
                    .find(|receipt| &receipt.receipt_id == receipt_id)?;
                Some((execution, receipt))
            })
            .max_by(|left, right| {
                left.1
                    .issued_at_unix
                    .cmp(&right.1.issued_at_unix)
                    .then_with(|| left.0.request_id.cmp(&right.0.request_id))
            })
            .map(|(execution, receipt)| DossierCandidate {
                origin: "execution-result".to_string(),
                request_id: Some(execution.request_id.clone()),
                receipt_id: Some(receipt.receipt_id.clone()),
                run_id: receipt.run_id.clone(),
                record_id: None,
                derived_state: None,
                task_revision: Some(receipt.task_revision.clone()),
            });
        let support_candidate = group.supports.last().map(|support| DossierCandidate {
            origin: "evidence-support".to_string(),
            request_id: None,
            receipt_id: None,
            run_id: None,
            record_id: Some(support.record.id.clone()),
            derived_state: Some(support.derived_state.as_str().to_string()),
            task_revision: support.record.task_revision.clone(),
        });
        let mut gaps = Vec::new();
        if !evidence_known {
            gaps.push(DossierGap {
                code: "evidence-store-unavailable".to_string(),
                reference_id: group.criterion_hash.clone(),
                explanation:
                    "the evidence store could not be read for this dossier; missing evidence is not asserted from absence"
                        .to_string(),
                next_check: Some(
                    "restore the evidence store read and re-open the dossier".to_string(),
                ),
            });
        } else if !group.fulfilled_by_verified_support {
            if group.supports.is_empty() {
                let next_check = if historical {
                    None
                } else {
                    Some(format!(
                        "record support evidence for criterion identity {} through the existing evidence flow",
                        group.criterion_hash
                    ))
                };
                gaps.push(DossierGap {
                    code: "missing".to_string(),
                    reference_id: group.criterion_hash.clone(),
                    explanation: "no support evidence is recorded for this criterion identity"
                        .to_string(),
                    next_check,
                });
            }
            for support in &group.supports {
                if support.derived_state != SupportDerivedState::Verified {
                    gaps.push(gap_for_state(
                        group,
                        &support.record.id,
                        support.derived_state,
                    ));
                }
            }
        }
        let mut review_decisions: Vec<DossierReviewDecision> = Vec::new();
        for evaluation in &group.evaluations {
            review_decisions.push(DossierReviewDecision {
                record_id: evaluation.id.clone(),
                kind: RecordKind::Evaluation.as_str().to_string(),
                producer: evaluation.producer.clone(),
                verdict: evaluation
                    .verdict
                    .map(|verdict| verdict.as_str().to_string()),
                confirmation: None,
                acceptor_subject: None,
                references: evaluation.references.clone(),
                task_revision: evaluation.task_revision.clone(),
                recorded_at: evaluation.recorded_at,
            });
        }
        for acceptance in &group.acceptances {
            review_decisions.push(DossierReviewDecision {
                record_id: acceptance.record.id.clone(),
                kind: RecordKind::Acceptance.as_str().to_string(),
                producer: acceptance.record.producer.clone(),
                verdict: None,
                confirmation: Some(acceptance.confirmation.as_str().to_string()),
                acceptor_subject: acceptance
                    .record
                    .acceptor
                    .as_ref()
                    .map(|acceptor| acceptor.subject.clone()),
                references: acceptance.record.references.clone(),
                task_revision: acceptance.record.task_revision.clone(),
                recorded_at: acceptance.record.recorded_at,
            });
        }
        review_decisions.sort_by(|left, right| {
            left.recorded_at
                .cmp(&right.recorded_at)
                .then_with(|| left.record_id.cmp(&right.record_id))
        });
        out.push(DossierCriterion {
            criterion_hash: group.criterion_hash.clone(),
            criterion_text: group.criterion_text.clone(),
            current_index: group.current_index,
            historical,
            execution_candidate,
            support_candidate,
            support_record_ids: group
                .supports
                .iter()
                .map(|support| support.record.id.clone())
                .collect(),
            fulfilled_by_verified_support: group.fulfilled_by_verified_support,
            gaps,
            review_decisions,
        });
    }
    out
}

fn build_chronology(
    input: &DossierInput,
    executions: &[DossierObservedExecution],
    external_findings: &[DossierExternalFinding],
) -> Vec<DossierChronologyEntry> {
    let mut entries = Vec::new();
    entries.push(DossierChronologyEntry {
        at_unix: None,
        at_label: Some(
            input
                .task
                .updated_date
                .clone()
                .unwrap_or_else(|| input.task.created_date.clone()),
        ),
        kind: "task-revision".to_string(),
        source: "native-task".to_string(),
        revision: input.task.file_revision.clone(),
        reference_id: input.task.identity.task_id.clone(),
        summary: format!("task-revision {}", input.task.identity.task_id),
    });
    let mut push_record = |record: &crate::evidence::EvidenceRecord| {
        entries.push(DossierChronologyEntry {
            at_unix: Some(record.recorded_at),
            at_label: None,
            kind: "evidence-record".to_string(),
            source: "evidence-store".to_string(),
            revision: record.task_revision.clone(),
            reference_id: record.id.clone(),
            summary: format!("evidence-record {} ({})", record.id, record.kind.as_str()),
        });
    };
    for group in input
        .evidence
        .criteria
        .iter()
        .chain(input.evidence.historical.iter())
    {
        for support in &group.supports {
            push_record(&support.record);
        }
        for record in group.claims.iter().chain(group.evaluations.iter()) {
            push_record(record);
        }
        for acceptance in &group.acceptances {
            push_record(&acceptance.record);
        }
    }
    for execution in executions {
        entries.push(DossierChronologyEntry {
            at_unix: Some(execution.issued_at_unix),
            at_label: None,
            kind: "execution-request".to_string(),
            source: "execution-outbox".to_string(),
            revision: Some(execution.task_revision.clone()),
            reference_id: execution.request_id.clone(),
            summary: format!(
                "execution-request {} ({})",
                execution.request_id, execution.phase
            ),
        });
        for receipt in &execution.receipts {
            entries.push(DossierChronologyEntry {
                at_unix: Some(receipt.issued_at_unix),
                at_label: None,
                kind: "execution-receipt".to_string(),
                source: "execution-receipts".to_string(),
                revision: Some(receipt.task_revision.clone()),
                reference_id: receipt.receipt_id.clone(),
                summary: format!(
                    "execution-receipt {} ({}/{})",
                    receipt.receipt_id, receipt.kind, receipt.verdict
                ),
            });
        }
    }
    for question in &input.questions {
        let reference_id = format!("{}#q{}", input.task.identity.task_id, question.index);
        entries.push(DossierChronologyEntry {
            at_unix: None,
            at_label: Some(question.created_date.clone()),
            kind: "task-question".to_string(),
            source: "native-task".to_string(),
            revision: input.task.file_revision.clone(),
            reference_id: reference_id.clone(),
            summary: format!(
                "task-question {reference_id} ({})",
                if question.answered {
                    "answered"
                } else {
                    "open"
                }
            ),
        });
    }
    for decision in &input.decisions {
        entries.push(DossierChronologyEntry {
            at_unix: None,
            at_label: Some(decision.date.clone()),
            kind: "project-decision".to_string(),
            source: "project-decisions".to_string(),
            revision: None,
            reference_id: decision.id.clone(),
            summary: format!("project-decision {}", decision.id),
        });
    }
    for finding in external_findings {
        entries.push(DossierChronologyEntry {
            at_unix: finding.observed_at_unix,
            at_label: None,
            kind: "external-finding".to_string(),
            source: finding.producer.clone(),
            revision: finding.anchor_hash.clone(),
            reference_id: finding.finding_id.clone(),
            summary: format!(
                "external-finding {} ({})",
                finding.finding_id, finding.status
            ),
        });
    }
    entries.sort_by(|left, right| {
        let left_label = left
            .at_unix
            .map(iso_label)
            .or_else(|| left.at_label.clone())
            .unwrap_or_default();
        let right_label = right
            .at_unix
            .map(iso_label)
            .or_else(|| right.at_label.clone())
            .unwrap_or_default();
        left_label
            .cmp(&right_label)
            .then_with(|| left.kind.cmp(&right.kind))
            .then_with(|| left.source.cmp(&right.source))
            .then_with(|| left.reference_id.cmp(&right.reference_id))
    });
    entries
}

fn intervention_rank(kind: &str) -> u8 {
    match kind {
        INTERVENTION_CONFLICT => 0,
        INTERVENTION_UNKNOWN_RESULT => 1,
        INTERVENTION_EVIDENCE_STALE => 2,
        INTERVENTION_EVIDENCE_PENDING => 3,
        _ => 4,
    }
}

fn build_interventions(
    input: &DossierInput,
    executions: &[DossierObservedExecution],
    claim: &Option<DossierClaimRef>,
    criteria: &[DossierCriterion],
) -> Vec<DossierIntervention> {
    let mut by_id: BTreeMap<String, DossierIntervention> = BTreeMap::new();
    let mut push = |entry: DossierIntervention| {
        by_id.entry(entry.id.clone()).or_insert(entry);
    };
    let file_revision = input.task.file_revision.as_deref();
    for execution in executions {
        if execution.unknown_result {
            push(DossierIntervention {
                id: dossier_intervention_id(
                    INTERVENTION_UNKNOWN_RESULT,
                    "result-indeterminate",
                    &execution.request_id,
                    Some(&execution.criterion_hash),
                    Some(&execution.task_revision),
                ),
                kind: INTERVENTION_UNKNOWN_RESULT.to_string(),
                cause_code: "result-indeterminate".to_string(),
                cause: format!(
                    "request {} was delivered but no receipt is observed; its result is indeterminate",
                    execution.request_id
                ),
                next_action: format!(
                    "reconcile {} through the consumer lookup before any re-emission; do not retry blindly",
                    execution.request_id
                ),
                resolution_flow: "task execution reconcile".to_string(),
                criterion_hash: Some(execution.criterion_hash.clone()),
                request_id: Some(execution.request_id.clone()),
                record_id: None,
                revision: Some(execution.task_revision.clone()),
                source: "execution-outbox".to_string(),
            });
        }
        if execution.phase == PHASE_REJECTED {
            let reason = execution
                .receipts
                .iter()
                .rev()
                .find(|receipt| receipt.kind == "rejected")
                .map(|receipt| receipt.receipt_id.clone())
                .unwrap_or_else(|| execution.request_id.clone());
            push(DossierIntervention {
                id: dossier_intervention_id(
                    INTERVENTION_CONFLICT,
                    "execution-rejected",
                    &execution.request_id,
                    Some(&execution.criterion_hash),
                    Some(&execution.task_revision),
                ),
                kind: INTERVENTION_CONFLICT.to_string(),
                cause_code: "execution-rejected".to_string(),
                cause: format!(
                    "the consumer rejected request {} (latest receipt {})",
                    execution.request_id, reason
                ),
                next_action: format!(
                    "read the rejection on request {}, correct the request or route, and issue a new request identity",
                    execution.request_id
                ),
                resolution_flow: "task execution state".to_string(),
                criterion_hash: Some(execution.criterion_hash.clone()),
                request_id: Some(execution.request_id.clone()),
                record_id: None,
                revision: Some(execution.task_revision.clone()),
                source: "execution-receipts".to_string(),
            });
        }
    }
    if input.claim_known {
        if let Some(claim) = claim {
            if claim.unresolved_operations > 0 {
                push(DossierIntervention {
                    id: dossier_intervention_id(
                        INTERVENTION_CONFLICT,
                        "claim-quarantined",
                        &input.task.identity.task_id,
                        None,
                        claim.observed_revision.as_deref().or(file_revision),
                    ),
                    kind: INTERVENTION_CONFLICT.to_string(),
                    cause_code: "claim-quarantined".to_string(),
                    cause: format!(
                        "claim generation {} keeps {} unresolved operation(s); succession stays blocked however much time passes",
                        claim.generation, claim.unresolved_operations
                    ),
                    next_action: format!(
                        "reconcile the unresolved operations of {} through the claim eligibility explanation before any successor",
                        input.task.identity.task_id
                    ),
                    resolution_flow: "task claim explain".to_string(),
                    criterion_hash: None,
                    request_id: None,
                    record_id: None,
                    revision: claim.observed_revision.clone().or_else(|| file_revision.map(str::to_string)),
                    source: "claims".to_string(),
                });
            }
            if claim.revision_moved {
                push(DossierIntervention {
                    id: dossier_intervention_id(
                        INTERVENTION_CONFLICT,
                        "claim-revision-moved",
                        &input.task.identity.task_id,
                        None,
                        claim.observed_revision.as_deref(),
                    ),
                    kind: INTERVENTION_CONFLICT.to_string(),
                    cause_code: "claim-revision-moved".to_string(),
                    cause: format!(
                        "the claim of {} was granted over a revision that no longer matches the current task file",
                        input.task.identity.task_id
                    ),
                    next_action: format!(
                        "refresh the revision of {} and re-explain eligibility before mutating under the claim",
                        input.task.identity.task_id
                    ),
                    resolution_flow: "task claim explain".to_string(),
                    criterion_hash: None,
                    request_id: None,
                    record_id: None,
                    revision: claim.observed_revision.clone(),
                    source: "claims".to_string(),
                });
            }
        }
    }
    if input.evidence_known {
        for criterion in criteria {
            if criterion.historical {
                if criterion.support_record_ids.is_empty() {
                    continue;
                }
                let latest = criterion.support_candidate.as_ref();
                let next_action = criterion
                    .gaps
                    .iter()
                    .find(|gap| gap.code == "stale")
                    .and_then(|gap| gap.next_check.clone())
                    .unwrap_or_else(|| {
                        "record new evidence against the current criterion text; history stays attached to its own hash".to_string()
                    });
                push(DossierIntervention {
                    id: dossier_intervention_id(
                        INTERVENTION_EVIDENCE_STALE,
                        "criterion-stale",
                        &criterion.criterion_hash,
                        Some(&criterion.criterion_hash),
                        latest.and_then(|candidate| candidate.task_revision.as_deref()).or(file_revision),
                    ),
                    kind: INTERVENTION_EVIDENCE_STALE.to_string(),
                    cause_code: "criterion-stale".to_string(),
                    cause: format!(
                        "evidence for historical criterion {} no longer applies to the current text and accredits nothing new",
                        criterion.criterion_hash
                    ),
                    next_action,
                    resolution_flow: "task evidence list".to_string(),
                    criterion_hash: Some(criterion.criterion_hash.clone()),
                    request_id: None,
                    record_id: latest.and_then(|candidate| candidate.record_id.clone()),
                    revision: latest
                        .and_then(|candidate| candidate.task_revision.clone())
                        .or_else(|| file_revision.map(str::to_string)),
                    source: "evidence-store".to_string(),
                });
            } else if !criterion.fulfilled_by_verified_support {
                let next_action = criterion
                    .gaps
                    .first()
                    .and_then(|gap| gap.next_check.clone())
                    .unwrap_or_else(|| {
                        "record support evidence through the existing evidence flow".to_string()
                    });
                push(DossierIntervention {
                    id: dossier_intervention_id(
                        INTERVENTION_EVIDENCE_PENDING,
                        "evidence-pending",
                        &criterion.criterion_hash,
                        Some(&criterion.criterion_hash),
                        file_revision,
                    ),
                    kind: INTERVENTION_EVIDENCE_PENDING.to_string(),
                    cause_code: "evidence-pending".to_string(),
                    cause: format!(
                        "criterion #{} ({}) has no verified support applying now",
                        criterion.current_index.unwrap_or(0),
                        criterion.criterion_hash
                    ),
                    next_action,
                    resolution_flow: "task evidence list".to_string(),
                    criterion_hash: Some(criterion.criterion_hash.clone()),
                    request_id: None,
                    record_id: criterion
                        .support_candidate
                        .as_ref()
                        .and_then(|candidate| candidate.record_id.clone()),
                    revision: file_revision.map(str::to_string),
                    source: "evidence-store".to_string(),
                });
            }
        }
    }
    for question in &input.questions {
        if question.answered {
            continue;
        }
        let reference_id = format!("{}#q{}", input.task.identity.task_id, question.index);
        push(DossierIntervention {
            id: dossier_intervention_id(
                INTERVENTION_QUESTION_OPEN,
                "question-open",
                &reference_id,
                None,
                file_revision,
            ),
            kind: INTERVENTION_QUESTION_OPEN.to_string(),
            cause_code: "question-open".to_string(),
            cause: format!(
                "question {} of {} has no recorded answer",
                question.index, input.task.identity.task_id
            ),
            next_action: format!(
                "answer question {} through the existing task question flow",
                question.index
            ),
            resolution_flow: "task answer".to_string(),
            criterion_hash: None,
            request_id: None,
            record_id: None,
            revision: file_revision.map(str::to_string),
            source: "native-task".to_string(),
        });
    }
    let mut interventions: Vec<DossierIntervention> = by_id.into_values().collect();
    interventions.sort_by(|left, right| {
        intervention_rank(&left.kind)
            .cmp(&intervention_rank(&right.kind))
            .then_with(|| left.cause_code.cmp(&right.cause_code))
            .then_with(|| left.id.cmp(&right.id))
    });
    interventions
}

fn control(
    id: &str,
    available: bool,
    state: &str,
    reason: String,
    next_action: Option<String>,
) -> DossierControl {
    DossierControl {
        id: id.to_string(),
        available,
        state: state.to_string(),
        reason,
        next_action,
    }
}

fn build_controls(
    input: &DossierInput,
    executions: &[DossierObservedExecution],
) -> Vec<DossierControl> {
    let task_id = &input.task.identity.task_id;
    let unknown = executions
        .iter()
        .find(|execution| execution.unknown_result)
        .map(|execution| execution.request_id.clone());
    let has_pending_reference = executions.iter().any(|execution| {
        execution.route == ExecutionRoute::ReferenceHarness.as_str()
            && execution.phase == PHASE_REGISTERED
    });
    let has_retryable = executions.iter().any(|execution| {
        matches!(
            execution.phase.as_str(),
            PHASE_REGISTERED | PHASE_ACKNOWLEDGED
        ) && execution.delivery_attempts < execution.max_deliveries
    });
    let delivery_gate = if !input.may_request {
        Some(control(
            "deliver",
            false,
            CONTROL_UNAVAILABLE,
            "the caller profile does not permit delivery operations".to_string(),
            Some("open the dossier in a profile that permits execution delivery".to_string()),
        ))
    } else if !input.adapter_offers_delivery {
        Some(control(
            "deliver",
            false,
            CONTROL_UNAVAILABLE,
            "no delivery adapter is composed for this profile".to_string(),
            None,
        ))
    } else {
        None
    };
    let orient = if input.capsule.is_some() {
        control(
            "orient",
            true,
            CONTROL_AVAILABLE,
            "the shared AG-02 capsule is embedded verbatim in this dossier".to_string(),
            None,
        )
    } else {
        control(
            "orient",
            false,
            CONTROL_UNAVAILABLE,
            "no capsule was built for this request; context is never summarized independently"
                .to_string(),
            Some(format!(
                "build the context capsule for {task_id} in the same authorized context"
            )),
        )
    };
    let request_execution = if !input.may_request {
        control(
            "request-execution",
            false,
            CONTROL_UNAVAILABLE,
            "the caller profile does not permit emitting executions".to_string(),
            Some("open the dossier in a profile that permits execution requests".to_string()),
        )
    } else if input.task.criteria.is_empty() {
        control(
            "request-execution",
            false,
            CONTROL_UNAVAILABLE,
            "the task has no current criterion to bind a request to".to_string(),
            Some("add a criterion through the native task flow first".to_string()),
        )
    } else {
        control(
            "request-execution",
            true,
            CONTROL_AVAILABLE,
            "registering a typed execution request records the solicitud here; it executes nothing by itself"
                .to_string(),
            None,
        )
    };
    let deliver = match delivery_gate {
        Some(gate) => gate,
        None => {
            if let Some(request_id) = &unknown {
                control(
                    "deliver",
                    false,
                    CONTROL_BLOCKED_UNKNOWN,
                    "a delivered request has unknown result; delivery stays blocked until lookup reconciliation"
                        .to_string(),
                    Some(format!(
                        "reconcile {request_id} through the consumer lookup before any re-emission"
                    )),
                )
            } else if has_pending_reference {
                control(
                    "deliver",
                    true,
                    CONTROL_AVAILABLE,
                    "the reference consumer deduplicates by request identity; effects stay exactly-once inside it"
                        .to_string(),
                    None,
                )
            } else if executions.is_empty() {
                control(
                    "deliver",
                    false,
                    CONTROL_UNAVAILABLE,
                    "no registered request is pending delivery".to_string(),
                    Some("register an execution request first".to_string()),
                )
            } else {
                control(
                    "deliver",
                    false,
                    CONTROL_UNAVAILABLE,
                    "no pending reference-harness request is observed; other routes are not served by the reference consumer"
                        .to_string(),
                    None,
                )
            }
        }
    };
    let reconcile = if !input.may_request || !input.adapter_offers_delivery {
        control(
            "reconcile",
            false,
            CONTROL_UNAVAILABLE,
            "no reconciliation adapter is composed for this profile".to_string(),
            None,
        )
    } else if executions.is_empty() {
        control(
            "reconcile",
            false,
            CONTROL_UNAVAILABLE,
            "no execution request is observed to reconcile".to_string(),
            Some("register an execution request first".to_string()),
        )
    } else {
        control(
            "reconcile",
            true,
            CONTROL_AVAILABLE,
            "reconciliation asks the consumer lookup before any re-emission; stored receipts remain the durable truth"
                .to_string(),
            None,
        )
    };
    let retry = if let Some(request_id) = &unknown {
        control(
            "retry",
            false,
            CONTROL_BLOCKED_UNKNOWN,
            "an unknown result is never retried blindly".to_string(),
            Some(format!(
                "reconcile {request_id} through the consumer lookup before any re-emission"
            )),
        )
    } else if !input.may_request || !input.adapter_offers_delivery {
        control(
            "retry",
            false,
            CONTROL_UNAVAILABLE,
            "no delivery adapter is composed for this profile".to_string(),
            None,
        )
    } else if has_retryable {
        control(
            "retry",
            true,
            CONTROL_AVAILABLE,
            "retry replays the same request identity; the consumer deduplicates effects"
                .to_string(),
            None,
        )
    } else {
        control(
            "retry",
            false,
            CONTROL_UNAVAILABLE,
            "no observed request can be retried without blind re-emission".to_string(),
            None,
        )
    };
    vec![
        orient,
        request_execution,
        deliver,
        reconcile,
        retry,
        control(
            "pause",
            false,
            CONTROL_UNAVAILABLE,
            "the INT-01 reference adapter offers no pause operation in this base; a requested pause is never presented here as a stopped process"
                .to_string(),
            Some(
                "use the owning runtime controls outside Boards; the dossier records only observed receipts"
                    .to_string(),
            ),
        ),
        control(
            "cancel",
            false,
            CONTROL_UNAVAILABLE,
            "the INT-01 reference adapter offers no cancel operation in this base; a deadline or a rejection is not a cancellation"
                .to_string(),
            Some(
                "use the owning runtime controls outside Boards; the dossier records only observed receipts"
                    .to_string(),
            ),
        ),
        control(
            "adopt",
            false,
            CONTROL_UNAVAILABLE,
            "the reference adapter offers no adoption operation in this base; a successor reconciles receipts and claim eligibility first"
                .to_string(),
            Some("follow the handoff next check before any successor attempt".to_string()),
        ),
    ]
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::claims::{
        ClaimRecord, VerifiedPrincipal, PRINCIPAL_LOCAL, PROVIDER_COMPATIBLE_FILE,
    };
    use crate::evidence::{
        build_report, CurrentCriterion, EvidenceRecord, ExecutionResult, KnowledgeClass,
        RecordKind, RecordOrigin, EVIDENCE_SCHEMA_VERSION,
    };
    use crate::execution::{
        CriterionBinding, ExecutionLimits, ExecutionRoute, ReferenceExecutor,
        EXECUTION_SCHEMA_VERSION,
    };

    const REV: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const NOW: i64 = 1_900_000_100;

    fn identity() -> TaskIdentity {
        TaskIdentity {
            account: "local".to_string(),
            source_id: "proj".to_string(),
            task_id: "TASK-1".to_string(),
            incarnation: Some("inc-1".to_string()),
        }
    }

    fn principal() -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: "alice".to_string(),
            kind: PRINCIPAL_LOCAL.to_string(),
            account: None,
        }
    }

    fn request(id: &str, text: &str) -> ExecutionRequest {
        ExecutionRequest {
            schema_version: EXECUTION_SCHEMA_VERSION.to_string(),
            request_id: id.to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            identity: identity(),
            task_revision: REV.to_string(),
            criterion: CriterionBinding {
                criterion_hash: criterion_identity(text),
                criterion_text: text.to_string(),
                criterion_index: Some(1),
            },
            requester: principal(),
            effective_actor: principal(),
            delegation: None,
            route: ExecutionRoute::ReferenceHarness,
            destination: "reference-harness".to_string(),
            limits: ExecutionLimits {
                max_deliveries: 5,
                deadline_unix: NOW + 3600,
            },
            work_order_ref: None,
            context_capsule_id: None,
            issued_at_unix: NOW - 100,
        }
    }

    fn support(id: &str, text: &str, recorded_at: i64) -> EvidenceRecord {
        EvidenceRecord {
            version: EVIDENCE_SCHEMA_VERSION,
            id: id.to_string(),
            kind: RecordKind::Support,
            task_id: "TASK-1".to_string(),
            source_id: None,
            task_revision: Some(REV.to_string()),
            criterion_hash: criterion_identity(text),
            criterion_text: text.to_string(),
            criterion_index: Some(1),
            code_revision: None,
            producer: "runner".to_string(),
            method: "cmd:true".to_string(),
            knowledge_class: KnowledgeClass::Observed,
            result: Some(ExecutionResult::Pass),
            verdict: None,
            command: Some("true".to_string()),
            exit_code: Some(0),
            artifacts: Vec::new(),
            references: Vec::new(),
            scope: None,
            policy: None,
            target_status: None,
            acceptor: None,
            canonical_receipt: None,
            origin: RecordOrigin::Local,
            recorded_at,
            note: None,
        }
    }

    fn base_input(
        status: &str,
        criteria_texts: &[&str],
        records: Vec<EvidenceRecord>,
    ) -> DossierInput {
        let current: Vec<CurrentCriterion> = criteria_texts
            .iter()
            .enumerate()
            .map(|(index, text)| CurrentCriterion {
                index: (index + 1) as u32,
                text: (*text).to_string(),
            })
            .collect();
        DossierInput {
            task: DossierTaskInput {
                identity: identity(),
                project_id: Some("proj".to_string()),
                title: "Work".to_string(),
                status: status.to_string(),
                file_revision: Some(REV.to_string()),
                terminal_status: Some("Done".to_string()),
                criteria: criteria_texts
                    .iter()
                    .enumerate()
                    .map(|(index, text)| DossierCriterionInput {
                        index: (index + 1) as u32,
                        text: (*text).to_string(),
                        checked: false,
                    })
                    .collect(),
                created_date: "2026-01-01T00:00:00Z".to_string(),
                updated_date: None,
                dependencies: Vec::new(),
            },
            capsule: None,
            evidence: build_report(
                "TASK-1",
                Some(REV.to_string()),
                status,
                &current,
                &records,
                |_| crate::evidence::ArtifactState::Unavailable,
            ),
            evidence_known: true,
            executions: Vec::new(),
            executions_known: true,
            missing_request_count: 0,
            claim: None,
            claim_known: true,
            questions: Vec::new(),
            decisions: Vec::new(),
            decisions_known: true,
            external_findings: Vec::new(),
            external_findings_known: true,
            cost_access: CostAccessInput::default(),
            may_request: true,
            adapter_offers_delivery: true,
            now_unix: NOW,
        }
    }

    fn control_named<'a>(view: &'a DossierView, id: &str) -> &'a DossierControl {
        view.controls
            .iter()
            .find(|control| control.id == id)
            .unwrap_or_else(|| panic!("control {id} missing"))
    }

    #[test]
    fn external_done_stays_visible_without_invented_approval() {
        let view = build_dossier(base_input("Done", &["Holds"], Vec::new()));
        assert_eq!(view.native.status, "Done");
        assert_eq!(view.native.status_class, NATIVE_COMPLETED);
        assert_eq!(view.native.source.file_revision.as_deref(), Some(REV));
        assert!(view.evidence.criteria[0].acceptances.is_empty());
        assert!(!view.criteria[0].fulfilled_by_verified_support);
        assert!(
            view.interventions
                .iter()
                .all(|entry| !entry.cause.contains("approve")),
            "no approval may be invented: {:?}",
            view.interventions
        );
        assert!(view.read_only_projection);
    }

    #[test]
    fn renumber_keeps_fulfillment_edit_moves_to_history_without_accrediting() {
        let records = vec![support("ev-1", "Holds", NOW - 50)];
        let renumbered = build_dossier(base_input(
            "To Do",
            &["Inserted first", "Holds"],
            records.clone(),
        ));
        let kept = renumbered
            .criteria
            .iter()
            .find(|criterion| criterion.criterion_text == "Holds")
            .expect("kept group");
        assert_eq!(kept.current_index, Some(2));
        assert!(kept.fulfilled_by_verified_support);
        assert!(kept.gaps.is_empty());

        let edited = build_dossier(base_input("To Do", &["Holds!"], records));
        let current = &edited.criteria[0];
        assert!(!current.historical);
        assert!(!current.fulfilled_by_verified_support);
        assert_eq!(current.gaps[0].code, "missing");
        let historical = edited
            .criteria
            .iter()
            .find(|criterion| criterion.historical)
            .expect("historical group preserved");
        assert_eq!(historical.support_record_ids, vec!["ev-1".to_string()]);
        assert!(historical
            .gaps
            .iter()
            .any(|gap| gap.code == "stale" && gap.next_check.is_some()));
        assert!(edited
            .interventions
            .iter()
            .any(|entry| entry.kind == INTERVENTION_EVIDENCE_STALE));
        assert!(edited
            .interventions
            .iter()
            .any(|entry| entry.kind == INTERVENTION_EVIDENCE_PENDING));
    }

    #[test]
    fn unknown_result_blocks_retry_and_dedupes_interventions() {
        let mut input = base_input("To Do", &["Holds"], Vec::new());
        let req = request("exec-unknown", "Holds");
        input.executions = vec![DossierExecutionInput {
            request: req,
            receipts: Vec::new(),
            delivery_attempts: 1,
            unknown_result: true,
        }];
        let first = build_dossier(input.clone());
        let second = build_dossier(input);
        assert_eq!(first.interventions, second.interventions);
        let ids: BTreeSet<&str> = first
            .interventions
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(
            ids.len(),
            first.interventions.len(),
            "no duplicate tray entries"
        );
        let retry = control_named(&first, "retry");
        assert!(!retry.available);
        assert_eq!(retry.state, CONTROL_BLOCKED_UNKNOWN);
        assert!(retry
            .next_action
            .as_deref()
            .is_some_and(|next| next.contains("lookup")));
        assert_eq!(
            control_named(&first, "deliver").state,
            CONTROL_BLOCKED_UNKNOWN
        );
        assert!(first.handoff.unknown_result_request_ids == ["exec-unknown"]);
        assert!(first.handoff.reconcile_before_successor);
        assert!(!first.handoff.creates_reservation && !first.handoff.reexecutes_work);
        assert!(first
            .interventions
            .iter()
            .any(|entry| entry.kind == INTERVENTION_UNKNOWN_RESULT));
    }

    #[test]
    fn phases_distinguish_solicitud_acuse_and_observed() {
        let req = request("exec-phase", "Holds");
        let mut harness = ReferenceExecutor::new();
        let minted = harness.consume(&req, false, 1, NOW - 90);
        let mut input = base_input("To Do", &["Holds"], Vec::new());
        input.executions = vec![DossierExecutionInput {
            request: req.clone(),
            receipts: minted
                .iter()
                .map(|receipt| DossierReceiptInput {
                    receipt: receipt.clone(),
                    verdict: "current".to_string(),
                })
                .collect(),
            delivery_attempts: 1,
            unknown_result: false,
        }];
        let view = build_dossier(input.clone());
        let observed = &view.observed.executions[0];
        assert_eq!(observed.phase, PHASE_OBSERVED_RESULT);
        assert_eq!(observed.receipts.len(), 2);
        assert!(observed.current_result_receipt_id.is_some());
        let candidate = view.criteria[0]
            .execution_candidate
            .as_ref()
            .expect("execution candidate");
        assert_eq!(candidate.origin, "execution-result");
        assert_eq!(candidate.request_id.as_deref(), Some("exec-phase"));

        input.executions[0].receipts.truncate(1);
        let admitted_only = build_dossier(input.clone());
        assert_eq!(
            admitted_only.observed.executions[0].phase,
            PHASE_ACKNOWLEDGED
        );
        input.executions[0].receipts.clear();
        input.executions[0].delivery_attempts = 0;
        let registered = build_dossier(input);
        assert_eq!(registered.observed.executions[0].phase, PHASE_REGISTERED);
        assert!(registered.handoff.pending_request_ids == ["exec-phase"]);
    }

    fn cost_receipt(
        request: &ExecutionRequest,
        sequence: u64,
        kind: crate::execution::ReceiptKind,
        issued_at_unix: i64,
    ) -> crate::execution::ExecutionReceipt {
        use crate::evidence::ExecutionResult as ExecOutcome;
        use crate::execution::{RunRef, EXECUTION_RECEIPT_SCHEMA_VERSION};
        ExecutionReceipt {
            schema_version: EXECUTION_RECEIPT_SCHEMA_VERSION.to_string(),
            receipt_id: format!("{}:receipt:{sequence}", request.request_id),
            request_id: request.request_id.clone(),
            sequence,
            kind,
            identity: request.identity.clone(),
            task_revision: request.task_revision.clone(),
            criterion_hash: request.criterion.criterion_hash.clone(),
            requester: request.requester.clone(),
            issuer: request.effective_actor.clone(),
            delegation: None,
            work_order_ref: None,
            run_ref: Some(RunRef {
                run_id: format!("run:{}", request.request_id),
                runtime: "reference-harness".to_string(),
            }),
            result: if kind == crate::execution::ReceiptKind::Result {
                Some(ExecOutcome::Pass)
            } else {
                None
            },
            reason: None,
            delivery_attempt: 1,
            issued_at_unix,
        }
    }

    fn cost_execution(
        id: &str,
        issued: i64,
        admitted_at: Option<i64>,
        result_at: Option<i64>,
    ) -> DossierExecutionInput {
        let mut req = request(id, "Holds");
        req.issued_at_unix = issued;
        let mut receipts = Vec::new();
        if let Some(at) = admitted_at {
            receipts.push(DossierReceiptInput {
                receipt: cost_receipt(&req, 1, crate::execution::ReceiptKind::Admitted, at),
                verdict: "current".to_string(),
            });
        }
        if let Some(at) = result_at {
            receipts.push(DossierReceiptInput {
                receipt: cost_receipt(
                    &req,
                    if admitted_at.is_some() { 2 } else { 1 },
                    crate::execution::ReceiptKind::Result,
                    at,
                ),
                verdict: "current".to_string(),
            });
        }
        DossierExecutionInput {
            request: req,
            receipts,
            delivery_attempts: 1,
            unknown_result: false,
        }
    }

    #[test]
    fn operational_cost_distinguishes_wall_waiting_and_accumulated() {
        // AC2: two executions separated by a long idle gap.
        // A: issued 1000, admitted 1100 (wait 100), result 1130
        // (observed execution 30). B: issued 2000, admitted 2010
        // (wait 10), result 2060 (observed 50). Wall-clock spans
        // the 1000..2060 union (1060) and includes waits and the
        // inter-execution gap; accumulated observed work sums
        // only admitted-to-result spans (80); waiting sums only
        // request-to-first-receipt latencies (110). None of the
        // three may be presented as another.
        let mut input = base_input("To Do", &["Holds"], Vec::new());
        input.executions = vec![
            cost_execution("exec-a", 1000, Some(1100), Some(1130)),
            cost_execution("exec-b", 2000, Some(2010), Some(2060)),
        ];
        let view = build_dossier(input);
        let cost = &view.operational_cost;
        assert_eq!(cost.executions.status, "present");
        assert_eq!(cost.executions.execution_count, Some(2));
        assert_eq!(cost.executions.wall_clock_seconds.status, COST_KNOWN);
        assert_eq!(cost.executions.wall_clock_seconds.seconds, Some(1060));
        assert_eq!(cost.executions.waiting_seconds.metric.seconds, Some(110));
        assert_eq!(cost.executions.waiting_seconds.included, 2);
        assert_eq!(cost.executions.waiting_seconds.excluded, 0);
        assert_eq!(
            cost.executions.accumulated_observed_seconds.metric.seconds,
            Some(80)
        );
        assert_eq!(cost.executions.accumulated_observed_seconds.included, 2);
        let entry_a = &cost.executions.entries[0];
        assert_eq!(entry_a.waiting_seconds.seconds, Some(100));
        assert_eq!(entry_a.observed_execution_seconds.seconds, Some(30));
        assert_eq!(entry_a.wall_span_seconds.seconds, Some(130));
        // Recorded process duration is recorded by no source:
        // declared unknown, never the observed span re-labelled.
        assert_eq!(
            cost.executions.recorded_duration_seconds.status,
            COST_UNKNOWN
        );
        assert_eq!(cost.executions.recorded_duration_seconds.seconds, None);
        assert!(cost.executions.recorded_duration_seconds.cause.is_some());
        // Union wall-clock with no evidence records: executions
        // alone bound the union (evidence read and absent).
        assert_eq!(cost.wall_clock_seconds.seconds, Some(1060));
        assert!(!cost.creates_cost_ledger);
        assert_eq!(view.coverage.operational_cost_status, "present");
    }

    #[test]
    fn operational_cost_unknown_is_never_zero_for_unrecorded_sources() {
        // AC1: stores read, nothing recorded anywhere. Every
        // time metric declares unknown with cause; none is a
        // borrowed zero. The only zeros are observed-absence
        // counts (Some(0) under an explicit absent status).
        let view = build_dossier(base_input("To Do", &["Holds"], Vec::new()));
        let cost = &view.operational_cost;
        assert_eq!(cost.executions.status, COST_ABSENT);
        assert_eq!(cost.executions.wall_clock_seconds.status, COST_UNKNOWN);
        assert_eq!(cost.executions.wall_clock_seconds.seconds, None);
        assert_eq!(cost.executions.waiting_seconds.metric.status, COST_UNKNOWN);
        assert_eq!(cost.executions.waiting_seconds.metric.seconds, None);
        assert_eq!(
            cost.executions.accumulated_observed_seconds.metric.seconds,
            None
        );
        assert_eq!(cost.evidence.status, COST_ABSENT);
        assert_eq!(cost.evidence.support_count, Some(0));
        assert_eq!(cost.evidence.wall_clock_seconds.status, COST_UNKNOWN);
        assert_eq!(cost.evidence.wall_clock_seconds.seconds, None);
        assert_eq!(cost.evidence.accumulated_seconds.status, COST_UNKNOWN);
        assert_eq!(cost.wall_clock_seconds.status, COST_UNKNOWN);
        assert_eq!(cost.wall_clock_seconds.seconds, None);
        assert_eq!(cost.operation_journal.status, COST_UNKNOWN);
        assert_eq!(cost.operation_journal.wall_clock_seconds.seconds, None);
        assert_eq!(cost.work_experience.status, COST_ABSENT);
        assert_eq!(cost.work_experience.held_seconds.status, COST_UNKNOWN);
        assert_eq!(cost.work_experience.held_seconds.seconds, None);
        let encoded = serde_json::to_value(cost).expect("cost encodes");
        assert_eq!(
            encoded["executions"]["wallClockSeconds"]["status"],
            "unknown"
        );
        assert!(encoded["executions"]["wallClockSeconds"]
            .get("seconds")
            .is_none());

        // Out-of-order issuer instants: negative waiting is
        // declared unknown, never clamped to zero (AC1).
        let mut input = base_input("To Do", &["Holds"], Vec::new());
        input.executions = vec![cost_execution("exec-neg", 1000, Some(900), Some(950))];
        let view = build_dossier(input);
        let entry = &view.operational_cost.executions.entries[0];
        assert_eq!(entry.waiting_seconds.status, COST_UNKNOWN);
        assert_eq!(entry.waiting_seconds.seconds, None);
        assert!(entry
            .waiting_seconds
            .cause
            .as_deref()
            .is_some_and(|cause| cause.contains("not clamped")));
        // Admitted-to-result stays bounded and positive here.
        assert_eq!(entry.observed_execution_seconds.seconds, Some(50));
    }

    #[test]
    fn operational_cost_not_visible_and_unread_sources_leak_nothing() {
        // AC3: with the execution source withheld, its request
        // ids, receipt ids and instants never reach the cost
        // projection — only the not-visible declaration does.
        let mut input = base_input(
            "To Do",
            &["Holds"],
            vec![support("ev-cost", "Holds", NOW - 500)],
        );
        input.executions = vec![cost_execution("exec-secret", 1000, Some(1100), Some(1130))];
        input.cost_access.executions = CostSourceAccess::NotVisible;
        let view = build_dossier(input);
        let cost = &view.operational_cost;
        assert_eq!(cost.executions.status, COST_NOT_VISIBLE);
        assert_eq!(cost.executions.execution_count, None);
        assert!(cost.executions.entries.is_empty());
        assert_eq!(cost.executions.wall_clock_seconds.status, COST_NOT_VISIBLE);
        assert_eq!(cost.wall_clock_seconds.status, COST_UNKNOWN);
        let encoded = serde_json::to_string(&cost.executions).expect("encode executions cost");
        assert!(!encoded.contains("exec-secret"), "leaked: {encoded}");
        assert!(!encoded.contains("1130"), "leaked instant: {encoded}");
        // The authorized evidence source still projects.
        assert_eq!(cost.evidence.status, "present");
        assert_eq!(cost.evidence.support_count, Some(1));

        // Unread store (known == false) with data mistakenly
        // passed: the dimension declares unknown and the passed
        // identifiers still never reach the cost projection.
        let mut input = base_input("To Do", &["Holds"], Vec::new());
        input.executions = vec![cost_execution("exec-unread", 1000, Some(1100), Some(1130))];
        input.executions_known = false;
        let view = build_dossier(input);
        assert_eq!(view.operational_cost.executions.status, COST_UNKNOWN);
        assert!(view.operational_cost.executions.entries.is_empty());
        let encoded =
            serde_json::to_string(&view.operational_cost.executions).expect("encode unread");
        assert!(!encoded.contains("exec-unread"), "leaked: {encoded}");
    }

    #[test]
    fn operational_cost_open_execution_has_age_not_a_duration() {
        // AC1/AC2: a registered-only execution has open age at
        // the observation instant, but waiting and observed
        // execution stay unknown (open-ended), never zero and
        // never the age re-labelled as a completed wait.
        let mut input = base_input("To Do", &["Holds"], Vec::new());
        input.executions = vec![cost_execution("exec-open", 1000, None, None)];
        let view = build_dossier(input);
        let entry = &view.operational_cost.executions.entries[0];
        assert_eq!(entry.waiting_seconds.status, COST_UNKNOWN);
        assert_eq!(entry.observed_execution_seconds.status, COST_UNKNOWN);
        assert_eq!(entry.wall_span_seconds.status, COST_UNKNOWN);
        assert_eq!(entry.open_age_seconds.seconds, Some(NOW - 1000));
        assert_eq!(
            view.operational_cost
                .executions
                .waiting_seconds
                .metric
                .status,
            COST_UNKNOWN
        );
        assert_eq!(view.operational_cost.executions.waiting_seconds.excluded, 1);
        // Evidence wall span from two recorded instants.
        let mut input = base_input(
            "To Do",
            &["Holds"],
            vec![
                support("ev-1", "Holds", NOW - 300),
                support("ev-2", "Holds", NOW - 100),
            ],
        );
        input.executions = Vec::new();
        let view = build_dossier(input);
        assert_eq!(view.operational_cost.evidence.status, "present");
        assert_eq!(view.operational_cost.evidence.support_count, Some(2));
        assert_eq!(
            view.operational_cost.evidence.wall_clock_seconds.seconds,
            Some(200)
        );
        assert_eq!(
            view.operational_cost.evidence.accumulated_seconds.status,
            COST_UNKNOWN
        );
        // Rebuilding over unchanged sources reproduces the
        // identical derivation; nothing accumulates (AC4).
        let again = build_dossier(base_input(
            "To Do",
            &["Holds"],
            vec![
                support("ev-1", "Holds", NOW - 300),
                support("ev-2", "Holds", NOW - 100),
            ],
        ));
        assert_eq!(view.operational_cost, again.operational_cost);
    }

    #[test]
    fn foreign_execution_is_withheld_and_expired_lease_is_not_stopped() {
        let mut foreign = request("exec-foreign", "Holds");
        foreign.identity.account = "other-tenant".to_string();
        let mut input = base_input("To Do", &["Holds"], Vec::new());
        input.executions = vec![DossierExecutionInput {
            request: foreign,
            receipts: Vec::new(),
            delivery_attempts: 0,
            unknown_result: false,
        }];
        input.claim = Some(ClaimRecord {
            scope: "TASK-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            status: "active".to_string(),
            holder_subject: Some("bob".to_string()),
            holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
            holder_account: None,
            generation: 2,
            lease_expires_at_unix: NOW - 10,
            observed_revision: Some(REV.to_string()),
            quarantined: true,
            unresolved_operations: 1,
        });
        let view = build_dossier(input);
        assert!(view.observed.executions.is_empty());
        assert_eq!(view.coverage.withheld_executions, 1);
        let claim = view.observed.claim.as_ref().expect("claim ref");
        assert_eq!(claim.lease_state, "expired");
        assert!(claim.blocks_succession);
        assert!(view.handoff.succession_blocked);
        assert!(view
            .interventions
            .iter()
            .any(|entry| entry.cause_code == "claim-quarantined"));
        let rendered = format!("{:?}", view.observed.claim);
        assert!(!rendered.contains("stopped"));
    }

    fn finding(producer: &str, id: &str, status: &str) -> ExternalFindingInput {
        ExternalFindingInput {
            producer: producer.to_string(),
            finding_id: id.to_string(),
            anchor_file: Some("crates/x/src/lib.rs".to_string()),
            anchor_line: Some(42),
            anchor_symbol: Some("run_local".to_string()),
            anchor_hash: Some(
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
            ),
            status: status.to_string(),
            observed_at_unix: Some(NOW - 60),
            evidence_record_id: None,
        }
    }

    #[test]
    fn external_findings_are_advisory_references_never_gates() {
        // AC1/AC2: open findings over a Done task change nothing
        // derived: no intervention, no gap, Done stays Done, and
        // producer/anchor/status survive verbatim.
        let mut input = base_input("Done", &["Holds"], Vec::new());
        input.external_findings = vec![
            finding("cognicode-guard", "fp-1", "observed"),
            finding("agentchanges", "n-01", "open"),
            finding("agentchanges", "n-01", "open"),
        ];
        let view = build_dossier(input);
        assert_eq!(view.native.status, "Done");
        assert_eq!(view.native.status_class, NATIVE_COMPLETED);
        assert_eq!(view.observed.external_findings.len(), 2);
        assert_eq!(view.coverage.external_findings_status, "present");
        for projected in &view.observed.external_findings {
            assert!(!projected.creates_task);
            assert!(!projected.blocks_closure);
            assert_eq!(projected.anchor_line, Some(42));
            assert_eq!(projected.anchor_symbol.as_deref(), Some("run_local"));
        }
        let guard = view
            .observed
            .external_findings
            .iter()
            .find(|entry| entry.producer == "cognicode-guard")
            .expect("guard finding projected");
        assert_eq!(guard.status, "observed");
        assert_eq!(guard.resolution, FINDING_RESOLUTION_EXTERNAL);
        assert!(guard.resolves_to.is_none());
        assert!(view
            .interventions
            .iter()
            .all(|entry| !entry.cause.contains("fp-1") && !entry.cause.contains("n-01")));
        assert!(view
            .chronology
            .iter()
            .any(|entry| { entry.kind == "external-finding" && entry.reference_id == "n-01" }));
        let serialized = serde_json::to_string(&view.observed.external_findings).unwrap();
        assert!(!serialized.contains("createsTask\":true"));
    }

    #[test]
    fn external_finding_resolves_only_inside_the_evidence_plane() {
        // AC3: a finding naming a record of this dossier resolves
        // internally; an unknown record id stays external.
        let text = "Holds";
        let record = support("sup-ext", text, NOW - 10);
        let mut input = base_input("To Do", &[text], vec![record]);
        let mut internal = finding("independent-review", "rev-1", "open");
        internal.evidence_record_id = Some("sup-ext".to_string());
        let mut dangling = finding("independent-review", "rev-2", "open");
        dangling.evidence_record_id = Some("nope".to_string());
        input.external_findings = vec![internal, dangling];
        let view = build_dossier(input);
        let by_id = |id: &str| {
            view.observed
                .external_findings
                .iter()
                .find(|entry| entry.finding_id == id)
                .expect("finding projected")
        };
        assert_eq!(by_id("rev-1").resolution, FINDING_RESOLUTION_INTERNAL);
        assert_eq!(by_id("rev-1").resolves_to.as_deref(), Some("sup-ext"));
        assert_eq!(by_id("rev-2").resolution, FINDING_RESOLUTION_EXTERNAL);
        assert!(by_id("rev-2").resolves_to.is_none());
        // Rebuild over the same document reproduces the same ids.
        let mut again = base_input("To Do", &[text], Vec::new());
        again.external_findings = vec![finding("independent-review", "rev-1", "open")];
        let rebuilt = build_dossier(again);
        assert_eq!(
            rebuilt.observed.external_findings[0].reference_id,
            external_finding_reference_id(&finding("independent-review", "rev-1", "open"))
        );
    }

    #[test]
    fn external_findings_coverage_distinguishes_unknown_from_absent() {
        let mut input = base_input("To Do", &["Holds"], Vec::new());
        input.external_findings_known = false;
        let unknown = build_dossier(input.clone());
        assert_eq!(unknown.coverage.external_findings_status, "unknown");
        assert!(unknown.observed.external_findings.is_empty());
        input.external_findings_known = true;
        let absent = build_dossier(input);
        assert_eq!(absent.coverage.external_findings_status, "absent");
    }

    #[test]
    fn pause_cancel_adopt_never_offered_by_reference_base() {
        let view = build_dossier(base_input("To Do", &["Holds"], Vec::new()));
        for id in ["pause", "cancel", "adopt"] {
            let entry = control_named(&view, id);
            assert!(!entry.available, "{id} must stay unavailable");
            assert_eq!(entry.state, CONTROL_UNAVAILABLE);
        }
        assert!(control_named(&view, "request-execution").available);
        assert!(!control_named(&view, "orient").available);
    }

    fn failed_support(id: &str, text: &str) -> EvidenceRecord {
        let mut record = support(id, text, NOW - 10);
        record.result = Some(ExecutionResult::Fail);
        record.method = "cmd:make test".to_string();
        record.exit_code = Some(1);
        record
    }

    fn claim_ref(
        holder: &str,
        generation: u64,
        lease_state: &str,
        unresolved: u64,
        revision_moved: bool,
    ) -> DossierClaimRef {
        DossierClaimRef {
            holder_subject: Some(holder.to_string()),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            status: if lease_state == "released" {
                "released".to_string()
            } else {
                "active".to_string()
            },
            generation,
            lease_expires_at_unix: NOW + 3600,
            lease_state: lease_state.to_string(),
            blocks_succession: lease_state == "active" || unresolved > 0,
            unresolved_operations: unresolved,
            observed_revision: Some(REV.to_string()),
            revision_moved,
        }
    }

    #[test]
    fn transfer_briefing_recovers_objective_decisions_pending_and_failed_tests() {
        let mut input = base_input(
            "In Progress",
            &["First holds", "Second renders"],
            vec![failed_support("ev-fail", "First holds")],
        );
        input.questions = vec![
            DossierQuestionInput {
                index: 1,
                created_date: "2026-01-01T00:00:00Z".to_string(),
                answered: true,
                decision_id: Some("decision-1".to_string()),
            },
            DossierQuestionInput {
                index: 2,
                created_date: "2026-01-02T00:00:00Z".to_string(),
                answered: false,
                decision_id: None,
            },
        ];
        input.decisions = vec![DossierDecisionInput {
            id: "decision-1".to_string(),
            title: "Store dates in UTC".to_string(),
            status: "accepted".to_string(),
            date: "2026-01-03".to_string(),
            source_index: Some(1),
        }];
        input.claim = Some(ClaimRecord {
            scope: "TASK-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            status: "active".to_string(),
            holder_subject: Some("alice".to_string()),
            holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
            holder_account: None,
            generation: 3,
            lease_expires_at_unix: NOW + 3600,
            observed_revision: Some(REV.to_string()),
            quarantined: false,
            unresolved_operations: 0,
        });
        let view = build_dossier(input);
        let briefing = build_transfer_briefing(&view);

        // Objective recovered from the native plane alone.
        assert_eq!(briefing.objective.task_id, "TASK-1");
        assert_eq!(briefing.objective.status, "In Progress");
        assert_eq!(briefing.objective.criteria.len(), 2);
        assert_eq!(briefing.objective.criteria[0].text, "First holds");
        // Linked decision and the still-open question survive.
        assert_eq!(briefing.decisions.len(), 1);
        assert_eq!(briefing.decisions[0].title, "Store dates in UTC");
        assert_eq!(briefing.open_questions.len(), 1);
        assert_eq!(briefing.open_questions[0].index, 2);
        // Pending: both criteria unfulfilled, interventions present.
        assert_eq!(briefing.unfulfilled_criteria.len(), 2);
        assert!(briefing.unfulfilled_criteria[0]
            .gaps
            .iter()
            .any(|gap| gap.code == "failed"));
        assert!(!briefing.pending_interventions.is_empty());
        // The failed test is named with its producer and method.
        assert_eq!(briefing.failed_tests.len(), 1);
        assert_eq!(briefing.failed_tests[0].record_id, "ev-fail");
        assert_eq!(briefing.failed_tests[0].result, "fail");
        assert_eq!(briefing.failed_tests[0].derived_state, "failed");
        assert_eq!(briefing.failed_tests[0].method, "cmd:make test");
        assert!(!briefing.failed_tests[0].historical);
        // The reservation is referenced, never transferred.
        assert_eq!(
            briefing.reservation.holder_subject.as_deref(),
            Some("alice")
        );
        assert_eq!(briefing.reservation.generation, Some(3));
        assert!(!briefing.reservation.transferred);
        assert!(briefing.reservation.requires_revalidation_before_effect);
        assert!(!briefing.creates_reservation && !briefing.reexecutes_work);
        assert!(briefing.read_only_projection);
        // No capsule was built: the confirmed point declares itself absent.
        assert!(briefing.checkpoint.capsule_id.is_none());
        assert_eq!(briefing.coverage.capsule_status, "unknown");
    }

    #[test]
    fn adoption_revalidates_holder_lease_quarantine_and_revision() {
        let active = claim_ref("alice", 2, "active", 0, false);
        // No actor presented: nothing requested, nothing transferred.
        let none = assess_adoption(Some(&active), None);
        assert_eq!(none.verdict, ADOPTION_NOT_REQUESTED);
        assert!(!none.transferred && none.requires_revalidation_before_effect);
        // The recorded holder confirms; a successor is refused.
        let holder = assess_adoption(Some(&active), Some("alice"));
        assert_eq!(holder.verdict, ADOPTION_HOLDER_CONFIRMED);
        assert_eq!(holder.generation, Some(2));
        assert!(!holder.transferred);
        let successor = assess_adoption(Some(&active), Some("bob"));
        assert_eq!(successor.verdict, ADOPTION_REFUSED);
        assert_eq!(successor.reason.as_deref(), Some("wrong-holder"));
        assert_eq!(successor.holder_subject.as_deref(), Some("alice"));
        // An expired lease transfers nothing, not even to its holder.
        let expired = claim_ref("alice", 2, "expired", 0, false);
        let stale = assess_adoption(Some(&expired), Some("alice"));
        assert_eq!(stale.reason.as_deref(), Some("lease-expired"));
        assert_eq!(stale.holder_subject.as_deref(), Some("alice"));
        // Quarantine and a moved revision refuse even the holder.
        let quarantined = claim_ref("alice", 2, "active", 1, false);
        assert_eq!(
            assess_adoption(Some(&quarantined), Some("alice"))
                .reason
                .as_deref(),
            Some("quarantined")
        );
        let moved = claim_ref("alice", 2, "active", 0, true);
        assert_eq!(
            assess_adoption(Some(&moved), Some("alice"))
                .reason
                .as_deref(),
            Some("revision-moved")
        );
        // Released tombstone and absent record refuse adoption.
        let released = claim_ref("alice", 2, "released", 0, false);
        assert_eq!(
            assess_adoption(Some(&released), Some("alice"))
                .reason
                .as_deref(),
            Some("lease-released")
        );
        assert_eq!(
            assess_adoption(None, Some("alice")).reason.as_deref(),
            Some("no-holder")
        );
        assert_eq!(
            assess_adoption(Some(&active), Some(" ")).reason.as_deref(),
            Some("actor-required")
        );
    }

    #[test]
    fn transfer_resume_without_capsule_declares_unknown_mode() {
        let mut input = base_input("To Do", &["Holds"], Vec::new());
        input.claim = Some(ClaimRecord {
            scope: "TASK-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            status: "active".to_string(),
            holder_subject: Some("alice".to_string()),
            holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
            holder_account: None,
            generation: 1,
            lease_expires_at_unix: NOW + 3600,
            observed_revision: Some(REV.to_string()),
            quarantined: false,
            unresolved_operations: 0,
        });
        let view = build_dossier(input);
        let resume = build_transfer_resume(&view, false, None, Some("bob"));
        assert_eq!(resume.mode, RESUME_MODE_UNKNOWN);
        assert!(resume.delta.is_none() && resume.resync.is_none());
        assert!(!resume.delta_omitted_by_budget);
        assert_eq!(resume.adoption.reason.as_deref(), Some("wrong-holder"));
        assert_eq!(resume.briefing.objective.title, "Work");
        // Classification without any capsule is unknown, never delta.
        let (mode, omitted) = classify_resume_mode(None, true);
        assert_eq!(mode, RESUME_MODE_UNKNOWN);
        assert!(!omitted);
    }

    fn push_ref(state: PushRefState, expected: &str, previous: &str) -> PushRefPublication {
        PushRefPublication {
            local_ref: "HEAD".to_string(),
            remote_ref: "refs/heads/feature/x".to_string(),
            expected_commit: expected.to_string(),
            previous_remote_commit: previous.to_string(),
            state,
            confirmed_by: None,
            provider_event_ids: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn pre_push_refs_parse_real_and_flattened_forms() {
        let real = parse_pre_push_refs(
            "HEAD\tabc123\trefs/heads/feature/x\t0000000000000000000000000000000000000000\nrefs/heads/y\tdef456\trefs/heads/y\t999\n",
        );
        assert!(real.diagnostics.is_empty(), "{real:?}");
        assert_eq!(real.refs.len(), 2);
        assert_eq!(real.refs[0].remote_ref, "refs/heads/feature/x");
        assert_eq!(real.refs[0].local_commit, "abc123");
        assert_eq!(real.refs[1].previous_remote_commit, "999");

        let flat = parse_pre_push_refs(
            "HEAD abc123 refs/heads/feature/x 0000000000000000000000000000000000000000;refs/heads/y def456 refs/heads/y 999",
        );
        assert_eq!(flat.refs, real.refs);

        let malformed = parse_pre_push_refs("HEAD only-two-fields\nHEAD a refs/heads/z 0");
        assert_eq!(malformed.refs.len(), 1);
        assert_eq!(malformed.diagnostics.len(), 1);
    }

    #[test]
    fn push_attempt_identity_converges_across_provenances() {
        let refs = vec![PushRefRequest {
            local_ref: "HEAD".to_string(),
            local_commit: "abc123".to_string(),
            remote_ref: "refs/heads/feature/x".to_string(),
            previous_remote_commit: "previous-sha".to_string(),
        }];
        let with_previous = push_attempt_id("locator-digest", &refs);
        let mut without_previous = refs.clone();
        without_previous[0].previous_remote_commit = String::new();
        without_previous[0].local_ref = "refs/heads/other".to_string();
        assert_eq!(
            with_previous,
            push_attempt_id("locator-digest", &without_previous)
        );
        assert_ne!(with_previous, push_attempt_id("other-locator", &refs));
    }

    #[test]
    fn requested_push_starts_every_ref_requested() {
        let publication = requested_push_publication(
            Some("origin".to_string()),
            Some("file:///tmp/bare.git".to_string()),
            "locator-digest".to_string(),
            Some("feature/x".to_string()),
            Some("/wt".to_string()),
            Some("/clone/.git".to_string()),
            Some("digest-1".to_string()),
            vec![
                PushRefRequest {
                    local_ref: "HEAD".to_string(),
                    local_commit: "bbb".to_string(),
                    remote_ref: "refs/heads/b".to_string(),
                    previous_remote_commit: "000".to_string(),
                },
                PushRefRequest {
                    local_ref: "HEAD".to_string(),
                    local_commit: "aaa".to_string(),
                    remote_ref: "refs/heads/a".to_string(),
                    previous_remote_commit: "000".to_string(),
                },
            ],
        );
        assert_eq!(
            publication.state_of("refs/heads/a"),
            Some(PushRefState::Requested)
        );
        assert_eq!(
            publication.state_of("refs/heads/b"),
            Some(PushRefState::Requested)
        );
        assert_eq!(
            publication.refs[0].remote_ref, "refs/heads/a",
            "refs sorted by remote ref"
        );
    }

    #[test]
    fn remote_observation_confirms_and_unchanged_proves_rejection() {
        let mut record = push_ref(PushRefState::Requested, "abc", "prev");
        assert!(transition_push_ref(
            &mut record,
            &PushEvidence::RemoteReferenceObserved {
                observed_commit: Some("abc".to_string()),
            }
        ));
        assert_eq!(record.state, PushRefState::Confirmed);
        assert_eq!(
            record.confirmed_by.as_deref(),
            Some(PUSH_CONFIRMED_BY_REMOTE_REFERENCE)
        );
        // Repeating the same observation is a no-op.
        assert!(!transition_push_ref(
            &mut record,
            &PushEvidence::RemoteReferenceObserved {
                observed_commit: Some("abc".to_string()),
            }
        ));

        let mut unchanged = push_ref(PushRefState::Requested, "abc", "prev");
        assert!(transition_push_ref(
            &mut unchanged,
            &PushEvidence::RemoteReferenceObserved {
                observed_commit: Some("prev".to_string()),
            }
        ));
        assert_eq!(unchanged.state, PushRefState::Rejected);
        // Positive proof later overrides the earlier inference.
        assert!(transition_push_ref(
            &mut unchanged,
            &PushEvidence::RemoteReferenceObserved {
                observed_commit: Some("abc".to_string()),
            }
        ));
        assert_eq!(unchanged.state, PushRefState::Confirmed);
    }

    #[test]
    fn transport_failure_is_unknown_never_success() {
        let mut record = push_ref(PushRefState::Requested, "abc", "prev");
        assert!(transition_push_ref(
            &mut record,
            &PushEvidence::TransportFailure {
                detail: "timed out after 15s".to_string(),
            }
        ));
        assert_eq!(record.state, PushRefState::Unknown);
        // A later definitive query still reconciles the same record.
        assert!(transition_push_ref(
            &mut record,
            &PushEvidence::RemoteReferenceObserved {
                observed_commit: Some("abc".to_string()),
            }
        ));
        assert_eq!(record.state, PushRefState::Confirmed);
        // And a later transport failure never downgrades proof.
        assert!(!transition_push_ref(
            &mut record,
            &PushEvidence::TransportFailure {
                detail: "timed out".to_string(),
            }
        ));
        assert_eq!(record.state, PushRefState::Confirmed);
    }

    #[test]
    fn provider_events_require_authentication_and_deduplicate() {
        let mut record = push_ref(PushRefState::Requested, "abc", "prev");
        assert!(!transition_push_ref(
            &mut record,
            &PushEvidence::ProviderPushEvent {
                event_id: "evt-1".to_string(),
                commit: "abc".to_string(),
                authenticated: false,
            }
        ));
        assert_eq!(record.state, PushRefState::Requested);
        assert!(record.provider_event_ids.is_empty());

        assert!(transition_push_ref(
            &mut record,
            &PushEvidence::ProviderPushEvent {
                event_id: "evt-1".to_string(),
                commit: "abc".to_string(),
                authenticated: true,
            }
        ));
        assert_eq!(record.state, PushRefState::Confirmed);
        assert_eq!(
            record.confirmed_by.as_deref(),
            Some(PUSH_CONFIRMED_BY_PROVIDER_EVENT)
        );

        // A repeated webhook delivery changes and records nothing.
        let diagnostics_before = record.diagnostics.len();
        assert!(!transition_push_ref(
            &mut record,
            &PushEvidence::ProviderPushEvent {
                event_id: "evt-1".to_string(),
                commit: "abc".to_string(),
                authenticated: true,
            }
        ));
        assert_eq!(record.provider_event_ids, vec!["evt-1".to_string()]);
        assert_eq!(record.diagnostics.len(), diagnostics_before);

        // A mismatched commit never confirms.
        let mut other = push_ref(PushRefState::Requested, "abc", "prev");
        assert!(!transition_push_ref(
            &mut other,
            &PushEvidence::ProviderPushEvent {
                event_id: "evt-2".to_string(),
                commit: "different".to_string(),
                authenticated: true,
            }
        ));
        assert_eq!(other.state, PushRefState::Requested);
    }

    #[test]
    fn remote_rejection_is_distinct_from_unknown() {
        let mut record = push_ref(PushRefState::Requested, "abc", "prev");
        assert!(transition_push_ref(
            &mut record,
            &PushEvidence::RemoteRejection {
                detail: "non-fast-forward".to_string(),
            }
        ));
        assert_eq!(record.state, PushRefState::Rejected);
        assert_ne!(record.state.as_str(), PushRefState::Unknown.as_str());

        // Rejection never downgrades an already confirmed ref.
        let mut confirmed = push_ref(PushRefState::Confirmed, "abc", "prev");
        assert!(!transition_push_ref(
            &mut confirmed,
            &PushEvidence::RemoteRejection {
                detail: "late refusal".to_string(),
            }
        ));
        assert_eq!(confirmed.state, PushRefState::Confirmed);
    }

    #[test]
    fn only_confirmed_refs_integrate_and_only_via_merge() {
        let mut requested = push_ref(PushRefState::Requested, "abc", "prev");
        assert!(!transition_push_ref(
            &mut requested,
            &PushEvidence::MergeObserved { integrated: true }
        ));
        assert_eq!(requested.state, PushRefState::Requested);

        let mut confirmed = push_ref(PushRefState::Confirmed, "abc", "prev");
        assert!(!transition_push_ref(
            &mut confirmed,
            &PushEvidence::MergeObserved { integrated: false }
        ));
        assert_eq!(confirmed.state, PushRefState::Confirmed);
        assert!(transition_push_ref(
            &mut confirmed,
            &PushEvidence::MergeObserved { integrated: true }
        ));
        assert_eq!(confirmed.state, PushRefState::Integrated);
    }

    #[test]
    fn deletion_confirms_only_when_the_ref_is_absent() {
        let zero = "0".repeat(40);
        let mut still_present = push_ref(PushRefState::Requested, &zero, "prev");
        assert!(transition_push_ref(
            &mut still_present,
            &PushEvidence::RemoteReferenceObserved {
                observed_commit: Some("prev".to_string()),
            }
        ));
        assert_eq!(still_present.state, PushRefState::Rejected);
        let mut record = push_ref(PushRefState::Requested, &zero, "prev");
        assert!(transition_push_ref(
            &mut record,
            &PushEvidence::RemoteReferenceObserved {
                observed_commit: None,
            }
        ));
        assert_eq!(record.state, PushRefState::Confirmed);
    }

    fn history_operation(
        id: &str,
        sequence: u64,
        scope: &str,
        previous: Option<&str>,
        current: Option<&str>,
    ) -> HistoryOperationInput {
        HistoryOperationInput {
            operation_id: id.to_string(),
            receipt_id: Some(format!("rcpt-{id}")),
            sequence,
            scope: scope.to_string(),
            field: "acceptance_criteria".to_string(),
            revision_before: "rev-1".to_string(),
            revision_after: "rev-2".to_string(),
            previous_text: previous.map(str::to_string),
            current_text: current.map(str::to_string),
            previous_checked: previous.map(|_| false),
            current_checked: current.map(|_| true),
        }
    }

    #[test]
    fn field_history_attributes_only_inside_authorized_scope() {
        let operations = vec![
            history_operation("op-in", 2, "acme/proj", Some("old text"), Some("new text")),
            history_operation(
                "op-out",
                1,
                "other/proj",
                Some("secret old"),
                Some("secret new"),
            ),
        ];
        let inside = build_field_history(&operations, &["acme/proj".to_string()])
            .expect("authorized session builds history");
        assert_eq!(inside.status, HISTORY_PRESENT);
        assert_eq!(inside.withheld_operations, 1);
        let hits = inside.entries_for_criterion_hash(&criterion_identity("new text"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].operation_id, "op-in");
        assert_eq!(hits[0].receipt_id.as_deref(), Some("rcpt-op-in"));
        assert_eq!(hits[0].revision_after, "rev-2");
        assert_eq!(
            hits[0].previous_criterion_hash.as_deref(),
            Some(criterion_identity("old text").as_str())
        );

        let outside = build_field_history(&operations, &["elsewhere".to_string()])
            .expect("foreign session builds an empty history");
        assert_eq!(outside.status, HISTORY_NOT_VISIBLE);
        assert!(outside.entries.is_empty());
        assert_eq!(outside.withheld_operations, 2);
        let encoded = serde_json::to_string(&outside).expect("encode history");
        for leaked in [
            "op-in",
            "op-out",
            "secret new",
            "new text",
            "rev-2",
            "rcpt-op-in",
        ] {
            assert!(!encoded.contains(leaked), "history leaked {leaked}");
        }
    }

    #[test]
    fn field_history_empty_slice_is_absent_not_not_visible() {
        let history = build_field_history(&[], &["acme/proj".to_string()])
            .expect("empty slice builds history");
        assert_eq!(history.status, HISTORY_ABSENT);
        assert_eq!(history.withheld_operations, 0);
    }

    #[test]
    fn field_history_invalid_input_is_typed_not_panicked() {
        let mut bad = history_operation("op-1", 1, "acme/proj", None, None);
        let error = build_field_history(std::slice::from_ref(&bad), &["acme/proj".to_string()])
            .expect_err("both texts absent is invalid");
        assert_eq!(error.code(), "INVALID_INPUT");
        bad.current_text = Some("text".to_string());
        bad.operation_id = " op-1".to_string();
        let error = build_field_history(std::slice::from_ref(&bad), &["acme/proj".to_string()])
            .expect_err("unclean operation id is invalid");
        assert_eq!(error, HistoryError::InvalidField("operationId"));
    }

    fn pending(id: &str, depends_on: &[&str]) -> PendingOperationInput {
        PendingOperationInput {
            operation_id: id.to_string(),
            depends_on: depends_on.iter().map(|dep| dep.to_string()).collect(),
        }
    }

    #[test]
    fn batch_plan_publishes_only_selected_and_warns_on_missing_dependency() {
        let pending_set = vec![
            pending("op-a", &[]),
            pending("op-b", &["op-a"]),
            pending("op-c", &["op-b"]),
        ];
        let blocked =
            plan_operation_batch(&pending_set, &["op-c".to_string()], &[]).expect("plan builds");
        assert_eq!(blocked.status, BATCH_BLOCKED_MISSING_DEPENDENCY);
        assert!(!blocked.publishable);
        assert_eq!(
            blocked.missing_dependencies,
            vec![MissingDependency {
                operation_id: "op-c".to_string(),
                depends_on: "op-b".to_string(),
            }]
        );
        assert_eq!(
            apply_operation_batch_plan(&pending_set, &blocked),
            Err(HistoryError::NotPublishable)
        );

        let ready =
            plan_operation_batch(&pending_set, &["op-b".to_string(), "op-a".to_string()], &[])
                .expect("ready plan builds");
        assert!(ready.publishable);
        assert_eq!(ready.status, BATCH_READY);
        assert_eq!(
            ready
                .publish
                .iter()
                .map(|op| op.operation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["op-a", "op-b"]
        );
        let (published, remaining) =
            apply_operation_batch_plan(&pending_set, &ready).expect("ready plan applies");
        assert_eq!(published, ready.publish);
        assert_eq!(remaining, vec![pending("op-c", &["op-b"])]);
        // The untouched pending set is not mutated by planning.
        assert_eq!(pending_set[2], pending("op-c", &["op-b"]));
    }

    #[test]
    fn batch_plan_unknown_selection_and_cycle_fail_closed() {
        let pending_set = vec![pending("op-a", &["op-b"]), pending("op-b", &["op-a"])];
        let error = plan_operation_batch(&pending_set, &["op-x".to_string()], &[])
            .expect_err("unknown selection fails closed");
        assert_eq!(error, HistoryError::UnknownOperation("op-x".to_string()));

        let cyclic =
            plan_operation_batch(&pending_set, &["op-a".to_string(), "op-b".to_string()], &[])
                .expect("cyclic plan builds as blocked");
        assert_eq!(cyclic.status, BATCH_BLOCKED_DEPENDENCY_CYCLE);
        assert!(!cyclic.publishable);
        assert_eq!(cyclic.cycle_operation_ids, vec!["op-a", "op-b"]);

        // A dependency already published satisfies the lot.
        let satisfied = plan_operation_batch(
            &[pending("op-a", &["op-base"])],
            &["op-a".to_string()],
            &["op-base".to_string()],
        )
        .expect("published dependency satisfies the lot");
        assert!(satisfied.publishable);
    }

    fn merge_task(title: &str, criteria: &[(&str, bool)]) -> MergeTask {
        MergeTask {
            title: title.to_string(),
            acceptance_criteria: criteria
                .iter()
                .map(|(text, checked)| MergeChecklistItem {
                    text: text.to_string(),
                    checked: *checked,
                })
                .collect(),
            ..MergeTask::default()
        }
    }

    #[test]
    fn draft_restore_recomputes_diff_and_conflicts_without_overwriting() {
        let base = merge_task("T", &[("A", false), ("B", false)]);
        let mut edited = base.clone();
        edited.acceptance_criteria[0].checked = true;
        let draft = save_recoverable_draft(
            "draft-1",
            "acme/proj",
            "rev-1",
            base.clone(),
            edited.clone(),
            NOW,
        )
        .expect("draft saves");

        // Clean restore at the same revision.
        let clean =
            restore_recoverable_draft(&draft, &base, "rev-1").expect("clean restore builds");
        assert_eq!(clean.status, DRAFT_RESTORE_CLEAN);
        assert!(
            clean
                .restored
                .expect("clean restore converges")
                .acceptance_criteria[0]
                .checked
        );
        assert!(!clean.overwrites_remote && !clean.overwrites_draft);

        // Remote moved and edited the same criterion the draft
        // checked: conflict, draft retained, remote untouched.
        let mut remote = base.clone();
        remote.acceptance_criteria[0].text = "A revised remotely".to_string();
        let conflicted =
            restore_recoverable_draft(&draft, &remote, "rev-2").expect("conflicted restore builds");
        assert_eq!(conflicted.status, DRAFT_RESTORE_CONFLICTS);
        assert!(conflicted.restored.is_none());
        assert_eq!(conflicted.conflicts.len(), 1);
        assert_eq!(conflicted.conflicts[0].field, "acceptance_criteria");
        assert_eq!(
            conflicted.conflicts[0].kind,
            crate::merge::MergeConflictKind::CriterionModified
        );
        assert_eq!(conflicted.retained_edited, edited);
        assert_eq!(draft.edited, edited);
        assert!(!conflicted.overwrites_remote && !conflicted.overwrites_draft);
        let criterion_diff = conflicted
            .diffs
            .iter()
            .find(|diff| diff.field == "acceptance_criteria")
            .expect("recalculated diff names the field");
        assert_eq!(criterion_diff.status, crate::merge::DiffStatus::Conflict);
        assert!(criterion_diff.merged.is_none());

        // Remote moved elsewhere only: rebase converges.
        let mut remote = base.clone();
        remote.title = "T remotely retitled".to_string();
        let rebased =
            restore_recoverable_draft(&draft, &remote, "rev-2").expect("rebased restore builds");
        assert_eq!(rebased.status, DRAFT_RESTORE_REBASED);
        let restored = rebased.restored.expect("rebased restore converges");
        assert_eq!(restored.title, "T remotely retitled");
        assert!(restored.acceptance_criteria[0].checked);
        assert!(rebased.conflicts.is_empty());
    }

    #[test]
    fn draft_restore_rejects_tampered_digest() {
        let base = merge_task("T", &[("A", false)]);
        let mut draft = save_recoverable_draft(
            "draft-1",
            "acme/proj",
            "rev-1",
            base.clone(),
            base.clone(),
            NOW,
        )
        .expect("draft saves");
        draft.digest = "0".repeat(64);
        let error = restore_recoverable_draft(&draft, &base, "rev-2")
            .expect_err("tampered draft is rejected");
        assert_eq!(error, HistoryError::InvalidField("digest"));
    }

    #[test]
    fn chronology_and_interventions_keep_stable_order_over_stale_evidence() {
        // AC1 characterization (HDB-150): editing a criterion moves
        // its evidence to history without accrediting the new text;
        // rebuilding over unchanged sources reproduces the same
        // chronology order and intervention tray.
        let input = base_input(
            "To Do",
            &["Holds!"],
            vec![support("ev-1", "Holds", NOW - 50)],
        );
        let first = build_dossier(input.clone());
        let second = build_dossier(input);
        assert_eq!(first.chronology, second.chronology);
        assert_eq!(first.interventions, second.interventions);
        assert_eq!(first.criteria, second.criteria);
        let chronology_kinds: Vec<&str> = first
            .chronology
            .iter()
            .map(|entry| entry.kind.as_str())
            .collect();
        assert_eq!(chronology_kinds, ["task-revision", "evidence-record"]);
        assert_eq!(first.chronology[1].reference_id, "ev-1");
        let intervention_kinds: Vec<&str> = first
            .interventions
            .iter()
            .map(|entry| entry.kind.as_str())
            .collect();
        assert_eq!(
            intervention_kinds,
            [INTERVENTION_EVIDENCE_STALE, INTERVENTION_EVIDENCE_PENDING]
        );
        let historical = first
            .criteria
            .iter()
            .find(|criterion| criterion.historical)
            .expect("historical group preserved");
        assert!(!historical.fulfilled_by_verified_support);
        assert!(historical.gaps.iter().any(|gap| gap.code == "stale"));
    }
}
