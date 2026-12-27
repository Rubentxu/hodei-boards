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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::capabilities::{DescribeStatus, DiscoveryRequest, Permission, Surface};
use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::locks::{format_utc_seconds, sha256_hex};
use hodei_boards_backlog::mutate::{
    self, publish_task_document, render_task_document, EditTaskInput, MutationError,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::{
    FileProposalStore, StoredDraft, StoredOperation, StoredPreview, StoredPreviewItem,
    PROPOSALS_SCHEMA_VERSION,
};
use hodei_boards_backlog::structured::TaskComment;
use hodei_boards_backlog::task::{self, ChecklistItem, Task};
use hodei_boards_core::{
    classify_sensitive, cyclic_dependencies, diff_fields, item_operation_id, merge_tasks,
    merge_tasks_with_resolutions, mint_preview_token, plan_sync_item, reconcile_pending,
    validate_preview_token, BatchReceipt, ClaimRecord, ClaimSnapshot, ConflictView, DiffStatus,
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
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
    /// Due date value.
    pub due_date: Option<String>,
    /// Clears the due date.
    pub clear_due_date: bool,
    /// Milestone value.
    pub milestone: Option<String>,
    /// Clears the milestone.
    pub clear_milestone: bool,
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

impl ChangeEdit {
    /// Converts the wire edit into the shared edit input.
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
            due_date: if self.clear_due_date {
                Some(None)
            } else {
                self.due_date.clone().map(Some)
            },
            milestone: if self.clear_milestone {
                Some(None)
            } else {
                self.milestone.clone().map(Some)
            },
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
        let receipt = operation.as_ref().and_then(|record| record.receipt.clone());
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

fn preview_json(preview: &StoredPreview) -> Value {
    json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "token": preview.token,
        "binding": preview.binding,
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
        }));
    }
    Ok(json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "token": preview.token,
        "binding": preview.binding,
        "createdAtUnix": preview.created_at_unix,
        "items": items,
    }))
}

fn edit_from_stored(value: &Value) -> Result<ChangeEdit, ChangeError> {
    serde_json::from_value(value.clone()).map_err(|error| ChangeError::Invalid(error.to_string()))
}

