//! Adapter-assembled dossier inputs (HDB-150): what the caller
//! already authorized and derived; nothing is read here.

use serde::{Deserialize, Serialize};

use crate::claims::ClaimRecord;
use crate::context::ContextCapsule;
use crate::evidence::EvidenceReport;
use crate::execution::{ExecutionReceipt, ExecutionRequest};
use crate::extension::TaskIdentity;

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
