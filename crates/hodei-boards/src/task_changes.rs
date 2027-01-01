//! Change-proposal use cases shared by CLI, MCP and the API (HDB-34 / AG-04).
//!
//! Preview and apply run the same edit validation and scope: preview
//! calls `preview_edit_task_with_visible_ids` (no locks, no writes, no
//! claims reserved) and apply re-runs `edit_task_with_visible_ids` with
//! the same stored edit, frozen timestamp and expected revision. Every
//! effect is reported per item with a receipt; retries reuse confirmed
//! receipts and reconcile a lost response by operation identity before
//! repeating any effect. A conflict preserves the proposed candidate in
//! the sidecar store and exposes original, proposed and current state
//! so the person can redo the proposal.
//!
//! Distributed integration (HDB-75 / DIST-SYN3) layers a three-way
//! field merge over the same previews: common base (the previewed
//! original), local candidate (the previewed proposal) and observed
//! remote (the current file, or the latest staged snapshot folded
//! from the sync staging store). Compatible field changes converge
//! into a new merged preview; divergent fields are explained per
//! field with their three versions and never resolved by wall-clock
//! time. Dependent conflicts (delete versus edit, dependency
//! cycles, acceptance of a modified criterion) retain only the
//! affected task while independent tasks keep advancing. Resolving
//! a field mints a new preview bound to the last observed remote
//! revision, and publishing it revalidates that revision
//! conditionally: a second race preserves the candidate without
//! overwriting the newer remote state. Rejected proposals stay in
//! the sidecar store as evidence.
//!
//! Versioned multi-task planning proposals (HDB-92 / DIST-PLAN1)
//! compose over the same preview binding: a plan proposal fixes
//! the base revision of every targeted task (the zero revision
//! for a proposed creation), shows the logical diff and impact of
//! creations, edits and dependencies, and reports dependency
//! cycles and duplicate candidates against the board without
//! mutating any task file and without any physical branch. The
//! simulation is purely logical; applying a subset requires
//! dependency closure inside the subset (or against the current
//! board) and a still-current base revision, and a refusal keeps
//! the stored plan draft intact and reusable. Repeating a
//! confirmation reuses the stored per-item receipts and never
//! creates a task twice. Receipts and pending changes are exposed
//! per source; no global atomicity across sources is simulated.
//! Simulation and apply share one pure validation over an
//! in-memory board snapshot (HDB-119): it identifies the same
//! operations in dependency order, the same closure gaps and the
//! same cycles on the same revision, with no disk, receipt or
//! effect access; apply folds durable operation receipts into
//! the applied ledger before validating, so resuming after an
//! interruption never replays a confirmed operation.
//!
//! Both confirmation paths (direct apply and merged publish) share
//! one runner since HDB-136: preparation, persistence and the
//! per-item receipt are a single implementation, and only the
//! concrete effect differs (rerunning the stored edit versus
//! publishing the merged document). Conflict resolution stays
//! explicit in the merge/resolve previews; the shared receipt
//! never resolves a diverged item on its own.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::capabilities::{DescribeStatus, DiscoveryRequest, Permission, Surface};
use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::locks::{format_utc_seconds, sha256_hex};
use hodei_boards_backlog::mutate::{
    self, create_task_with_intent, create_task_with_visible_ids, publish_task_document,
    render_task_document, restore_task_document, CreateTaskInput, CreateTaskIntent, EditTaskInput,
    MutationError, Patch, TASK_CREATE_INTENT_OPERATION,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::{
    FileProposalStore, StoredConflict, StoredDraft, StoredOperation, StoredPreview,
    StoredPreviewItem, StoredResolution, WithdrawnProposal, PROPOSALS_SCHEMA_VERSION,
};
use hodei_boards_backlog::structured::TaskComment;
use hodei_boards_backlog::task::{self, ChecklistItem, Task};
use hodei_boards_core::{
    classify_sensitive, cyclic_dependencies, diff_fields, item_operation_id, merge_tasks,
    merge_tasks_with_resolutions, mint_preview_token, plan_sync_item, reconcile_pending,
    validate_preview_token, validate_preview_token_for_review, BatchReceipt, ClaimRecord,
    ClaimSnapshot, ConflictView, DiffStatus,
    EffectState, FieldConflict, ItemReceipt, MergeChecklistItem, MergeComment, MergeConflictKind,
    MergeOutcome, MergeSide, MergeTask, PreviewTargetBinding, ProposalBinding, ProposalError,
    Reconciliation, RemoteEvent, RemoteEventKind, SensitiveDecision, SyncItemDisposition,
    SyncItemOutcome, SyncPolicy, BASELINE_BATCH_CONTRACT, CHANGE_CAPABILITY, CODE_CLAIM_CHANGED,
    CODE_TASK_CHANGED, SYNC_POLICY_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

static PREVIEW_NONCE: AtomicU64 = AtomicU64::new(0);

/// Typed failures of the change-proposal use cases.
///
/// An `Err` aborts the whole run and produces no report; its stable
/// machine code is available via [`ChangeError::code`]. Per-item
/// failures inside a completed batch are not errors: they surface as
/// non-confirmed item receipts (rejected, failed or indeterminate)
/// in the returned report, alongside any `conflicts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeError {
    /// The request payload is invalid.
    Invalid(String),
    /// The preview token or target does not exist.
    NotFound(String),
    /// Shared proposal-contract failure (token, binding, claim).
    Proposal(ProposalError),
    /// Shared mutation failure from the edit pipeline.
    Mutation(MutationError),
    /// Sidecar storage failure (fail closed).
    Store(String),
}

impl ChangeError {
    /// Stable machine code for surfaces.
    #[must_use]
    pub fn code(&self) -> String {
        match self {
            Self::Invalid(_) => "INVALID_INPUT".to_string(),
            Self::NotFound(_) => "NOT_FOUND".to_string(),
            Self::Proposal(error) => error.code().to_string(),
            Self::Mutation(MutationError::TaskChanged { .. }) => CODE_TASK_CHANGED.to_string(),
            Self::Mutation(MutationError::IntentConflict { .. }) => {
                "CREATE_INTENT_CONFLICT".to_string()
            }
            Self::Mutation(MutationError::IntentIncomplete { .. }) => {
                "CREATE_INTENT_INCOMPLETE".to_string()
            }
            Self::Mutation(MutationError::NotFound { .. })
            | Self::Mutation(MutationError::InvalidId { .. }) => "NOT_FOUND".to_string(),
            Self::Mutation(MutationError::Ambiguous { .. }) => "AMBIGUOUS".to_string(),
            Self::Mutation(MutationError::Validation(_))
            | Self::Mutation(MutationError::FrontmatterReference { .. }) => {
                "VALIDATION".to_string()
            }
            Self::Mutation(MutationError::Lock(_)) => "LOCKED".to_string(),
            Self::Mutation(MutationError::Io { .. }) | Self::Mutation(MutationError::Parse(_)) => {
                "STORAGE".to_string()
            }
            Self::Store(_) => "STORE_UNAVAILABLE".to_string(),
        }
    }
}

impl fmt::Display for ChangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::NotFound(message) => write!(f, "{message} not found"),
            Self::Proposal(error) => error.fmt(f),
            Self::Mutation(error) => error.fmt(f),
            Self::Store(message) => write!(f, "proposal store unavailable: {message}"),
        }
    }
}

impl std::error::Error for ChangeError {}

impl From<ProposalError> for ChangeError {
    fn from(error: ProposalError) -> Self {
        Self::Proposal(error)
    }
}

impl From<MutationError> for ChangeError {
    fn from(error: MutationError) -> Self {
        Self::Mutation(error)
    }
}

/// Edit payload accepted by proposal previews. It mirrors the shared edit
/// input contract in camelCase and is stored verbatim so apply reruns the
/// exact same edit through the shared pipeline.
///
/// `due_date` and `milestone` are tri-state [`Patch`] values, so a
/// set-and-clear contradiction is unrepresentable in Rust. On the
/// wire the legacy value-plus-clear-flag pair is preserved for
/// stored previews and older clients; the pair is converted to a
/// patch exactly once when the edit is decoded (see
/// `ChangeEditWire`), and a contradictory pair is rejected there
/// with an explicit error instead of silently clearing. That
/// silent clear-wins precedence was the pre-HDB-351 behavior of
/// this surface only: the CLI direct edit already refused the
/// combination, and MCP/GUI direct edits express clear as a
/// single null, so no in-repo consumer depended on the precedence.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(try_from = "ChangeEditWire", into = "ChangeEditWire")]
pub struct ChangeEdit {
    /// Replacement title.
    pub title: Option<String>,
    /// Replacement description.
    pub description: Option<String>,
    /// Replacement status.
    pub status: Option<String>,
    /// Replacement assignee list (empty clears).
    pub assignee: Option<Vec<String>>,
    /// Replacement labels.
    pub labels: Option<Vec<String>>,
    /// Labels to add.
    pub add_labels: Vec<String>,
    /// Labels to remove.
    pub remove_labels: Vec<String>,
    /// Replacement priority.
    pub priority: Option<String>,
    /// Replacement type.
    pub task_type: Option<String>,
    /// Replacement project.
    pub project: Option<String>,
    /// Due date patch: keep, set a date, or clear it.
    pub due_date: Patch<String>,
    /// Milestone patch: keep, set a milestone, or clear it.
    pub milestone: Patch<String>,
    /// Replacement ordinal.
    pub ordinal: Option<i64>,
    /// Replacement dependencies.
    pub dependencies: Option<Vec<String>>,
    /// Dependencies to add.
    pub add_dependencies: Vec<String>,
    /// Dependencies to remove.
    pub remove_dependencies: Vec<String>,
    /// Replacement references.
    pub references: Option<Vec<String>>,
    /// References to add.
    pub add_references: Vec<String>,
    /// References to remove.
    pub remove_references: Vec<String>,
    /// Replacement documentation links.
    pub documentation: Option<Vec<String>>,
    /// Documentation links to add.
    pub add_documentation: Vec<String>,
    /// Documentation links to remove.
    pub remove_documentation: Vec<String>,
    /// Replacement modified files.
    pub modified_files: Option<Vec<String>>,
    /// Replacement acceptance criteria.
    pub acceptance_criteria_set: Option<Vec<String>>,
    /// Replacement acceptance criteria with explicit checked state.
    pub acceptance_criteria_items_set: Option<Vec<(String, bool)>>,
    /// Acceptance criteria to add.
    pub add_acceptance_criteria: Vec<String>,
    /// Acceptance criteria indexes to remove (1-based).
    pub remove_acceptance_criteria: Vec<usize>,
    /// Acceptance criteria indexes to check.
    pub check_acceptance_criteria: Vec<usize>,
    /// Acceptance criteria indexes to uncheck.
    pub uncheck_acceptance_criteria: Vec<usize>,
    /// Definition of Done items to add.
    pub add_definition_of_done: Vec<String>,
    /// Definition of Done indexes to remove.
    pub remove_definition_of_done: Vec<i64>,
    /// Definition of Done indexes to check.
    pub check_definition_of_done: Vec<i64>,
    /// Definition of Done indexes to uncheck.
    pub uncheck_definition_of_done: Vec<i64>,
    /// Replacement implementation plan.
    pub implementation_plan: Option<String>,
    /// Plan chunks to append.
    pub append_implementation_plan: Vec<String>,
    /// Clears the implementation plan.
    pub clear_implementation_plan: bool,
    /// Replacement implementation notes.
    pub implementation_notes: Option<String>,
    /// Notes chunks to append.
    pub append_implementation_notes: Vec<String>,
    /// Clears the implementation notes.
    pub clear_implementation_notes: bool,
    /// Replacement final summary.
    pub final_summary: Option<String>,
    /// Final summary chunks to append.
    pub append_final_summary: Vec<String>,
    /// Clears the final summary.
    pub clear_final_summary: bool,
    /// Comment bodies to append.
    pub comments_append: Vec<String>,
    /// Author recorded for appended comments.
    pub comment_author: Option<String>,
    /// Optional expected revision guard carried by the edit itself.
    pub expected_revision: Option<String>,
}

/// Legacy wire shape of [`ChangeEdit`]: the pre-HDB-351 field pair
/// (`dueDate` plus `clearDueDate`, `milestone` plus
/// `clearMilestone`) that stored previews, stored plans and older
/// SDK/MCP/HTTP clients already speak. Serialization emits this
/// same pair, so stored documents stay readable across the
/// refactor; deserialization converts each pair into one
/// [`Patch`] exactly once, here at the border. A pair carrying
/// both a value and the clear flag is ambiguous and is rejected:
/// before HDB-351 the clear flag silently won on this surface,
/// while the CLI direct edit refused the combination outright.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ChangeEditWire {
    title: Option<String>,
    description: Option<String>,
    status: Option<String>,
    assignee: Option<Vec<String>>,
    labels: Option<Vec<String>>,
    add_labels: Vec<String>,
    remove_labels: Vec<String>,
    priority: Option<String>,
    task_type: Option<String>,
    project: Option<String>,
    due_date: Option<String>,
    clear_due_date: bool,
    milestone: Option<String>,
    clear_milestone: bool,
    ordinal: Option<i64>,
    dependencies: Option<Vec<String>>,
    add_dependencies: Vec<String>,
    remove_dependencies: Vec<String>,
    references: Option<Vec<String>>,
    add_references: Vec<String>,
    remove_references: Vec<String>,
    documentation: Option<Vec<String>>,
    add_documentation: Vec<String>,
    remove_documentation: Vec<String>,
    modified_files: Option<Vec<String>>,
    acceptance_criteria_set: Option<Vec<String>>,
    acceptance_criteria_items_set: Option<Vec<(String, bool)>>,
    add_acceptance_criteria: Vec<String>,
    remove_acceptance_criteria: Vec<usize>,
    check_acceptance_criteria: Vec<usize>,
    uncheck_acceptance_criteria: Vec<usize>,
    add_definition_of_done: Vec<String>,
    remove_definition_of_done: Vec<i64>,
    check_definition_of_done: Vec<i64>,
    uncheck_definition_of_done: Vec<i64>,
    implementation_plan: Option<String>,
    append_implementation_plan: Vec<String>,
    clear_implementation_plan: bool,
    implementation_notes: Option<String>,
    append_implementation_notes: Vec<String>,
    clear_implementation_notes: bool,
    final_summary: Option<String>,
    append_final_summary: Vec<String>,
    clear_final_summary: bool,
    comments_append: Vec<String>,
    comment_author: Option<String>,
    expected_revision: Option<String>,
}

/// Splits one patch back into the legacy wire pair.
fn patch_wire_parts(patch: &Patch<String>) -> (Option<String>, bool) {
    match patch {
        Patch::Keep => (None, false),
        Patch::Set(value) => (Some(value.clone()), false),
        Patch::Clear => (None, true),
    }
}

/// Converts one legacy wire pair into a patch, refusing the
/// contradictory value-plus-clear combination.
fn patch_from_wire_parts(
    value: Option<String>,
    clear: bool,
    value_name: &str,
    clear_name: &str,
) -> Result<Patch<String>, String> {
    match (value, clear) {
        (Some(_), true) => Err(format!(
            "Cannot use {value_name} and {clear_name} together; pass a value or clear it, not both."
        )),
        (Some(value), false) => Ok(Patch::Set(value)),
        (None, true) => Ok(Patch::Clear),
        (None, false) => Ok(Patch::Keep),
    }
}

impl From<ChangeEdit> for ChangeEditWire {
    fn from(edit: ChangeEdit) -> Self {
        let (due_date, clear_due_date) = patch_wire_parts(&edit.due_date);
        let (milestone, clear_milestone) = patch_wire_parts(&edit.milestone);
        Self {
            title: edit.title,
            description: edit.description,
            status: edit.status,
            assignee: edit.assignee,
            labels: edit.labels,
            add_labels: edit.add_labels,
            remove_labels: edit.remove_labels,
            priority: edit.priority,
            task_type: edit.task_type,
            project: edit.project,
            due_date,
            clear_due_date,
            milestone,
            clear_milestone,
            ordinal: edit.ordinal,
            dependencies: edit.dependencies,
            add_dependencies: edit.add_dependencies,
            remove_dependencies: edit.remove_dependencies,
            references: edit.references,
            add_references: edit.add_references,
            remove_references: edit.remove_references,
            documentation: edit.documentation,
            add_documentation: edit.add_documentation,
            remove_documentation: edit.remove_documentation,
            modified_files: edit.modified_files,
            acceptance_criteria_set: edit.acceptance_criteria_set,
            acceptance_criteria_items_set: edit.acceptance_criteria_items_set,
            add_acceptance_criteria: edit.add_acceptance_criteria,
            remove_acceptance_criteria: edit.remove_acceptance_criteria,
            check_acceptance_criteria: edit.check_acceptance_criteria,
            uncheck_acceptance_criteria: edit.uncheck_acceptance_criteria,
            add_definition_of_done: edit.add_definition_of_done,
            remove_definition_of_done: edit.remove_definition_of_done,
            check_definition_of_done: edit.check_definition_of_done,
            uncheck_definition_of_done: edit.uncheck_definition_of_done,
            implementation_plan: edit.implementation_plan,
            append_implementation_plan: edit.append_implementation_plan,
            clear_implementation_plan: edit.clear_implementation_plan,
            implementation_notes: edit.implementation_notes,
            append_implementation_notes: edit.append_implementation_notes,
            clear_implementation_notes: edit.clear_implementation_notes,
            final_summary: edit.final_summary,
            append_final_summary: edit.append_final_summary,
            clear_final_summary: edit.clear_final_summary,
            comments_append: edit.comments_append,
            comment_author: edit.comment_author,
            expected_revision: edit.expected_revision,
        }
    }
}

impl TryFrom<ChangeEditWire> for ChangeEdit {
    type Error = String;

    fn try_from(wire: ChangeEditWire) -> Result<Self, Self::Error> {
        Ok(Self {
            title: wire.title,
            description: wire.description,
            status: wire.status,
            assignee: wire.assignee,
            labels: wire.labels,
            add_labels: wire.add_labels,
            remove_labels: wire.remove_labels,
            priority: wire.priority,
            task_type: wire.task_type,
            project: wire.project,
            due_date: patch_from_wire_parts(wire.due_date, wire.clear_due_date, "dueDate", "clearDueDate")?,
            milestone: patch_from_wire_parts(
                wire.milestone,
                wire.clear_milestone,
                "milestone",
                "clearMilestone",
            )?,
            ordinal: wire.ordinal,
            dependencies: wire.dependencies,
            add_dependencies: wire.add_dependencies,
            remove_dependencies: wire.remove_dependencies,
            references: wire.references,
            add_references: wire.add_references,
            remove_references: wire.remove_references,
            documentation: wire.documentation,
            add_documentation: wire.add_documentation,
            remove_documentation: wire.remove_documentation,
            modified_files: wire.modified_files,
            acceptance_criteria_set: wire.acceptance_criteria_set,
            acceptance_criteria_items_set: wire.acceptance_criteria_items_set,
            add_acceptance_criteria: wire.add_acceptance_criteria,
            remove_acceptance_criteria: wire.remove_acceptance_criteria,
            check_acceptance_criteria: wire.check_acceptance_criteria,
            uncheck_acceptance_criteria: wire.uncheck_acceptance_criteria,
            add_definition_of_done: wire.add_definition_of_done,
            remove_definition_of_done: wire.remove_definition_of_done,
            check_definition_of_done: wire.check_definition_of_done,
            uncheck_definition_of_done: wire.uncheck_definition_of_done,
            implementation_plan: wire.implementation_plan,
            append_implementation_plan: wire.append_implementation_plan,
            clear_implementation_plan: wire.clear_implementation_plan,
            implementation_notes: wire.implementation_notes,
            append_implementation_notes: wire.append_implementation_notes,
            clear_implementation_notes: wire.clear_implementation_notes,
            final_summary: wire.final_summary,
            append_final_summary: wire.append_final_summary,
            clear_final_summary: wire.clear_final_summary,
            comments_append: wire.comments_append,
            comment_author: wire.comment_author,
            expected_revision: wire.expected_revision,
        })
    }
}

impl ChangeEdit {
    /// Converts the validated edit into the shared edit input. This
    /// is the single translation consumed by preview, plan
    /// simulation and both apply paths (direct and plan), so plan
    /// and write can never diverge on due_date/milestone meaning:
    /// the [`Patch`] was already validated once at the wire border
    /// (see `ChangeEditWire`), and persistence in `mutate` keeps
    /// its task lock and expected-revision check unchanged.
    #[must_use]
    pub fn to_edit_input(&self) -> EditTaskInput {
        EditTaskInput {
            title: self.title.clone(),
            description: self.description.clone(),
            status: self.status.clone(),
            assignee: self.assignee.clone(),
            labels: self.labels.clone(),
            add_labels: self.add_labels.clone(),
            remove_labels: self.remove_labels.clone(),
            priority: self.priority.clone(),
            task_type: self.task_type.clone(),
            project: self.project.clone(),
            due_date: self.due_date.clone(),
            milestone: self.milestone.clone(),
            ordinal: self.ordinal,
            dependencies: self.dependencies.clone(),
            add_dependencies: self.add_dependencies.clone(),
            remove_dependencies: self.remove_dependencies.clone(),
            references: self.references.clone(),
            add_references: self.add_references.clone(),
            remove_references: self.remove_references.clone(),
            documentation: self.documentation.clone(),
            add_documentation: self.add_documentation.clone(),
            remove_documentation: self.remove_documentation.clone(),
            modified_files: self.modified_files.clone(),
            acceptance_criteria_set: self.acceptance_criteria_set.clone(),
            acceptance_criteria_items_set: self.acceptance_criteria_items_set.clone(),
            add_acceptance_criteria: self.add_acceptance_criteria.clone(),
            remove_acceptance_criteria: self.remove_acceptance_criteria.clone(),
            check_acceptance_criteria: self.check_acceptance_criteria.clone(),
            uncheck_acceptance_criteria: self.uncheck_acceptance_criteria.clone(),
            add_definition_of_done: self.add_definition_of_done.clone(),
            remove_definition_of_done: self.remove_definition_of_done.clone(),
            check_definition_of_done: self.check_definition_of_done.clone(),
            uncheck_definition_of_done: self.uncheck_definition_of_done.clone(),
            implementation_plan: self.implementation_plan.clone(),
            append_implementation_plan: self.append_implementation_plan.clone(),
            clear_implementation_plan: self.clear_implementation_plan,
            implementation_notes: self.implementation_notes.clone(),
            append_implementation_notes: self.append_implementation_notes.clone(),
            clear_implementation_notes: self.clear_implementation_notes,
            final_summary: self.final_summary.clone(),
            append_final_summary: self.append_final_summary.clone(),
            clear_final_summary: self.clear_final_summary,
            comments_append: self.comments_append.clone(),
            comment_author: self.comment_author.clone(),
            ask_question: None,
            answer_question: None,
            question_link: None,
            extension: None,
            expected_revision: self.expected_revision.clone(),
            frozen_updated_date: None,
        }
    }
}

/// One target requested in a preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewItemRequest {
    /// Visible task identifier targeted.
    pub task_id: String,
    /// Edit payload to preview.
    pub edit: ChangeEdit,
}

/// Source of current claim records for a coordination scope.
pub trait ClaimSource {
    /// Current claim record of one task scope, if any.
    fn current_claim(&self, task_id: &str) -> Result<Option<ClaimRecord>, String>;
}

/// File-profile claim reader.
pub struct FileClaimSource {
    store: FileClaimStore,
}

impl FileClaimSource {
    /// Builds a claim source for one project.
    #[must_use]
    pub fn for_project(project: &ProjectContext) -> Self {
        Self {
            store: FileClaimStore::for_project(project),
        }
    }
}

impl ClaimSource for FileClaimSource {
    fn current_claim(&self, task_id: &str) -> Result<Option<ClaimRecord>, String> {
        self.store
            .current(task_id)
            .map_err(|error| error.to_string())
    }
}

/// Preloaded claim records (hosted profile reads them asynchronously
/// before invoking the shared synchronous use cases).
#[derive(Debug, Clone, Default)]
pub struct PreloadedClaims {
    claims: BTreeMap<String, Option<ClaimRecord>>,
}

impl PreloadedClaims {
    /// Empty preload.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the claim observed for `task_id`.
    pub fn insert(&mut self, task_id: &str, record: Option<ClaimRecord>) {
        self.claims.insert(task_id.to_string(), record);
    }
}

impl ClaimSource for PreloadedClaims {
    fn current_claim(&self, task_id: &str) -> Result<Option<ClaimRecord>, String> {
        Ok(self.claims.get(task_id).cloned().flatten())
    }
}

/// Machine code of an ambiguous destination refusal.
pub const CODE_AMBIGUOUS_DESTINATION: &str = "AMBIGUOUS_DESTINATION";
/// Machine code of a missing project destination.
pub const CODE_PROJECT_NOT_FOUND: &str = "PROJECT_NOT_FOUND";
/// Machine code of a failed project open after destination resolution.
pub const CODE_PROJECT_OPEN_FAILED: &str = "PROJECT_OPEN_FAILED";
/// Machine code of an incompatible catalog version negotiation.
pub const CODE_INCOMPATIBLE_VERSION: &str = "INCOMPATIBLE_VERSION";

/// Typed failures of the SDK destination and version gates
/// (HDB-90 / DIST-API2). These gates run before any write: an
/// ambiguous destination is refused here, never guessed, and an
/// unsupported catalog version is refused explicitly instead of
/// silently downgrading. Domain failures keep their
/// [`ChangeError`] code through the [`SdkError::Change`] variant.
#[derive(Debug)]
pub enum SdkError {
    /// Several incompatible projects contain the start directory
    /// and none was explicitly selected; carries every candidate
    /// root, nearest first. Nothing was opened or written.
    AmbiguousDestination {
        /// Candidate project roots that were refused.
        candidates: Vec<String>,
    },
    /// No project encloses the start directory.
    ProjectNotFound {
        /// Directory resolution started from.
        start: String,
    },
    /// The resolved project could not be opened.
    Open(String),
    /// The requested catalog version is not the supported one.
    IncompatibleVersion {
        /// Catalog version the caller requested.
        requested: u32,
        /// Catalog version this build serves.
        supported: u32,
    },
    /// Shared change-proposal failure, code preserved.
    Change(ChangeError),
}

impl SdkError {
    /// Stable machine code for surfaces.
    #[must_use]
    pub fn code(&self) -> String {
        match self {
            Self::AmbiguousDestination { .. } => CODE_AMBIGUOUS_DESTINATION.to_string(),
            Self::ProjectNotFound { .. } => CODE_PROJECT_NOT_FOUND.to_string(),
            Self::Open(_) => CODE_PROJECT_OPEN_FAILED.to_string(),
            Self::IncompatibleVersion { .. } => CODE_INCOMPATIBLE_VERSION.to_string(),
            Self::Change(error) => error.code(),
        }
    }
}