/// Applies a previewed batch per item, producing a receipt per element.
/// Confirmed items are kept by operation identity and never replayed; a
/// lost response is reconciled against the observed revision before any
/// effect is repeated. A changed task becomes a recoverable conflict
/// that preserves the proposed candidate.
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
    let batch_id = batch_id_for(token, batch_id);
    let mut receipts: Vec<ItemReceipt> = Vec::with_capacity(preview.items.len());
    let mut conflicts: Vec<ConflictView> = Vec::new();
    for item in &preview.items {
        let op_id = item_operation_id(&batch_id, &item.task_id, &item.expected_revision);
        let prior_operation = store.load_operation(&op_id).map_err(store_error)?;
        let prior_receipt = prior_operation.as_ref().and_then(|op| op.receipt.clone());
        let was_prepared = prior_operation
            .as_ref()
            .is_some_and(|op| op.state == "prepared" || op.state == "indeterminate");
        let snapshot = task_snapshot(project, &item.task_id, visible_ids)?;
        let Some((_, snapshot)) = snapshot else {
            // Task vanished between preview and apply: failed effect.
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
                save_candidate(&store, &preview, item, None, "failed", now_unix)?;
            }
            persist_operation(
                &store,
                &preview,
                &item.task_id,
                &op_id,
                &batch_id,
                item,
                "done",
                Some(&receipt),
                now_unix,
                &batch_id,
            )?;
            receipts.push(receipt);
            continue;
        };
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "claim-changed",
                    now_unix,
                )?;
            }
            persist_operation(
                &store,
                &preview,
                &item.task_id,
                &op_id,
                &batch_id,
                item,
                "done",
                Some(&receipt),
                now_unix,
                &batch_id,
            )?;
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
            persist_operation(
                &store,
                &preview,
                &item.task_id,
                &op_id,
                &batch_id,
                item,
                "done",
                Some(&receipt),
                now_unix,
                &batch_id,
            )?;
            receipts.push(receipt);
            continue;
        }
        let proposed_revision = item
            .proposed_revision
            .clone()
            .unwrap_or_else(|| item.expected_revision.clone());
        match reconcile_pending(
            &op_id,
            &item.task_id,
            &item.expected_revision,
            &proposed_revision,
            &snapshot.revision,
            prior_receipt.as_ref(),
            was_prepared,
        ) {
            Reconciliation::AlreadyConfirmed(receipt) => {
                receipts.push(receipt);
                continue;
            }
            Reconciliation::ObserveConfirmed(receipt) => {
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
                receipts.push(receipt);
                continue;
            }
            Reconciliation::Conflict(receipt) => {
                let conflict = build_conflict(&store, &preview, item, &snapshot, now_unix)?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
                conflicts.push(conflict);
                receipts.push(receipt);
                continue;
            }
            Reconciliation::Indeterminate(receipt) => {
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "indeterminate",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
                receipts.push(receipt);
                continue;
            }
            Reconciliation::ApplyNow => {}
        }
        // Persist the prepared operation (with its proposed candidate)
        // before any effect so a lost response is reconcilable.
        persist_operation(
            &store,
            &preview,
            &item.task_id,
            &op_id,
            &batch_id,
            item,
            "prepared",
            None,
            now_unix,
            &batch_id,
        )?;
        let edit = edit_from_stored(&item.edit)?;
        let mut input = edit.to_edit_input();
        input.expected_revision = Some(item.expected_revision.clone());
        input.frozen_updated_date = Some(preview.frozen_updated_date.clone());
        match mutate::edit_task_with_visible_ids(project, &item.task_id, input, visible_ids) {
            Ok(mutated) => {
                let resulting_revision = std::fs::read(&mutated.file_path)
                    .map(|bytes| sha256_hex(&bytes))
                    .map_err(|error| ChangeError::Store(error.to_string()))?;
                if resulting_revision == proposed_revision {
                    let receipt = ItemReceipt::confirmed(
                        &op_id,
                        &item.task_id,
                        Some(item.expected_revision.clone()),
                        &resulting_revision,
                        false,
                    );
                    persist_operation(
                        &store,
                        &preview,
                        &item.task_id,
                        &op_id,
                        &batch_id,
                        item,
                        "done",
                        Some(&receipt),
                        now_unix,
                        &batch_id,
                    )?;
                    receipts.push(receipt);
                } else {
                    let receipt = ItemReceipt::not_confirmed(
                        &op_id,
                        &item.task_id,
                        EffectState::Indeterminate,
                        "PROPOSED_MISMATCH",
                        "observed content does not match the previewed proposal",
                        Some(item.expected_revision.clone()),
                        false,
                    );
                    save_candidate(
                        &store,
                        &preview,
                        item,
                        Some(resulting_revision),
                        "failed",
                        now_unix,
                    )?;
                    persist_operation(
                        &store,
                        &preview,
                        &item.task_id,
                        &op_id,
                        &batch_id,
                        item,
                        "indeterminate",
                        Some(&receipt),
                        now_unix,
                        &batch_id,
                    )?;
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
                let conflict = build_conflict(&store, &preview, item, &current, now_unix)?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "indeterminate",
                    now_unix,
                )?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "indeterminate",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
                receipts.push(receipt);
            }
        }
    }
    let batch_receipt = BatchReceipt::from_items(&batch_id, receipts);
    Ok(json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "receipt": batch_receipt,
        "conflicts": conflicts,
    }))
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

fn task_from_merge(remote: &Task, merged: &MergeTask, updated_date: String) -> Task {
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
) -> Result<StoredPreviewItem, ChangeError> {
    let merged_task = task_from_merge(current_task, merged, frozen_updated_date.to_string());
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
    mut items: Vec<ItemMerge>,
    claims: &dyn ClaimSource,
    now_unix: i64,
    frozen_updated_date: String,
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
    for item in &mut items {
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
        if item.outcome == "converged" {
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
        items,
        claims,
        now_unix,
        frozen_updated_date,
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
            staged_sequence: None,
        });
    };
    let Some((current_task, snap)) = snapshot else {
        if task_file_present_but_unloadable(project, &item.task_id, &task_prefix(project)) {
            save_candidate(store, preview, item, None, "conflict", now_unix)?;
            return Ok(ItemMerge {
                source,
                outcome: "conflicted".to_string(),
                diffs: Vec::new(),
                conflicts: vec![unparsed_conflict()],
                merged: None,
                current: None,
                preserved: true,
                staged_sequence: None,
            });
        }
        let diffs = diff_fields(Some(&base_merge), &local_merge, None);
        let conflicts = vec![FieldConflict {
            field: "task".to_string(),
            kind: MergeConflictKind::DeleteVsEdit,
            base: base_merge.title.clone(),
            local: local_merge.title.clone(),
            remote: "<deleted>".to_string(),
        }];
        save_candidate(store, preview, item, None, "conflict", now_unix)?;
        return Ok(ItemMerge {
            source,
            outcome: "delete-vs-edit".to_string(),
            diffs,
            conflicts,
            merged: None,
            current: None,
            preserved: true,
            staged_sequence: None,
        });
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
                staged_sequence: None,
            })
        }
    }
}

