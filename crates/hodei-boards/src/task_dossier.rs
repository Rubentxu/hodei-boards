//! Work-dossier use cases shared by CLI and the local API
//! (HDB-42 / UX-04).
//!
//! Every rule (three planes, per-criterion gaps, chronology,
//! intervention tray, controls, handoff) lives in the pure
//! `hodei-boards-core::dossier` module. This adapter only
//! collects already-authorized data through the owning services:
//! the native task file, the AG-02 capsule builder (embedded
//! verbatim, never summarized), the AG-03 evidence report, the
//! INT-01 execution projections over the HST-02 journal, the
//! AG-01 claim record as a reference, and task questions with
//! their linked project decisions. Reading a dossier writes no
//! task byte, creates no claim and re-executes nothing; opening
//! the local journal may create its operational-state database
//! beside the project, exactly like the read-only execution
//! state surface, but no journal record is added by a read.
//!
//! Task transfer (HDB-88 / DIST-AG3) derives from this same
//! dossier: `handoff_local` projects the briefing a second
//! agent recovers without conversational history (objective,
//! linked decisions, open questions, pending interventions,
//! unfulfilled criteria, failed tests, confirmed-point
//! checkpoint and untouched reservation), and `resume_local`
//! rebuilds it against the capsule anchored at a supplied
//! checkpoint — delta when the base still anchors, resync full
//! capsule when it does not, rejection when the checkpoint is
//! foreign or invalid. Neither creates or moves a claim:
//! adoption of live operations is only assessed, never
//! granted, and always requires revalidation of holder and
//! generation before any effect.
//!
//! Split in HDB-192 by reason to change into private
//! submodules: `load` (authorized collection from the owning
//! services), `compose` (dossier assembly and the local
//! dossier coordination), `resume` (transfer handoff and
//! resume composition) and `render` (plain-text presentation
//! of the dossier and of the transfer/resume outcomes). This
//! facade keeps every original path, shared type and error;
//! CLI and local API callers keep consuming this surface
//! unchanged, and composition flows load -> compose ->
//! resume with render as a leaf, so no cycle is introduced.

use hodei_boards_core::{
    ContextCapsule, DossierDecisionInput, DossierExecutionInput, DossierQuestionInput,
    DossierTaskInput, EvidenceReport,
};

mod compose;
mod load;
mod render;
mod resume;
mod tabs;

pub use compose::{
    assemble_dossier, dossier_local, dossier_local_async, dossier_local_async_with_checkpoint,
    dossier_local_async_with_findings, dossier_local_with_findings,
};
pub use load::{
    capsule_local, capsule_local_with_checkpoint, claim_for, collect_executions, decision_inputs,
    decisions_with_known, evidence_for, hosted_identity, question_inputs, task_input,
    task_input_with_identity,
};
pub use render::{
    render_operational_cost_plain, render_plain, render_resume_plain, render_transfer_plain,
};
pub use resume::{handoff_local, handoff_local_async, resume_local, resume_local_async};
pub use tabs::{
    check_dossier_revision_guard, classify_and_stat_reference, dossier_tabs_local,
    list_task_attachments_metadata, list_task_references_metadata, ConversationTabView,
    DetailTabView, DossierEditView, DossierTab, DossierTabLoadOptions, DossierTabView,
    ExecutionTabView, ReferenceKind, RelationsTabView, TabChecklistItem, TabCommentItem,
    TabQuestionItem, TaskAttachmentEntry, TaskReferenceEntry,
};

/// Typed failure of a dossier request at the application seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DossierError {
    /// The task does not exist here or is withheld: one uniform
    /// absence, never an existence oracle across scopes.
    NotFound,
    /// An authorized source could not be read (sanitized).
    Io(String),
    /// A supplied transfer checkpoint is foreign or invalid
    /// (HDB-88): another account/source/task/incarnation, a
    /// malformed or tampered document, or a future issuance.
    /// The rejection carries no content from any scope; the
    /// caller may still fetch the authorized references or
    /// request a fresh full capsule without a checkpoint.
    CheckpointRejected(hodei_boards_core::CheckpointRejection),
}

impl std::fmt::Display for DossierError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("task not found"),
            Self::Io(message) => write!(f, "dossier source unavailable: {message}"),
            Self::CheckpointRejected(rejection) => {
                write!(f, "CHECKPOINT_REJECTED: {}", rejection.reason)
            }
        }
    }
}

impl std::error::Error for DossierError {}

/// Already-authorized parts of one dossier. The hosted gate
/// assembles these from its visibility-filtered corpus (with no
/// execution provider composed, declared unknown); the local
/// profile collects them from the owning services.
#[derive(Debug, Clone)]
pub struct DossierParts {
    /// Native task input.
    pub task: DossierTaskInput,
    /// Shared capsule verbatim, when built.
    pub capsule: Option<ContextCapsule>,
    /// Shared evidence report.
    pub evidence: EvidenceReport,
    /// Whether the evidence report was actually read.
    pub evidence_known: bool,
    /// Observed executions bound to the task.
    pub executions: Vec<DossierExecutionInput>,
    /// Whether the execution journal was readable.
    pub executions_known: bool,
    /// Explicitly requested missing execution ids (count).
    pub missing_request_count: usize,
    /// Current claim record as reference only.
    pub claim: Option<hodei_boards_core::ClaimRecord>,
    /// Whether the claim store was actually read.
    pub claim_known: bool,
    /// Task questions (answer state and links).
    pub questions: Vec<DossierQuestionInput>,
    /// Linked project decisions.
    pub decisions: Vec<DossierDecisionInput>,
    /// Whether the decision store was actually read.
    pub decisions_known: bool,
    /// External finding references read from caller-supplied
    /// producer documents (HDB-48), already parsed as
    /// references only.
    pub external_findings: Vec<hodei_boards_core::ExternalFindingInput>,
    /// Whether a findings document was actually read.
    pub external_findings_known: bool,
    /// Caller authorization over each operational-cost source
    /// (HDB-51): the hosted gate declares the execution journal
    /// not visible; the local profile declares every source
    /// visible. A withheld source reaches the pure builder only
    /// as this declaration, never as data.
    pub cost_access: hodei_boards_core::CostAccessInput,
    /// Whether the caller may emit executions here.
    pub may_request: bool,
    /// Whether a delivery adapter is composed here.
    pub adapter_offers_delivery: bool,
    /// Observation instant, Unix seconds.
    pub now_unix: i64,
}