impl fmt::Display for SdkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AmbiguousDestination { candidates } => write!(
                f,
                "ambiguous destination; {} project candidates match: {}",
                candidates.len(),
                candidates.join(", ")
            ),
            Self::ProjectNotFound { start } => {
                write!(f, "no project found from {start}")
            }
            Self::Open(message) => write!(f, "project open failed: {message}"),
            Self::IncompatibleVersion {
                requested,
                supported,
            } => write!(
                f,
                "incompatible catalog version {requested}; supported version is {supported}"
            ),
            Self::Change(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SdkError {}

impl From<ChangeError> for SdkError {
    fn from(error: ChangeError) -> Self {
        Self::Change(error)
    }
}

/// Resolves the unique project destination for `start` without
/// opening anything for writing. An ambiguous start (several
/// enclosing projects, none explicitly selected) fails with
/// [`SdkError::AmbiguousDestination`] before any project is
/// opened, so no SDK write can land in a guessed destination.
pub fn resolve_destination(start: &std::path::Path) -> Result<PathBuf, SdkError> {
    let explanation = hodei_boards_backlog::project::explain_project_resolution(start)
        .map_err(|error| SdkError::Open(error.to_string()))?;
    if explanation.ambiguous {
        return Err(SdkError::AmbiguousDestination {
            candidates: explanation
                .candidates
                .iter()
                .map(|candidate| candidate.root.clone())
                .collect(),
        });
    }
    match explanation.selected_root {
        Some(root) if !root.is_empty() => Ok(PathBuf::from(root)),
        _ => Err(SdkError::ProjectNotFound {
            start: start.display().to_string(),
        }),
    }
}

/// Opens the unique project at `start` for writing, after the
/// destination gate of [`resolve_destination`]. The gate is
/// read-only: when it refuses, no project was opened and no
/// configuration migration or other write happened.
pub fn open_destination(start: &std::path::Path) -> Result<ProjectContext, SdkError> {
    let root = resolve_destination(start)?;
    ProjectContext::open(&root).map_err(|error| SdkError::Open(error.to_string()))
}

/// Negotiates the capability catalog version explicitly: only the
/// served version is agreed; any other requested version fails
/// with [`SdkError::IncompatibleVersion`] instead of silently
/// downgrading to a contract the caller did not ask for.
pub fn negotiate_catalog_version(requested: u32) -> Result<u32, SdkError> {
    let supported = crate::capabilities::CATALOG_SCHEMA_VERSION;
    if requested == supported {
        Ok(requested)
    } else {
        Err(SdkError::IncompatibleVersion {
            requested,
            supported,
        })
    }
}

/// Schema version of the versioned recipe documents (HDB-102 /
/// DIST-RCP1). The TypeScript client mirrors this constant from the
/// generator, so a recipe document always declares the recipe
/// contract version it was produced under.
pub const RECIPE_SCHEMA_VERSION: u32 = 1;
/// Machine code of a required capability that is not available to
/// the recipe caller (absent or denied, with the describe reason).
pub const CODE_CAPABILITY_UNAVAILABLE: &str = "CAPABILITY_UNAVAILABLE";
/// Machine code of a preview token presented to a project or actor
/// binding other than the one that issued it. A recipe confirmation
/// never crosses projects: authority on project A writes nothing
/// in project B.
pub const CODE_FOREIGN_PREVIEW: &str = "FOREIGN_PREVIEW";
/// Capability a recipe preview requires by default.
pub const RECIPE_PREVIEW_CAPABILITY: &str = "change.preview";
/// Capability a recipe confirmation requires by default.
pub const RECIPE_APPLY_CAPABILITY: &str = "change.apply";

/// Typed failures of the versioned recipe use cases (HDB-102 /
/// DIST-RCP1). The recipe composes the destination and version
/// gates of [`SdkError`], the capability verdicts of the API1
/// catalog and the change-proposal path of [`preview_changes`] /
/// [`apply_change`]; it re-decides no permission, destination or
/// merge rule of its own. Domain failures keep their
/// [`ChangeError`] code through the [`RecipeError::Change`] variant.
#[derive(Debug)]
pub enum RecipeError {
    /// An explicit recipe input is missing or malformed (actor,
    /// project root, token, items). Nothing was opened or written.
    Invalid(String),
    /// Shared SDK destination/version gate failure, code preserved
    /// (`AMBIGUOUS_DESTINATION`, `INCOMPATIBLE_VERSION`, ...).
    Sdk(SdkError),
    /// A required capability is absent or denied for this caller.
    /// Carries the capability identifier plus the describe status
    /// and machine reason so the refusal explains itself; the
    /// recipe stops before minting or applying anything.
    CapabilityUnavailable {
        /// Required capability that is not available.
        capability: String,
        /// Describe status: `absent` or `denied`.
        status: String,
        /// Describe reason, for example `unknown-capability`,
        /// `not-on-surface`, `hosted-profile` or
        /// `permission-denied`.
        reason: String,
    },
    /// The preview token was not issued by the explicitly selected
    /// project binding: it is absent from this project's proposal
    /// store, or its stored binding names another scope, tenant or
    /// actor. Confirmation refuses before any write, so a token
    /// minted under project A never applies in project B.
    ForeignPreview {
        /// Coordination scope of the explicitly selected project.
        project_scope: String,
        /// Coordination scope stored in the preview binding, when
        /// the token exists in this project's store at all.
        preview_scope: Option<String>,
        /// Human-readable refusal motive.
        reason: String,
    },
    /// Shared change-proposal failure, code preserved.
    Change(ChangeError),
}

impl RecipeError {
    /// Stable machine code for surfaces.
    #[must_use]
    pub fn code(&self) -> String {
        match self {
            Self::Invalid(_) => "INVALID_INPUT".to_string(),
            Self::Sdk(error) => error.code(),
            Self::CapabilityUnavailable { .. } => CODE_CAPABILITY_UNAVAILABLE.to_string(),
            Self::ForeignPreview { .. } => CODE_FOREIGN_PREVIEW.to_string(),
            Self::Change(error) => error.code(),
        }
    }
}

impl fmt::Display for RecipeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::Sdk(error) => error.fmt(f),
            Self::CapabilityUnavailable {
                capability,
                status,
                reason,
            } => write!(
                f,
                "required capability {capability} is {status} ({reason}); recipe stopped before writing"
            ),
            Self::ForeignPreview {
                project_scope,
                preview_scope,
                reason,
            } => write!(
                f,
                "foreign preview refused for project scope {project_scope} (preview scope {}): {reason}",
                preview_scope.as_deref().unwrap_or("<none>")
            ),
            Self::Change(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RecipeError {}

impl From<SdkError> for RecipeError {
    fn from(error: SdkError) -> Self {
        Self::Sdk(error)
    }
}

impl From<ChangeError> for RecipeError {
    fn from(error: ChangeError) -> Self {
        Self::Change(error)
    }
}

/// Explicit inputs of one recipe preview (HDB-102). Version,
/// project root, actor and findings are caller-supplied fields:
/// nothing is inferred from the working directory, the
/// environment or a configuration discovery. `visible_ids` is the
/// already-authorized scope of the caller (the hosted CLA filter
/// of API3 supplies it in that profile); the recipe passes it
/// through unchanged and never widens it.
#[derive(Debug, Clone)]
pub struct RecipePreviewRequest {
    /// Catalog version negotiated explicitly before anything else.
    pub catalog_version: u32,
    /// Explicit project root: the unique destination gate opens
    /// exactly this project, and an ambiguous start refuses.
    pub project_root: PathBuf,
    /// Explicit actor identity bound into the preview token.
    pub actor: String,
    /// Authorized findings grouped as proposed edits, one per
    /// targeted task. The recipe only groups them into the shared
    /// preview; it writes nothing itself.
    pub items: Vec<PreviewItemRequest>,
    /// Capabilities the recipe requires. Empty selects the default
    /// (`change.preview`); any other list replaces it entirely.
    pub required_capabilities: Vec<String>,
    /// Surface the capability verdicts are evaluated on.
    pub surface: Option<Surface>,
    /// Permission the actor presents; `None` presents the full
    /// local set (read and write).
    pub presented_permission: Option<Permission>,
    /// Already-authorized visible scope, passed through to the
    /// shared preview unchanged; `None` is the local profile.
    pub visible_ids: Option<BTreeSet<String>>,
    /// Frozen instant (Unix seconds) bound into the preview.
    pub now_unix: i64,
}

/// Explicit inputs of one recipe confirmation (HDB-102). Confirming
/// revalidates the preview token against the binding of the
/// explicitly selected project before applying anything, so a
/// token issued by another project refuses as foreign.
#[derive(Debug, Clone)]
pub struct RecipeConfirmRequest {
    /// Catalog version negotiated explicitly before anything else.
    pub catalog_version: u32,
    /// Explicit project root whose preview store must hold the
    /// token; another project's token refuses as foreign.
    pub project_root: PathBuf,
    /// Explicit actor identity; must match the preview binding.
    pub actor: String,
    /// Preview token minted by [`preview_recipe`] for this project.
    pub token: String,
    /// Batch identity of this confirmation. `None` derives the
    /// deterministic identity from the token, so repeating the
    /// same confirmation reuses the single stored batch.
    pub batch_id: Option<String>,
    /// Capabilities the recipe requires. Empty selects the
    /// defaults (`change.preview` and `change.apply`).
    pub required_capabilities: Vec<String>,
    /// Surface the capability verdicts are evaluated on.
    pub surface: Option<Surface>,
    /// Permission the actor presents; `None` presents the full
    /// local set (read and write).
    pub presented_permission: Option<Permission>,
    /// Already-authorized visible scope, passed through unchanged.
    pub visible_ids: Option<BTreeSet<String>>,
    /// Instant (Unix seconds) recorded on new operation receipts.
    pub now_unix: i64,
}

/// Explicit inputs of one recipe receipts read (HDB-102): the
/// stored expedition of one confirmed batch, consulted under the
/// same explicit project and actor binding that issued it.
#[derive(Debug, Clone)]
pub struct RecipeReceiptsRequest {
    /// Catalog version negotiated explicitly before anything else.
    pub catalog_version: u32,
    /// Explicit project root holding the proposal store.
    pub project_root: PathBuf,
    /// Explicit actor identity; must match the preview binding.
    pub actor: String,
    /// Preview token whose batch receipts are consulted.
    pub token: String,
    /// Batch identity to consult; `None` derives it from the token
    /// exactly as confirmation does.
    pub batch_id: Option<String>,
    /// Unused for reads (kept explicit for envelope parity), the
    /// observation instant is not persisted by a read.
    pub now_unix: i64,
}

fn recipe_validate_explicit(actor: &str, project_root: &PathBuf) -> Result<(), RecipeError> {
    if actor.trim().is_empty() {
        return Err(RecipeError::Invalid(
            "actor is required: recipes never infer the actor".to_string(),
        ));
    }
    if project_root.as_os_str().is_empty() {
        return Err(RecipeError::Invalid(
            "projectRoot is required: recipes never infer the project from the environment"
                .to_string(),
        ));
    }
    Ok(())
}

fn recipe_required(requested: &[String], defaults: &[&str]) -> Vec<String> {
    if requested.is_empty() {
        defaults.iter().map(|value| (*value).to_string()).collect()
    } else {
        requested.to_vec()
    }
}

/// Evaluates every required capability against the versioned
/// catalog and fails on the first one that is not available,
/// carrying its describe status and reason. Runs before any
/// project is opened for the recipe step, so a missing capability
/// stops the recipe with no minted preview and no applied effect.
fn recipe_require_capabilities(
    required: &[String],
    actor: &str,
    surface: Option<Surface>,
    presented: Option<Permission>,
    catalog_version: u32,
) -> Result<Vec<Value>, RecipeError> {
    let mut discovery = DiscoveryRequest::new(crate::capabilities::current_profile());
    discovery.actor = Some(actor.to_string());
    discovery.presented = presented;
    discovery.surface = surface;
    discovery.version = catalog_version;
    let mut verdicts = Vec::with_capacity(required.len());
    for capability in required {
        let description = crate::capabilities::describe(capability, &discovery);
        if description.status != DescribeStatus::Available {
            return Err(RecipeError::CapabilityUnavailable {
                capability: capability.clone(),
                status: description.status.as_str().to_string(),
                reason: description.reason.to_string(),
            });
        }
        verdicts.push(json!({
            "id": capability,
            "status": description.status.as_str(),
            "reason": description.reason,
        }));
    }
    Ok(verdicts)
}

fn recipe_base_document(
    catalog_version: u32,
    project_root: &PathBuf,
    actor: &str,
    verdicts: Vec<Value>,
) -> Value {
    let resolved = std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.clone());
    json!({
        "recipeSchemaVersion": RECIPE_SCHEMA_VERSION,
        "catalogVersion": catalog_version,
        "projectRoot": resolved.display().to_string(),
        "actor": actor,
        "requiredCapabilities": verdicts,
    })
}

/// Proposed dependency edits of the grouped findings, in input
/// order. Only items whose edit touches dependencies appear, so
/// the preview envelope shows the dependency proposal next to the
/// changed fields without mutating anything.
fn recipe_proposed_dependencies(items: &[PreviewItemRequest]) -> Vec<Value> {
    items
        .iter()
        .filter_map(|item| {
            let edit = &item.edit;
            if edit.dependencies.is_none()
                && edit.add_dependencies.is_empty()
                && edit.remove_dependencies.is_empty()
            {
                return None;
            }
            let mut document = json!({
                "taskId": item.task_id,
                "add": edit.add_dependencies,
                "remove": edit.remove_dependencies,
            });
            if let Some(set) = &edit.dependencies {
                document["set"] = json!(set);
            }
            Some(document)
        })
        .collect()
}

/// Batch identity of a recipe confirmation: the explicit batch
/// when presented, otherwise the deterministic derivation from
/// the preview token. Repeating a confirmation with the same
/// inputs therefore addresses the same single stored batch.
#[must_use]
pub fn recipe_batch_id(token: &str, presented: Option<&str>) -> String {
    batch_id_for(token, presented)
}

/// Mints the reviewable proposal of one versioned recipe
/// (HDB-102 / DIST-RCP1) without mutating any task: the explicit
/// catalog version is negotiated, every required capability must
/// be available, the explicit project root passes the typed
/// destination gate, and only then does the shared preview run.
/// The returned envelope carries the capability verdicts, the
/// full preview document, a compact change summary and the
/// proposed dependency edits. The recipe itself writes nothing
/// beyond the proposal sidecar the shared preview always records.
pub fn preview_recipe(request: &RecipePreviewRequest) -> Result<Value, RecipeError> {
    recipe_validate_explicit(&request.actor, &request.project_root)?;
    negotiate_catalog_version(request.catalog_version)?;
    if request.items.is_empty() {
        return Err(RecipeError::Invalid(
            "at least one recipe finding is required".to_string(),
        ));
    }
    let required = recipe_required(&request.required_capabilities, &[RECIPE_PREVIEW_CAPABILITY]);
    let verdicts = recipe_require_capabilities(
        &required,
        &request.actor,
        request.surface,
        request.presented_permission,
        request.catalog_version,
    )?;
    let project = open_destination(&request.project_root)?;
    let binding = local_binding(&project, &request.actor);
    let claims = FileClaimSource::for_project(&project);
    let preview = preview_changes(
        &project,
        &binding,
        &request.items,
        &claims,
        request.now_unix,
        request.visible_ids.as_ref(),
    )?;
    let changes = preview
        .get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    json!({
                        "taskId": item.get("taskId"),
                        "expectedRevision": item.get("expectedRevision"),
                        "proposedRevision": item.get("proposedRevision"),
                        "changedFields": item.get("changedFields"),
                        "mutated": item.get("mutated"),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut document = recipe_base_document(
        request.catalog_version,
        &request.project_root,
        &request.actor,
        verdicts,
    );
    document["preview"] = preview;
    document["changes"] = json!(changes);
    document["proposedDependencies"] = json!(recipe_proposed_dependencies(&request.items));
    Ok(document)
}

/// Confirms one recipe proposal through the shared apply path
/// (HDB-102 / DIST-RCP1). The preview token must have been issued
/// by the explicitly selected project binding: a token absent
/// from this project's store, or bound to another scope, tenant
/// or actor, refuses as foreign before any write. Confirming the
/// same proposal twice addresses one batch (explicit or derived
/// from the token) and returns the same stored receipts.
pub fn confirm_recipe(request: &RecipeConfirmRequest) -> Result<Value, RecipeError> {
    recipe_validate_explicit(&request.actor, &request.project_root)?;
    if request.token.trim().is_empty() {
        return Err(RecipeError::Invalid(
            "preview token is required to confirm a recipe".to_string(),
        ));
    }
    negotiate_catalog_version(request.catalog_version)?;
    let required = recipe_required(
        &request.required_capabilities,
        &[RECIPE_PREVIEW_CAPABILITY, RECIPE_APPLY_CAPABILITY],
    );
    let verdicts = recipe_require_capabilities(
        &required,
        &request.actor,
        request.surface,
        request.presented_permission,
        request.catalog_version,
    )?;
    let project = open_destination(&request.project_root)?;
    let binding = local_binding(&project, &request.actor);
    let store = FileProposalStore::for_project(&project);
    let stored = store
        .load_preview(&request.token)
        .map_err(|error| RecipeError::Change(store_error(error)))?;
    match stored {
        None => {
            return Err(RecipeError::ForeignPreview {
                project_scope: binding.scope.clone(),
                preview_scope: None,
                reason: "preview token was not issued by this project; a recipe confirmation never crosses projects".to_string(),
            });
        }
        Some(preview) => {
            let foreign = preview.binding.tenant != binding.tenant
                || preview.binding.actor != binding.actor
                || preview.binding.scope != binding.scope;
            if foreign {
                let reason = if preview.binding.scope != binding.scope {
                    "preview token belongs to another project scope"
                } else {
                    "preview token belongs to another tenant or actor binding"
                };
                return Err(RecipeError::ForeignPreview {
                    project_scope: binding.scope.clone(),
                    preview_scope: Some(preview.binding.scope.clone()),
                    reason: reason.to_string(),
                });
            }
        }
    }
    let claims = FileClaimSource::for_project(&project);
    let applied = apply_change(
        &project,
        &request.token,
        &binding,
        request.batch_id.as_deref(),
        &claims,
        request.now_unix,
        request.visible_ids.as_ref(),
    )?;
    let batch_id = recipe_batch_id(&request.token, request.batch_id.as_deref());
    let receipt = applied.get("receipt").cloned().unwrap_or(Value::Null);
    let mut document = recipe_base_document(
        request.catalog_version,
        &request.project_root,
        &request.actor,
        verdicts,
    );
    document["token"] = json!(request.token);
    document["batchId"] = json!(batch_id);
    document["apply"] = applied;
    document["receipt"] = receipt;
    Ok(document)
}

/// Consults the stored receipts of one confirmed recipe batch
/// from the proposal expedition (HDB-102 / DIST-RCP1): the
/// preview is revalidated against the explicit binding, then
/// each item's operation record is read back by its stable
/// operation identity. The document reports per-item receipts
/// and, when every operation is stored, the recomputed batch
/// receipt with its counters; `complete` says whether the whole
/// batch expedition was found. A read writes nothing.
pub fn recipe_receipts(request: &RecipeReceiptsRequest) -> Result<Value, RecipeError> {
    recipe_validate_explicit(&request.actor, &request.project_root)?;
    if request.token.trim().is_empty() {
        return Err(RecipeError::Invalid(
            "preview token is required to consult recipe receipts".to_string(),
        ));
    }
    negotiate_catalog_version(request.catalog_version)?;
    let project = open_destination(&request.project_root)?;
    let binding = local_binding(&project, &request.actor);
    let store = FileProposalStore::for_project(&project);
    let preview = revalidate_preview(&store, &request.token, &binding)?;
    let batch_id = recipe_batch_id(&request.token, request.batch_id.as_deref());
    let mut items = Vec::with_capacity(preview.items.len());
    let mut receipts: Vec<ItemReceipt> = Vec::new();
    let mut complete = true;
    for item in &preview.items {
        let operation_id = item_operation_id(&batch_id, &item.task_id, &item.expected_revision);
        let operation = store
            .load_operation(&operation_id)
            .map_err(|error| RecipeError::Change(store_error(error)))?;
        let found = operation.is_some();
        let state = operation.as_ref().map(|record| record.state.clone());
        let receipt = operation
            .as_ref()
            .and_then(|record| record.receipt.clone().map(ItemReceipt::into_projected));
        if !found || receipt.is_none() {
            complete = false;
        }
        if let Some(receipt) = &receipt {
            receipts.push(receipt.clone());
        }
        items.push(json!({
            "taskId": item.task_id,
            "operationId": operation_id,
            "found": found,
            "state": state,
            "receipt": receipt,
        }));
    }
    let batch_receipt = if complete {
        serde_json::to_value(BatchReceipt::from_items(&batch_id, receipts)).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    Ok(json!({
        "recipeSchemaVersion": RECIPE_SCHEMA_VERSION,
        "catalogVersion": request.catalog_version,
        "projectRoot": std::fs::canonicalize(&request.project_root)
            .unwrap_or_else(|_| request.project_root.clone())
            .display()
            .to_string(),
        "actor": request.actor,
        "token": preview.token,
        "batchId": batch_id,
        "binding": preview.binding,
        "complete": complete,
        "items": items,
        "batchReceipt": batch_receipt,
    }))
}

/// Builds the local-profile binding of `actor` for this project.
#[must_use]
pub fn local_binding(project: &ProjectContext, actor: &str) -> ProposalBinding {
    let scope = std::fs::canonicalize(&project.backlog_path)
        .unwrap_or_else(|_| project.backlog_path.clone())
        .display()
        .to_string();
    ProposalBinding {
        tenant: "local".to_string(),
        actor: actor.trim().to_string(),
        scope,
    }
}

fn task_prefix(project: &ProjectContext) -> String {
    project
        .config
        .task_prefix
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "task".to_string())
}

struct TaskSnapshot {
    content: String,
    revision: String,
}

fn task_snapshot(
    project: &ProjectContext,
    task_id: &str,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<Option<(Task, TaskSnapshot)>, ChangeError> {
    let prefix = task_prefix(project);
    let tasks = task::load_tasks(project).map_err(|error| ChangeError::Store(error.to_string()))?;
    let Some(task) = tasks.into_iter().find(|candidate| {
        task::task_ids_equal(task_id, &candidate.id, &prefix)
            && visible_ids.is_none_or(|set| set.contains(&candidate.id))
    }) else {
        return Ok(None);
    };
    let Some(path) = task.file_path.clone() else {
        return Ok(None);
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ChangeError::Store(error.to_string())),
    };
    let revision = sha256_hex(&bytes);
    let content =
        String::from_utf8(bytes).map_err(|error| ChangeError::Store(error.to_string()))?;
    Ok(Some((task, TaskSnapshot { content, revision })))
}

fn preview_targets(preview: &StoredPreview) -> Vec<PreviewTargetBinding> {
    preview
        .items
        .iter()
        .map(|item| PreviewTargetBinding {
            task_id: item.task_id.clone(),
            expected_revision: item.expected_revision.clone(),
            proposed_sha256: item
                .proposed_revision
                .clone()
                .unwrap_or_else(|| item.expected_revision.clone()),
            claim: item.claim.clone(),
        })
        .collect()
}

fn store_error(error: impl fmt::Display) -> ChangeError {
    ChangeError::Store(error.to_string())
}

fn revalidate_preview(
    store: &FileProposalStore,
    token: &str,
    presented: &ProposalBinding,
) -> Result<StoredPreview, ChangeError> {
    presented.validate()?;
    let preview = store
        .load_preview(token)
        .map_err(store_error)?
        .ok_or_else(|| ChangeError::NotFound("preview".to_string()))?;
    let targets = preview_targets(&preview);
    validate_preview_token(token, &preview.binding, presented, &targets, &preview.nonce)?;
    Ok(preview)
}

fn save_candidate(
    store: &FileProposalStore,
    preview: &StoredPreview,
    item: &StoredPreviewItem,
    current_revision: Option<String>,
    reason: &str,
    now_unix: i64,
) -> Result<StoredDraft, ChangeError> {
    let content = item
        .proposed_content
        .clone()
        .unwrap_or_else(|| item.original_content.clone());
    let draft = StoredDraft {
        schema_version: PROPOSALS_SCHEMA_VERSION,
        draft_id: FileProposalStore::draft_id(&preview.token, &item.task_id, &content),
        token: preview.token.clone(),
        binding: preview.binding.clone(),
        task_id: item.task_id.clone(),
        proposed_content: content,
        expected_revision: item.expected_revision.clone(),
        current_revision,
        reason: reason.to_string(),
        preserved_at_unix: now_unix,
    };
    store.save_draft(&draft).map_err(store_error)?;
    Ok(draft)
}

fn preview_item_json(item: &StoredPreviewItem) -> Value {
    json!({
        "taskId": item.task_id,
        "expectedRevision": item.expected_revision,
        "proposedRevision": item.proposed_revision,
        "changedFields": item.changed_fields,
        "mutated": item.mutated,
        "original": item.original_content,
        "proposed": item.proposed_content,
        "claim": item.claim,
    })
}

/// Actor that originally proposed a preview (HDB-328 corrector):
/// the preserved original proposer after a local review take
/// re-bound the preview to a taker, otherwise the recorded
/// binding actor. `proposerActor` in the bandeja surfaces names
/// this original proposer; the current holder (taker) is the
/// binding actor.
fn original_proposer_actor(preview: &StoredPreview) -> &str {
    preview
        .previous_proposer_actor
        .as_deref()
        .unwrap_or(&preview.binding.actor)
}

fn preview_json(preview: &StoredPreview) -> Value {
    json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "token": preview.token,
        "binding": preview.binding,
        "proposerActor": original_proposer_actor(preview),
        "originalProposerActor": original_proposer_actor(preview),
        "previousProposerActor": preview.previous_proposer_actor,
        "previousToken": preview.previous_token,
        "replacedAtUnix": preview.replaced_at_unix,
        "createdAtUnix": preview.created_at_unix,
        "frozenUpdatedDate": preview.frozen_updated_date,
        "items": preview.items.iter().map(preview_item_json).collect::<Vec<_>>(),
    })
}

/// Mints a preview token over `items` and persists the preview in the
/// sidecar store. Shared by the edit preview and the SYN3 merge
/// previews so both bind tenant, actor, scope, targets and claims
/// identically.
fn mint_and_store_preview(
    project: &ProjectContext,
    binding: &ProposalBinding,
    stored_items: Vec<StoredPreviewItem>,
    now_unix: i64,
    frozen_updated_date: String,
) -> Result<StoredPreview, ChangeError> {
    let targets: Vec<PreviewTargetBinding> = stored_items
        .iter()
        .map(|item| PreviewTargetBinding {
            task_id: item.task_id.clone(),
            expected_revision: item.expected_revision.clone(),
            proposed_sha256: item
                .proposed_revision
                .clone()
                .unwrap_or_else(|| item.expected_revision.clone()),
            claim: item.claim.clone(),
        })
        .collect();
    let nonce_counter = PREVIEW_NONCE.fetch_add(1, Ordering::SeqCst);
    let nonce = format!("{now_unix}-{}-{nonce_counter}", std::process::id());
    let token = mint_preview_token(binding, &targets, &nonce)?;
    let preview = StoredPreview::new(
        token,
        nonce,
        binding.clone(),
        now_unix,
        frozen_updated_date,
        stored_items,
    );
    let store = FileProposalStore::for_project(project);
    store.save_preview(&preview).map_err(store_error)?;
    Ok(preview)
}

fn batch_id_for(token: &str, presented: Option<&str>) -> String {
    match presented.filter(|value| !value.trim().is_empty()) {
        Some(value) => value.trim().to_string(),
        None => {
            let suffix = token
                .strip_prefix("hdbprev1-")
                .unwrap_or(token)
                .chars()
                .take(16)
                .collect::<String>();
            format!("batch-{suffix}")
        }
    }
}

/// Builds a deterministic preview of `items` using the exact same edit
/// validation and visible scope as apply, without touching task files,
/// locks or claims. Only the proposal sidecar records the preview.
pub fn preview_changes(
    project: &ProjectContext,
    binding: &ProposalBinding,
    items: &[PreviewItemRequest],
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    binding.validate()?;
    if items.is_empty() {
        return Err(ChangeError::Invalid(
            "at least one change target is required".to_string(),
        ));
    }
    let frozen_updated_date = format_utc_seconds(now_unix.max(0) as u64);
    let mut stored_items = Vec::with_capacity(items.len());
    for request in items {
        if request.task_id.trim().is_empty() {
            return Err(ChangeError::Invalid("taskId is required".to_string()));
        }
        let mut input = request.edit.to_edit_input();
        input.frozen_updated_date = Some(frozen_updated_date.clone());
        let previewed = mutate::preview_edit_task_with_visible_ids(
            project,
            &request.task_id,
            input,
            visible_ids,
        )?;
        let claim_record = claims
            .current_claim(&previewed.task.id)
            .map_err(ChangeError::Store)?;
        let claim = ClaimSnapshot::from_record(claim_record.as_ref(), now_unix);
        let expected_revision = previewed.original_revision.clone();
        let proposed_revision = previewed
            .proposed_revision
            .clone()
            .unwrap_or_else(|| expected_revision.clone());
        stored_items.push(StoredPreviewItem {
            task_id: previewed.task.id.clone(),
            edit: serde_json::to_value(&request.edit)
                .map_err(|error| ChangeError::Invalid(error.to_string()))?,
            expected_revision,
            original_content: previewed.original_content,
            proposed_content: previewed.proposed_content,
            proposed_revision: Some(proposed_revision),
            changed_fields: previewed.changed_fields,
            mutated: previewed.mutated,
            claim,
        });
    }
    let preview = mint_and_store_preview(
        project,
        binding,
        stored_items,
        now_unix,
        frozen_updated_date,
    )?;
    Ok(preview_json(&preview))
}

/// Re-reads the current state of a preview and reports conflicts with
/// original, proposed and current content, preserving the candidate on
/// conflict. The token binding and current claim are revalidated.
pub fn view_change(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let preview = revalidate_preview(&store, token, presented)?;
    let mut items = Vec::with_capacity(preview.items.len());
    let mut flags = Vec::with_capacity(preview.items.len());
    for item in &preview.items {
        let claim_record = claims
            .current_claim(&item.task_id)
            .map_err(ChangeError::Store)?;
        item.claim.still_valid(claim_record.as_ref(), now_unix)?;
        let snapshot = task_snapshot(project, &item.task_id, visible_ids)?;
        let Some((_, snapshot)) = snapshot else {
            return Err(ChangeError::NotFound(item.task_id.clone()));
        };
        let applied = item
            .proposed_revision
            .as_deref()
            .is_some_and(|proposed| proposed == snapshot.revision);
        let mut conflict = None;
        let mut preserved = false;
        if snapshot.revision != item.expected_revision && !applied {
            let draft = save_candidate(
                &store,
                &preview,
                item,
                Some(snapshot.revision.clone()),
                "conflict",
                now_unix,
            )?;
            preserved = true;
            conflict = Some(ConflictView {
                code: CODE_TASK_CHANGED.to_string(),
                task_id: item.task_id.clone(),
                original: item.original_content.clone(),
                proposed: item
                    .proposed_content
                    .clone()
                    .unwrap_or_else(|| item.original_content.clone()),
                current: snapshot.content.clone(),
                expected_revision: item.expected_revision.clone(),
                current_revision: snapshot.revision.clone(),
                preserved_candidate: true,
                can_redo: true,
            });
            let _ = draft;
        }
        let (field_diff, merge_outcome_word) = merge_explanation(item, &snapshot.content);
        let (receipt, operation_state) = latest_receipt_json(&store, token, &item.task_id)?;
        flags.push((applied, conflict.is_some()));
        items.push(json!({
            "taskId": item.task_id,
            "expectedRevision": item.expected_revision,
            "currentRevision": snapshot.revision,
            "proposedRevision": item.proposed_revision,
            "changedFields": item.changed_fields,
            "mutated": item.mutated,
            "applied": applied,
            "original": item.original_content,
            "proposed": item.proposed_content,
            "current": snapshot.content,
            "claim": item.claim,
            "conflict": conflict,
            "preservedCandidate": preserved,
            "canRedo": true,
            "fieldDiff": field_diff,
            "mergeOutcome": merge_outcome_word,
            "receipt": receipt,
            "operationState": operation_state,
        }));
    }
    Ok(json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "token": preview.token,
        "state": bandeja_state(&preview, &flags),
        "proposerActor": original_proposer_actor(&preview),
        "originalProposerActor": original_proposer_actor(&preview),
        "previousProposerActor": preview.previous_proposer_actor,
        "previousToken": preview.previous_token,
        "replacedAtUnix": preview.replaced_at_unix,
        "withdrawn": preview.withdrawn,
        "supersededByToken": preview.superseded_by_token,
        "binding": preview.binding,
        "createdAtUnix": preview.created_at_unix,
        "items": items,
    }))
}

/// Bandeja state word for one preview (HDB-328). Precedence:
/// withdrawn, then applied (every item observed at its proposed
/// revision), then superseded (a redo replaced it), then conflict
/// (any item diverged from its expected revision), else pending.
fn bandeja_state(
    preview: &StoredPreview,
    item_flags: &[(bool, bool)],
) -> &'static str {
    if preview.withdrawn.is_some() {
        return "withdrawn";
    }
    if !item_flags.is_empty() && item_flags.iter().all(|(applied, _)| *applied) {
        return "applied";
    }
    if preview.superseded_by_token.is_some() {
        return "superseded";
    }
    if item_flags.iter().any(|(_, conflict)| *conflict) {
        return "conflict";
    }
    "pending"
}

fn item_is_applied(item: &StoredPreviewItem, current_revision: Option<&str>) -> bool {
    current_revision.is_some()
        && item.proposed_revision.as_deref() == current_revision
        && item.mutated
}

/// Loads a preview and revalidates its token integrity for a review
/// read or transfer (HDB-328). Tenant and scope always must match
/// the presented binding; the actor may differ only when
/// `allow_actor_change` is set. The fingerprint is always checked
/// against the recorded binding, targets and nonce.
fn load_preview_for_review(
    store: &FileProposalStore,
    token: &str,
    presented: &ProposalBinding,
    allow_actor_change: bool,
) -> Result<StoredPreview, ChangeError> {
    presented.validate()?;
    let preview = store
        .load_preview(token)
        .map_err(store_error)?
        .ok_or_else(|| ChangeError::NotFound("preview".to_string()))?;
    let targets = preview_targets(&preview);
    validate_preview_token_for_review(
        token,
        &preview.binding,
        presented,
        &targets,
        &preview.nonce,
        allow_actor_change,
    )?;
    Ok(preview)
}

fn latest_receipt_json(
    store: &FileProposalStore,
    token: &str,
    task_id: &str,
) -> Result<(Value, Option<String>), ChangeError> {
    let operation = store
        .latest_operation_for(token, task_id)
        .map_err(store_error)?;
    match operation {
        Some(operation) => {
            let receipt = operation
                .receipt
                .as_ref()
                .map(|receipt| serde_json::to_value(receipt).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
            Ok((receipt, Some(operation.state)))
        }
        None => Ok((Value::Null, None)),
    }
}

/// Lists the bandeja of stored proposals for one tenant and scope
/// (HDB-328). Any actor of the scope may list (the list carries no
/// token secrets beyond the presented token itself, which the
/// bandeja needs to open the review); callers in the hosted profile
/// only see proposals whose targets are all visible to them.
/// States are derived live from the current task revisions, so a
/// proposal applied elsewhere reads `applied` and a diverged one
/// reads `conflict` without any stored-state duplication.
pub fn list_changes(
    project: &ProjectContext,
    presented: &ProposalBinding,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    presented.validate()?;
    let store = FileProposalStore::for_project(project);
    let previews = store.list_previews().map_err(store_error)?;
    let mut proposals = Vec::new();
    for preview in &previews {
        if preview.binding.tenant != presented.tenant
            || preview.binding.scope != presented.scope
        {
            continue;
        }
        if let Some(visible) = visible_ids {
            if preview.items.iter().any(|item| !visible.contains(&item.task_id)) {
                continue;
            }
        }
        let mut flags = Vec::with_capacity(preview.items.len());
        let mut items = Vec::with_capacity(preview.items.len());
        for item in &preview.items {
            let snapshot = task_snapshot(project, &item.task_id, visible_ids)?;
            let current_revision = snapshot.as_ref().map(|(_, snap)| snap.revision.clone());
            let applied = item_is_applied(item, current_revision.as_deref());
            let missing = current_revision.is_none();
            let conflict = missing
                || (current_revision.as_deref() != Some(item.expected_revision.as_str())
                    && !applied);
            flags.push((applied, conflict));
            let proposed_title = item
                .proposed_content
                .as_deref()
                .and_then(parse_merge)
                .map(|parsed| parsed.title)
                .or_else(|| parse_merge(&item.original_content).map(|parsed| parsed.title));
            items.push(json!({
                "taskId": item.task_id,
                "expectedRevision": item.expected_revision,
                "currentRevision": current_revision,
                "proposedRevision": item.proposed_revision,
                "changedFields": item.changed_fields,
                "mutated": item.mutated,
                "applied": applied,
                "conflict": conflict,
                "missing": missing,
                "proposedTitle": proposed_title,
            }));
        }
        proposals.push(json!({
            "token": preview.token,
            "state": bandeja_state(preview, &flags),
            "proposerActor": original_proposer_actor(preview),
            "originalProposerActor": original_proposer_actor(preview),
            "previousProposerActor": preview.previous_proposer_actor,
            "previousToken": preview.previous_token,
            "replacedAtUnix": preview.replaced_at_unix,
            "binding": preview.binding,
            "createdAtUnix": preview.created_at_unix,
            "withdrawn": preview.withdrawn,
            "supersededByToken": preview.superseded_by_token,
            "items": items,
        }));
    }
    Ok(json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "proposals": proposals,
    }))
}