/// Resolves conflicted fields of a previewed proposal and mints a
/// new merged preview bound to the last observed remote revision.
///
/// `resolutions` names, per field, the side to keep (`local` keeps
/// the candidate value, `remote` the observed one). Resolution is
/// conditional: when the current file revision no longer equals
/// `expected_remote_revision` (a second race), nothing is previewed
/// or written and the candidate is preserved with a `stale-remote`
/// outcome. Unresolved divergent fields likewise stay conflicted.
/// Publishing the returned preview revalidates its revision again
/// (see [`publish_merged_change`]).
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
    let (merged_preview, item_jsons) = finish_merge_batch(
        project,
        &store,
        &preview,
        presented,
        items,
        claims,
        now_unix,
        frozen_updated_date,
    )?;
    let mut out = json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "token": preview.token,
        "previewToken": merged_preview.as_ref().map(|merged| merged.token.clone()),
        "replacesToken": preview.token,
        "outcome": if merged_preview.is_some() { "converged" } else { "conflicted" },
        "items": item_jsons,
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
    let mut receipts: Vec<ItemReceipt> = Vec::with_capacity(preview.items.len());
    let mut conflicts: Vec<ConflictView> = Vec::new();
    for item in &preview.items {
        let op_id = item_operation_id(&batch_id, &item.task_id, &item.expected_revision);
        let prior_operation = store.load_operation(&op_id).map_err(store_error)?;
        let prior_receipt = prior_operation.as_ref().and_then(|op| op.receipt.clone());
        let was_prepared = prior_operation
            .as_ref()
            .is_some_and(|op| op.state == "prepared" || op.state == "indeterminate");
        let snapshot = task_snapshot(project, &item.task_id, visible_ids)?;
        let Some((_, snapshot)) = snapshot else {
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
                save_candidate(&store, &preview, item, None, "failed", now_unix)?;
            }
            persist_operation(
                &store,
                &preview,
                &item.task_id,
                &op_id,
                &batch_id,
                item,
                "done",
                Some(&receipt),
                now_unix,
                &batch_id,
            )?;
            receipts.push(receipt);
            continue;
        };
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "claim-changed",
                    now_unix,
                )?;
            }
            persist_operation(
                &store,
                &preview,
                &item.task_id,
                &op_id,
                &batch_id,
                item,
                "done",
                Some(&receipt),
                now_unix,
                &batch_id,
            )?;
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
            persist_operation(
                &store,
                &preview,
                &item.task_id,
                &op_id,
                &batch_id,
                item,
                "done",
                Some(&receipt),
                now_unix,
                &batch_id,
            )?;
            receipts.push(receipt);
            continue;
        }
        let Some(proposed_content) = item.proposed_content.clone() else {
            let receipt = ItemReceipt::not_confirmed(
                &op_id,
                &item.task_id,
                EffectState::Failed,
                "VALIDATION",
                "merged preview carries no proposed content",
                Some(item.expected_revision.clone()),
                false,
            );
            save_candidate(
                &store,
                &preview,
                item,
                Some(snapshot.revision.clone()),
                "failed",
                now_unix,
            )?;
            persist_operation(
                &store,
                &preview,
                &item.task_id,
                &op_id,
                &batch_id,
                item,
                "done",
                Some(&receipt),
                now_unix,
                &batch_id,
            )?;
            receipts.push(receipt);
            continue;
        };
        let proposed_revision = item
            .proposed_revision
            .clone()
            .unwrap_or_else(|| item.expected_revision.clone());
        match reconcile_pending(
            &op_id,
            &item.task_id,
            &item.expected_revision,
            &proposed_revision,
            &snapshot.revision,
            prior_receipt.as_ref(),
            was_prepared,
        ) {
            Reconciliation::AlreadyConfirmed(receipt) => {
                receipts.push(receipt);
                continue;
            }
            Reconciliation::ObserveConfirmed(receipt) => {
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
                receipts.push(receipt);
                continue;
            }
            Reconciliation::Conflict(receipt) => {
                let conflict = build_conflict(&store, &preview, item, &snapshot, now_unix)?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
                conflicts.push(conflict);
                receipts.push(receipt);
                continue;
            }
            Reconciliation::Indeterminate(receipt) => {
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "indeterminate",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
                receipts.push(receipt);
                continue;
            }
            Reconciliation::ApplyNow => {}
        }
        persist_operation(
            &store,
            &preview,
            &item.task_id,
            &op_id,
            &batch_id,
            item,
            "prepared",
            None,
            now_unix,
            &batch_id,
        )?;
        if snapshot.revision != item.expected_revision {
            let receipt = ItemReceipt::not_confirmed(
                &op_id,
                &item.task_id,
                EffectState::Rejected,
                CODE_TASK_CHANGED,
                "task changed between resolve and publish",
                Some(item.expected_revision.clone()),
                false,
            );
            let conflict = build_conflict(&store, &preview, item, &snapshot, now_unix)?;
            persist_operation(
                &store,
                &preview,
                &item.task_id,
                &op_id,
                &batch_id,
                item,
                "done",
                Some(&receipt),
                now_unix,
                &batch_id,
            )?;
            conflicts.push(conflict);
            receipts.push(receipt);
            continue;
        }
        let merged_task = match task::parse_task(&proposed_content, None) {
            Ok(parsed) => parsed,
            Err(error) => {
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
                receipts.push(receipt);
                continue;
            }
        };
        match publish_task_document(
            project,
            &item.task_id,
            &merged_task,
            &proposed_content,
            &item.expected_revision,
        ) {
            Ok(path) => {
                let resulting_revision = std::fs::read(&path)
                    .map(|bytes| sha256_hex(&bytes))
                    .map_err(|error| ChangeError::Store(error.to_string()))?;
                if resulting_revision == proposed_revision {
                    let receipt = ItemReceipt::confirmed(
                        &op_id,
                        &item.task_id,
                        Some(item.expected_revision.clone()),
                        &resulting_revision,
                        false,
                    );
                    persist_operation(
                        &store,
                        &preview,
                        &item.task_id,
                        &op_id,
                        &batch_id,
                        item,
                        "done",
                        Some(&receipt),
                        now_unix,
                        &batch_id,
                    )?;
                    receipts.push(receipt);
                } else {
                    let receipt = ItemReceipt::not_confirmed(
                        &op_id,
                        &item.task_id,
                        EffectState::Indeterminate,
                        "PROPOSED_MISMATCH",
                        "observed content does not match the merged proposal",
                        Some(item.expected_revision.clone()),
                        false,
                    );
                    save_candidate(
                        &store,
                        &preview,
                        item,
                        Some(resulting_revision),
                        "failed",
                        now_unix,
                    )?;
                    persist_operation(
                        &store,
                        &preview,
                        &item.task_id,
                        &op_id,
                        &batch_id,
                        item,
                        "indeterminate",
                        Some(&receipt),
                        now_unix,
                        &batch_id,
                    )?;
                    receipts.push(receipt);
                }
            }
            Err(MutationError::TaskChanged { .. }) => {
                let fresh = task_snapshot(project, &item.task_id, visible_ids)?;
                let current = fresh.map(|(_, snap)| snap).unwrap_or(TaskSnapshot {
                    content: String::new(),
                    revision: String::new(),
                });
                let receipt = ItemReceipt::not_confirmed(
                    &op_id,
                    &item.task_id,
                    EffectState::Rejected,
                    CODE_TASK_CHANGED,
                    "task changed between resolve and publish",
                    Some(item.expected_revision.clone()),
                    false,
                );
                let conflict = build_conflict(&store, &preview, item, &current, now_unix)?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "failed",
                    now_unix,
                )?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "done",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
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
                    &store,
                    &preview,
                    item,
                    Some(snapshot.revision.clone()),
                    "indeterminate",
                    now_unix,
                )?;
                persist_operation(
                    &store,
                    &preview,
                    &item.task_id,
                    &op_id,
                    &batch_id,
                    item,
                    "indeterminate",
                    Some(&receipt),
                    now_unix,
                    &batch_id,
                )?;
                receipts.push(receipt);
            }
        }
    }
    let batch_receipt = BatchReceipt::from_items(&batch_id, receipts);
    Ok(json!({
        "capability": CHANGE_CAPABILITY,
        "baselineBatchContract": BASELINE_BATCH_CONTRACT,
        "receipt": batch_receipt,
        "conflicts": conflicts,
    }))
}