/// Review read for the bandeja (HDB-328): original, proposed and
/// current content per item plus the legible field comparison, the
/// derived state, any preserved candidate and the latest operation
/// receipt. Reading never writes: a diverged item is reported as a
/// conflict with its candidate preserved (the apply path is what
/// persists a fresh preserved draft on refusal). The claim snapshot
/// is reported as `claimChanged` instead of failing the read, so a
/// reviewer can still compare before deciding; apply revalidates
/// the claim and fences the revision.
#[allow(clippy::too_many_arguments)]
pub fn review_change(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
    allow_actor_change: bool,
) -> Result<Value, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let preview = load_preview_for_review(&store, token, presented, allow_actor_change)?;
    if let Some(visible) = visible_ids {
        if preview.items.iter().any(|item| !visible.contains(&item.task_id)) {
            return Err(ChangeError::NotFound("preview".to_string()));
        }
    }
    let mut flags = Vec::with_capacity(preview.items.len());
    let mut items = Vec::with_capacity(preview.items.len());
    for item in &preview.items {
        let claim_record = claims
            .current_claim(&item.task_id)
            .map_err(ChangeError::Store)?;
        let claim_changed = item
            .claim
            .still_valid(claim_record.as_ref(), now_unix)
            .is_err();
        let snapshot = task_snapshot(project, &item.task_id, visible_ids)?;
        let (current_revision, missing) = match &snapshot {
            Some((_, snap)) => (Some(snap.revision.clone()), false),
            None => (None, true),
        };
        let applied = item_is_applied(item, current_revision.as_deref());
        let conflict = missing
            || (current_revision.as_deref() != Some(item.expected_revision.as_str())
                && !applied);
        flags.push((applied, conflict));
        let (field_diff, merge_outcome_word) = match &snapshot {
            Some((_, snap)) => merge_explanation(item, &snap.content),
            None => (json!([]), "missing".to_string()),
        };
        let preserved = store
            .latest_draft(token, &item.task_id)
            .map_err(store_error)?;
        let preserved_json = preserved.as_ref().map(|draft| {
            json!({
                "draftId": draft.draft_id,
                "reason": draft.reason,
                "preservedAtUnix": draft.preserved_at_unix,
                "currentRevision": draft.current_revision,
                "proposedContent": draft.proposed_content,
            })
        });
        let (receipt, operation_state) = latest_receipt_json(&store, token, &item.task_id)?;
        items.push(json!({
            "taskId": item.task_id,
            "expectedRevision": item.expected_revision,
            "currentRevision": current_revision,
            "proposedRevision": item.proposed_revision,
            "changedFields": item.changed_fields,
            "mutated": item.mutated,
            "applied": applied,
            "missing": missing,
            "original": item.original_content,
            "proposed": item.proposed_content,
            "current": snapshot.as_ref().map(|(_, snap)| snap.content.clone()),
            "claim": item.claim,
            "claimChanged": claim_changed,
            "conflict": if conflict && !missing {
                Some(json!({
                    "code": CODE_TASK_CHANGED,
                    "taskId": item.task_id,
                    "original": item.original_content,
                    "proposed": item.proposed_content.clone().unwrap_or_else(|| item.original_content.clone()),
                    "current": snapshot.as_ref().map(|(_, snap)| snap.content.clone()).unwrap_or_default(),
                    "expectedRevision": item.expected_revision,
                    "currentRevision": current_revision,
                    "preservedCandidate": preserved.is_some(),
                    "canRedo": true,
                }))
            } else {
                None
            },
            "preservedCandidate": preserved.is_some(),
            "preservedDraft": preserved_json,
            "canRedo": true,
            "fieldDiff": field_diff,
            "mergeOutcome": merge_outcome_word,
            "receipt": receipt,
            "operationState": operation_state,
        }));
    }
    Ok(json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "token": preview.token,
        "state": bandeja_state(&preview, &flags),
        "proposerActor": original_proposer_actor(&preview),
        "originalProposerActor": original_proposer_actor(&preview),
        "previousProposerActor": preview.previous_proposer_actor,
        "previousToken": preview.previous_token,
        "replacedAtUnix": preview.replaced_at_unix,
        "binding": preview.binding,
        "presentedActor": presented.actor,
        "viewerIsProposer": presented.actor == preview.binding.actor,
        "createdAtUnix": preview.created_at_unix,
        "withdrawn": preview.withdrawn,
        "supersededByToken": preview.superseded_by_token,
        "items": items,
    }))
}

/// Transfers a proposal into review by another actor (HDB-328):
/// re-binds the stored preview to the presented actor under a new
/// token, retiring the old token file. The targets, revisions and
/// frozen date are unchanged, so the fingerprint of the new token
/// binds the reviewer to exactly the same candidate; the old token
/// stops resolving (a second reviewer lists the bandeja to find
/// the current token). The re-bound preview preserves the
/// original proposer in the sidecar (`previousProposerActor`,
/// `previousToken`, `replacedAtUnix`; HDB-328 corrector), set by
/// the first take and kept by later takes, so the resulting
/// preview, list and review name both the original proposer and
/// the current holder (the taker, the binding actor). The save
/// of the re-bound preview and the removal of the old token file
/// are not atomic: a crash between both writes leaves both
/// tokens resolving until an operator reconciles the sidecar.
/// With `allow_transfer` unset this is the strict HDB-34 check
/// (hosted profile, unchanged and non-transferable).
/// Transferring a proposal the presenter already owns is an
/// idempotent no-op returning the same token.
pub fn take_review(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
    allow_transfer: bool,
) -> Result<Value, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let preview = load_preview_for_review(&store, token, presented, allow_transfer)?;
    if let Some(visible) = visible_ids {
        if preview.items.iter().any(|item| !visible.contains(&item.task_id)) {
            return Err(ChangeError::NotFound("preview".to_string()));
        }
    }
    if preview.withdrawn.is_some() {
        return Err(ChangeError::Invalid(
            "proposal withdrawn; it cannot be taken into review".to_string(),
        ));
    }
    if presented == &preview.binding {
        let mut value = preview_json(&preview);
        if let Value::Object(map) = &mut value {
            map.insert("transferred".to_string(), Value::Bool(false));
            map.insert("replacesToken".to_string(), Value::String(token.to_string()));
        }
        return Ok(value);
    }
    let targets = preview_targets(&preview);
    let nonce_counter = PREVIEW_NONCE.fetch_add(1, Ordering::SeqCst);
    let nonce = format!("review-{}-{nonce_counter}", std::process::id());
    let new_token = mint_preview_token(presented, &targets, &nonce)?;
    let mut rebound = StoredPreview::new(
        new_token,
        nonce,
        presented.clone(),
        preview.created_at_unix,
        preview.frozen_updated_date.clone(),
        preview.items.clone(),
    );
    // Preserve the original proposer across the take (HDB-328
    // corrector): only the first take sets the predecessor; a
    // later take keeps the earliest original proposer while the
    // binding names the newest holder.
    if preview.previous_proposer_actor.is_none() {
        rebound.previous_proposer_actor = Some(preview.binding.actor.clone());
        rebound.previous_token = Some(token.to_string());
        rebound.replaced_at_unix = Some(now_unix);
    } else {
        rebound.previous_proposer_actor = preview.previous_proposer_actor.clone();
        rebound.previous_token = preview.previous_token.clone();
        rebound.replaced_at_unix = preview.replaced_at_unix;
    }
    store.save_preview(&rebound).map_err(store_error)?;
    store.remove_preview(token).map_err(store_error)?;
    let mut value = preview_json(&rebound);
    if let Value::Object(map) = &mut value {
        map.insert("transferred".to_string(), Value::Bool(true));
        map.insert(
            "replacesToken".to_string(),
            Value::String(token.to_string()),
        );
    }
    Ok(value)
}

fn withdraw_json(preview: &StoredPreview) -> Value {
    json!({
        "capability": CHANGE_CAPABILITY,
        "token": preview.token,
        "state": "withdrawn",
        "withdrawn": preview.withdrawn,
        "proposerActor": original_proposer_actor(preview),
        "originalProposerActor": original_proposer_actor(preview),
        "previousProposerActor": preview.previous_proposer_actor,
        "previousToken": preview.previous_token,
        "replacedAtUnix": preview.replaced_at_unix,
        "binding": preview.binding,
    })
}

/// Withdraws a proposal without applying it (HDB-328). The
/// preview document is preserved with its withdrawal record so the
/// rejected change stays legible in the bandeja; applying it
/// afterwards is refused. The presenter must be the recorded
/// binding actor (after a review transfer, the reviewing actor),
/// revalidated strictly. Withdrawing an already withdrawn
/// proposal is idempotent; withdrawing a fully applied one is
/// refused without touching anything.
pub fn withdraw_change(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let mut preview = revalidate_preview(&store, token, presented)?;
    if preview.withdrawn.is_some() {
        return Ok(withdraw_json(&preview));
    }
    let mut all_applied = !preview.items.is_empty();
    for item in &preview.items {
        let snapshot = task_snapshot(project, &item.task_id, visible_ids)?;
        let current = snapshot.as_ref().map(|(_, snap)| snap.revision.clone());
        if !item_is_applied(item, current.as_deref()) {
            all_applied = false;
        }
    }
    if all_applied {
        return Err(ChangeError::Invalid(
            "proposal already applied; it cannot be withdrawn".to_string(),
        ));
    }
    preview.withdrawn = Some(WithdrawnProposal {
        by_actor: presented.actor.clone(),
        at_unix: now_unix,
    });
    store.save_preview(&preview).map_err(store_error)?;
    Ok(withdraw_json(&preview))
}

fn edit_from_stored(value: &Value) -> Result<ChangeEdit, ChangeError> {
    serde_json::from_value(value.clone()).map_err(|error| ChangeError::Invalid(error.to_string()))
}

/// Concrete per-item effect of a confirmation run, executed after
/// the shared preparation (revision reconciliation) and before the
/// shared receipt. The outer `Err` aborts the whole batch (only the
/// stored-edit decoding of the direct path can fail that way); the
/// inner `Err` is one item's mutation failure, mapped to a receipt
/// by the common runner.
type ConfirmationEffect<'a> = dyn Fn(&StoredPreviewItem, Option<&TaskSnapshot>) -> Result<Result<EffectOutcome, MutationError>, ChangeError>
    + 'a;

/// Result of one confirmed item effect: a rewritten document at a
/// path, or the removal of a task whose remote side was a tombstone.
enum EffectOutcome {
    Written(PathBuf),
    Deleted { resulting_revision: String },
}

/// The shared confirmation runner behind [`apply_change`] and
/// [`publish_merged_change`] (HDB-136): preparation (snapshot, claim
/// and mutation gates plus revision reconciliation), persistence
/// (prepared/done operation records and preserved candidates) and
/// the per-item receipt are one implementation; only `effect`
/// differs (rerunning the stored edit versus publishing the merged
/// document). Conflict *resolution* stays outside: a diverged item
/// is rejected with its candidate preserved, never silently merged.
#[allow(clippy::too_many_arguments)]
fn confirm_preview_items(
    project: &ProjectContext,
    store: &FileProposalStore,
    preview: &StoredPreview,
    batch_id: &str,
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
    effect: &ConfirmationEffect<'_>,
) -> Result<Value, ChangeError> {
    let mut receipts: Vec<ItemReceipt> = Vec::with_capacity(preview.items.len());
    let mut conflicts: Vec<ConflictView> = Vec::new();
    for item in &preview.items {
        let op_id = item_operation_id(batch_id, &item.task_id, &item.expected_revision);
        let persist = |state: &str, receipt: Option<&ItemReceipt>| {
            persist_operation(
                store,
                preview,
                &item.task_id,
                &op_id,
                batch_id,
                item,
                state,
                receipt,
                now_unix,
                batch_id,
            )
        };
        let prior_operation = store.load_operation(&op_id).map_err(store_error)?;
        let prior_receipt = prior_operation.as_ref().and_then(|op| op.receipt.clone());
        let was_prepared = prior_operation
            .as_ref()
            .is_some_and(|op| op.state == "prepared" || op.state == "indeterminate");
        let action = merge_action(item);
        let snapshot = task_snapshot(project, &item.task_id, visible_ids)?
            .map(|(_, snapshot)| snapshot);
        if snapshot.is_none() && action.is_none() {
            // Task vanished between preview and confirmation: failed effect.
            let receipt = ItemReceipt::not_confirmed(
                &op_id,
                &item.task_id,
                EffectState::Failed,
                "TASK_NOT_FOUND",
                "the task no longer exists or is not visible",
                Some(item.expected_revision.clone()),
                false,
            );
            if item.proposed_content.is_some() {
                save_candidate(store, preview, item, None, "failed", now_unix)?;
            }
            persist("done", Some(&receipt))?;
            receipts.push(receipt);
            continue;
        }
        let claim_record = claims
            .current_claim(&item.task_id)
            .map_err(ChangeError::Store)?;
        if item
            .claim
            .still_valid(claim_record.as_ref(), now_unix)
            .is_err()
        {
            let receipt = ItemReceipt::not_confirmed(
                &op_id,
                &item.task_id,
                EffectState::Rejected,
                CODE_CLAIM_CHANGED,
                "claim state changed since preview",
                Some(item.expected_revision.clone()),
                false,
            );
            if item.proposed_content.is_some() {
                save_candidate(
                    store,
                    preview,
                    item,
                    snapshot.as_ref().map(|snapshot| snapshot.revision.clone()),
                    "claim-changed",
                    now_unix,
                )?;
            }
            persist("done", Some(&receipt))?;
            receipts.push(receipt);
            continue;
        }
        if !item.mutated {
            let receipt = ItemReceipt::confirmed(
                &op_id,
                &item.task_id,
                Some(item.expected_revision.clone()),
                &item.expected_revision,
                false,
            );
            persist("done", Some(&receipt))?;
            receipts.push(receipt);
            continue;
        }
        let proposed_revision = item
            .proposed_revision
            .clone()
            .unwrap_or_else(|| item.expected_revision.clone());
        let current_revision = match action {
            Some(MERGE_ACTION_DELETE) => snapshot
                .as_ref()
                .map(|snapshot| snapshot.revision.clone())
                .unwrap_or_else(|| proposed_revision.clone()),
            Some(MERGE_ACTION_RESTORE) => snapshot
                .as_ref()
                .map(|snapshot| snapshot.revision.clone())
                .unwrap_or_else(|| item.expected_revision.clone()),
            _ => snapshot
                .as_ref()
                .map(|snapshot| snapshot.revision.clone())
                .unwrap_or_default(),
        };
        match reconcile_pending(
            &op_id,
            &item.task_id,
            &item.expected_revision,
            &proposed_revision,
            &current_revision,
            prior_receipt.as_ref(),
            was_prepared,
        ) {
            Reconciliation::AlreadyConfirmed(receipt) => {
                receipts.push(receipt);
                continue;
            }
            Reconciliation::ObserveConfirmed(receipt) => {
                persist("done", Some(&receipt))?;
                receipts.push(receipt);
                continue;
            }
            Reconciliation::Conflict(receipt) => {
                let fallback = TaskSnapshot {
                    content: String::new(),
                    revision: item.expected_revision.clone(),
                };
                let conflict = build_conflict(
                    store,
                    preview,
                    item,
                    snapshot.as_ref().unwrap_or(&fallback),
                    now_unix,
                )?;
                persist("done", Some(&receipt))?;
                conflicts.push(conflict);
                receipts.push(receipt);
                continue;
            }
            Reconciliation::Indeterminate(receipt) => {
                persist("indeterminate", Some(&receipt))?;
                receipts.push(receipt);
                continue;
            }
            Reconciliation::ApplyNow => {}
        }
        // Persist the prepared operation (with its proposed candidate)
        // before any effect so a lost response is reconcilable.
        persist("prepared", None)?;
        match effect(item, snapshot.as_ref())? {
            Ok(outcome) => {
                let resulting_revision = match outcome {
                    EffectOutcome::Written(path) => std::fs::read(&path)
                        .map(|bytes| sha256_hex(&bytes))
                        .map_err(|error| ChangeError::Store(error.to_string()))?,
                    EffectOutcome::Deleted { resulting_revision } => resulting_revision,
                };
                if resulting_revision == proposed_revision {
                    let receipt = ItemReceipt::confirmed(
                        &op_id,
                        &item.task_id,
                        Some(item.expected_revision.clone()),
                        &resulting_revision,
                        false,
                    );
                    persist("done", Some(&receipt))?;
                    receipts.push(receipt);
                } else {
                    let receipt = ItemReceipt::not_confirmed(
                        &op_id,
                        &item.task_id,
                        EffectState::Indeterminate,
                        "PROPOSED_MISMATCH",
                        "observed content does not match the proposed revision",
                        Some(item.expected_revision.clone()),
                        false,
                    );
                    save_candidate(
                        store,
                        preview,
                        item,
                        Some(resulting_revision),
                        "failed",
                        now_unix,
                    )?;
                    persist("indeterminate", Some(&receipt))?;
                    receipts.push(receipt);
                }
            }
            Err(MutationError::TaskChanged { .. }) => {
                let fresh = task_snapshot(project, &item.task_id, visible_ids)?;
                let current = fresh.map(|(_, snapshot)| snapshot).unwrap_or(TaskSnapshot {
                    content: String::new(),
                    revision: String::new(),
                });
                let receipt = ItemReceipt::not_confirmed(
                    &op_id,
                    &item.task_id,
                    EffectState::Rejected,
                    CODE_TASK_CHANGED,
                    "task changed between preview and apply",
                    Some(item.expected_revision.clone()),
                    false,
                );
                let conflict = build_conflict(store, preview, item, &current, now_unix)?;
                persist("done", Some(&receipt))?;
                conflicts.push(conflict);
                receipts.push(receipt);
            }
            Err(
                error @ (MutationError::Validation(_) | MutationError::FrontmatterReference { .. }),
            ) => {
                let receipt = ItemReceipt::not_confirmed(
                    &op_id,
                    &item.task_id,
                    EffectState::Failed,
                    "VALIDATION",
                    error.to_string(),
                    Some(item.expected_revision.clone()),
                    false,
                );
                save_candidate(
                    store,
                    preview,
                    item,
                    snapshot.as_ref().map(|snapshot| snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist("done", Some(&receipt))?;
                receipts.push(receipt);
            }
            Err(
                error @ (MutationError::NotFound { .. }
                | MutationError::InvalidId { .. }
                | MutationError::Ambiguous { .. }),
            ) => {
                let receipt = ItemReceipt::not_confirmed(
                    &op_id,
                    &item.task_id,
                    EffectState::Failed,
                    "TASK_NOT_FOUND",
                    error.to_string(),
                    Some(item.expected_revision.clone()),
                    false,
                );
                save_candidate(
                    store,
                    preview,
                    item,
                    snapshot.as_ref().map(|snapshot| snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist("done", Some(&receipt))?;
                receipts.push(receipt);
            }
            Err(error @ MutationError::Lock(_)) => {
                let receipt = ItemReceipt::not_confirmed(
                    &op_id,
                    &item.task_id,
                    EffectState::Failed,
                    "LOCKED",
                    error.to_string(),
                    Some(item.expected_revision.clone()),
                    false,
                );
                save_candidate(
                    store,
                    preview,
                    item,
                    snapshot.as_ref().map(|snapshot| snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist("done", Some(&receipt))?;
                receipts.push(receipt);
            }
            Err(error) => {
                let receipt = ItemReceipt::not_confirmed(
                    &op_id,
                    &item.task_id,
                    EffectState::Indeterminate,
                    "EFFECT_INDETERMINATE",
                    error.to_string(),
                    Some(item.expected_revision.clone()),
                    false,
                );
                save_candidate(
                    store,
                    preview,
                    item,
                    snapshot.as_ref().map(|snapshot| snapshot.revision.clone()),
                    "indeterminate",
                    now_unix,
                )?;
                persist("indeterminate", Some(&receipt))?;
                receipts.push(receipt);
            }
        }
    }
    let batch_receipt = BatchReceipt::from_items(batch_id, receipts);
    Ok(json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "receipt": batch_receipt,
        "conflicts": conflicts,
    }))
}

/// Applies a previewed batch per item, producing a receipt per element.
/// Confirmed items are kept by operation identity and never replayed; a
/// lost response is reconciled against the observed revision before any
/// effect is repeated. A changed task becomes a recoverable conflict
/// that preserves the proposed candidate.
///
/// The call is synchronous and takes no cancellation token:
/// interrupting the caller stops the run with no result value, and a
/// retry with the same token and batch reuses the confirmed receipts
/// instead of repeating any effect. Permissions fail closed: the
/// token binding and the previewed claim are revalidated, and a task
/// outside `visible_ids` is treated as absent (a failed
/// `TASK_NOT_FOUND` receipt, not a write). Per-item refusals — claim
/// changed, task changed, task vanished — are receipts and preserved
/// candidates in the result, not `Err` values; only an invalid
/// token/binding or a store failure aborts the batch as a
/// [`ChangeError`].
#[allow(clippy::too_many_arguments)]
pub fn apply_change(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    batch_id: Option<&str>,
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let preview = revalidate_preview(&store, token, presented)?;
    if preview.withdrawn.is_some() {
        return Err(ChangeError::Invalid(
            "proposal withdrawn; it cannot be applied".to_string(),
        ));
    }
    let batch_id = batch_id_for(token, batch_id);
    let effect = |item: &StoredPreviewItem,
                  _snapshot: Option<&TaskSnapshot>|
     -> Result<Result<EffectOutcome, MutationError>, ChangeError> {
        let edit = edit_from_stored(&item.edit)?;
        let mut input = edit.to_edit_input();
        input.expected_revision = Some(item.expected_revision.clone());
        input.frozen_updated_date = Some(preview.frozen_updated_date.clone());
        Ok(
            mutate::edit_task_with_visible_ids(project, &item.task_id, input, visible_ids)
                .map(|mutated| EffectOutcome::Written(mutated.file_path)),
        )
    };
    confirm_preview_items(
        project,
        &store,
        &preview,
        &batch_id,
        claims,
        now_unix,
        visible_ids,
        &effect,
    )
}

fn build_conflict(
    store: &FileProposalStore,
    preview: &StoredPreview,
    item: &StoredPreviewItem,
    snapshot: &TaskSnapshot,
    now_unix: i64,
) -> Result<ConflictView, ChangeError> {
    save_candidate(
        store,
        preview,
        item,
        Some(snapshot.revision.clone()),
        "conflict",
        now_unix,
    )?;
    Ok(ConflictView {
        code: CODE_TASK_CHANGED.to_string(),
        task_id: item.task_id.clone(),
        original: item.original_content.clone(),
        proposed: item
            .proposed_content
            .clone()
            .unwrap_or_else(|| item.original_content.clone()),
        current: snapshot.content.clone(),
        expected_revision: item.expected_revision.clone(),
        current_revision: snapshot.revision.clone(),
        preserved_candidate: true,
        can_redo: true,
    })
}

#[allow(clippy::too_many_arguments)]
fn persist_operation(
    store: &FileProposalStore,
    preview: &StoredPreview,
    task_id: &str,
    op_id: &str,
    batch_id: &str,
    item: &StoredPreviewItem,
    state: &str,
    receipt: Option<&ItemReceipt>,
    now_unix: i64,
    _batch: &str,
) -> Result<(), ChangeError> {
    let operation = StoredOperation {
        schema_version: PROPOSALS_SCHEMA_VERSION,
        operation_id: op_id.to_string(),
        batch_id: batch_id.to_string(),
        token: preview.token.clone(),
        binding: preview.binding.clone(),
        task_id: task_id.to_string(),
        expected_revision: item.expected_revision.clone(),
        proposed_revision: item
            .proposed_revision
            .clone()
            .unwrap_or_else(|| item.expected_revision.clone()),
        edit: item.edit.clone(),
        proposed_content: item.proposed_content.clone(),
        state: state.to_string(),
        receipt: receipt.cloned(),
        updated_at_unix: now_unix,
    };
    store.save_operation(&operation).map_err(store_error)
}

/// Preserves a local proposed candidate even when apply failed or the
/// response was lost. Never touches the canonical task file.
pub fn preserve_draft(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    task_id: &str,
    proposed_content: Option<&str>,
    reason: Option<&str>,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let preview = revalidate_preview(&store, token, presented)?;
    let Some(item) = preview.items.iter().find(|item| item.task_id == task_id) else {
        return Err(ChangeError::NotFound(format!("task {task_id} in preview")));
    };
    let current_revision =
        task_snapshot(project, task_id, visible_ids)?.map(|(_, snapshot)| snapshot.revision);
    let content = match proposed_content {
        Some(content) => content.to_string(),
        None => item
            .proposed_content
            .clone()
            .unwrap_or_else(|| item.original_content.clone()),
    };
    let draft = StoredDraft {
        schema_version: PROPOSALS_SCHEMA_VERSION,
        draft_id: FileProposalStore::draft_id(&preview.token, task_id, &content),
        token: preview.token.clone(),
        binding: preview.binding.clone(),
        task_id: task_id.to_string(),
        proposed_content: content,
        expected_revision: item.expected_revision.clone(),
        current_revision,
        reason: reason.unwrap_or("preserved").to_string(),
        preserved_at_unix: now_unix,
    };
    store.save_draft(&draft).map_err(store_error)?;
    Ok(json!({
        "capability": CHANGE_CAPABILITY,
        "preserved": true,
        "draft": draft,
    }))
}

/// Rebuilds a proposal against the current state after a conflict or
/// failure, preserving the previous candidate first. The new preview
/// has its own token; the old one is not resurrected.
pub fn redo_change(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let preview = revalidate_preview(&store, token, presented)?;
    if preview.withdrawn.is_some() {
        return Err(ChangeError::Invalid(
            "proposal withdrawn; it cannot be redone".to_string(),
        ));
    }
    for item in &preview.items {
        let current_revision = task_snapshot(project, &item.task_id, visible_ids)?
            .map(|(_, snapshot)| snapshot.revision);
        save_candidate(&store, &preview, item, current_revision, "redo", now_unix)?;
    }
    let requests: Result<Vec<PreviewItemRequest>, ChangeError> = preview
        .items
        .iter()
        .map(|item| {
            Ok(PreviewItemRequest {
                task_id: item.task_id.clone(),
                edit: edit_from_stored(&item.edit)?,
            })
        })
        .collect();
    let mut value = preview_changes(
        project,
        presented,
        &requests?,
        claims,
        now_unix,
        visible_ids,
    )?;
    if let Value::Object(map) = &mut value {
        map.insert(
            "replacesToken".to_string(),
            Value::String(preview.token.clone()),
        );
        map.insert("capability".to_string(), json!(CHANGE_CAPABILITY));
    }
    // The rebuilt preview replaces this one in the bandeja
    // (HDB-328): the old candidate stays preserved above and the
    // old token keeps resolving for reads, but its derived state
    // becomes `superseded` pointing at the new token.
    if let Some(new_token) = value.get("token").and_then(Value::as_str) {
        let mut old = store
            .load_preview(token)
            .map_err(store_error)?
            .ok_or_else(|| ChangeError::NotFound("preview".to_string()))?;
        if old.binding == preview.binding && old.superseded_by_token.is_none() {
            old.superseded_by_token = Some(new_token.to_string());
            store.save_preview(&old).map_err(store_error)?;
        }
    }
    Ok(value)
}

/// Latest preserved draft for one preview and target, used by views to
/// show the preserved candidate.
pub fn preserved_draft(
    project: &ProjectContext,
    token: &str,
    task_id: &str,
) -> Result<Option<Value>, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let draft = store.latest_draft(token, task_id).map_err(store_error)?;
    Ok(draft.map(|draft| serde_json::to_value(draft).unwrap_or(Value::Null)))
}

// --- Distributed integration (HDB-75 / DIST-SYN3) ---------------------
//
// The merge itself is pure (core). This section only translates
// parsed backlog tasks into merge snapshots, observes the remote
// side (current file or staged events folded latest-per-task),
// renders converged documents through the shared backlog writers
// and publishes them conditionally through the existing proposal
// receipts and preserved drafts. No second queue or identity
// mechanism is introduced: staging comes from the sync store fed
// in as already-loaded events, candidates and receipts reuse the
// sidecar operation records, and the publish CAS is the same
// expected-revision rule the journal push applies to its ref head.

fn merge_from_task(task: &Task) -> MergeTask {
    MergeTask {
        title: task.title.clone(),
        status: task.status.clone(),
        priority: task.priority.clone(),
        task_type: task.task_type.clone(),
        project: task.project.clone(),
        milestone: task.milestone.clone(),
        due_date: task.due_date.clone(),
        ordinal: task.ordinal,
        assignee: task.assignee.clone(),
        labels: task.labels.clone(),
        dependencies: task.dependencies.clone(),
        references: task.references.clone(),
        documentation: task.documentation.clone(),
        modified_files: task.modified_files.clone(),
        description: task.description.clone(),
        implementation_plan: task.implementation_plan.clone(),
        implementation_notes: task.implementation_notes.clone(),
        final_summary: task.final_summary.clone(),
        acceptance_criteria: task
            .acceptance_criteria_items
            .iter()
            .map(|item| MergeChecklistItem {
                text: item.text.clone(),
                checked: item.checked,
            })
            .collect(),
        definition_of_done: task
            .definition_of_done_items
            .iter()
            .map(|item| MergeChecklistItem {
                text: item.text.clone(),
                checked: item.checked,
            })
            .collect(),
        comments: task
            .comments
            .iter()
            .map(|comment| MergeComment {
                author: comment.author.clone(),
                created_date: comment.created_date.clone(),
                body: comment.body.clone(),
            })
            .collect(),
    }
}

fn task_from_merge(
    remote: &Task,
    merged: &MergeTask,
    updated_date: String,
    config: &BacklogConfig,
) -> Task {
    let previous_status = remote.status.clone();
    let mut task = remote.clone();
    task.title = merged.title.clone();
    task.status = merged.status.clone();
    task.priority = merged.priority.clone();
    task.task_type = merged.task_type.clone();
    task.project = merged.project.clone();
    task.milestone = merged.milestone.clone();
    task.due_date = merged.due_date.clone();
    task.ordinal = merged.ordinal;
    task.assignee = merged.assignee.clone();
    task.labels = merged.labels.clone();
    task.dependencies = merged.dependencies.clone();
    task.references = merged.references.clone();
    task.documentation = merged.documentation.clone();
    task.modified_files = merged.modified_files.clone();
    task.description = merged.description.clone();
    task.implementation_plan = merged.implementation_plan.clone();
    task.implementation_notes = merged.implementation_notes.clone();
    task.final_summary = merged.final_summary.clone();
    task.acceptance_criteria_items = merged
        .acceptance_criteria
        .iter()
        .enumerate()
        .map(|(index, item)| ChecklistItem {
            index: index as u32 + 1,
            text: item.text.clone(),
            checked: item.checked,
        })
        .collect();
    task.definition_of_done_items = merged
        .definition_of_done
        .iter()
        .enumerate()
        .map(|(index, item)| ChecklistItem {
            index: index as u32 + 1,
            text: item.text.clone(),
            checked: item.checked,
        })
        .collect();
    task.comments = merged
        .comments
        .iter()
        .enumerate()
        .map(|(index, comment)| TaskComment {
            index: index as u32 + 1,
            body: comment.body.clone(),
            created_date: comment.created_date.clone(),
            author: comment.author.clone(),
        })
        .collect();
    // A merged status transition is observed by this publication, so
    // it carries the same completion rule as the shared edit path,
    // stamped at the frozen publication instant.
    task::apply_completion_transition(&mut task, &previous_status, config, &updated_date);
    task.updated_date = Some(updated_date);
    task
}

fn parse_merge(content: &str) -> Option<MergeTask> {
    task::parse_task(content, None)
        .ok()
        .map(|task| merge_from_task(&task))
}

fn merge_outcome_word(outcome: &MergeOutcome) -> &'static str {
    match outcome {
        MergeOutcome::Converged(Some(_)) => "converged",
        MergeOutcome::Converged(None) => "deleted",
        MergeOutcome::Conflicted(conflicts) => {
            if conflicts
                .iter()
                .any(|conflict| conflict.kind == MergeConflictKind::DeleteVsEdit)
            {
                "delete-vs-edit"
            } else {
                "conflicted"
            }
        }
    }
}

/// Per-field explanation of a previewed item against the current
/// file content, for `view_change`: base is the previewed original,
/// local the previewed proposal, remote the current file.
fn merge_explanation(item: &StoredPreviewItem, current_content: &str) -> (Value, String) {
    let base = parse_merge(&item.original_content);
    let local_content = item
        .proposed_content
        .as_deref()
        .unwrap_or(&item.original_content);
    let local = parse_merge(local_content);
    let remote = parse_merge(current_content);
    match (base, local, remote) {
        (Some(base), Some(local), Some(remote)) => {
            let diffs = diff_fields(Some(&base), &local, Some(&remote));
            let word = merge_outcome_word(&merge_tasks(Some(&base), &local, Some(&remote)));
            (
                serde_json::to_value(&diffs).unwrap_or_else(|_| json!([])),
                word.to_string(),
            )
        }
        _ => (json!([]), "unparsed".to_string()),
    }
}

/// Tasks inside a dependency cycle once `overrides` (merged
/// dependency lists by canonical task ID) replace the current
/// lists. Dependencies naming tasks outside the corpus cannot
/// close a cycle and are dropped from the graph edges.
fn cyclic_tasks(
    project: &ProjectContext,
    overrides: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeSet<String>, ChangeError> {
    let prefix = task_prefix(project);
    let tasks = task::load_tasks(project).map_err(|error| ChangeError::Store(error.to_string()))?;
    let canonical = |raw: &str| {
        tasks
            .iter()
            .find(|candidate| task::task_ids_equal(raw, &candidate.id, &prefix))
            .map(|candidate| candidate.id.clone())
    };
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for current in &tasks {
        let deps = overrides
            .get(&current.id)
            .cloned()
            .unwrap_or_else(|| current.dependencies.clone());
        graph.insert(
            current.id.clone(),
            deps.iter().filter_map(|raw| canonical(raw)).collect(),
        );
    }
    Ok(cyclic_dependencies(&graph))
}

fn changed_fields_between(current: &Task, merged: &MergeTask) -> Vec<String> {
    let current_merge = merge_from_task(current);
    diff_fields(Some(&current_merge), merged, Some(&current_merge))
        .into_iter()
        .filter(|diff| matches!(diff.status, DiffStatus::LocalOnly | DiffStatus::Converged))
        .map(|diff| diff.field)
        .collect()
}

/// Builds the stored preview item of one converged merge: the
/// document rendered through the shared backlog writers over the
/// current file content, bound to the current file revision.
#[allow(clippy::too_many_arguments)]
fn merged_preview_item(
    task_id: &str,
    current_task: &Task,
    current_content: &str,
    current_revision: &str,
    merged: &MergeTask,
    claim: ClaimSnapshot,
    frozen_updated_date: &str,
    config: &BacklogConfig,
) -> Result<StoredPreviewItem, ChangeError> {
    let merged_task = task_from_merge(
        current_task,
        merged,
        frozen_updated_date.to_string(),
        config,
    );
    let document =
        render_task_document(current_content, &merged_task).map_err(ChangeError::Invalid)?;
    let proposed_revision = sha256_hex(document.as_bytes());
    Ok(StoredPreviewItem {
        task_id: task_id.to_string(),
        edit: json!({ "merge": true, "title": merged.title }),
        expected_revision: current_revision.to_string(),
        original_content: current_content.to_string(),
        proposed_revision: Some(proposed_revision),
        proposed_content: Some(document.clone()),
        changed_fields: changed_fields_between(current_task, merged),
        mutated: document != current_content,
        claim,
    })
}

const MERGE_ACTION_DELETE: &str = "delete";
const MERGE_ACTION_RESTORE: &str = "restore";

/// Action marker of a merged preview item that resolves delete-versus-edit
/// independent of a normal document rewrite. Normal merged items carry only
/// `merge: true` and their title.
fn merge_action(item: &StoredPreviewItem) -> Option<&str> {
    item.edit.get("mergeAction").and_then(Value::as_str)
}

/// Deterministic revision recording the confirmed absence of a task
/// file. It is a valid SHA-256 so receipt invariants stay fail-closed
/// while remaining stable across retries and restarts.
fn deletion_revision(task_id: &str, expected_revision: &str) -> String {
    sha256_hex(format!("<hodei:tombstone>|{task_id}|{expected_revision}").as_bytes())
}

/// Looks up the durable tombstone conflict observed by an earlier pull
/// for exactly this preview's base and local candidates. Its presence
/// proves the remote side was a deletion even while the stale local
/// file remains on disk.
fn tombstone_conflict_for(
    store: &FileProposalStore,
    preview: &StoredPreview,
    item: &StoredPreviewItem,
) -> Result<Option<StoredConflict>, ChangeError> {
    let base_content = &item.original_content;
    let local_content = item
        .proposed_content
        .as_deref()
        .unwrap_or(&item.original_content);
    let base_revision = sha256_hex(base_content.as_bytes());
    let local_revision = sha256_hex(local_content.as_bytes());
    let conflict_id = FileProposalStore::conflict_id(
        &preview.token,
        &item.task_id,
        &base_revision,
        &local_revision,
        None,
        true,
        "delete-vs-edit",
    );
    store.load_conflict(&conflict_id).map_err(store_error)
}

fn delete_merge_preview_item(
    source: &StoredPreviewItem,
    current_revision: Option<&str>,
    claim: ClaimSnapshot,
) -> StoredPreviewItem {
    let expected_revision = current_revision
        .unwrap_or(&source.expected_revision)
        .to_string();
    let proposed_revision = deletion_revision(&source.task_id, &expected_revision);
    StoredPreviewItem {
        task_id: source.task_id.clone(),
        edit: json!({ "merge": true, "mergeAction": "delete" }),
        expected_revision,
        original_content: source.original_content.clone(),
        proposed_content: None,
        proposed_revision: Some(proposed_revision),
        changed_fields: source.changed_fields.clone(),
        mutated: true,
        claim,
    }
}

fn restore_merge_preview_item(
    source: &StoredPreviewItem,
    claim: ClaimSnapshot,
) -> StoredPreviewItem {
    let content = source
        .proposed_content
        .clone()
        .unwrap_or_else(|| source.original_content.clone());
    let proposed_revision = sha256_hex(content.as_bytes());
    StoredPreviewItem {
        task_id: source.task_id.clone(),
        edit: json!({ "merge": true, "mergeAction": "restore" }),
        expected_revision: source.expected_revision.clone(),
        original_content: source.original_content.clone(),
        proposed_content: Some(content),
        proposed_revision: Some(proposed_revision),
        changed_fields: source.changed_fields.clone(),
        mutated: true,
        claim,
    }
}

/// One item of a pull/resolve batch before publication decisions.
struct ItemMerge {
    source: StoredPreviewItem,
    outcome: String,
    diffs: Vec<hodei_boards_core::FieldDiff>,
    conflicts: Vec<FieldConflict>,
    merged: Option<MergeTask>,
    current: Option<(Task, String, String)>,
    preserved: bool,
    staged_sequence: Option<u64>,
    observed_content: Option<String>,
}

/// Demotes converged items whose merged dependencies cycle, builds
/// one merged preview from the survivors and renders the per-item
/// JSON report. Conflicted items keep their preserved candidates;
/// independent converged items are never held back by them.
#[allow(clippy::too_many_arguments)]
fn finish_merge_batch(
    project: &ProjectContext,
    store: &FileProposalStore,
    preview: &StoredPreview,
    binding: &ProposalBinding,
    items: &mut [ItemMerge],
    claims: &dyn ClaimSource,
    now_unix: i64,
    frozen_updated_date: String,
    build_resolution_preview: bool,
) -> Result<(Option<StoredPreview>, Vec<Value>), ChangeError> {
    let overrides: BTreeMap<String, Vec<String>> = items
        .iter()
        .filter(|item| item.outcome == "converged")
        .filter_map(|item| {
            item.merged
                .as_ref()
                .map(|merged| (item.source.task_id.clone(), merged.dependencies.clone()))
        })
        .collect();
    let cyclic = if overrides.is_empty() {
        BTreeSet::new()
    } else {
        cyclic_tasks(project, &overrides)?
    };
    let mut preview_items: Vec<StoredPreviewItem> = Vec::new();
    let mut conflict_ids: BTreeMap<String, String> = BTreeMap::new();
    for item in items.iter_mut() {
        if item.outcome == "converged" && cyclic.contains(&item.source.task_id) {
            let (base, local, remote) = item
                .diffs
                .iter()
                .find(|diff| diff.field == "dependencies")
                .map(|diff| (diff.base.clone(), diff.local.clone(), diff.remote.clone()))
                .unwrap_or_default();
            item.conflicts = vec![FieldConflict {
                field: "dependencies".to_string(),
                kind: MergeConflictKind::DependencyCycle,
                base,
                local,
                remote,
            }];
            item.outcome = "conflicted".to_string();
            item.merged = None;
            let current_revision = item
                .current
                .as_ref()
                .map(|(_, _, revision)| revision.clone());
            save_candidate(
                store,
                preview,
                &item.source,
                current_revision,
                "conflict",
                now_unix,
            )?;
            item.preserved = true;
        }
        if item.outcome != "converged" && item.outcome != "deleted" {
            // Preserve the common base, the local candidate and the
            // observed remote candidate (or tombstone marker) durably,
            // so resolving after a restart still sees all three sides.
            let base_content = item.source.original_content.clone();
            let local_content = item
                .source
                .proposed_content
                .clone()
                .unwrap_or_else(|| item.source.original_content.clone());
            let remote_deleted = item.outcome == "delete-vs-edit"
                || item
                    .conflicts
                    .iter()
                    .any(|conflict| conflict.kind == MergeConflictKind::DeleteVsEdit);
            let remote_content = if remote_deleted {
                None
            } else {
                item.observed_content.clone()
            };
            let base_revision = sha256_hex(base_content.as_bytes());
            let local_revision = sha256_hex(local_content.as_bytes());
            let remote_revision = remote_content
                .as_ref()
                .map(|content| sha256_hex(content.as_bytes()));
            let conflict_id = FileProposalStore::conflict_id(
                &preview.token,
                &item.source.task_id,
                &base_revision,
                &local_revision,
                remote_revision.as_deref(),
                remote_deleted,
                &item.outcome,
            );
            store
                .save_conflict(&StoredConflict {
                    schema_version: PROPOSALS_SCHEMA_VERSION,
                    conflict_id: conflict_id.clone(),
                    token: preview.token.clone(),
                    task_id: item.source.task_id.clone(),
                    outcome: item.outcome.clone(),
                    recorded_at_unix: now_unix,
                    base_revision,
                    local_revision,
                    remote_revision,
                    remote_deleted,
                    base_content,
                    local_content,
                    remote_content,
                    conflicts: serde_json::to_value(&item.conflicts).unwrap_or_else(|_| json!([])),
                })
                .map_err(store_error)?;
            conflict_ids.insert(item.source.task_id.clone(), conflict_id);
        }
        let needs_resolution_item = build_resolution_preview
            && (item.outcome == "deleted"
                || (item.outcome == "converged" && item.current.is_none()));
        if needs_resolution_item {
            let claim_record = claims
                .current_claim(&item.source.task_id)
                .map_err(ChangeError::Store)?;
            let claim = ClaimSnapshot::from_record(claim_record.as_ref(), now_unix);
            if item.outcome == "deleted" {
                let current_revision = item
                    .current
                    .as_ref()
                    .map(|(_, _, revision)| revision.as_str());
                preview_items.push(delete_merge_preview_item(
                    &item.source,
                    current_revision,
                    claim,
                ));
            } else {
                preview_items.push(restore_merge_preview_item(&item.source, claim));
            }
        } else if item.outcome == "converged" {
            if let (Some(merged), Some((current_task, current_content, current_revision))) =
                (&item.merged, &item.current)
            {
                let claim_record = claims
                    .current_claim(&item.source.task_id)
                    .map_err(ChangeError::Store)?;
                let claim = ClaimSnapshot::from_record(claim_record.as_ref(), now_unix);
                preview_items.push(merged_preview_item(
                    &item.source.task_id,
                    current_task,
                    current_content,
                    current_revision,
                    merged,
                    claim,
                    &frozen_updated_date,
                    &project.config,
                )?);
            }
        }
    }
    let merged_preview = if preview_items.is_empty() {
        None
    } else {
        Some(mint_and_store_preview(
            project,
            binding,
            preview_items,
            now_unix,
            frozen_updated_date,
        )?)
    };
    let item_jsons = items
        .iter()
        .map(|item| {
            json!({
                "taskId": item.source.task_id,
                "outcome": item.outcome,
                "fieldDiff": serde_json::to_value(&item.diffs).unwrap_or_else(|_| json!([])),
                "conflicts": serde_json::to_value(&item.conflicts).unwrap_or_else(|_| json!([])),
                "preservedCandidate": item.preserved,
                "stagedSequence": item.staged_sequence,
                "currentRevision": item.current.as_ref().map(|(_, _, revision)| revision.clone()),
                "conflictId": conflict_ids.get(&item.source.task_id),
            })
        })
        .collect();
    Ok((merged_preview, item_jsons))
}

fn unparsed_conflict() -> FieldConflict {
    FieldConflict {
        field: "task".to_string(),
        kind: MergeConflictKind::ValueDiverged,
        base: "<unparseable>".to_string(),
        local: "<unparseable>".to_string(),
        remote: "<unparseable>".to_string(),
    }
}

/// Parses `content` as the merge snapshot of `expected_id`, refusing
/// documents whose parsed identity is another task (or no task at
/// all). The backlog parser accepts frontmatter-less text as an
/// empty task, so an observed remote payload is only trusted when
/// its parsed `id` names the item being integrated (review B1 on
/// HDB-75): garbage and foreign documents both fail closed here.
fn parse_merge_for(content: &str, expected_id: &str, prefix: &str) -> Option<MergeTask> {
    let parsed = task::parse_task(content, None).ok()?;
    if task::task_ids_equal(&parsed.id, expected_id, prefix) {
        Some(merge_from_task(&parsed))
    } else {
        None
    }
}

/// Whether a file for `task_id` sits in the active tasks directory
/// even though the snapshot loader did not return it as that task
/// (present but unloadable: skipped parse or a foreign document
/// under this task's file name). Such a file is corrupt evidence,
/// not a remote deletion, so callers label it unparsed/conflicted
/// instead of deleted/delete-vs-edit.
fn task_file_present_but_unloadable(project: &ProjectContext, task_id: &str, prefix: &str) -> bool {
    let directory = project.tasks_dir();
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(stem) = name.strip_suffix(".md") else {
            return false;
        };
        let id_part = stem.split(" - ").next().unwrap_or(stem).trim();
        task::task_ids_equal(id_part, task_id, prefix)
    })
}

#[allow(clippy::too_many_arguments)]
fn pull_item(
    project: &ProjectContext,
    store: &FileProposalStore,
    preview: &StoredPreview,
    item: &StoredPreviewItem,
    staged: &[RemoteEvent],
    prefix: &str,
    now_unix: i64,
    visible_ids: Option<&BTreeSet<String>>,
    deletable: Option<&BTreeSet<String>>,
) -> Result<ItemMerge, ChangeError> {
    let snapshot = task_snapshot(project, &item.task_id, visible_ids)?;
    let current = snapshot
        .as_ref()
        .map(|(task, snap)| (task.clone(), snap.content.clone(), snap.revision.clone()));
    let current_revision = current.as_ref().map(|(_, _, revision)| revision.clone());
    let unloadable_present =
        current.is_none() && task_file_present_but_unloadable(project, &item.task_id, prefix);
    let best = staged
        .iter()
        .filter(|event| task::task_ids_equal(event.item_id(), &item.task_id, prefix))
        .max_by_key(|event| event.sequence());
    let staged_sequence = best.map(|event| event.sequence());
    let observed_content = match best {
        Some(event) => event.kind().content().map(str::to_string),
        None => current.as_ref().map(|(_, content, _)| content.clone()),
    };
    let observed_revision = match best.and_then(|event| event.kind().content()) {
        Some(content) => Some(sha256_hex(content.as_bytes())),
        None => current_revision.clone(),
    };
    let source = item.clone();
    let local_content = item
        .proposed_content
        .as_deref()
        .unwrap_or(&item.original_content);
    let (Some(base_merge), Some(local_merge)) = (
        parse_merge(&item.original_content),
        parse_merge(local_content),
    ) else {
        save_candidate(
            store,
            preview,
            item,
            observed_revision,
            "conflict",
            now_unix,
        )?;
        return Ok(ItemMerge {
            source,
            outcome: "conflicted".to_string(),
            diffs: Vec::new(),
            conflicts: vec![unparsed_conflict()],
            merged: None,
            current,
            preserved: true,
            observed_content: observed_content.clone(),
            staged_sequence,
        });
    };
    enum RemoteState {
        Present(MergeTask),
        Deleted,
        Unparsed,
    }
    let remote_state = match best {
        Some(event) => match event.kind() {
            RemoteEventKind::Tombstone => RemoteState::Deleted,
            RemoteEventKind::Upsert { content } => {
                match parse_merge_for(content, &item.task_id, prefix) {
                    Some(remote) => RemoteState::Present(remote),
                    None => RemoteState::Unparsed,
                }
            }
        },
        None => match &snapshot {
            Some((_, snap)) => match parse_merge_for(&snap.content, &item.task_id, prefix) {
                Some(remote) => RemoteState::Present(remote),
                None => RemoteState::Unparsed,
            },
            None => {
                if unloadable_present {
                    RemoteState::Unparsed
                } else {
                    RemoteState::Deleted
                }
            }
        },
    };
    match remote_state {
        RemoteState::Unparsed => {
            save_candidate(
                store,
                preview,
                item,
                observed_revision,
                "conflict",
                now_unix,
            )?;
            Ok(ItemMerge {
                source,
                outcome: "conflicted".to_string(),
                diffs: Vec::new(),
                conflicts: vec![unparsed_conflict()],
                merged: None,
                current,
                preserved: true,
                observed_content: observed_content.clone(),
                staged_sequence,
            })
        }
        RemoteState::Deleted => {
            let diffs = diff_fields(Some(&base_merge), &local_merge, None);
            let outcome = merge_tasks(Some(&base_merge), &local_merge, None);
            match outcome {
                MergeOutcome::Converged(None) => {
                    // A converged deletion removes the file only
                    // when the caller gated this task as deletable
                    // (HDB-77): with a gate, unlisted tasks keep
                    // their file and are reported as deleted only.
                    let may_delete = deletable.is_none_or(|allowed| {
                        allowed
                            .iter()
                            .any(|id| task::task_ids_equal(id, &item.task_id, prefix))
                    });
                    if may_delete {
                        if let Some((task, _, _)) = &current {
                            if let Some(path) = &task.file_path {
                                std::fs::remove_file(path)
                                    .map_err(|error| ChangeError::Store(error.to_string()))?;
                            }
                        }
                    }
                    Ok(ItemMerge {
                        source,
                        outcome: "deleted".to_string(),
                        diffs,
                        conflicts: Vec::new(),
                        merged: None,
                        current: None,
                        preserved: false,
                        observed_content: observed_content.clone(),
                        staged_sequence,
                    })
                }
                MergeOutcome::Converged(Some(_)) => {
                    save_candidate(
                        store,
                        preview,
                        item,
                        observed_revision,
                        "conflict",
                        now_unix,
                    )?;
                    Ok(ItemMerge {
                        source,
                        outcome: "conflicted".to_string(),
                        diffs,
                        conflicts: vec![unparsed_conflict()],
                        merged: None,
                        current,
                        preserved: true,
                        observed_content: observed_content.clone(),
                        staged_sequence,
                    })
                }
                MergeOutcome::Conflicted(conflicts) => {
                    let word = merge_outcome_word(&MergeOutcome::Conflicted(conflicts.clone()));
                    save_candidate(
                        store,
                        preview,
                        item,
                        observed_revision,
                        "conflict",
                        now_unix,
                    )?;
                    Ok(ItemMerge {
                        source,
                        outcome: word.to_string(),
                        diffs,
                        conflicts,
                        merged: None,
                        current,
                        preserved: true,
                        observed_content: observed_content.clone(),
                        staged_sequence,
                    })
                }
            }
        }
        RemoteState::Present(remote_merge) => {
            if unloadable_present {
                save_candidate(
                    store,
                    preview,
                    item,
                    observed_revision,
                    "conflict",
                    now_unix,
                )?;
                return Ok(ItemMerge {
                    source,
                    outcome: "conflicted".to_string(),
                    diffs: Vec::new(),
                    conflicts: vec![unparsed_conflict()],
                    merged: None,
                    current: None,
                    preserved: true,
                    observed_content: observed_content.clone(),
                    staged_sequence,
                });
            }
            let diffs = diff_fields(Some(&base_merge), &local_merge, Some(&remote_merge));
            let outcome = merge_tasks(Some(&base_merge), &local_merge, Some(&remote_merge));
            match outcome {
                MergeOutcome::Converged(Some(merged)) => {
                    if current.is_none() {
                        let conflicts = vec![FieldConflict {
                            field: "task".to_string(),
                            kind: MergeConflictKind::DeleteVsEdit,
                            base: base_merge.title.clone(),
                            local: local_merge.title.clone(),
                            remote: remote_merge.title.clone(),
                        }];
                        save_candidate(store, preview, item, None, "conflict", now_unix)?;
                        Ok(ItemMerge {
                            source,
                            outcome: "delete-vs-edit".to_string(),
                            diffs,
                            conflicts,
                            merged: None,
                            current: None,
                            preserved: true,
                            observed_content: observed_content.clone(),
                            staged_sequence,
                        })
                    } else {
                        Ok(ItemMerge {
                            source,
                            outcome: "converged".to_string(),
                            diffs,
                            conflicts: Vec::new(),
                            merged: Some(*merged),
                            current,
                            preserved: false,
                            observed_content: observed_content.clone(),
                            staged_sequence,
                        })
                    }
                }
                MergeOutcome::Converged(None) => {
                    save_candidate(
                        store,
                        preview,
                        item,
                        observed_revision,
                        "conflict",
                        now_unix,
                    )?;
                    Ok(ItemMerge {
                        source,
                        outcome: "conflicted".to_string(),
                        diffs,
                        conflicts: vec![unparsed_conflict()],
                        merged: None,
                        current,
                        preserved: true,
                        observed_content: observed_content.clone(),
                        staged_sequence,
                    })
                }
                MergeOutcome::Conflicted(conflicts) => {
                    let word = merge_outcome_word(&MergeOutcome::Conflicted(conflicts.clone()));
                    save_candidate(
                        store,
                        preview,
                        item,
                        observed_revision,
                        "conflict",
                        now_unix,
                    )?;
                    Ok(ItemMerge {
                        source,
                        outcome: word.to_string(),
                        diffs,
                        conflicts,
                        merged: None,
                        current,
                        preserved: true,
                        observed_content: observed_content.clone(),
                        staged_sequence,
                    })
                }
            }
        }
    }
}

/// Pulls the observed remote state into a previewed proposal and
/// merges it three-way (base, local candidate, remote).
///
/// `staged` is the already-loaded staged replica for the cursor
/// (for example `SyncStore::staged_events` at the async edge): the
/// latest event per task wins, an upsert contributes its document
/// and a tombstone is a remote deletion. An upsert whose parsed
/// `id` does not name the staged task (garbage without frontmatter
/// or another task's document) is unparsed: the item conflicts,
/// its candidate is preserved and nothing is integrated. Without
/// a staged event for a task, the current file is the observed
/// remote. Converged
/// items become one new merged preview bound to the current file
/// revision; conflicted items (including delete versus edit) keep
/// their preserved candidate and write nothing, while independent
/// items still converge. Nothing is published here: call
/// [`publish_merged_change`] with the returned preview token.
#[allow(clippy::too_many_arguments)]
pub fn pull_changes(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    staged: &[RemoteEvent],
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    pull_changes_gated(
        project,
        token,
        presented,
        staged,
        claims,
        now_unix,
        visible_ids,
        None,
    )
}

/// Like [`pull_changes`], but a converged remote deletion removes
/// the local file only for tasks named in `deletable` (canonical
/// task identity, prefix spellings accepted). `None` keeps the
/// legacy ungated behaviour. Gated-out deletions are reported
/// with outcome `deleted` and their file is preserved untouched,
/// so a sync policy can hold a deletion back without losing the
/// merged preview of independent items (HDB-77).
#[allow(clippy::too_many_arguments)]
pub fn pull_changes_gated(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    staged: &[RemoteEvent],
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&BTreeSet<String>>,
    deletable: Option<&BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let preview = revalidate_preview(&store, token, presented)?;
    let prefix = task_prefix(project);
    let frozen_updated_date = format_utc_seconds(now_unix.max(0) as u64);
    let mut items: Vec<ItemMerge> = Vec::with_capacity(preview.items.len());
    for item in &preview.items {
        items.push(pull_item(
            project,
            &store,
            &preview,
            item,
            staged,
            &prefix,
            now_unix,
            visible_ids,
            deletable,
        )?);
    }
    let (merged_preview, item_jsons) = finish_merge_batch(
        project,
        &store,
        &preview,
        presented,
        &mut items,
        claims,
        now_unix,
        frozen_updated_date,
        false,
    )?;
    let mut out = json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "token": preview.token,
        "previewToken": merged_preview.as_ref().map(|merged| merged.token.clone()),
        "items": item_jsons,
    });
    if let Some(merged) = &merged_preview {
        out["preview"] = preview_json(merged);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn resolve_item(
    project: &ProjectContext,
    store: &FileProposalStore,
    preview: &StoredPreview,
    item: &StoredPreviewItem,
    resolutions: &BTreeMap<String, MergeSide>,
    expected_remote_revision: &str,
    now_unix: i64,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<ItemMerge, ChangeError> {
    let snapshot = task_snapshot(project, &item.task_id, visible_ids)?;
    // A tombstone recorded by pull defines the remote side even while
    // the stale local file remains on disk; an absent file is itself a
    // tombstone. Only a present remote document is merged as content.
    let tombstone_conflict = tombstone_conflict_for(store, preview, item)?;
    let remote_tombstone = tombstone_conflict.is_some() || snapshot.is_none();
    let observed_content = if remote_tombstone {
        None
    } else {
        snapshot.as_ref().map(|(_, snap)| snap.content.clone())
    };
    let source = item.clone();
    let local_content = item
        .proposed_content
        .as_deref()
        .unwrap_or(&item.original_content);
    let (Some(base_merge), Some(local_merge)) = (
        parse_merge(&item.original_content),
        parse_merge(local_content),
    ) else {
        let current_revision = snapshot.as_ref().map(|(_, snap)| snap.revision.clone());
        save_candidate(store, preview, item, current_revision, "conflict", now_unix)?;
        let current = snapshot.map(|(task, snap)| (task, snap.content, snap.revision));
        return Ok(ItemMerge {
            source,
            outcome: "conflicted".to_string(),
            diffs: Vec::new(),
            conflicts: vec![unparsed_conflict()],
            merged: None,
            current,
            preserved: true,
            observed_content: observed_content.clone(),
            staged_sequence: None,
        });
    };
    if snapshot.is_none()
        && task_file_present_but_unloadable(project, &item.task_id, &task_prefix(project))
    {
        save_candidate(store, preview, item, None, "conflict", now_unix)?;
        return Ok(ItemMerge {
            source,
            outcome: "conflicted".to_string(),
            diffs: Vec::new(),
            conflicts: vec![unparsed_conflict()],
            merged: None,
            current: None,
            preserved: true,
            observed_content: observed_content.clone(),
            staged_sequence: None,
        });
    }
    if remote_tombstone {
        let current = snapshot
            .as_ref()
            .map(|(task, snap)| (task.clone(), snap.content.clone(), snap.revision.clone()));
        let diffs = diff_fields(Some(&base_merge), &local_merge, None);
        if let Some((_, _, revision)) = &current {
            if revision != expected_remote_revision {
                let observed = merge_tasks(Some(&base_merge), &local_merge, None);
                let conflicts = observed.conflicts().to_vec();
                save_candidate(
                    store,
                    preview,
                    item,
                    Some(revision.clone()),
                    "conflict",
                    now_unix,
                )?;
                return Ok(ItemMerge {
                    source,
                    outcome: "stale-remote".to_string(),
                    diffs,
                    conflicts,
                    merged: None,
                    current,
                    preserved: true,
                    observed_content: None,
                    staged_sequence: None,
                });
            }
        }
        let outcome =
            merge_tasks_with_resolutions(Some(&base_merge), &local_merge, None, resolutions);
        return match outcome {
            MergeOutcome::Converged(None) => Ok(ItemMerge {
                source,
                outcome: "deleted".to_string(),
                diffs,
                conflicts: Vec::new(),
                merged: None,
                current,
                preserved: false,
                observed_content: None,
                staged_sequence: None,
            }),
            MergeOutcome::Converged(Some(merged)) => Ok(ItemMerge {
                source,
                outcome: "converged".to_string(),
                diffs,
                conflicts: Vec::new(),
                merged: Some(*merged),
                current,
                preserved: false,
                observed_content: None,
                staged_sequence: None,
            }),
            MergeOutcome::Conflicted(conflicts) => {
                let word = merge_outcome_word(&MergeOutcome::Conflicted(conflicts.clone()));
                let current_revision = current
                    .as_ref()
                    .map(|(_, _, revision)| revision.clone());
                save_candidate(store, preview, item, current_revision, "conflict", now_unix)?;
                Ok(ItemMerge {
                    source,
                    outcome: word.to_string(),
                    diffs,
                    conflicts,
                    merged: None,
                    current,
                    preserved: true,
                    observed_content: None,
                    staged_sequence: None,
                })
            }
        };
    }
    let Some((current_task, snap)) = snapshot else {
        unreachable!("a present remote always has a snapshot");
    };
    let current = (
        current_task.clone(),
        snap.content.clone(),
        snap.revision.clone(),
    );
    let Some(remote_merge) = parse_merge_for(&snap.content, &item.task_id, &task_prefix(project))
    else {
        save_candidate(
            store,
            preview,
            item,
            Some(snap.revision.clone()),
            "conflict",
            now_unix,
        )?;
        return Ok(ItemMerge {
            source,
            outcome: "conflicted".to_string(),
            diffs: Vec::new(),
            conflicts: vec![unparsed_conflict()],
            merged: None,
            current: Some(current),
            preserved: true,
            observed_content: observed_content.clone(),
            staged_sequence: None,
        });
    };
    let diffs = diff_fields(Some(&base_merge), &local_merge, Some(&remote_merge));
    if snap.revision != expected_remote_revision {
        let observed = merge_tasks(Some(&base_merge), &local_merge, Some(&remote_merge));
        let conflicts = observed.conflicts().to_vec();
        save_candidate(
            store,
            preview,
            item,
            Some(snap.revision.clone()),
            "conflict",
            now_unix,
        )?;
        return Ok(ItemMerge {
            source,
            outcome: "stale-remote".to_string(),
            diffs,
            conflicts,
            merged: None,
            current: Some(current),
            preserved: true,
            observed_content: observed_content.clone(),
            staged_sequence: None,
        });
    }
    let outcome = merge_tasks_with_resolutions(
        Some(&base_merge),
        &local_merge,
        Some(&remote_merge),
        resolutions,
    );
    match outcome {
        MergeOutcome::Converged(Some(merged)) => Ok(ItemMerge {
            source,
            outcome: "converged".to_string(),
            diffs,
            conflicts: Vec::new(),
            merged: Some(*merged),
            current: Some(current),
            preserved: false,
            observed_content: observed_content.clone(),
            staged_sequence: None,
        }),
        MergeOutcome::Converged(None) | MergeOutcome::Conflicted(_) => {
            let conflicts = outcome.conflicts().to_vec();
            let word = merge_outcome_word(&outcome);
            save_candidate(
                store,
                preview,
                item,
                Some(snap.revision.clone()),
                "conflict",
                now_unix,
            )?;
            Ok(ItemMerge {
                source,
                outcome: word.to_string(),
                diffs,
                conflicts,
                merged: None,
                current: Some(current),
                preserved: true,
                observed_content: observed_content.clone(),
                staged_sequence: None,
            })
        }
    }
}

fn fields_map(resolutions: &BTreeMap<String, MergeSide>) -> BTreeMap<String, String> {
    resolutions
        .iter()
        .map(|(field, side)| (field.clone(), side.as_str().to_string()))
        .collect()
}

fn resolution_decision_json(decision: &StoredResolution) -> Value {
    json!({
        "decisionId": decision.decision_id,
        "token": decision.token,
        "taskId": decision.task_id,
        "actor": decision.actor,
        "decidedAtUnix": decision.decided_at_unix,
        "expectedRemoteRevision": decision.expected_remote_revision,
        "fields": decision.fields,
        "outcome": decision.outcome,
        "state": decision.state,
        "mergedPreviewToken": decision.merged_preview_token,
        "proposedRevision": decision.proposed_revision,
        "baseRevision": decision.base_revision,
        "localRevision": decision.local_revision,
        "remoteRevision": decision.remote_revision,
        "remoteDeleted": decision.remote_deleted,
        "baseContent": decision.base_content,
        "localContent": decision.local_content,
        "remoteContent": decision.remote_content,
        "conflictId": decision.conflict_id,
        "confirmedAtUnix": decision.confirmed_at_unix,
        "resultingRevision": decision.resulting_revision,
    })
}

/// Returns the report of an identical previously recorded resolution so
/// resolving again after a restart reuses the attributed decision and
/// mints no new preview or event. Any missing or mismatched piece
/// falls back to computing the resolution again.
fn reuse_resolution_decision(
    project: &ProjectContext,
    store: &FileProposalStore,
    preview: &StoredPreview,
    presented: &ProposalBinding,
    fields: &BTreeMap<String, String>,
    expected_remote_revision: &str,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<Option<Value>, ChangeError> {
    let mut decisions: Vec<StoredResolution> = Vec::with_capacity(preview.items.len());
    for item in &preview.items {
        let decision_id = FileProposalStore::resolution_id(
            &preview.token,
            &item.task_id,
            &presented.actor,
            expected_remote_revision,
            fields,
        );
        let Some(decision) = store.load_resolution(&decision_id).map_err(store_error)? else {
            return Ok(None);
        };
        if decision.token != preview.token
            || decision.actor != presented.actor
            || decision.binding != *presented
            || decision.expected_remote_revision != expected_remote_revision
            || decision.fields != *fields
        {
            return Ok(None);
        }
        // A repeated decision is reusable while the remote still sits
        // at the revision it was taken against, or after its effect
        // already materialized the proposed revision. A moved remote
        // falls through to the conditional stale check.
        match task_snapshot(project, &item.task_id, visible_ids)? {
            Some((_, snapshot)) => {
                let expected_match = snapshot.revision == expected_remote_revision;
                let applied_match = decision.resulting_revision.as_deref()
                    == Some(snapshot.revision.as_str())
                    || decision.proposed_revision.as_deref() == Some(snapshot.revision.as_str());
                if !expected_match && !applied_match {
                    return Ok(None);
                }
            }
            None => {
                // An absent task matches a tombstone decision (delete
                // materialized or restore still pending); decisions over
                // a present remote must recompute instead of masking a
                // deletion.
                if !decision.remote_deleted && decision.outcome != "deleted" {
                    return Ok(None);
                }
            }
        }
        decisions.push(decision);
    }
    let mut merged_token: Option<String> = None;
    for decision in &decisions {
        if let Some(token) = &decision.merged_preview_token {
            match &merged_token {
                Some(existing) if existing != token => return Ok(None),
                Some(_) => {}
                None => merged_token = Some(token.clone()),
            }
        }
    }
    let merged_preview = match &merged_token {
        Some(token) => match store.load_preview(token).map_err(store_error)? {
            Some(loaded) => Some(loaded),
            None => return Ok(None),
        },
        None => None,
    };
    let items: Vec<Value> = decisions
        .iter()
        .map(|decision| decision.item_report.clone())
        .collect();
    let mut out = json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "token": preview.token,
        "previewToken": merged_token,
        "replacesToken": preview.token,
        "outcome": if merged_preview.is_some() { "converged" } else { "conflicted" },
        "items": items,
        "decisions": decisions.iter().map(resolution_decision_json).collect::<Vec<_>>(),
        "reusedDecision": true,
    });
    if let Some(merged) = &merged_preview {
        out["preview"] = preview_json(merged);
    }
    Ok(Some(out))
}

/// Resolves conflicted fields of a previewed proposal and mints a
/// new merged preview bound to the last observed remote revision.
///
/// `resolutions` names, per field, the side to keep (`local` keeps
/// the candidate value, `remote` the observed one), including the
/// task-level delete-versus-edit choice. A tombstone observed by
/// `pull_changes` (or an already absent task file) is honored in both
/// directions: `task=remote` mints a preview that confirms the deletion
/// without imposing the local edit, while `task=local` keeps or
/// restores the local candidate even when the file vanished, preserving
/// the common base and both candidates in the decision. Resolution is
/// conditional: when the current file revision no longer equals
/// `expected_remote_revision` (a second race), nothing is previewed
/// or written and the candidate is preserved with a `stale-remote`
/// outcome. Unresolved divergent fields likewise stay conflicted. The
/// attributed decision (actor, chosen sides, base and both candidates,
/// including the tombstone marker and its conflict identity) is
/// recorded apart from the local proposal and reused when the same
/// decision is repeated after a restart, even while the task file is
/// absent. Publishing the returned preview revalidates its revision
/// again (see [`publish_merged_change`]).
#[allow(clippy::too_many_arguments)]
pub fn resolve_change(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    resolutions: &BTreeMap<String, MergeSide>,
    expected_remote_revision: &str,
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    if expected_remote_revision.trim().is_empty() {
        return Err(ChangeError::Invalid(
            "expectedRemoteRevision is required".to_string(),
        ));
    }
    let store = FileProposalStore::for_project(project);
    let preview = revalidate_preview(&store, token, presented)?;
    let fields = fields_map(resolutions);
    if let Some(reused) = reuse_resolution_decision(
        project,
        &store,
        &preview,
        presented,
        &fields,
        expected_remote_revision,
        visible_ids,
    )? {
        return Ok(reused);
    }
    let frozen_updated_date = format_utc_seconds(now_unix.max(0) as u64);
    let mut items: Vec<ItemMerge> = Vec::with_capacity(preview.items.len());
    for item in &preview.items {
        items.push(resolve_item(
            project,
            &store,
            &preview,
            item,
            resolutions,
            expected_remote_revision,
            now_unix,
            visible_ids,
        )?);
    }
    let (merged_preview, mut item_jsons) = finish_merge_batch(
        project,
        &store,
        &preview,
        presented,
        &mut items,
        claims,
        now_unix,
        frozen_updated_date,
        true,
    )?;
    let actor = presented.actor.clone();
    let mut decisions: Vec<StoredResolution> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if matches!(item.outcome.as_str(), "stale-remote" | "unparsed") {
            continue;
        }
        let decision_id = FileProposalStore::resolution_id(
            &preview.token,
            &item.source.task_id,
            &actor,
            expected_remote_revision,
            &fields,
        );
        let base_content = item.source.original_content.clone();
        let local_content = item
            .source
            .proposed_content
            .clone()
            .unwrap_or_else(|| item.source.original_content.clone());
        let tombstone_conflict = tombstone_conflict_for(&store, &preview, &item.source)?;
        let remote_deleted = tombstone_conflict.is_some()
            || matches!(item.outcome.as_str(), "delete-vs-edit" | "deleted")
            || (item.outcome == "converged" && item.observed_content.is_none());
        let remote_content = if remote_deleted {
            None
        } else {
            item.observed_content.clone()
        };
        let base_revision = sha256_hex(base_content.as_bytes());
        let local_revision = sha256_hex(local_content.as_bytes());
        let remote_revision = remote_content
            .as_ref()
            .map(|content| sha256_hex(content.as_bytes()));
        let merged_candidate = merged_preview.as_ref().and_then(|merged| {
            merged
                .items
                .iter()
                .find(|candidate| candidate.task_id == item.source.task_id)
                .map(|candidate| (merged.token.clone(), candidate.proposed_revision.clone()))
        });
        let merged_preview_token = merged_candidate
            .as_ref()
            .map(|(token, _)| token.clone());
        let proposed_revision = merged_candidate.and_then(|(_, revision)| revision);
        let conflict_id = tombstone_conflict
            .as_ref()
            .map(|conflict| conflict.conflict_id.clone())
            .or_else(|| {
                item_jsons
                    .get(index)
                    .and_then(|report| report.get("conflictId"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
        let mut report = item_jsons[index].clone();
        if let Value::Object(map) = &mut report {
            map.insert(
                "resolutionDecisionId".to_string(),
                json!(decision_id.clone()),
            );
            if let Some(conflict_id) = &conflict_id {
                map.insert("conflictId".to_string(), json!(conflict_id.clone()));
            }
        }
        item_jsons[index] = report.clone();
        let decision = StoredResolution {
            schema_version: PROPOSALS_SCHEMA_VERSION,
            decision_id: decision_id.clone(),
            token: preview.token.clone(),
            binding: presented.clone(),
            actor: actor.clone(),
            decided_at_unix: now_unix,
            expected_remote_revision: expected_remote_revision.to_string(),
            task_id: item.source.task_id.clone(),
            fields: fields.clone(),
            outcome: item.outcome.clone(),
            state: "decided".to_string(),
            merged_preview_token,
            proposed_revision,
            base_revision,
            local_revision,
            remote_revision,
            remote_deleted,
            base_content,
            local_content,
            remote_content,
            item_report: report,
            confirmed_at_unix: None,
            resulting_revision: None,
            conflict_id,
        };
        store.save_resolution(&decision).map_err(store_error)?;
        let stored = store
            .load_resolution(&decision_id)
            .map_err(store_error)?
            .unwrap_or(decision);
        decisions.push(stored);
    }
    let mut out = json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "token": preview.token,
        "previewToken": merged_preview.as_ref().map(|merged| merged.token.clone()),
        "replacesToken": preview.token,
        "outcome": if merged_preview.is_some() { "converged" } else { "conflicted" },
        "items": item_jsons,
        "decisions": decisions.iter().map(resolution_decision_json).collect::<Vec<_>>(),
    });
    if let Some(merged) = &merged_preview {
        out["preview"] = preview_json(merged);
    }
    Ok(out)
}

// --- Mode-gated synchronization (HDB-77 / DIST-SYN5) ------------------
//
// `sync_changes` orchestrates the primitives above under a pure
// core policy: the caller supplies the already-staged replica
// (loaded at the async edge from the SYN1 store; this function
// never opens the network itself) and a previewed local
// candidate. Planning is a read-only assessment that mirrors
// `pull_item` without its effects: a dry run, an offline run, a
// manual run without an order and a source that accepts no
// publication stop there and write nothing at all. A publishing
// run delegates integration to the gated pull (conflicts keep
// their preserved candidates, deletions apply only to gated
// tasks), then mints a subset preview holding exactly the items
// whose assessed plan is `Publish` and whose merged document
// still matches the assessment, and publishes only that subset
// through the same conditional receipt path. Sensitive decisions
// (accepting a criterion, deleting, changing criteria) publish
// only with their specific grant; conflicts are never resolved
// here and stay retained for the explicit SYN3 resolution path.

/// Read-only assessment of one preview item against the observed
/// remote (latest staged event per task, else the current file).
/// Mirrors the remote-state logic of `pull_item` without any of
/// its effects: no candidate is preserved, no file is removed,
/// no preview is minted.
struct ItemAssessment {
    source: StoredPreviewItem,
    outcome: String,
    diffs: Vec<hodei_boards_core::FieldDiff>,
    conflicts: Vec<FieldConflict>,
    merged: Option<MergeTask>,
    current: Option<(Task, String, String)>,
    staged_sequence: Option<u64>,
}

fn assess_pull_item(
    project: &ProjectContext,
    item: &StoredPreviewItem,
    staged: &[RemoteEvent],
    prefix: &str,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<ItemAssessment, ChangeError> {
    let snapshot = task_snapshot(project, &item.task_id, visible_ids)?;
    let current = snapshot
        .as_ref()
        .map(|(task, snap)| (task.clone(), snap.content.clone(), snap.revision.clone()));
    let unloadable_present =
        current.is_none() && task_file_present_but_unloadable(project, &item.task_id, prefix);
    let best = staged
        .iter()
        .filter(|event| task::task_ids_equal(event.item_id(), &item.task_id, prefix))
        .max_by_key(|event| event.sequence());
    let staged_sequence = best.map(|event| event.sequence());
    let source = item.clone();
    let local_content = item
        .proposed_content
        .as_deref()
        .unwrap_or(&item.original_content);
    let (Some(base_merge), Some(local_merge)) = (
        parse_merge(&item.original_content),
        parse_merge(local_content),
    ) else {
        return Ok(ItemAssessment {
            source,
            outcome: "conflicted".to_string(),
            diffs: Vec::new(),
            conflicts: vec![unparsed_conflict()],
            merged: None,
            current,
            staged_sequence,
        });
    };
    enum RemoteState {
        Present(MergeTask),
        Deleted,
        Unparsed,
    }
    let remote_state = match best {
        Some(event) => match event.kind() {
            RemoteEventKind::Tombstone => RemoteState::Deleted,
            RemoteEventKind::Upsert { content } => {
                match parse_merge_for(content, &item.task_id, prefix) {
                    Some(remote) => RemoteState::Present(remote),
                    None => RemoteState::Unparsed,
                }
            }
        },
        None => match &snapshot {
            Some((_, snap)) => match parse_merge_for(&snap.content, &item.task_id, prefix) {
                Some(remote) => RemoteState::Present(remote),
                None => RemoteState::Unparsed,
            },
            None => {
                if unloadable_present {
                    RemoteState::Unparsed
                } else {
                    RemoteState::Deleted
                }
            }
        },
    };
    let conflicted = |outcome: &str,
                      diffs: Vec<hodei_boards_core::FieldDiff>,
                      conflicts: Vec<FieldConflict>|
     -> ItemAssessment {
        ItemAssessment {
            source: source.clone(),
            outcome: outcome.to_string(),
            diffs,
            conflicts,
            merged: None,
            current: current.clone(),
            staged_sequence,
        }
    };
    match remote_state {
        RemoteState::Unparsed => Ok(conflicted(
            "conflicted",
            Vec::new(),
            vec![unparsed_conflict()],
        )),
        RemoteState::Deleted => {
            let diffs = diff_fields(Some(&base_merge), &local_merge, None);
            match merge_tasks(Some(&base_merge), &local_merge, None) {
                MergeOutcome::Converged(None) => Ok(ItemAssessment {
                    source,
                    outcome: "deleted".to_string(),
                    diffs,
                    conflicts: Vec::new(),
                    merged: None,
                    current,
                    staged_sequence,
                }),
                MergeOutcome::Converged(Some(_)) => {
                    Ok(conflicted("conflicted", diffs, vec![unparsed_conflict()]))
                }
                MergeOutcome::Conflicted(conflicts) => {
                    let word = merge_outcome_word(&MergeOutcome::Conflicted(conflicts.clone()));
                    Ok(conflicted(word, diffs, conflicts))
                }
            }
        }
        RemoteState::Present(remote_merge) => {
            if unloadable_present {
                return Ok(conflicted(
                    "conflicted",
                    Vec::new(),
                    vec![unparsed_conflict()],
                ));
            }
            let diffs = diff_fields(Some(&base_merge), &local_merge, Some(&remote_merge));
            match merge_tasks(Some(&base_merge), &local_merge, Some(&remote_merge)) {
                MergeOutcome::Converged(Some(merged)) => {
                    if current.is_none() {
                        let conflicts = vec![FieldConflict {
                            field: "task".to_string(),
                            kind: MergeConflictKind::DeleteVsEdit,
                            base: base_merge.title.clone(),
                            local: local_merge.title.clone(),
                            remote: remote_merge.title.clone(),
                        }];
                        Ok(conflicted("delete-vs-edit", diffs, conflicts))
                    } else {
                        Ok(ItemAssessment {
                            source,
                            outcome: "converged".to_string(),
                            diffs,
                            conflicts: Vec::new(),
                            merged: Some(*merged),
                            current,
                            staged_sequence,
                        })
                    }
                }
                MergeOutcome::Converged(None) => {
                    Ok(conflicted("conflicted", diffs, vec![unparsed_conflict()]))
                }
                MergeOutcome::Conflicted(conflicts) => {
                    let word = merge_outcome_word(&MergeOutcome::Conflicted(conflicts.clone()));
                    Ok(conflicted(word, diffs, conflicts))
                }
            }
        }
    }
}

fn sync_outcome_of(assessment: &ItemAssessment) -> SyncItemOutcome {
    match assessment.outcome.as_str() {
        "converged" => SyncItemOutcome::Converged,
        "deleted" => SyncItemOutcome::Deleted,
        _ => SyncItemOutcome::Conflicted,
    }
}

fn sync_allow_listed(policy: &SyncPolicy, task_id: &str, prefix: &str) -> bool {
    policy
        .allow_list()
        .iter()
        .any(|entry| task::task_ids_equal(entry, task_id, prefix))
}

/// Synchronizes one previewed proposal under a mode policy
/// (HDB-77 / DIST-SYN5): manual runs need an explicit order,
/// assisted runs publish exclusively the allowed list, automatic
/// runs follow the source policy and the specific decision
/// grants, and offline runs only preview provisionally over the
/// already-staged replica. A dry run writes nothing at all: no
/// staged rows, no cursor, no sidecar records, no task files.
///
/// Planning assesses every item read-only first (including the
/// merged dependency-cycle demotion), then classifies sensitive
/// decisions and decides each disposition with the pure core
/// policy. Only a publishing run reaches the gated SYN3 pull:
/// conflicts keep their preserved candidates there, deletions
/// apply only to tasks whose plan is `Publish`, and publication
/// goes through a subset preview minted from exactly the
/// `Publish` items whose merged document still matches the
/// assessment (a race holds the item instead of publishing a
/// different document than the one that was planned).
///
/// Conflicts never abort the run and are never auto-resolved: the
/// item is reported `conflicted` with disposition `conflict-retained`,
/// its per-field `conflicts` and `fieldDiff` (base, local and remote
/// values) and, on a publishing run, `preservedCandidate: true` in
/// the sidecar store, while independent converged items still
/// publish. Resolution stays the explicit [`resolve_change`] path.
///
/// Errors versus per-item outcomes: an invalid policy, an
/// unknown/invalid preview token or binding, or a store failure
/// aborts the run as a [`ChangeError`] (stable code via
/// `ChangeError::code`) and produces no report. Conflicts, holds and
/// per-item receipt refusals inside a completed run are report
/// items, not errors.
///
/// Cancellation and retry: the call is synchronous and takes no
/// cancellation token, so interrupting the caller stops the run with
/// no report; publication persists each operation before its effect
/// (see [`publish_merged_change`]), so a retry reconciles by
/// operation identity instead of repeating effects. The same token
/// stays reusable after dry, offline, held or conflicted runs —
/// nothing is consumed by a run that published nothing — and after a
/// successful publish a repeat run converges against the now-current
/// file to a no-change confirmed local receipt at the same resulting
/// revision. Either way the honest presentation ([`crate::sync_presentation`])
/// stays `applied_local` pending remote confirmation; a local retry
/// never upgrades it to `confirmed_by_receipt`.
///
/// Permissions fail closed: the token binding is revalidated, tasks
/// outside `visible_ids` never publish or confirm, sensitive
/// decisions (accepting criteria, deleting, changing criteria) need
/// their specific grant in the policy — otherwise the item is
/// `hold-sensitive` with the decision named in `missingAuthority` —
/// assisted mode publishes only allow-listed tasks, and the source
/// policy must allow publication. Listing or mode never substitutes
/// for a specific grant.
#[allow(clippy::too_many_arguments)]
pub fn sync_changes(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    staged: &[RemoteEvent],
    claims: &dyn ClaimSource,
    now_unix: i64,
    policy: &SyncPolicy,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    policy
        .validate()
        .map_err(|error| ChangeError::Invalid(error.to_string()))?;
    let store = FileProposalStore::for_project(project);
    let preview = revalidate_preview(&store, token, presented)?;
    let prefix = task_prefix(project);
    let frozen_updated_date = format_utc_seconds(now_unix.max(0) as u64);
    let mut assessments: Vec<ItemAssessment> = Vec::with_capacity(preview.items.len());
    for item in &preview.items {
        assessments.push(assess_pull_item(
            project,
            item,
            staged,
            &prefix,
            visible_ids,
        )?);
    }
    // Dependency-cycle demotion, mirroring `finish_merge_batch`
    // but read-only: cyclic converged items become conflicts.
    let overrides: BTreeMap<String, Vec<String>> = assessments
        .iter()
        .filter(|item| item.outcome == "converged")
        .filter_map(|item| {
            item.merged
                .as_ref()
                .map(|merged| (item.source.task_id.clone(), merged.dependencies.clone()))
        })
        .collect();
    if !overrides.is_empty() {
        let cyclic = cyclic_tasks(project, &overrides)?;
        for item in &mut assessments {
            if item.outcome == "converged" && cyclic.contains(&item.source.task_id) {
                let (base, local, remote) = item
                    .diffs
                    .iter()
                    .find(|diff| diff.field == "dependencies")
                    .map(|diff| (diff.base.clone(), diff.local.clone(), diff.remote.clone()))
                    .unwrap_or_default();
                item.conflicts = vec![FieldConflict {
                    field: "dependencies".to_string(),
                    kind: MergeConflictKind::DependencyCycle,
                    base,
                    local,
                    remote,
                }];
                item.outcome = "conflicted".to_string();
                item.merged = None;
            }
        }
    }
    // Per-item plans aligned with `assessments`, plus the merged
    // document revision each converged item was assessed against.
    struct Planned {
        plan: hodei_boards_core::SyncItemPlan,
        sensitive: Vec<SensitiveDecision>,
        listed: bool,
        proposed_revision: Option<String>,
    }
    let mut planned: Vec<Planned> = Vec::with_capacity(assessments.len());
    for assessment in &assessments {
        let current_merge = assessment
            .current
            .as_ref()
            .map(|(task, _, _)| merge_from_task(task));
        let sensitive = classify_sensitive(
            current_merge.as_ref(),
            assessment.merged.as_ref(),
            &assessment.conflicts,
            assessment.outcome == "deleted",
        );
        let listed = sync_allow_listed(policy, &assessment.source.task_id, &prefix);
        let plan = plan_sync_item(policy, sync_outcome_of(assessment), &sensitive, listed);
        let proposed_revision = match (&assessment.merged, &assessment.current, plan.disposition) {
            (Some(merged), Some((task, content, revision)), _)
                if matches!(plan.disposition, SyncItemDisposition::Publish) =>
            {
                let claim_record = claims
                    .current_claim(&assessment.source.task_id)
                    .map_err(ChangeError::Store)?;
                let claim = ClaimSnapshot::from_record(claim_record.as_ref(), now_unix);
                let item = merged_preview_item(
                    &assessment.source.task_id,
                    task,
                    content,
                    revision,
                    merged,
                    claim,
                    &frozen_updated_date,
                    &project.config,
                )?;
                item.proposed_revision
            }
            _ => None,
        };
        planned.push(Planned {
            plan,
            sensitive,
            listed,
            proposed_revision,
        });
    }
    // Publishing run: gated pull, then a subset preview with
    // exactly the planned items, then conditional publication.
    let mut pulled_token: Option<String> = None;
    let mut published_token: Option<String> = None;
    let mut published_receipt = Value::Null;
    let mut deletions_applied: Vec<String> = Vec::new();
    let mut preserved: BTreeMap<String, bool> = BTreeMap::new();
    if policy.allows_publish() {
        let deletable: BTreeSet<String> = assessments
            .iter()
            .zip(&planned)
            .filter(|(_, planned)| matches!(planned.plan.disposition, SyncItemDisposition::Publish))
            .filter(|(assessment, _)| assessment.outcome == "deleted")
            .map(|(assessment, _)| assessment.source.task_id.clone())
            .collect();
        let pulled = pull_changes_gated(
            project,
            token,
            presented,
            staged,
            claims,
            now_unix,
            visible_ids,
            Some(&deletable),
        )?;
        pulled_token = pulled["previewToken"].as_str().map(str::to_string);
        if let Some(items) = pulled["items"].as_array() {
            for entry in items {
                let task_id = entry["taskId"].as_str().unwrap_or_default();
                preserved.insert(
                    task_id.to_string(),
                    entry["preservedCandidate"].as_bool().unwrap_or(false),
                );
                if entry["outcome"] == "deleted"
                    && deletable
                        .iter()
                        .any(|id| task::task_ids_equal(id, task_id, &prefix))
                {
                    deletions_applied.push(task_id.to_string());
                }
            }
        }
        if let Some(merged_token) = pulled_token.clone() {
            if let Some(merged_preview) = store.load_preview(&merged_token).map_err(store_error)? {
                let mut subset: Vec<StoredPreviewItem> = Vec::new();
                for item in merged_preview.items {
                    let Some(index) = assessments.iter().position(|assessment| {
                        task::task_ids_equal(&assessment.source.task_id, &item.task_id, &prefix)
                    }) else {
                        continue;
                    };
                    let planned = &planned[index];
                    if !matches!(planned.plan.disposition, SyncItemDisposition::Publish) {
                        continue;
                    }
                    if item.proposed_revision != planned.proposed_revision {
                        continue;
                    }
                    subset.push(item);
                }
                if !subset.is_empty() {
                    let subset_preview = mint_and_store_preview(
                        project,
                        presented,
                        subset,
                        now_unix,
                        merged_preview.frozen_updated_date.clone(),
                    )?;
                    published_token = Some(subset_preview.token.clone());
                    let published = publish_merged_change(
                        project,
                        &subset_preview.token,
                        presented,
                        None,
                        claims,
                        now_unix,
                        visible_ids,
                    )?;
                    published_receipt = published["receipt"].clone();
                }
            }
        }
    }
    let mut summary = BTreeMap::from([
        ("publish", 0usize),
        ("would-publish", 0usize),
        ("preview-only", 0usize),
        ("skipped-manual-order", 0usize),
        ("hold-not-listed", 0usize),
        ("hold-sensitive", 0usize),
        ("conflict-retained", 0usize),
    ]);
    let mut item_jsons: Vec<Value> = Vec::with_capacity(assessments.len());
    for (assessment, planned) in assessments.iter().zip(&planned) {
        if let Some(count) = summary.get_mut(planned.plan.disposition.as_str()) {
            *count += 1;
        }
        item_jsons.push(json!({
            "taskId": assessment.source.task_id,
            "outcome": assessment.outcome,
            "disposition": planned.plan.disposition.as_str(),
            "reason": planned.plan.reason,
            "sensitiveDecisions": planned.sensitive.iter().map(|d| d.as_str()).collect::<Vec<_>>(),
            "missingAuthority": planned.plan.missing_authority.iter().map(|d| d.as_str()).collect::<Vec<_>>(),
            "allowListed": planned.listed,
            "conflicts": serde_json::to_value(&assessment.conflicts).unwrap_or_else(|_| json!([])),
            "fieldDiff": serde_json::to_value(&assessment.diffs).unwrap_or_else(|_| json!([])),
            "preservedCandidate": preserved.get(&assessment.source.task_id).copied().unwrap_or(false),
            "stagedSequence": assessment.staged_sequence,
            "currentRevision": assessment.current.as_ref().map(|(_, _, revision)| revision.clone()),
        }));
    }
    Ok(json!({
        "capability": CHANGE_CAPABILITY,
        "syncSchemaVersion": SYNC_POLICY_SCHEMA_VERSION,
        "mode": policy.mode().as_str(),
        "invocation": policy.invocation().as_str(),
        "dryRun": policy.dry_run(),
        "provisional": policy.is_provisional(),
        "sourceAllowsPublish": policy.source().allows_publish(),
        "allowList": policy.allow_list().iter().collect::<Vec<_>>(),
        "decisions": {
            "acceptCriteria": policy.decisions().can_accept_criteria(),
            "delete": policy.decisions().can_delete(),
            "changeCriteria": policy.decisions().can_change_criteria(),
        },
        "token": preview.token,
        "previewToken": pulled_token,
        "publishedPreviewToken": published_token,
        "published": published_receipt,
        "deletionsApplied": deletions_applied,
        "items": item_jsons,
        "summary": summary,
    }))
}

/// One project job of a batch synchronization (HDB-77): the
/// project, its preview token and presented binding, the staged
/// replica loaded at the async edge, and the run policy. The
/// job tenant is the verified account the caller intends; a
/// binding minted for another tenant is refused for this job
/// before the project is touched.
pub struct SyncProjectJob {
    /// Caller label for the project (workspace key or root).
    pub label: String,
    /// Tenant (verified account) this job belongs to.
    pub tenant: String,
    /// Project to synchronize.
    pub project: ProjectContext,
    /// Preview token minted for this project.
    pub token: String,
    /// Binding presented with the token.
    pub presented: ProposalBinding,
    /// Already-staged remote events for this project.
    pub staged: Vec<RemoteEvent>,
    /// Run policy for this project.
    pub policy: SyncPolicy,
    /// Observation instant (Unix seconds, frozen into merges).
    pub now_unix: i64,
}

/// Per-project outcome of a batch synchronization: exactly one
/// outcome per job, in job order. A failed job never stops the
/// batch and never leaks into another tenant's project.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncProjectOutcome {
    /// Caller label of the project.
    pub label: String,
    /// Tenant of the job.
    pub tenant: String,
    /// Whether the job ran to a report.
    pub ok: bool,
    /// Stable failure code when `ok` is false.
    pub code: Option<String>,
    /// Failure message when `ok` is false.
    pub message: Option<String>,
    /// Full `sync_changes` report when `ok` is true.
    pub report: Option<Value>,
}

/// Synchronizes every job independently (HDB-77): each job is
/// tenant-checked against its presented binding, then run
/// through [`sync_changes`] with that project's own file claim
/// source. A refusal or failure in one job becomes that job's
/// outcome and the remaining jobs still run, so `--all` returns
/// one result per selected project and isolates failures
/// between tenants.
pub fn sync_projects(jobs: Vec<SyncProjectJob>) -> Vec<SyncProjectOutcome> {
    let mut outcomes = Vec::with_capacity(jobs.len());
    for job in jobs {
        let SyncProjectJob {
            label,
            tenant,
            project,
            token,
            presented,
            staged,
            policy,
            now_unix,
        } = job;
        if tenant != presented.tenant {
            outcomes.push(SyncProjectOutcome {
                label,
                tenant,
                ok: false,
                code: Some("TENANT_MISMATCH".to_string()),
                message: Some("job tenant does not match the presented binding tenant".to_string()),
                report: None,
            });
            continue;
        }
        let claims = FileClaimSource::for_project(&project);
        match sync_changes(
            &project, &token, &presented, &staged, &claims, now_unix, &policy, None,
        ) {
            Ok(report) => outcomes.push(SyncProjectOutcome {
                label,
                tenant,
                ok: true,
                code: None,
                message: None,
                report: Some(report),
            }),
            Err(error) => outcomes.push(SyncProjectOutcome {
                label,
                tenant,
                ok: false,
                code: Some(error.code()),
                message: Some(error.to_string()),
                report: None,
            }),
        }
    }
    outcomes
}

/// Schema version of the versioned plan-proposal documents
/// (HDB-92 / DIST-PLAN1).
pub const PLAN_SCHEMA_VERSION: u32 = 1;
/// Machine code of a plan whose proposed dependency graph cycles.
pub const CODE_PLAN_CYCLIC: &str = "PLAN_CYCLIC_DEPENDENCIES";
/// Machine code of a subset whose dependencies are not closed.
pub const CODE_PLAN_CLOSURE: &str = "PLAN_DEPENDENCY_CLOSURE";
/// Machine code of a subset whose base revision is no longer current.
pub const CODE_PLAN_STALE_BASE: &str = "PLAN_STALE_BASE";
/// Machine code of a creation that now duplicates a board task.
pub const CODE_PLAN_DUPLICATE: &str = "PLAN_DUPLICATE_CANDIDATE";
/// Synthetic expected revision of a proposed creation: the task
/// does not exist yet, so its base is the all-zero SHA-256.
pub const PLAN_ZERO_REVISION: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Typed failures of the versioned plan-proposal use cases
/// (HDB-92 / DIST-PLAN1). Domain failures keep their
/// [`ChangeError`] code through the wrapped variants; every
/// refusal happens before any task effect of the refused subset,
/// and the stored plan draft stays intact and reusable.
#[derive(Debug)]
pub enum PlanError {
    /// The request payload is invalid (kind mix, duplicate keys,
    /// unknown selection key).
    Invalid(String),
    /// The plan identity does not exist in this project's store.
    NotFound(String),
    /// Shared proposal-contract failure (token, binding, claim).
    Proposal(ProposalError),
    /// Shared mutation failure from the edit/create pipeline.
    Mutation(MutationError),
    /// Sidecar storage failure (fail closed).
    Store(String),
    /// The proposed dependency graph cycles through the named
    /// plan keys; nothing was applied.
    CyclicDependencies {
        /// Plan keys named by a cycle.
        keys: Vec<String>,
    },
    /// A dependency of the subset is neither already applied, nor
    /// selected, nor present on the current board.
    DependencyClosure {
        /// References that could not be closed.
        missing: Vec<String>,
    },
    /// A targeted task moved since the simulation fixed its base.
    StaleBase {
        /// Plan keys whose base revision is stale.
        keys: Vec<String>,
    },
    /// A proposed creation now duplicates a board task under the
    /// normalized-title rule of the simulation.
    DuplicateCandidate {
        /// Plan keys that duplicate a current board task.
        keys: Vec<String>,
    },
}

impl PlanError {
    /// Stable machine code for surfaces.
    #[must_use]
    pub fn code(&self) -> String {
        match self {
            Self::Invalid(_) => "INVALID_INPUT".to_string(),
            Self::NotFound(_) => "NOT_FOUND".to_string(),
            Self::Proposal(error) => error.code().to_string(),
            Self::Mutation(error) => ChangeError::from(error.clone()).code(),
            Self::Store(_) => "STORE_UNAVAILABLE".to_string(),
            Self::CyclicDependencies { .. } => CODE_PLAN_CYCLIC.to_string(),
            Self::DependencyClosure { .. } => CODE_PLAN_CLOSURE.to_string(),
            Self::StaleBase { .. } => CODE_PLAN_STALE_BASE.to_string(),
            Self::DuplicateCandidate { .. } => CODE_PLAN_DUPLICATE.to_string(),
        }
    }
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::NotFound(message) => write!(f, "{message} not found"),
            Self::Proposal(error) => error.fmt(f),
            Self::Mutation(error) => error.fmt(f),
            Self::Store(message) => write!(f, "proposal store unavailable: {message}"),
            Self::CyclicDependencies { keys } => {
                write!(
                    f,
                    "proposed dependencies cycle through: {}",
                    keys.join(", ")
                )
            }
            Self::DependencyClosure { missing } => {
                write!(f, "dependency closure missing: {}", missing.join(", "))
            }
            Self::StaleBase { keys } => {
                write!(
                    f,
                    "base revision is no longer current for: {}",
                    keys.join(", ")
                )
            }
            Self::DuplicateCandidate { keys } => {
                write!(f, "duplicate creation candidate: {}", keys.join(", "))
            }
        }
    }
}

impl std::error::Error for PlanError {}

impl From<ProposalError> for PlanError {
    fn from(error: ProposalError) -> Self {
        Self::Proposal(error)
    }
}

impl From<MutationError> for PlanError {
    fn from(error: MutationError) -> Self {
        Self::Mutation(error)
    }
}

impl From<ChangeError> for PlanError {
    fn from(error: ChangeError) -> Self {
        match error {
            ChangeError::Invalid(message) => Self::Invalid(message),
            ChangeError::NotFound(message) => Self::NotFound(message),
            ChangeError::Proposal(inner) => Self::Proposal(inner),
            ChangeError::Mutation(inner) => Self::Mutation(inner),
            ChangeError::Store(message) => Self::Store(message),
        }
    }
}

/// Proposed creation of one plan item (HDB-92). `client_ref` is
/// the stable key of the not-yet-created task inside this
/// proposal: dependency references of other items may name it
/// until the creation is applied and a real task id exists.
/// `parent` and `dependencies` accept board task ids or client
/// refs of creations in the same proposal.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PlanCreateTask {
    /// Stable proposal-local key of the proposed task.
    pub client_ref: String,
    /// Task title.
    pub title: String,
    /// Description body.
    pub description: Option<String>,
    /// Requested status.
    pub status: Option<String>,
    /// Explicit assignee list; `None` uses the configured default.
    pub assignee: Option<Vec<String>>,
    /// Labels.
    pub labels: Vec<String>,
    /// Priority.
    pub priority: Option<String>,
    /// Task type.
    pub task_type: Option<String>,
    /// Project.
    pub project: Option<String>,
    /// Due date in YYYY-MM-DD.
    pub due_date: Option<String>,
    /// Milestone identifier or title.
    pub milestone: Option<String>,
    /// Parent reference: a board task id or a client ref.
    pub parent: Option<String>,
    /// Dependency references: board task ids or client refs.
    pub dependencies: Vec<String>,
    /// Reference URLs or paths.
    pub references: Vec<String>,
    /// Documentation links.
    pub documentation: Vec<String>,
    /// Modified files.
    pub modified_files: Vec<String>,
    /// Single-line acceptance criteria to add.
    pub acceptance_criteria: Vec<String>,
    /// Acceptance criteria items with explicit checked state.
    pub acceptance_criteria_items: Vec<(String, bool)>,
    /// Implementation plan body.
    pub implementation_plan: Option<String>,
    /// Implementation notes body.
    pub implementation_notes: Option<String>,
    /// Final summary body.
    pub final_summary: Option<String>,
}

impl PlanCreateTask {
    /// Converts the wire creation into the shared create input
    /// with already-resolved dependency and parent references.
    #[must_use]
    pub fn to_create_input(
        &self,
        resolved_dependencies: Vec<String>,
        resolved_parent: Option<String>,
    ) -> CreateTaskInput {
        CreateTaskInput {
            title: self.title.clone(),
            description: self.description.clone(),
            status: self.status.clone(),
            assignee: self.assignee.clone(),
            labels: self.labels.clone(),
            priority: self.priority.clone(),
            task_type: self.task_type.clone(),
            project: self.project.clone(),
            due_date: self.due_date.clone(),
            milestone: self.milestone.clone(),
            parent: resolved_parent,
            dependencies: resolved_dependencies,
            references: self.references.clone(),
            documentation: self.documentation.clone(),
            modified_files: self.modified_files.clone(),
            ordinal: None,
            acceptance_criteria: self.acceptance_criteria.clone(),
            acceptance_criteria_items: self.acceptance_criteria_items.clone(),
            definition_of_done_add: Vec::new(),
            disable_definition_of_done_defaults: false,
            implementation_plan: self.implementation_plan.clone(),
            implementation_notes: self.implementation_notes.clone(),
            final_summary: self.final_summary.clone(),
        }
    }
}

/// One item requested in a plan simulation (HDB-92): exactly one
/// of an edit (`task_id` plus `edit`) or a creation (`create`).
/// `source` names the origin of the item (for example the
/// finding source that proposed it); receipts and pending
/// changes are reported grouped by it, with no global atomicity
/// simulated across sources. An empty source reads as `board`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PlanItemRequest {
    /// Origin of this item, used to group receipts and pending
    /// changes. Empty reads as `board`.
    pub source: String,
    /// Existing task targeted by an edit item.
    pub task_id: Option<String>,
    /// Edit payload of an edit item.
    pub edit: Option<ChangeEdit>,
    /// Creation payload of a create item.
    pub create: Option<PlanCreateTask>,
}

impl PlanItemRequest {
    /// Whether this item is a creation.
    #[must_use]
    pub fn is_create(&self) -> bool {
        self.create.is_some()
    }

    /// Origin label used in grouped receipts.
    #[must_use]
    pub fn source_label(&self) -> String {
        let trimmed = self.source.trim();
        if trimmed.is_empty() {
            "board".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

/// One stored plan item: the simulated creation or edit with its
/// fixed base revision and logically computed dependencies.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPlanItem {
    /// Plan key: the canonical task id for edits, the client ref
    /// for creations.
    key: String,
    /// `create` or `edit`.
    kind: String,
    /// Origin label grouping receipts and pending changes.
    source: String,
    /// Canonical board id of an edit target; `None` for creations.
    task_id: Option<String>,
    /// Creation payload of a create item.
    create: Option<PlanCreateTask>,
    /// Edit payload of an edit item.
    edit: Option<ChangeEdit>,
    /// Parent reference (canonical board id or client ref) of a
    /// creation, when any.
    parent_ref: Option<String>,
    /// Revision fixed at simulation: the board revision for
    /// edits, [`PLAN_ZERO_REVISION`] for creations.
    expected_revision: String,
    /// SHA-256 of the proposed item (previewed document for exact
    /// edits, canonical item JSON otherwise).
    proposed_revision: String,
    /// Exact original document of an edit target, when read.
    original_content: Option<String>,
    /// Exact proposed document of an exact edit preview; `None`
    /// when dependencies were computed logically instead.
    proposed_content: Option<String>,
    /// Whether the shared preview accepted the whole edit
    /// (`false` for creations and for logically diffed edits).
    exact_preview: bool,
    /// Fields the item changes. For edits whose dependencies
    /// name plan creations or close a cycle, the shared preview
    /// rejects the dependency part, so it is computed logically
    /// and reported here next to the previewed remainder.
    changed_fields: Vec<String>,
    /// Effective dependencies after the item: canonical board ids
    /// or client refs of creations in this proposal.
    effective_dependencies: Vec<String>,
    /// Claim snapshot observed at simulation (edits only).
    claim: ClaimSnapshot,
}

/// Applied record of one plan item, persisted in the plan draft
/// so a repeated confirmation reuses the single stored effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPlanApplied {
    /// Real task id the item materialized as.
    task_id: String,
    /// Stable operation identity of the applied effect.
    operation_id: String,
    /// Confirmed receipt of the effect.
    receipt: ItemReceipt,
}

/// Stored versioned plan proposal (HDB-92): token-bound items,
/// simulation findings and the applied ledger, kept in the
/// proposal sidecar so a refusal preserves the reusable draft.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPlan {
    /// Sidecar schema version of this document.
    schema_version: u32,
    /// Plan identity (`planId`).
    plan_id: String,
    /// Preview token binding binding, targets and nonce.
    token: String,
    /// Nonce mixed into the token fingerprint.
    nonce: String,
    /// Binder that simulated the plan.
    binding: ProposalBinding,
    /// Simulation instant (Unix seconds).
    created_at_unix: i64,
    /// Frozen `updated_date` reproduced by applies.
    frozen_updated_date: String,
    /// Board fingerprint observed at simulation.
    board_fingerprint: String,
    /// Simulated items in request order.
    items: Vec<StoredPlanItem>,
    /// Plan keys inside a dependency cycle of the proposed graph.
    cycles: Vec<String>,
    /// Duplicate creation candidates found at simulation.
    duplicate_candidates: Vec<Value>,
    /// Applied ledger by plan key.
    applied: BTreeMap<String, StoredPlanApplied>,
}

/// Normalized title used by the duplicate-candidate rule:
/// trimmed, inner whitespace collapsed, lowercased.
fn plan_normalize_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Splits comma-delimited references, trims and drops empties,
/// preserving order without deduplication.
fn plan_split_refs(values: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        for part in value.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

/// Canonical form of one dependency reference: the client ref
/// itself when it names a creation of this proposal, the board
/// task id when it matches a visible task, the raw trimmed
/// reference otherwise (an unknown reference the caller reports).
fn plan_canonical_ref(
    raw: &str,
    board: &[Task],
    create_keys: &BTreeSet<String>,
    prefix: &str,
) -> String {
    let trimmed = raw.trim();
    if create_keys.contains(trimmed) {
        return trimmed.to_string();
    }
    if let Some(task) = board
        .iter()
        .find(|candidate| task::task_ids_equal(trimmed, &candidate.id, prefix))
    {
        return task.id.clone();
    }
    trimmed.to_string()
}

/// Effective dependencies of an edit item: the replacement list
/// when the edit sets one, otherwise the current dependencies
/// with removals dropped and additions appended, all canonical.
fn plan_effective_edit_deps(
    edit: &ChangeEdit,
    current: &[String],
    board: &[Task],
    create_keys: &BTreeSet<String>,
    prefix: &str,
) -> Vec<String> {
    let canonical = |values: &[String]| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for raw in plan_split_refs(values) {
            let resolved = plan_canonical_ref(&raw, board, create_keys, prefix);
            if !out.contains(&resolved) {
                out.push(resolved);
            }
        }
        out
    };
    let mut effective = match &edit.dependencies {
        Some(set) => canonical(set),
        None => canonical(current),
    };
    if edit.dependencies.is_none() {
        let removals = canonical(&edit.remove_dependencies);
        effective.retain(|candidate| !removals.contains(candidate));
    }
    for added in canonical(&edit.add_dependencies) {
        if !effective.contains(&added) {
            effective.push(added);
        }
    }
    effective
}

/// SHA-256 of the current bytes of one task file, when it has one.
fn plan_revision_of(task: &Task) -> Result<Option<String>, PlanError> {
    let Some(path) = &task.file_path else {
        return Ok(None);
    };
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(sha256_hex(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(PlanError::Store(error.to_string())),
    }
}

/// Deterministic fingerprint of one visible board snapshot:
/// SHA-256 over the sorted `id|revision` lines of every entry,
/// with `<missing>` for an entry whose file was not readable.
fn plan_board_fingerprint(entries: &[PlanBoardEntry]) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(entries.len());
    for entry in entries {
        let revision = entry
            .revision
            .clone()
            .unwrap_or_else(|| "<missing>".to_string());
        lines.push(format!("{}|{revision}", entry.id));
    }
    lines.sort();
    sha256_hex(lines.join("\n").as_bytes())
}

fn plan_targets(plan: &StoredPlan) -> Vec<PreviewTargetBinding> {
    plan.items
        .iter()
        .map(|item| PreviewTargetBinding {
            task_id: item.key.clone(),
            expected_revision: item.expected_revision.clone(),
            proposed_sha256: item.proposed_revision.clone(),
            claim: item.claim.clone(),
        })
        .collect()
}

fn plan_save(project: &ProjectContext, plan: &StoredPlan) -> Result<(), PlanError> {
    let document =
        serde_json::to_value(plan).map_err(|error| PlanError::Store(error.to_string()))?;
    FileProposalStore::for_project(project)
        .save_plan(&plan.plan_id, &document)
        .map_err(|error| PlanError::Store(error.to_string()))
}

/// Loads one stored plan and revalidates its token against the
/// presented binding: another tenant, actor or scope fails with
/// the typed not-transferable code before anything is read back.
fn plan_load_validated(
    project: &ProjectContext,
    plan_id: &str,
    presented: &ProposalBinding,
) -> Result<StoredPlan, PlanError> {
    presented.validate()?;
    let store = FileProposalStore::for_project(project);
    let document = store
        .load_plan(plan_id)
        .map_err(|error| PlanError::Store(error.to_string()))?
        .ok_or_else(|| PlanError::NotFound(format!("plan {plan_id}")))?;
    let plan: StoredPlan =
        serde_json::from_value(document).map_err(|error| PlanError::Store(error.to_string()))?;
    if plan.plan_id != plan_id {
        return Err(PlanError::Store(format!(
            "stored plan identity mismatch for {plan_id}"
        )));
    }
    let targets = plan_targets(&plan);
    validate_preview_token(&plan.token, &plan.binding, presented, &targets, &plan.nonce)?;
    Ok(plan)
}

/// Visible board tasks for plan computations: the active tasks,
/// restricted to the caller-visible set when one is presented.
fn plan_visible_tasks(
    project: &ProjectContext,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<Vec<Task>, PlanError> {
    let tasks = task::load_tasks(project).map_err(|error| PlanError::Store(error.to_string()))?;
    Ok(match visible_ids {
        Some(set) => tasks
            .into_iter()
            .filter(|task| set.contains(&task.id))
            .collect(),
        None => tasks,
    })
}

/// Batch identity of a plan confirmation: the explicit batch
/// when presented, otherwise the deterministic derivation from
/// the plan token, so repeating the same confirmation addresses
/// the same single stored batch.
#[must_use]
pub fn plan_batch_id(token: &str, presented: Option<&str>) -> String {
    batch_id_for(token, presented)
}

/// Dependency references of one plan item that name a node
/// inside `within`, preserving order without duplicates. This
/// is the shared structural edge rule of plan simulation and
/// apply ordering: an edge to a node outside the considered
/// set (a board task, an already-applied creation or an
/// unknown reference) never blocks, cycles or orders inside
/// the set — the same restriction `cyclic_dependencies`
/// applies when it skips edges to IDs outside its graph.
fn plan_within_set_edges(dependencies: &[String], within: &BTreeSet<String>) -> Vec<String> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut edges: Vec<String> = Vec::new();
    for reference in dependencies {
        if within.contains(reference) && seen.insert(reference.as_str()) {
            edges.push(reference.clone());
        }
    }
    edges
}

/// Structural outcome of ordering one remaining plan subset.
/// `leftover` holds the keys that could not be ordered (a
/// dependency cycle inside the subset) in pending order, empty
/// when the subset ordered completely. `edge_visits` counts
/// every dependency reference examined while building the edge
/// index plus every reverse edge traversed while emitting, so
/// it stays linear in the subset's dependencies instead of
/// growing with repeated sweeps over the pending keys.
#[allow(dead_code)] // read by the ordering unit tests
struct PlanDependencyOrder {
    ordered: Vec<String>,
    leftover: Vec<String>,
    edge_visits: usize,
}

/// Orders `remaining` so every key runs after the keys it
/// depends on that are also in `remaining`, through an edge
/// index plus eligible passes (HDB-118) instead of repeated
/// sweeps over the pending keys. The pass semantics reproduce
/// the previous sweep algorithm exactly, tie-breaks included:
/// a pass scans the pending order, emits every key whose
/// in-subset dependencies are done by the moment the scan
/// reaches it, and a key unlocked after its scan position has
/// passed waits for the next pass. A key unlocked before its
/// scan position joins the current pass at that position.
/// Edges to nodes outside `remaining` never block, matching
/// the shared [`plan_within_set_edges`] rule. This is a purely
/// structural ordering: it reads no claims and authorizes
/// nothing; claim and revision gates stay in `apply_plan`.
fn plan_dependency_order(
    remaining: &[String],
    dependencies_by_key: &BTreeMap<String, Vec<String>>,
) -> PlanDependencyOrder {
    let within: BTreeSet<String> = remaining.iter().cloned().collect();
    let position: BTreeMap<&str, usize> = remaining
        .iter()
        .enumerate()
        .map(|(index, key)| (key.as_str(), index))
        .collect();
    let mut indegree: Vec<usize> = vec![0; remaining.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); remaining.len()];
    let mut edge_visits = 0usize;
    for (index, key) in remaining.iter().enumerate() {
        let Some(dependencies) = dependencies_by_key.get(key) else {
            continue;
        };
        edge_visits += dependencies.len();
        for reference in plan_within_set_edges(dependencies, &within) {
            if let Some(&dependency_index) = position.get(reference.as_str()) {
                indegree[index] += 1;
                dependents[dependency_index].push(index);
            }
        }
    }
    let mut current: BTreeSet<usize> = (0..remaining.len())
        .filter(|index| indegree[*index] == 0)
        .collect();
    let mut next: BTreeSet<usize> = BTreeSet::new();
    let mut ordered: Vec<String> = Vec::with_capacity(remaining.len());
    let mut emitted: Vec<bool> = vec![false; remaining.len()];
    while let Some(&index) = current.iter().next() {
        current.remove(&index);
        emitted[index] = true;
        ordered.push(remaining[index].clone());
        for &dependent in &dependents[index] {
            edge_visits += 1;
            indegree[dependent] -= 1;
            if indegree[dependent] == 0 {
                if dependent > index {
                    current.insert(dependent);
                } else {
                    next.insert(dependent);
                }
            }
        }
        if current.is_empty() && !next.is_empty() {
            std::mem::swap(&mut current, &mut next);
        }
    }
    let leftover: Vec<String> = remaining
        .iter()
        .enumerate()
        .filter(|(index, _)| !emitted[*index])
        .map(|(_, key)| key.clone())
        .collect();
    PlanDependencyOrder {
        ordered,
        leftover,
        edge_visits,
    }
}

#[cfg(test)]
mod plan_ordering_tests {
    use super::plan_dependency_order;
    use std::collections::{BTreeMap, BTreeSet};

    /// Transcription of the pre-HDB-118 sweep algorithm that
    /// `apply_plan` used to run, kept as the equivalence oracle:
    /// repeated passes over the pending keys, a key blocked by
    /// any not-yet-done in-subset dependency waits for the next
    /// pass, and a pass without progress fails with the pending
    /// keys of that pass. Returns the emitted prefix, the
    /// leftover keys and the dependency references examined
    /// (short-circuiting at the first blocker, like `.any`).
    fn sweep_oracle(
        remaining: &[String],
        dependencies_by_key: &BTreeMap<String, Vec<String>>,
    ) -> (Vec<String>, Vec<String>, usize) {
        let remaining_set: BTreeSet<String> = remaining.iter().cloned().collect();
        let mut ordered: Vec<String> = Vec::new();
        let mut done: BTreeSet<String> = BTreeSet::new();
        let mut pending: Vec<String> = remaining.to_vec();
        let mut visits = 0usize;
        while !pending.is_empty() {
            let mut progressed = false;
            let mut next_pending: Vec<String> = Vec::new();
            for key in pending {
                let mut blocked = false;
                if let Some(dependencies) = dependencies_by_key.get(&key) {
                    for reference in dependencies {
                        visits += 1;
                        if remaining_set.contains(reference) && !done.contains(reference) {
                            blocked = true;
                            break;
                        }
                    }
                }
                if blocked {
                    next_pending.push(key);
                } else {
                    done.insert(key.clone());
                    ordered.push(key);
                    progressed = true;
                }
            }
            if !progressed {
                return (ordered, next_pending, visits);
            }
            pending = next_pending;
        }
        (ordered, Vec::new(), visits)
    }

    fn deps(entries: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        entries
            .iter()
            .map(|(key, references)| {
                (
                    key.to_string(),
                    references.iter().map(|value| value.to_string()).collect(),
                )
            })
            .collect()
    }

    fn keys(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn assert_matches_oracle(
        remaining: &[String],
        dependencies_by_key: &BTreeMap<String, Vec<String>>,
    ) {
        let (oracle_ordered, oracle_leftover, _) = sweep_oracle(remaining, dependencies_by_key);
        let outcome = plan_dependency_order(remaining, dependencies_by_key);
        assert_eq!(
            outcome.ordered, oracle_ordered,
            "order diverges for pending {remaining:?} deps {dependencies_by_key:?}"
        );
        assert_eq!(
            outcome.leftover, oracle_leftover,
            "leftover diverges for pending {remaining:?} deps {dependencies_by_key:?}"
        );
    }

    #[test]
    fn ordering_matches_sweep_oracle_on_hand_cases() {
        // Same-pass unlock: X is scanned after A, so the old
        // sweep emitted A, X, B (a plain FIFO queue would differ).
        assert_matches_oracle(
            &keys(&["A", "X", "B"]),
            &deps(&[("A", &[]), ("X", &["A"]), ("B", &[])]),
        );
        // Reversed chain emits head-first.
        assert_matches_oracle(
            &keys(&["c", "b", "a"]),
            &deps(&[("c", &["b"]), ("b", &["a"]), ("a", &[])]),
        );
        assert_eq!(
            plan_dependency_order(
                &keys(&["c", "b", "a"]),
                &deps(&[("c", &["b"]), ("b", &["a"]), ("a", &[])]),
            )
            .ordered,
            keys(&["a", "b", "c"])
        );
        // Diamond in reverse pending order: position tie-break.
        assert_matches_oracle(
            &keys(&["d", "c", "b", "a"]),
            &deps(&[("d", &["b", "c"]), ("c", &["a"]), ("b", &["a"]), ("a", &[])]),
        );
        assert_eq!(
            plan_dependency_order(
                &keys(&["d", "c", "b", "a"]),
                &deps(&[("d", &["b", "c"]), ("c", &["a"]), ("b", &["a"]), ("a", &[]),]),
            )
            .ordered,
            keys(&["a", "c", "b", "d"])
        );
        // Cycle with a downstream dependent: nothing emits and
        // the leftover keeps the whole pending order.
        assert_matches_oracle(
            &keys(&["a", "b", "c"]),
            &deps(&[("a", &["b"]), ("b", &["a"]), ("c", &["a"])]),
        );
        // Self-dependency never emits.
        assert_matches_oracle(&keys(&["a"]), &deps(&[("a", &["a"])]));
        // External and omitted dependencies never block.
        assert_matches_oracle(&keys(&["a", "b"]), &deps(&[("a", &["EXT"]), ("b", &["a"])]));
        assert_matches_oracle(&keys(&["b", "c"]), &deps(&[("b", &["a"]), ("c", &["b"])]));
        // Duplicate references behave like a single edge.
        assert_matches_oracle(&keys(&["b", "a"]), &deps(&[("b", &["a", "a"]), ("a", &[])]));
        // Empty subset.
        assert_matches_oracle(&[], &deps(&[]));
    }

    #[test]
    fn ordering_matches_sweep_oracle_on_random_small_graphs() {
        // Deterministic LCG so the generated graphs are fixed:
        // every tie-break divergence would fail the same way on
        // every run.
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as usize
        };
        for _ in 0..400 {
            let count = next() % 8 + 1;
            let remaining: Vec<String> = (0..count).map(|index| format!("k{index}")).collect();
            let mut dependencies_by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for key in &remaining {
                let mut references: Vec<String> = Vec::new();
                let degree = next() % 4;
                for _ in 0..degree {
                    let pick = next() % (count + 1);
                    if pick == count {
                        references.push("EXT".to_string());
                    } else {
                        references.push(remaining[pick].clone());
                    }
                }
                dependencies_by_key.insert(key.clone(), references);
            }
            assert_matches_oracle(&remaining, &dependencies_by_key);
        }
    }

    #[test]
    fn chain_edge_visits_are_linear_not_sweep_quadratic() {
        for count in [100usize, 1000usize] {
            let forward: Vec<String> = (0..count).map(|index| format!("n{index}")).collect();
            let mut dependencies_by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (index, key) in forward.iter().enumerate() {
                let references = if index == 0 {
                    Vec::new()
                } else {
                    vec![forward[index - 1].clone()]
                };
                dependencies_by_key.insert(key.clone(), references);
            }
            let reversed: Vec<String> = forward.iter().rev().cloned().collect();
            let outcome = plan_dependency_order(&reversed, &dependencies_by_key);
            assert_eq!(
                outcome.ordered, forward,
                "chain {count} must order head-first"
            );
            assert!(outcome.leftover.is_empty());
            // One examination per reference while indexing plus
            // one reverse-edge traversal per edge while emitting.
            assert_eq!(outcome.edge_visits, 2 * (count - 1));
            let (_, _, oracle_visits) = sweep_oracle(&reversed, &dependencies_by_key);
            assert!(
                oracle_visits > count * count / 4,
                "chain {count}: sweep visits {oracle_visits} must stay quadratic"
            );
            assert!(
                oracle_visits > 10 * outcome.edge_visits,
                "chain {count}: sweep visits {oracle_visits} must dwarf linear visits {}",
                outcome.edge_visits
            );
        }
    }
}

/// In-memory snapshot of one visible board task consumed by the
/// pure plan validation: identity, title, archived flag,
/// canonical dependencies and the revision observed when the
/// snapshot was taken. Building the snapshot is the only step
/// that touches disk (reading each task file once for its
/// revision); [`validate_plan_selection`] itself reads no file,
/// receipt store or database and runs no effect.
struct PlanBoardEntry {
    /// Canonical board task id.
    id: String,
    /// Task title as loaded.
    title: String,
    /// Whether the task is archived.
    archived: bool,
    /// Canonical dependencies (board ids or creation client
    /// refs), deduplicated in first-seen order.
    dependencies: Vec<String>,
    /// SHA-256 of the task file bytes when read, else `None`.
    revision: Option<String>,
}

/// One duplicate-creation finding of the pure validation: the
/// creation key whose normalized title matches a visible board
/// task (`matches_task_id`), a sibling remaining creation
/// (`matches_key`), or whose client ref collides with a board
/// id (`matches_task_id` again). Simulation reports every
/// finding; apply refuses only the board-title and sibling
/// matches (see `duplicate_keys` in [`PlanValidation`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PlanDuplicateCandidate {
    /// Creation key carrying the finding.
    key: String,
    /// Creation title as proposed.
    title: String,
    /// Board task matched by title or by client-ref collision.
    matches_task_id: Option<String>,
    /// Sibling creation matched by normalized title.
    matches_key: Option<String>,
}

impl PlanDuplicateCandidate {
    /// JSON shape stored in the plan draft and reported by the
    /// simulation, unchanged since HDB-92.
    fn to_json(&self) -> Value {
        match (&self.matches_task_id, &self.matches_key) {
            (Some(task_id), _) => json!({
                "key": self.key,
                "title": self.title,
                "matchesTaskId": task_id,
            }),
            (None, Some(sibling)) => json!({
                "key": self.key,
                "title": self.title,
                "matchesKey": sibling,
            }),
            (None, None) => json!({
                "key": self.key,
                "title": self.title,
            }),
        }
    }
}

/// One dependency reference of a remaining item that names
/// neither a visible board task nor a creation of the plan.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PlanUnknownDependency {
    /// Plan key carrying the reference.
    key: String,
    /// Unresolved canonical reference.
    reference: String,
}

/// Structured outcome of the pure plan validation over one
/// in-memory revision (HDB-119). `selected` is the resolved
/// selection in selection order and `remaining` the selected
/// keys not yet applied; `ordered` orders `remaining` through
/// the shared DT-06 `plan_dependency_order`, with `unordered`
/// holding its leftover. `cycles` are the remaining keys inside
/// a cycle of the full proposed graph and `cyclic_all` every
/// cyclic node of that graph. The remaining fields collect the
/// closure gaps (`missing_closure`, sorted), the edit keys
/// whose snapshot revision moved (`stale`), the creation keys
/// duplicating a board or sibling title (`duplicate_keys`)
/// and the detailed simulation findings.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PlanValidation {
    /// Resolved selection in selection order.
    selected: Vec<String>,
    /// Selected keys not in the applied set, in selection order.
    remaining: Vec<String>,
    /// `remaining` in dependency order (the prefix that ordered).
    ordered: Vec<String>,
    /// Remaining keys the ordering could not emit, in pending order.
    unordered: Vec<String>,
    /// Remaining keys inside a cycle of the proposed graph.
    cycles: Vec<String>,
    /// Every cyclic node of the full proposed graph.
    cyclic_all: BTreeSet<String>,
    /// Sorted references closing neither against the applied
    /// set, the remaining subset nor the board snapshot.
    missing_closure: Vec<String>,
    /// Remaining edit keys whose expected revision is stale.
    stale: Vec<String>,
    /// Remaining creation keys duplicating a board task title
    /// or a sibling remaining creation title.
    duplicate_keys: Vec<String>,
    /// Detailed duplicate findings over the remaining creations.
    duplicate_candidates: Vec<PlanDuplicateCandidate>,
    /// Unresolved references of the remaining items.
    unknown_dependencies: Vec<PlanUnknownDependency>,
}

/// Builds the in-memory board snapshot from already-loaded
/// tasks: canonicalizes every dependency against the board and
/// the plan creation keys, and reads each task file once for
/// its revision. `revision_ids` bounds those reads: `None`
/// reads every revision (the simulation fingerprint needs
/// them all), while `apply_plan` passes only its remaining
/// edit targets, the sole entries whose revision the stale
/// gate compares. This builder is the IO boundary of the pure
/// validation; callers pass the snapshot to
/// [`validate_plan_selection`] and never read files inside it.
fn plan_board_snapshot(
    board: &[Task],
    create_keys: &BTreeSet<String>,
    prefix: &str,
    revision_ids: Option<&BTreeSet<String>>,
) -> Result<Vec<PlanBoardEntry>, PlanError> {
    let mut entries = Vec::with_capacity(board.len());
    for task in board {
        let mut dependencies: Vec<String> = Vec::new();
        for raw in plan_split_refs(&task.dependencies) {
            let resolved = plan_canonical_ref(&raw, board, create_keys, prefix);
            if !dependencies.contains(&resolved) {
                dependencies.push(resolved);
            }
        }
        let revision = match revision_ids {
            Some(ids) if !ids.contains(&task.id) => None,
            _ => plan_revision_of(task)?,
        };
        entries.push(PlanBoardEntry {
            id: task.id.clone(),
            title: task.title.clone(),
            archived: task.archived,
            dependencies,
            revision,
        });
    }
    Ok(entries)
}

/// Resolves a presented selection against the plan items: an
/// empty selection names every item in stored order; otherwise
/// each key is trimmed, must name a plan item and is kept once
/// in first-seen order. Shared by receipt folding (which runs
/// before validation) and by the pure validation itself.
fn plan_resolve_selection(
    items: &[StoredPlanItem],
    selected_keys: &[String],
) -> Result<Vec<String>, PlanError> {
    if selected_keys.is_empty() {
        return Ok(items.iter().map(|item| item.key.clone()).collect());
    }
    let known: BTreeSet<&str> = items.iter().map(|item| item.key.as_str()).collect();
    let mut out: Vec<String> = Vec::new();
    for key in selected_keys {
        let trimmed = key.trim().to_string();
        if !known.contains(trimmed.as_str()) {
            return Err(PlanError::Invalid(format!(
                "unknown plan key {trimmed} in selection"
            )));
        }
        if !out.contains(&trimmed) {
            out.push(trimmed);
        }
    }
    Ok(out)
}

/// Pure validation of one plan selection over one in-memory
/// board revision (HDB-119), shared by [`simulate_plan`] and
/// [`apply_plan`] so both identify the same operations, closure
/// gaps and cycles on the same revision. The function reads only
/// `items`, `board` and `applied_keys`: no file, receipt store
/// or database access and no effect. `applied_keys` is plain
/// data (the caller folds durable receipts into the applied
/// ledger before calling); an empty `selected_keys` selects
/// every item. Gate precedence is the caller's; every finding
/// is collected here in the orders the HDB-92 gates reported:
/// selection order for `remaining`, `stale` and
/// `duplicate_keys`, sorted order for `missing_closure`, and
/// the DT-06 dependency order for `ordered`.
fn validate_plan_selection(
    items: &[StoredPlanItem],
    board: &[PlanBoardEntry],
    applied_keys: &BTreeSet<String>,
    selected_keys: &[String],
    prefix: &str,
) -> Result<PlanValidation, PlanError> {
    let by_key: BTreeMap<&str, &StoredPlanItem> =
        items.iter().map(|item| (item.key.as_str(), item)).collect();
    let selected = plan_resolve_selection(items, selected_keys)?;
    let remaining: Vec<String> = selected
        .iter()
        .filter(|key| !applied_keys.contains(*key))
        .cloned()
        .collect();
    let remaining_set: BTreeSet<String> = remaining.iter().cloned().collect();
    let create_keys: BTreeSet<String> = items
        .iter()
        .filter(|item| item.kind == "create")
        .map(|item| item.key.clone())
        .collect();
    let board_ids: BTreeSet<String> = board.iter().map(|entry| entry.id.clone()).collect();
    // Proposed dependency graph: current board edges overridden
    // by every plan item, plus one node per proposed creation.
    // Edges are restricted to graph nodes through the same
    // `plan_within_set_edges` rule the DT-06 ordering uses, so
    // an edge to an unknown reference never closes a cycle.
    let mut graph_keys: BTreeSet<String> = board_ids.clone();
    for item in items {
        match &item.task_id {
            Some(task_id) => {
                graph_keys.insert(task_id.clone());
            }
            None => {
                graph_keys.insert(item.key.clone());
            }
        }
    }
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in board {
        let edges = plan_within_set_edges(&entry.dependencies, &graph_keys);
        graph.insert(entry.id.clone(), edges);
    }
    for item in items {
        let edges = plan_within_set_edges(&item.effective_dependencies, &graph_keys);
        match &item.task_id {
            Some(task_id) => {
                graph.insert(task_id.clone(), edges);
            }
            None => {
                graph.insert(item.key.clone(), edges);
            }
        }
    }
    let cyclic_all = cyclic_dependencies(&graph);
    let cycles: Vec<String> = remaining
        .iter()
        .filter(|key| cyclic_all.contains(*key))
        .cloned()
        .collect();
    // Dependency closure of the remaining subset: a reference
    // closes against an applied creation, a remaining creation
    // or a task of the snapshot (prefix-insensitive id match,
    // as the board lookup of HDB-92 did).
    let mut missing: BTreeSet<String> = BTreeSet::new();
    for key in &remaining {
        let item = by_key[key.as_str()];
        let mut refs: Vec<String> = item.effective_dependencies.clone();
        if let Some(parent_ref) = &item.parent_ref {
            refs.push(parent_ref.clone());
        }
        for reference in refs {
            if create_keys.contains(&reference) {
                if !applied_keys.contains(&reference) && !remaining_set.contains(&reference) {
                    missing.insert(reference);
                }
            } else if !board_ids
                .iter()
                .any(|id| task::task_ids_equal(&reference, id, prefix))
            {
                missing.insert(reference);
            }
        }
    }
    // Stale base: every remaining edit must still sit on the
    // revision the snapshot carries for its target.
    let mut stale: Vec<String> = Vec::new();
    for key in &remaining {
        let item = by_key[key.as_str()];
        if item.kind != "edit" {
            continue;
        }
        let task_id = item.task_id.clone().unwrap_or_default();
        let current = board
            .iter()
            .find(|entry| entry.id == task_id)
            .and_then(|entry| entry.revision.clone());
        if current.as_deref() != Some(item.expected_revision.as_str()) {
            stale.push(key.clone());
        }
    }
    // Duplicate creations over the remaining subset: detailed
    // findings (board title, client-ref collision, sibling
    // title) plus the refusal keys (board and sibling titles).
    // Normalized titles are computed once per board entry and
    // once per remaining creation, never per comparison pair.
    let board_titles: Vec<String> = board
        .iter()
        .map(|entry| plan_normalize_title(&entry.title))
        .collect();
    let remaining_titles: BTreeMap<&str, String> = remaining
        .iter()
        .filter_map(|key| {
            by_key[key.as_str()]
                .create
                .as_ref()
                .map(|create| (key.as_str(), plan_normalize_title(&create.title)))
        })
        .collect();
    let mut duplicate_candidates: Vec<PlanDuplicateCandidate> = Vec::new();
    let mut duplicate_keys: Vec<String> = Vec::new();
    for key in &remaining {
        let item = by_key[key.as_str()];
        let Some(create) = &item.create else {
            continue;
        };
        let normalized = &remaining_titles[key.as_str()];
        let mut board_title_hit = false;
        for (entry, board_title) in board.iter().zip(&board_titles) {
            if !entry.archived && board_title == normalized {
                board_title_hit = true;
                duplicate_candidates.push(PlanDuplicateCandidate {
                    key: key.clone(),
                    title: create.title.clone(),
                    matches_task_id: Some(entry.id.clone()),
                    matches_key: None,
                });
            }
            if task::task_ids_equal(&item.key, &entry.id, prefix) {
                duplicate_candidates.push(PlanDuplicateCandidate {
                    key: key.clone(),
                    title: create.title.clone(),
                    matches_task_id: Some(entry.id.clone()),
                    matches_key: None,
                });
            }
        }
        let mut sibling_hit = false;
        for sibling_key in &remaining {
            if sibling_key == key {
                continue;
            }
            if remaining_titles.get(sibling_key.as_str()) == Some(normalized) {
                sibling_hit = true;
                duplicate_candidates.push(PlanDuplicateCandidate {
                    key: key.clone(),
                    title: create.title.clone(),
                    matches_task_id: None,
                    matches_key: Some(sibling_key.clone()),
                });
            }
        }
        if board_title_hit || sibling_hit {
            duplicate_keys.push(key.clone());
        }
    }
    duplicate_candidates.sort();
    duplicate_candidates.dedup();
    // Unknown references of the remaining items, in remaining
    // order with effective dependencies before the parent.
    let mut unknown_dependencies: Vec<PlanUnknownDependency> = Vec::new();
    for key in &remaining {
        let item = by_key[key.as_str()];
        for reference in &item.effective_dependencies {
            if !board_ids.contains(reference) && !create_keys.contains(reference) {
                unknown_dependencies.push(PlanUnknownDependency {
                    key: key.clone(),
                    reference: reference.clone(),
                });
            }
        }
        if let Some(parent_ref) = &item.parent_ref {
            if !board_ids.contains(parent_ref) && !create_keys.contains(parent_ref) {
                unknown_dependencies.push(PlanUnknownDependency {
                    key: key.clone(),
                    reference: parent_ref.clone(),
                });
            }
        }
    }
    // Dependency order over the remaining subset through the
    // shared DT-06 ordering (HDB-118).
    let dependencies_by_key: BTreeMap<String, Vec<String>> = remaining
        .iter()
        .map(|key| {
            (
                key.clone(),
                by_key[key.as_str()].effective_dependencies.clone(),
            )
        })
        .collect();
    let order = plan_dependency_order(&remaining, &dependencies_by_key);
    Ok(PlanValidation {
        selected,
        remaining,
        ordered: order.ordered,
        unordered: order.leftover,
        cycles,
        cyclic_all,
        missing_closure: missing.into_iter().collect(),
        stale,
        duplicate_keys,
        duplicate_candidates,
        unknown_dependencies,
    })
}

#[cfg(test)]
mod plan_validation_tests {
    use super::*;

    fn create_stored(key: &str, title: &str, dependencies: &[&str]) -> StoredPlanItem {
        let refs: Vec<String> = dependencies.iter().map(|value| value.to_string()).collect();
        StoredPlanItem {
            key: key.to_string(),
            kind: "create".to_string(),
            source: "test".to_string(),
            task_id: None,
            create: Some(PlanCreateTask {
                client_ref: key.to_string(),
                title: title.to_string(),
                dependencies: refs.clone(),
                ..PlanCreateTask::default()
            }),
            edit: None,
            parent_ref: None,
            expected_revision: PLAN_ZERO_REVISION.to_string(),
            proposed_revision: "proposed".to_string(),
            original_content: None,
            proposed_content: None,
            exact_preview: false,
            changed_fields: vec!["title".to_string()],
            effective_dependencies: refs,
            claim: ClaimSnapshot::from_record(None, 0),
        }
    }

    fn edit_stored(key: &str, dependencies: &[&str], expected_revision: &str) -> StoredPlanItem {
        StoredPlanItem {
            key: key.to_string(),
            kind: "edit".to_string(),
            source: "test".to_string(),
            task_id: Some(key.to_string()),
            create: None,
            edit: Some(ChangeEdit::default()),
            parent_ref: None,
            expected_revision: expected_revision.to_string(),
            proposed_revision: "proposed".to_string(),
            original_content: None,
            proposed_content: None,
            exact_preview: true,
            changed_fields: vec!["dependencies".to_string()],
            effective_dependencies: dependencies.iter().map(|value| value.to_string()).collect(),
            claim: ClaimSnapshot::from_record(None, 0),
        }
    }

    fn board_entry(
        id: &str,
        title: &str,
        dependencies: &[&str],
        revision: Option<&str>,
    ) -> PlanBoardEntry {
        PlanBoardEntry {
            id: id.to_string(),
            title: title.to_string(),
            archived: false,
            dependencies: dependencies.iter().map(|value| value.to_string()).collect(),
            revision: revision.map(str::to_string),
        }
    }

    fn keys(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn applied_set(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn pure_validation_orders_diamond_and_resolves_empty_selection() {
        let items = vec![
            create_stored("d", "D", &["b", "c"]),
            create_stored("c", "C", &["a"]),
            create_stored("b", "B", &["a"]),
            create_stored("a", "A", &[]),
        ];
        let board = vec![board_entry("TASK-1", "Alpha", &[], Some("rev-1"))];
        let outcome = validate_plan_selection(&items, &board, &BTreeSet::new(), &[], "task")
            .expect("pure validation succeeds");
        assert_eq!(outcome.selected, keys(&["d", "c", "b", "a"]));
        assert_eq!(outcome.remaining, keys(&["d", "c", "b", "a"]));
        assert_eq!(outcome.ordered, keys(&["a", "c", "b", "d"]));
        assert!(outcome.unordered.is_empty());
        assert!(outcome.cycles.is_empty());
        assert!(outcome.missing_closure.is_empty());
        assert!(outcome.unknown_dependencies.is_empty());
    }

    #[test]
    fn pure_validation_reports_closure_gaps_and_unknown_refs() {
        let mut follower = create_stored("b", "B", &["a"]);
        follower.parent_ref = Some("TASK-98".to_string());
        let mut orphan = create_stored("c", "C", &["TASK-99"]);
        orphan.parent_ref = Some("ghost-parent".to_string());
        let items = vec![create_stored("a", "A", &[]), follower, orphan];
        let board = vec![board_entry("TASK-1", "Alpha", &[], Some("rev-1"))];
        // Selecting b without its creation a leaves a gap; the
        // unknown parent and board refs are reported too.
        let outcome =
            validate_plan_selection(&items, &board, &BTreeSet::new(), &keys(&["b", "c"]), "task")
                .expect("pure validation succeeds");
        assert_eq!(
            outcome.missing_closure,
            vec![
                "TASK-98".to_string(),
                "TASK-99".to_string(),
                "a".to_string(),
                "ghost-parent".to_string()
            ]
        );
        assert_eq!(
            outcome.unknown_dependencies,
            vec![
                PlanUnknownDependency {
                    key: "b".to_string(),
                    reference: "TASK-98".to_string()
                },
                PlanUnknownDependency {
                    key: "c".to_string(),
                    reference: "TASK-99".to_string()
                },
                PlanUnknownDependency {
                    key: "c".to_string(),
                    reference: "ghost-parent".to_string()
                },
            ]
        );
        // An applied creation closes the omitted dependency.
        let closed =
            validate_plan_selection(&items, &board, &applied_set(&["a"]), &keys(&["b"]), "task")
                .expect("pure validation succeeds");
        assert_eq!(closed.missing_closure, vec!["TASK-98".to_string()]);
        assert_eq!(closed.ordered, keys(&["b"]));
        // An unknown selection key is the typed refusal.
        let refused =
            validate_plan_selection(&items, &board, &BTreeSet::new(), &keys(&["ghost"]), "task");
        match refused {
            Err(PlanError::Invalid(message)) => {
                assert!(message.contains("unknown plan key ghost"), "got {message}");
            }
            other => panic!("expected invalid selection, got {other:?}"),
        }
    }

    #[test]
    fn pure_selection_trims_dedupes_and_keeps_first_seen_order() {
        let items = vec![
            create_stored("a", "A", &[]),
            create_stored("b", "B", &["a"]),
            create_stored("c", "C", &[]),
        ];
        let outcome = validate_plan_selection(
            &items,
            &[],
            &BTreeSet::new(),
            &keys(&[" b ", "a", "b", " c "]),
            "task",
        )
        .expect("pure validation succeeds");
        // Trimmed, deduplicated, first-seen order preserved.
        assert_eq!(outcome.selected, keys(&["b", "a", "c"]));
        assert_eq!(outcome.remaining, keys(&["b", "a", "c"]));
        // Dependency order still heads the subset: a before b.
        assert_eq!(outcome.ordered, keys(&["a", "c", "b"]));
    }

    #[test]
    fn pure_unknown_selection_key_fails_in_validation_itself() {
        let items = vec![create_stored("a", "A", &[])];
        let refused =
            validate_plan_selection(&items, &[], &BTreeSet::new(), &keys(&["ghost"]), "task");
        match refused {
            Err(PlanError::Invalid(message)) => {
                assert!(message.contains("unknown plan key ghost"), "got {message}");
            }
            other => panic!("expected invalid selection, got {other:?}"),
        }
        // The same data with a known key validates: the refusal
        // above belongs to the selection rule at the pure level,
        // not to persistence, board state or receipts (HDB-125).
        let outcome = validate_plan_selection(&items, &[], &BTreeSet::new(), &keys(&["a"]), "task")
            .expect("known key validates");
        assert_eq!(outcome.selected, keys(&["a"]));
    }

    #[test]
    fn pure_validation_separates_cycle_members_from_ordering_leftover() {
        let items = vec![
            create_stored("a", "A", &["b"]),
            create_stored("b", "B", &["a"]),
            create_stored("c", "C", &["a"]),
        ];
        let outcome = validate_plan_selection(&items, &[], &BTreeSet::new(), &[], "task")
            .expect("pure validation succeeds");
        assert_eq!(outcome.cyclic_all, applied_set(&["a", "b"]));
        assert_eq!(outcome.cycles, keys(&["a", "b"]));
        assert_eq!(outcome.unordered, keys(&["a", "b", "c"]));
        assert!(outcome.ordered.is_empty());
        // A self-dependent creation cycles alone.
        let selfish = vec![create_stored("a", "A", &["a"])];
        let outcome = validate_plan_selection(&selfish, &[], &BTreeSet::new(), &[], "task")
            .expect("pure validation succeeds");
        assert_eq!(outcome.cycles, keys(&["a"]));
        assert_eq!(outcome.unordered, keys(&["a"]));
    }

    #[test]
    fn pure_validation_flags_stale_and_duplicate_creations() {
        let mut archived = board_entry("TASK-3", "Archived Beta", &[], Some("rev-3"));
        archived.archived = true;
        let board = vec![
            board_entry("TASK-1", "Alpha", &[], Some("rev-1")),
            board_entry("TASK-2", "Beta", &[], Some("rev-2")),
            archived,
        ];
        let items = vec![
            edit_stored("TASK-1", &[], "rev-1"),
            edit_stored("TASK-2", &[], "stale-rev"),
            create_stored("new-a", "  alpha ", &[]),
            create_stored("new-b", "New Title", &[]),
            create_stored("new-c", "new   TITLE", &[]),
            create_stored("new-d", "Archived Beta", &[]),
        ];
        let outcome = validate_plan_selection(&items, &board, &BTreeSet::new(), &[], "task")
            .expect("pure validation succeeds");
        assert_eq!(outcome.stale, keys(&["TASK-2"]));
        assert_eq!(outcome.duplicate_keys, keys(&["new-a", "new-b", "new-c"]));
        assert!(outcome
            .duplicate_candidates
            .iter()
            .any(|candidate| candidate.key == "new-a"
                && candidate.matches_task_id.as_deref() == Some("TASK-1")));
        assert!(outcome
            .duplicate_candidates
            .iter()
            .any(|candidate| candidate.key == "new-b"
                && candidate.matches_key.as_deref() == Some("new-c")));
        // Already-applied creations leave the remaining set, so
        // their own titles stop counting as duplicates.
        let resumed = validate_plan_selection(
            &items,
            &board,
            &applied_set(&["new-a", "TASK-1"]),
            &[],
            "task",
        )
        .expect("pure validation succeeds");
        assert_eq!(
            resumed.remaining,
            keys(&["TASK-2", "new-b", "new-c", "new-d"])
        );
        assert!(resumed.stale.iter().all(|key| key != "TASK-1"));
        assert!(!resumed.duplicate_keys.contains(&"new-a".to_string()));
    }
}

/// Pure logical simulation of one versioned multi-task plan
/// proposal (HDB-92 / DIST-PLAN1). It computes the creations,
/// edits and effective dependencies of every item, fixes each
/// edit target's current revision (and the zero revision for
/// creations) into a preview token bound like the shared
/// preview/apply flow, and reports dependency cycles of the
/// proposed graph plus duplicate creation candidates (a
/// normalized title matching a visible board task or another
/// proposed creation, or a client ref colliding with a board
/// id). No task file is mutated and no physical branch is
/// created: only the plan sidecar document is stored, so later
/// subset applies can reuse it. The shared edit preview runs
/// exactly as in [`preview_changes`] whenever it accepts the
/// edit; when it rejects only the dependency part (a reference
/// to a plan creation, a self-dependency or a joint cycle), the
/// remaining fields are previewed with dependencies set aside and
/// the dependency diff is computed logically, which the item
/// output exposes through `exactPreview`. The shared pure
/// validation of `validate_plan_selection` fixes the
/// dependency order (`orderedKeys`, with `unorderedKeys` as
/// its leftover), the closure gaps (`missingDependencies`)
/// and the cycle findings over the simulated revision, so
/// simulation and apply identify the same operations before
/// any effect runs.
#[allow(clippy::too_many_arguments)]
pub fn simulate_plan(
    project: &ProjectContext,
    binding: &ProposalBinding,
    items: &[PlanItemRequest],
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<Value, PlanError> {
    binding.validate()?;
    if items.is_empty() {
        return Err(PlanError::Invalid(
            "at least one plan item is required".to_string(),
        ));
    }
    let prefix = task_prefix(project);
    let board = plan_visible_tasks(project, visible_ids)?;
    let frozen_updated_date = format_utc_seconds(now_unix.max(0) as u64);
    // Collect the creation keys first so dependency references
    // naming a proposed creation resolve logically.
    let mut create_keys: BTreeSet<String> = BTreeSet::new();
    for request in items {
        match (&request.create, &request.task_id, &request.edit) {
            (Some(create), None, None) => {
                let key = create.client_ref.trim().to_string();
                if key.is_empty() {
                    return Err(PlanError::Invalid(
                        "clientRef is required for every proposed creation".to_string(),
                    ));
                }
                if create.title.trim().is_empty() {
                    return Err(PlanError::Invalid(
                        "title is required for every proposed creation".to_string(),
                    ));
                }
                if !create_keys.insert(key.clone()) {
                    return Err(PlanError::Invalid(format!(
                        "duplicate clientRef {key} in plan"
                    )));
                }
            }
            (None, Some(task_id), Some(_)) => {
                if task_id.trim().is_empty() {
                    return Err(PlanError::Invalid("taskId is required".to_string()));
                }
            }
            _ => {
                return Err(PlanError::Invalid(
                    "each plan item is exactly one creation or one edit".to_string(),
                ));
            }
        }
    }
    let mut stored_items: Vec<StoredPlanItem> = Vec::with_capacity(items.len());
    let mut seen_edit_targets: BTreeSet<String> = BTreeSet::new();
    for request in items {
        let source = request.source_label();
        if let Some(create) = &request.create {
            let key = create.client_ref.trim().to_string();
            let mut effective: Vec<String> = Vec::new();
            for raw in plan_split_refs(&create.dependencies) {
                let resolved = plan_canonical_ref(&raw, &board, &create_keys, &prefix);
                if !effective.contains(&resolved) {
                    effective.push(resolved);
                }
            }
            let parent_ref = create
                .parent
                .as_deref()
                .map(|raw| plan_canonical_ref(raw, &board, &create_keys, &prefix));
            let mut changed_fields = vec!["title".to_string()];
            for (present, field) in [
                (create.description.is_some(), "description"),
                (create.status.is_some(), "status"),
                (create.assignee.is_some(), "assignee"),
                (!create.labels.is_empty(), "labels"),
                (create.priority.is_some(), "priority"),
                (!effective.is_empty(), "dependencies"),
                (!create.references.is_empty(), "references"),
                (
                    !create.acceptance_criteria.is_empty()
                        || !create.acceptance_criteria_items.is_empty(),
                    "acceptanceCriteria",
                ),
            ] {
                if present {
                    changed_fields.push(field.to_string());
                }
            }
            let seed = serde_json::json!({
                "create": create,
                "effectiveDependencies": effective,
                "parent": parent_ref,
            });
            let proposed_revision = sha256_hex(seed.to_string().as_bytes());
            stored_items.push(StoredPlanItem {
                key,
                kind: "create".to_string(),
                source,
                task_id: None,
                create: Some(create.clone()),
                edit: None,
                parent_ref,
                expected_revision: PLAN_ZERO_REVISION.to_string(),
                proposed_revision,
                original_content: None,
                proposed_content: None,
                exact_preview: false,
                changed_fields,
                effective_dependencies: effective,
                claim: ClaimSnapshot::from_record(None, now_unix),
            });
            continue;
        }
        let task_id = request.task_id.clone().unwrap_or_default();
        let edit = request.edit.clone().unwrap_or_default();
        let Some(task) = board
            .iter()
            .find(|candidate| task::task_ids_equal(&task_id, &candidate.id, &prefix))
            .cloned()
        else {
            return Err(PlanError::Mutation(MutationError::NotFound {
                id: task_id.clone(),
            }));
        };
        if !seen_edit_targets.insert(task.id.clone()) {
            return Err(PlanError::Invalid(format!(
                "duplicate edit target {} in plan",
                task.id
            )));
        }
        let claim_record = claims.current_claim(&task.id).map_err(PlanError::Store)?;
        let claim = ClaimSnapshot::from_record(claim_record.as_ref(), now_unix);
        let current_deps: Vec<String> = {
            let mut out: Vec<String> = Vec::new();
            for raw in plan_split_refs(&task.dependencies) {
                let resolved = plan_canonical_ref(&raw, &board, &create_keys, &prefix);
                if !out.contains(&resolved) {
                    out.push(resolved);
                }
            }
            out
        };
        let effective =
            plan_effective_edit_deps(&edit, &task.dependencies, &board, &create_keys, &prefix);
        let deps_differ = effective != current_deps;
        let mut input = edit.to_edit_input();
        input.frozen_updated_date = Some(frozen_updated_date.clone());
        let (
            mut changed_fields,
            proposed_content,
            proposed_revision,
            expected_revision,
            original_content,
            exact,
        ) = match mutate::preview_edit_task_with_visible_ids(
            project,
            &task.id,
            input.clone(),
            visible_ids,
        ) {
            Ok(previewed) => (
                previewed.changed_fields.clone(),
                previewed.proposed_content.clone(),
                previewed
                    .proposed_revision
                    .clone()
                    .unwrap_or_else(|| previewed.original_revision.clone()),
                previewed.original_revision.clone(),
                Some(previewed.original_content.clone()),
                true,
            ),
            Err(MutationError::Validation(_)) => {
                // The dependency part alone is not previewable
                // (plan-internal reference, self-dependency or
                // cycle): preview the remaining fields with
                // dependencies untouched and diff them logically.
                let mut aside = edit.clone();
                aside.dependencies = None;
                aside.add_dependencies = Vec::new();
                aside.remove_dependencies = Vec::new();
                let mut aside_input = aside.to_edit_input();
                aside_input.frozen_updated_date = Some(frozen_updated_date.clone());
                let previewed = mutate::preview_edit_task_with_visible_ids(
                    project,
                    &task.id,
                    aside_input,
                    visible_ids,
                )?;
                let seed = serde_json::json!({
                    "edit": edit,
                    "effectiveDependencies": effective,
                    "expectedRevision": previewed.original_revision,
                });
                (
                    previewed.changed_fields.clone(),
                    previewed.proposed_content.clone(),
                    sha256_hex(seed.to_string().as_bytes()),
                    previewed.original_revision.clone(),
                    Some(previewed.original_content.clone()),
                    false,
                )
            }
            Err(error) => return Err(PlanError::Mutation(error)),
        };
        if deps_differ && !changed_fields.iter().any(|field| field == "dependencies") {
            changed_fields.push("dependencies".to_string());
        }
        stored_items.push(StoredPlanItem {
            key: task.id.clone(),
            kind: "edit".to_string(),
            source,
            task_id: Some(task.id.clone()),
            create: None,
            edit: Some(edit),
            parent_ref: None,
            expected_revision,
            proposed_revision,
            original_content,
            proposed_content,
            exact_preview: exact,
            changed_fields,
            effective_dependencies: effective,
            claim,
        });
    }
    // Shared pure validation over the simulated revision
    // (HDB-119): one in-memory snapshot plus the stored items
    // identify the operations in DT-06 order, the closure gaps,
    // the cycles and the duplicate/unknown findings exactly as
    // `apply_plan` will see them on this same revision. The
    // snapshot builder is the only step reading task files.
    let snapshot = plan_board_snapshot(&board, &create_keys, &prefix, None)?;
    let validation =
        validate_plan_selection(&stored_items, &snapshot, &BTreeSet::new(), &[], &prefix)?;
    let cyclic_all = validation.cyclic_all.clone();
    let cycles: Vec<String> = validation.cycles.clone();
    // Duplicate candidates and unknown references come from
    // the same pure validation (remaining is every item here,
    // so the findings match the HDB-92 simulation listings).
    let duplicate_candidates: Vec<Value> = validation
        .duplicate_candidates
        .iter()
        .map(|candidate| candidate.to_json())
        .collect();
    let unknown_dependencies: Vec<Value> = validation
        .unknown_dependencies
        .iter()
        .map(|unknown| {
            json!({
                "key": unknown.key,
                "reference": unknown.reference,
            })
        })
        .collect();
    let duplicate_keys: BTreeSet<String> = duplicate_candidates
        .iter()
        .filter_map(|entry| entry.get("key").and_then(Value::as_str).map(str::to_string))
        .collect();
    // Mint the plan token over the same target binding shape as
    // the shared preview, then store the versioned draft.
    let nonce_counter = PREVIEW_NONCE.fetch_add(1, Ordering::SeqCst);
    let nonce = format!("{now_unix}-{}-{nonce_counter}", std::process::id());
    let targets: Vec<PreviewTargetBinding> = stored_items
        .iter()
        .map(|item| PreviewTargetBinding {
            task_id: item.key.clone(),
            expected_revision: item.expected_revision.clone(),
            proposed_sha256: item.proposed_revision.clone(),
            claim: item.claim.clone(),
        })
        .collect();
    let token = mint_preview_token(binding, &targets, &nonce)?;
    let keys_seed = stored_items
        .iter()
        .map(|item| item.key.clone())
        .collect::<Vec<_>>()
        .join(",");
    let plan_id = format!(
        "plan-{}",
        &sha256_hex(format!("{token}|{keys_seed}").as_bytes())[..32]
    );
    let board_fingerprint = plan_board_fingerprint(&snapshot);
    let plan = StoredPlan {
        schema_version: PLAN_SCHEMA_VERSION,
        plan_id: plan_id.clone(),
        token: token.clone(),
        nonce,
        binding: binding.clone(),
        created_at_unix: now_unix,
        frozen_updated_date: frozen_updated_date.clone(),
        board_fingerprint: board_fingerprint.clone(),
        items: stored_items.clone(),
        cycles: cycles.clone(),
        duplicate_candidates: duplicate_candidates.clone(),
        applied: BTreeMap::new(),
    };
    plan_save(project, &plan)?;
    let mut creates = 0usize;
    let mut edits = 0usize;
    let mut edges_added = 0usize;
    let mut edges_removed = 0usize;
    let mut by_source: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut output_items: Vec<Value> = Vec::with_capacity(stored_items.len());
    for item in &stored_items {
        let is_create = item.kind == "create";
        if is_create {
            creates += 1;
        } else {
            edits += 1;
        }
        let bucket = by_source.entry(item.source.clone()).or_default();
        *bucket.entry(item.kind.clone()).or_insert(0) += 1;
        let (added, removed): (Vec<String>, Vec<String>) = match (&item.task_id, &board) {
            (Some(task_id), board) => {
                let current: Vec<String> = board
                    .iter()
                    .find(|candidate| &candidate.id == task_id)
                    .map(|task| {
                        let mut out: Vec<String> = Vec::new();
                        for raw in plan_split_refs(&task.dependencies) {
                            let resolved = plan_canonical_ref(&raw, board, &create_keys, &prefix);
                            if !out.contains(&resolved) {
                                out.push(resolved);
                            }
                        }
                        out
                    })
                    .unwrap_or_default();
                let added = item
                    .effective_dependencies
                    .iter()
                    .filter(|candidate| !current.contains(candidate))
                    .cloned()
                    .collect::<Vec<_>>();
                let removed = current
                    .iter()
                    .filter(|candidate| !item.effective_dependencies.contains(candidate))
                    .cloned()
                    .collect::<Vec<_>>();
                (added, removed)
            }
            (None, _) => (item.effective_dependencies.clone(), Vec::new()),
        };
        edges_added += added.len();
        edges_removed += removed.len();
        output_items.push(json!({
            "key": item.key,
            "kind": item.kind,
            "source": item.source,
            "taskId": item.task_id,
            "expectedRevision": item.expected_revision,
            "proposedRevision": item.proposed_revision,
            "changedFields": item.changed_fields,
            "mutated": !item.changed_fields.is_empty() || is_create,
            "exactPreview": item.exact_preview,
            "proposedContent": item.proposed_content,
            "duplicateCandidate": duplicate_keys.contains(&item.key),
            "dependencies": {
                "added": added,
                "removed": removed,
                "effective": item.effective_dependencies,
            },
        }));
    }
    let by_source_json: Vec<Value> = by_source
        .iter()
        .map(|(source, counts)| {
            json!({
                "source": source,
                "creates": counts.get("create").copied().unwrap_or(0),
                "edits": counts.get("edit").copied().unwrap_or(0),
            })
        })
        .collect();
    Ok(json!({
        "planSchemaVersion": PLAN_SCHEMA_VERSION,
        "capability": CHANGE_CAPABILITY,
        "planId": plan_id,
        "token": token,
        "binding": binding,
        "createdAtUnix": now_unix,
        "boardFingerprint": board_fingerprint,
        "mutated": false,
        "globalAtomicity": false,
        "items": output_items,
        "impact": {
            "creates": creates,
            "edits": edits,
            "dependencyEdgesAdded": edges_added,
            "dependencyEdgesRemoved": edges_removed,
            "affectedTaskIds": stored_items.iter().filter_map(|item| item.task_id.clone()).collect::<Vec<_>>(),
            "newKeys": stored_items.iter().filter(|item| item.kind == "create").map(|item| item.key.clone()).collect::<Vec<_>>(),
            "bySource": by_source_json,
        },
        "cycles": cycles,
        "cyclicTaskIds": cyclic_all.into_iter().collect::<Vec<_>>(),
        "orderedKeys": validation.ordered,
        "unorderedKeys": validation.unordered,
        "missingDependencies": validation.missing_closure,
        "duplicateCandidates": duplicate_candidates,
        "unknownDependencies": unknown_dependencies,
    }))
}

/// Persists one plan item operation record (prepared/done) so a
/// lost response is reconciled by operation identity.
#[allow(clippy::too_many_arguments)]
fn plan_persist_operation(
    store: &FileProposalStore,
    plan: &StoredPlan,
    item: &StoredPlanItem,
    operation_id: &str,
    batch_id: &str,
    task_id: &str,
    state: &str,
    receipt: Option<&ItemReceipt>,
    now_unix: i64,
) -> Result<(), PlanError> {
    let edit = match (&item.edit, &item.create) {
        (Some(edit), _) => {
            serde_json::to_value(edit).map_err(|error| PlanError::Store(error.to_string()))?
        }
        (_, Some(create)) => {
            serde_json::to_value(create).map_err(|error| PlanError::Store(error.to_string()))?
        }
        _ => Value::Null,
    };
    let proposed_content = match (&item.proposed_content, &item.create) {
        (Some(content), _) => Some(content.clone()),
        (None, Some(create)) => Some(
            serde_json::to_value(create)
                .map_err(|error| PlanError::Store(error.to_string()))?
                .to_string(),
        ),
        _ => None,
    };
    let operation = StoredOperation {
        schema_version: PROPOSALS_SCHEMA_VERSION,
        operation_id: operation_id.to_string(),
        batch_id: batch_id.to_string(),
        token: plan.token.clone(),
        binding: plan.binding.clone(),
        task_id: task_id.to_string(),
        expected_revision: item.expected_revision.clone(),
        proposed_revision: item.proposed_revision.clone(),
        edit,
        proposed_content,
        state: state.to_string(),
        receipt: receipt.cloned(),
        updated_at_unix: now_unix,
    };
    store
        .save_operation(&operation)
        .map_err(|error| PlanError::Store(error.to_string()))
}

/// Preserves one refused item candidate as a sidecar draft. The
/// plan document itself also stays intact and reusable.
fn plan_preserve_item_draft(
    store: &FileProposalStore,
    plan: &StoredPlan,
    item: &StoredPlanItem,
    current_revision: Option<String>,
    reason: &str,
    now_unix: i64,
) -> Result<(), PlanError> {
    let content = match (&item.proposed_content, &item.create) {
        (Some(content), _) => content.clone(),
        (None, Some(create)) => serde_json::to_value(create)
            .map_err(|error| PlanError::Store(error.to_string()))?
            .to_string(),
        _ => item
            .original_content
            .clone()
            .unwrap_or_else(|| item.key.clone()),
    };
    let draft = StoredDraft {
        schema_version: PROPOSALS_SCHEMA_VERSION,
        draft_id: FileProposalStore::draft_id(&plan.token, &item.key, &content),
        token: plan.token.clone(),
        binding: plan.binding.clone(),
        task_id: item.key.clone(),
        proposed_content: content,
        expected_revision: item.expected_revision.clone(),
        current_revision,
        reason: reason.to_string(),
        preserved_at_unix: now_unix,
    };
    store
        .save_draft(&draft)
        .map_err(|error| PlanError::Store(error.to_string()))
}

/// Applies a subset of one stored plan proposal (HDB-92). An
/// empty selection applies every not-yet-applied item. Durable
/// operation receipts are folded into the applied ledger
/// before validation (HDB-119), so an interruption after any
/// completed operation resumes without replaying it: the prior
/// receipts, not the possibly stale ledger, decide what is
/// already applied. The shared pure validation of
/// `validate_plan_selection` then runs over the current
/// board snapshot; before any effect, the subset must close
/// its dependencies (against already-applied creations or the
/// current board), must not cycle through its own keys, must
/// still hold the base revision fixed at simulation for every
/// edit, and must not duplicate a current board or sibling
/// title with a creation; any refusal is typed, stops the
/// conditional effects and preserves every prior receipt and
/// the stored plan draft. Effects then run per item in
/// dependency order with a receipt per item and no global
/// atomicity across sources. Repeating the confirmation (same
/// deterministic batch unless an explicit `batch_id` is
/// presented) reuses the applied ledger and the stored
/// operation receipts, so no creation is duplicated.
#[allow(clippy::too_many_arguments)]
pub fn apply_plan(
    project: &ProjectContext,
    plan_id: &str,
    presented: &ProposalBinding,
    selected_keys: &[String],
    batch_id: Option<&str>,
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&BTreeSet<String>>,
) -> Result<Value, PlanError> {
    let mut plan = plan_load_validated(project, plan_id, presented)?;
    let store = FileProposalStore::for_project(project);
    let prefix = task_prefix(project);
    let batch = batch_id_for(&plan.token, batch_id);
    let by_key: BTreeMap<String, StoredPlanItem> = plan
        .items
        .iter()
        .map(|item| (item.key.clone(), item.clone()))
        .collect();
    let selected = plan_resolve_selection(&plan.items, selected_keys)?;
    let create_keys: BTreeSet<String> = plan
        .items
        .iter()
        .filter(|item| item.kind == "create")
        .map(|item| item.key.clone())
        .collect();
    // Fold durable operation receipts into the applied ledger
    // BEFORE any validation gate (HDB-119): an interruption
    // after a completed operation and before the final
    // `plan_save` leaves the ledger stale but the per-item
    // operation receipt durable, and the receipts are the
    // authority for what was already applied. Without this
    // fold the stale/duplicate gates would refuse the resume
    // (the interrupted creation now matches its own title on
    // the board; the interrupted edit no longer sits on its
    // expected revision) before reconciliation could run.
    let mut folded_any = false;
    for key in &selected {
        if plan.applied.contains_key(key) {
            continue;
        }
        let item = &by_key[key];
        let operation_id = item_operation_id(&batch, key, &item.expected_revision);
        let prior = store
            .load_operation(&operation_id)
            .map_err(|error| PlanError::Store(error.to_string()))?;
        let prior_receipt = prior
            .as_ref()
            .and_then(|record| record.receipt.clone())
            .filter(|receipt| receipt.is_confirmed_with_receipt());
        if let Some(receipt) = prior_receipt {
            plan.applied.insert(
                key.clone(),
                StoredPlanApplied {
                    task_id: receipt.task_id.clone(),
                    operation_id,
                    receipt,
                },
            );
            folded_any = true;
        }
    }
    if folded_any {
        plan_save(project, &plan)?;
    }
    let mut remaining: Vec<String> = Vec::new();
    let mut results: BTreeMap<String, ItemReceipt> = BTreeMap::new();
    for key in &selected {
        match plan.applied.get(key) {
            Some(applied) => {
                results.insert(key.clone(), applied.receipt.clone());
            }
            None => remaining.push(key.clone()),
        }
    }
    if !remaining.is_empty() {
        // One board snapshot, read once at the IO boundary,
        // then the shared pure validation over that revision
        // (HDB-119): the same identification `simulate_plan`
        // reported, now over the current board. A revision
        // that moved since simulation surfaces as `stale` here
        // and stops every conditional effect below; prior
        // receipts stay untouched because no effect has run.
        let current_board = plan_visible_tasks(project, visible_ids)?;
        let revision_ids: BTreeSet<String> = remaining
            .iter()
            .filter_map(|key| by_key[key].task_id.clone())
            .collect();
        let snapshot =
            plan_board_snapshot(&current_board, &create_keys, &prefix, Some(&revision_ids))?;
        let applied_keys: BTreeSet<String> = plan.applied.keys().cloned().collect();
        let validation =
            validate_plan_selection(&plan.items, &snapshot, &applied_keys, &selected, &prefix)?;
        // Dependency closure gate.
        if !validation.missing_closure.is_empty() {
            return Err(PlanError::DependencyClosure {
                missing: validation.missing_closure.clone(),
            });
        }
        // Cycle gate over the proposed graph of this revision.
        if !validation.cycles.is_empty() {
            return Err(PlanError::CyclicDependencies {
                keys: validation.cycles.clone(),
            });
        }
        // Stale-base gate: every selected edit must still hash to
        // the revision fixed at simulation.
        if !validation.stale.is_empty() {
            return Err(PlanError::StaleBase {
                keys: validation.stale.clone(),
            });
        }
        // Duplicate-now gate for creations: board titles and
        // sibling titles inside the remaining subset, the same
        // identification the simulation reports as candidates.
        if !validation.duplicate_keys.is_empty() {
            return Err(PlanError::DuplicateCandidate {
                keys: validation.duplicate_keys.clone(),
            });
        }
        // Dependency order over the remaining subset: a creation
        // runs after every creation it references that is also
        // selected. Ordering goes through the shared edge index
        // and eligible passes of `plan_dependency_order`, which
        // reproduce the previous sweep order and tie-breaks in
        // linear edge visits; a leftover cycle here refuses
        // before effects with the same keys in pending order.
        if !validation.unordered.is_empty() {
            return Err(PlanError::CyclicDependencies {
                keys: validation.unordered.clone(),
            });
        }
        remaining = validation.ordered.clone();
    }
    // Effects, per item in dependency order. A failed item keeps
    // its own receipt; already-applied items are never replayed.
    let mut conflicts: Vec<Value> = Vec::new();
    let mut ref_map: BTreeMap<String, String> = plan
        .applied
        .iter()
        .map(|(key, applied)| (key.clone(), applied.task_id.clone()))
        .collect();
    let resolve_ref = |reference: &str, ref_map: &BTreeMap<String, String>| -> String {
        ref_map
            .get(reference)
            .cloned()
            .unwrap_or_else(|| reference.to_string())
    };
    for key in &remaining {
        let item = by_key[key].clone();
        let operation_id = item_operation_id(&batch, &item.key, &item.expected_revision);
        let prior = store
            .load_operation(&operation_id)
            .map_err(|error| PlanError::Store(error.to_string()))?;
        let prior_receipt = prior.as_ref().and_then(|record| record.receipt.clone());
        if let Some(receipt) = prior_receipt
            .as_ref()
            .filter(|receipt| receipt.is_confirmed_with_receipt())
        {
            let real_id = receipt.task_id.clone();
            ref_map.insert(item.key.clone(), real_id.clone());
            plan.applied.insert(
                item.key.clone(),
                StoredPlanApplied {
                    task_id: real_id,
                    operation_id: operation_id.clone(),
                    receipt: receipt.clone(),
                },
            );
            results.insert(item.key.clone(), receipt.clone());
            continue;
        }
        if item.kind == "create" {
            let create = item.create.clone().unwrap_or_default();
            let resolved_deps: Vec<String> = item
                .effective_dependencies
                .iter()
                .map(|reference| resolve_ref(reference, &ref_map))
                .collect();
            let resolved_parent = item
                .parent_ref
                .as_deref()
                .map(|reference| resolve_ref(reference, &ref_map));
            plan_persist_operation(
                &store,
                &plan,
                &item,
                &operation_id,
                &batch,
                &item.key,
                "prepared",
                None,
                now_unix,
            )?;
            let input = create.to_create_input(resolved_deps, resolved_parent);
            // The plan operation identity doubles as the create
            // intent key (HDB-346): if confirmation persisted the
            // task but crashed before its receipt, the replayed
            // batch finds the intent in the task document itself
            // and reuses that task instead of duplicating it.
            let intent = CreateTaskIntent::new(
                operation_id.clone(),
                presented.actor.clone(),
                TASK_CREATE_INTENT_OPERATION,
            );
            match create_task_with_intent(project, input, visible_ids, &[], Some(&intent)) {
                Ok(created) => {
                    let resulting_revision = std::fs::read(&created.file_path)
                        .map(|bytes| sha256_hex(&bytes))
                        .map_err(|error| PlanError::Store(error.to_string()))?;
                    let receipt = ItemReceipt::confirmed(
                        &operation_id,
                        &created.task.id,
                        None,
                        &resulting_revision,
                        false,
                    );
                    plan_persist_operation(
                        &store,
                        &plan,
                        &item,
                        &operation_id,
                        &batch,
                        &created.task.id,
                        "done",
                        Some(&receipt),
                        now_unix,
                    )?;
                    ref_map.insert(item.key.clone(), created.task.id.clone());
                    plan.applied.insert(
                        item.key.clone(),
                        StoredPlanApplied {
                            task_id: created.task.id.clone(),
                            operation_id: operation_id.clone(),
                            receipt: receipt.clone(),
                        },
                    );
                    results.insert(item.key.clone(), receipt);
                }
                Err(error) => {
                    let code = ChangeError::from(error.clone()).code();
                    let receipt = ItemReceipt::not_confirmed(
                        &operation_id,
                        &item.key,
                        EffectState::Failed,
                        &code,
                        error.to_string(),
                        None,
                        false,
                    );
                    plan_preserve_item_draft(&store, &plan, &item, None, "failed", now_unix)?;
                    plan_persist_operation(
                        &store,
                        &plan,
                        &item,
                        &operation_id,
                        &batch,
                        &item.key,
                        "done",
                        Some(&receipt),
                        now_unix,
                    )?;
                    results.insert(item.key.clone(), receipt);
                }
            }
            continue;
        }
        // Edit item.
        let task_id = item.task_id.clone().unwrap_or_default();
        let claim_record = claims.current_claim(&task_id).map_err(PlanError::Store)?;
        if item
            .claim
            .still_valid(claim_record.as_ref(), now_unix)
            .is_err()
        {
            let receipt = ItemReceipt::not_confirmed(
                &operation_id,
                &task_id,
                EffectState::Rejected,
                CODE_CLAIM_CHANGED,
                "claim state changed since simulation",
                Some(item.expected_revision.clone()),
                false,
            );
            let current_revision = task_snapshot(project, &task_id, visible_ids)
                .map_err(PlanError::from)?
                .map(|(_, snapshot)| snapshot.revision);
            plan_preserve_item_draft(
                &store,
                &plan,
                &item,
                current_revision,
                "claim-changed",
                now_unix,
            )?;
            plan_persist_operation(
                &store,
                &plan,
                &item,
                &operation_id,
                &batch,
                &task_id,
                "done",
                Some(&receipt),
                now_unix,
            )?;
            results.insert(item.key.clone(), receipt);
            continue;
        }
        plan_persist_operation(
            &store,
            &plan,
            &item,
            &operation_id,
            &batch,
            &task_id,
            "prepared",
            None,
            now_unix,
        )?;
        let mut edit = item.edit.clone().unwrap_or_default();
        let translate = |values: &[String]| -> Vec<String> {
            let mut out: Vec<String> = Vec::new();
            for raw in plan_split_refs(values) {
                let resolved = resolve_ref(&raw, &ref_map);
                if !out.contains(&resolved) {
                    out.push(resolved);
                }
            }
            out
        };
        if edit.dependencies.is_some() {
            edit.dependencies = Some(translate(edit.dependencies.as_deref().unwrap_or(&[])));
        }
        edit.add_dependencies = translate(&edit.add_dependencies.clone());
        edit.remove_dependencies = translate(&edit.remove_dependencies.clone());
        let mut input = edit.to_edit_input();
        input.expected_revision = Some(item.expected_revision.clone());
        input.frozen_updated_date = Some(plan.frozen_updated_date.clone());
        match mutate::edit_task_with_visible_ids(project, &task_id, input, visible_ids) {
            Ok(mutated) => {
                let resulting_revision = std::fs::read(&mutated.file_path)
                    .map(|bytes| sha256_hex(&bytes))
                    .map_err(|error| PlanError::Store(error.to_string()))?;
                let receipt = ItemReceipt::confirmed(
                    &operation_id,
                    &task_id,
                    Some(item.expected_revision.clone()),
                    &resulting_revision,
                    false,
                );
                plan_persist_operation(
                    &store,
                    &plan,
                    &item,
                    &operation_id,
                    &batch,
                    &task_id,
                    "done",
                    Some(&receipt),
                    now_unix,
                )?;
                ref_map.insert(item.key.clone(), task_id.clone());
                plan.applied.insert(
                    item.key.clone(),
                    StoredPlanApplied {
                        task_id: task_id.clone(),
                        operation_id: operation_id.clone(),
                        receipt: receipt.clone(),
                    },
                );
                results.insert(item.key.clone(), receipt);
            }
            Err(MutationError::TaskChanged { .. }) => {
                let receipt = ItemReceipt::not_confirmed(
                    &operation_id,
                    &task_id,
                    EffectState::Rejected,
                    CODE_TASK_CHANGED,
                    "task changed between simulation and apply",
                    Some(item.expected_revision.clone()),
                    false,
                );
                let snapshot =
                    task_snapshot(project, &task_id, visible_ids).map_err(PlanError::from)?;
                let (current_content, current_revision) = match &snapshot {
                    Some((_, snapshot)) => {
                        (snapshot.content.clone(), Some(snapshot.revision.clone()))
                    }
                    None => (String::new(), None),
                };
                plan_preserve_item_draft(
                    &store,
                    &plan,
                    &item,
                    current_revision.clone(),
                    "conflict",
                    now_unix,
                )?;
                plan_persist_operation(
                    &store,
                    &plan,
                    &item,
                    &operation_id,
                    &batch,
                    &task_id,
                    "done",
                    Some(&receipt),
                    now_unix,
                )?;
                conflicts.push(json!({
                    "code": CODE_TASK_CHANGED,
                    "taskId": task_id,
                    "key": item.key,
                    "original": item.original_content.clone().unwrap_or_default(),
                    "proposed": item.proposed_content.clone().unwrap_or_else(|| item.original_content.clone().unwrap_or_default()),
                    "current": current_content,
                    "expectedRevision": item.expected_revision,
                    "currentRevision": current_revision,
                    "preservedCandidate": true,
                    "canRedo": true,
                }));
                results.insert(item.key.clone(), receipt);
            }
            Err(error) => {
                let code = ChangeError::from(error.clone()).code();
                let state = if matches!(error, MutationError::Io { .. } | MutationError::Parse(_)) {
                    EffectState::Indeterminate
                } else {
                    EffectState::Failed
                };
                let receipt = ItemReceipt::not_confirmed(
                    &operation_id,
                    &task_id,
                    state,
                    &code,
                    error.to_string(),
                    Some(item.expected_revision.clone()),
                    false,
                );
                let snapshot =
                    task_snapshot(project, &task_id, visible_ids).map_err(PlanError::from)?;
                let current_revision = snapshot.map(|(_, snapshot)| snapshot.revision);
                plan_preserve_item_draft(
                    &store,
                    &plan,
                    &item,
                    current_revision,
                    "failed",
                    now_unix,
                )?;
                plan_persist_operation(
                    &store,
                    &plan,
                    &item,
                    &operation_id,
                    &batch,
                    &task_id,
                    if state == EffectState::Indeterminate {
                        "indeterminate"
                    } else {
                        "done"
                    },
                    Some(&receipt),
                    now_unix,
                )?;
                results.insert(item.key.clone(), receipt);
            }
        }
    }
    plan_save(project, &plan)?;
    let mut receipts: Vec<ItemReceipt> = Vec::with_capacity(selected.len());
    let mut output_items: Vec<Value> = Vec::with_capacity(selected.len());
    for key in &selected {
        let item = &by_key[key];
        let receipt = results.get(key).cloned().unwrap_or_else(|| {
            ItemReceipt::not_confirmed(
                &item_operation_id(&batch, key, &item.expected_revision),
                key,
                EffectState::Indeterminate,
                "NOT_APPLIED",
                "item was not applied by this confirmation",
                Some(item.expected_revision.clone()),
                false,
            )
        });
        output_items.push(json!({
            "key": item.key,
            "kind": item.kind,
            "source": item.source,
            "taskId": plan.applied.get(key).map(|applied| applied.task_id.clone()).or_else(|| item.task_id.clone()),
            "operationId": receipt.operation_id,
            "receipt": receipt,
        }));
        receipts.push(receipt);
    }
    let batch_receipt = BatchReceipt::from_items(&batch, receipts);
    let pending: Vec<String> = plan
        .items
        .iter()
        .map(|item| item.key.clone())
        .filter(|key| !plan.applied.contains_key(key))
        .collect();
    Ok(json!({
        "planSchemaVersion": PLAN_SCHEMA_VERSION,
        "capability": CHANGE_CAPABILITY,
        "planId": plan.plan_id,
        "token": plan.token,
        "batchId": batch,
        "binding": plan.binding,
        "receipt": batch_receipt,
        "items": output_items,
        "conflicts": conflicts,
        "appliedNow": remaining,
        "pending": pending,
        "globalAtomicity": false,
    }))
}

/// Consults the receipts and pending changes of one stored plan
/// grouped by source (HDB-92). The token is revalidated against
/// the presented binding; a read writes nothing. An item is
/// `confirmed` when the applied ledger holds its receipt,
/// `pending` when no effect was recorded for it yet, and
/// otherwise reports the stored operation state. The document
/// states `globalAtomicity: false` honestly: sources advance
/// per item, never under a simulated global transaction.
pub fn plan_receipts(
    project: &ProjectContext,
    plan_id: &str,
    presented: &ProposalBinding,
    batch_id: Option<&str>,
) -> Result<Value, PlanError> {
    let plan = plan_load_validated(project, plan_id, presented)?;
    let store = FileProposalStore::for_project(project);
    let batch = batch_id_for(&plan.token, batch_id);
    let mut by_source: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut all_receipts: Vec<Value> = Vec::new();
    let mut pending_all: Vec<String> = Vec::new();
    let mut complete = true;
    for item in &plan.items {
        let operation_id = item_operation_id(&batch, &item.key, &item.expected_revision);
        let applied = plan.applied.get(&item.key);
        let receipt = match applied {
            Some(record) => Some(record.receipt.clone()),
            None => store
                .load_operation(&operation_id)
                .map_err(|error| PlanError::Store(error.to_string()))?
                .and_then(|record| record.receipt.clone()),
        };
        let status = if applied.is_some() {
            "confirmed"
        } else if receipt.is_some() {
            "recorded"
        } else {
            "pending"
        };
        if status != "confirmed" {
            complete = false;
        }
        if status == "pending" {
            pending_all.push(item.key.clone());
        }
        if let Some(receipt) = &receipt {
            all_receipts.push(serde_json::to_value(receipt).unwrap_or(Value::Null));
        }
        by_source.entry(item.source.clone()).or_default().push(json!({
            "key": item.key,
            "kind": item.kind,
            "taskId": applied.map(|record| record.task_id.clone()).or_else(|| item.task_id.clone()),
            "status": status,
            "operationId": operation_id,
            "receipt": receipt,
        }));
    }
    let by_source_json: Vec<Value> = by_source
        .iter()
        .map(|(source, items)| {
            let pending: Vec<String> = items
                .iter()
                .filter(|entry| entry.get("status").and_then(Value::as_str) == Some("pending"))
                .filter_map(|entry| entry.get("key").and_then(Value::as_str).map(str::to_string))
                .collect();
            json!({
                "source": source,
                "pending": pending,
                "items": items,
            })
        })
        .collect();
    Ok(json!({
        "planSchemaVersion": PLAN_SCHEMA_VERSION,
        "capability": CHANGE_CAPABILITY,
        "planId": plan.plan_id,
        "token": plan.token,
        "batchId": batch,
        "binding": plan.binding,
        "complete": complete,
        "globalAtomicity": false,
        "pending": pending_all,
        "receipts": all_receipts,
        "bySource": by_source_json,
    }))
}

/// Publishes a merged preview (from [`pull_changes`] or
/// [`resolve_change`]) per item, with the same receipt and
/// reconciliation contract as [`apply_change`].
///
/// Publication is conditional on the last observed revision: the
/// file must still hash to each item's expected revision when the
/// write starts, and the write itself revalidates under the task
/// lock. A second race between resolution and publication rejects
/// the item (`TASK_CHANGED`), preserves the merged candidate in
/// the sidecar store and leaves the newer remote state untouched.
/// Confirmed items are never replayed on retry; a lost response is
/// reconciled by operation identity before any effect repeats.
#[allow(clippy::too_many_arguments)]
pub fn publish_merged_change(
    project: &ProjectContext,
    token: &str,
    presented: &ProposalBinding,
    batch_id: Option<&str>,
    claims: &dyn ClaimSource,
    now_unix: i64,
    visible_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<Value, ChangeError> {
    let store = FileProposalStore::for_project(project);
    let preview = revalidate_preview(&store, token, presented)?;
    let batch_id = batch_id_for(token, batch_id);
    let effect = |item: &StoredPreviewItem,
                  snapshot: Option<&TaskSnapshot>|
     -> Result<Result<EffectOutcome, MutationError>, ChangeError> {
        match merge_action(item) {
            Some(MERGE_ACTION_DELETE) => {
                let resulting_revision = item
                    .proposed_revision
                    .clone()
                    .unwrap_or_else(|| deletion_revision(&item.task_id, &item.expected_revision));
                if let Some(snapshot) = snapshot {
                    if snapshot.revision != item.expected_revision {
                        return Ok(Err(MutationError::TaskChanged {
                            id: item.task_id.clone(),
                        }));
                    }
                    let current = task_snapshot(project, &item.task_id, visible_ids)?;
                    if let Some((task, fresh)) = current {
                        if fresh.revision != item.expected_revision {
                            return Ok(Err(MutationError::TaskChanged {
                                id: item.task_id.clone(),
                            }));
                        }
                        if let Some(path) = task.file_path {
                            match std::fs::remove_file(&path) {
                                Ok(()) => {}
                                Err(error)
                                    if error.kind() == std::io::ErrorKind::NotFound => {}
                                Err(error) => {
                                    return Ok(Err(MutationError::Io {
                                        path: path.display().to_string(),
                                        message: error.to_string(),
                                    }));
                                }
                            }
                        }
                    }
                }
                Ok(Ok(EffectOutcome::Deleted { resulting_revision }))
            }
            Some(MERGE_ACTION_RESTORE) => {
                let Some(proposed_content) = item.proposed_content.clone() else {
                    return Ok(Err(MutationError::Validation(
                        "restore item carries no proposed content".to_string(),
                    )));
                };
                if let Some(snapshot) = snapshot {
                    if snapshot.revision != item.expected_revision {
                        return Ok(Err(MutationError::TaskChanged {
                            id: item.task_id.clone(),
                        }));
                    }
                    let restored_task = match task::parse_task(&proposed_content, None) {
                        Ok(parsed) => parsed,
                        Err(error) => {
                            return Ok(Err(MutationError::Validation(error.to_string())));
                        }
                    };
                    Ok(publish_task_document(
                        project,
                        &item.task_id,
                        &restored_task,
                        &proposed_content,
                        &item.expected_revision,
                    )
                    .map(EffectOutcome::Written))
                } else {
                    Ok(restore_task_document(
                        project,
                        &item.task_id,
                        &proposed_content,
                    )
                    .map(EffectOutcome::Written))
                }
            }
            _ => {
                let Some(snapshot) = snapshot else {
                    return Ok(Err(MutationError::TaskChanged {
                        id: item.task_id.clone(),
                    }));
                };
                let Some(proposed_content) = item.proposed_content.clone() else {
                    return Ok(Err(MutationError::Validation(
                        "merged preview carries no proposed content".to_string(),
                    )));
                };
                if snapshot.revision != item.expected_revision {
                    return Ok(Err(MutationError::TaskChanged {
                        id: item.task_id.clone(),
                    }));
                }
                let merged_task = match task::parse_task(&proposed_content, None) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        return Ok(Err(MutationError::Validation(error.to_string())));
                    }
                };
                Ok(publish_task_document(
                    project,
                    &item.task_id,
                    &merged_task,
                    &proposed_content,
                    &item.expected_revision,
                )
                .map(EffectOutcome::Written))
            }
        }
    };
    let mut result = confirm_preview_items(
        project,
        &store,
        &preview,
        &batch_id,
        claims,
        now_unix,
        visible_ids,
        &effect,
    )?;
    let decisions = store
        .resolutions_for_preview(&preview.token)
        .map_err(store_error)?;
    if !decisions.is_empty() {
        let receipt_items = result["receipt"]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut confirmed_ids: Vec<Value> = Vec::new();
        for mut decision in decisions {
            if decision.state == "confirmed" {
                confirmed_ids.push(json!(decision.decision_id));
                continue;
            }
            let Some(receipt) = receipt_items
                .iter()
                .find(|entry| entry["taskId"] == json!(decision.task_id))
            else {
                continue;
            };
            if receipt["state"] == json!("confirmed") {
                decision.state = "confirmed".to_string();
                decision.confirmed_at_unix = Some(now_unix);
                decision.resulting_revision = receipt["resultingRevision"]
                    .as_str()
                    .map(str::to_string);
                store.update_resolution(&decision).map_err(store_error)?;
                confirmed_ids.push(json!(decision.decision_id));
            }
        }
        if !confirmed_ids.is_empty() {
            result["confirmedDecisions"] = json!(confirmed_ids);
        }
    }
    Ok(result)
}
