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

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::locks::{format_utc_seconds, sha256_hex};
use hodei_boards_backlog::mutate::{self, EditTaskInput, MutationError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::{
    FileProposalStore, StoredDraft, StoredOperation, StoredPreview, StoredPreviewItem,
    PROPOSALS_SCHEMA_VERSION,
};
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    item_operation_id, mint_preview_token, reconcile_pending, validate_preview_token, BatchReceipt,
    ClaimRecord, ClaimSnapshot, ConflictView, EffectState, ItemReceipt, PreviewTargetBinding,
    ProposalBinding, ProposalError, Reconciliation, BASELINE_BATCH_CONTRACT, CHANGE_CAPABILITY,
    CODE_CLAIM_CHANGED, CODE_TASK_CHANGED,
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
    backlog_path: PathBuf,
}

impl FileClaimSource {
    /// Builds a claim source for one project.
    #[must_use]
    pub fn for_project(project: &ProjectContext) -> Self {
        Self {
            backlog_path: project.backlog_path.clone(),
        }
    }
}

impl ClaimSource for FileClaimSource {
    fn current_claim(&self, task_id: &str) -> Result<Option<ClaimRecord>, String> {
        FileClaimStore::new(&self.backlog_path)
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
    let batch_id = match batch_id.filter(|value| !value.trim().is_empty()) {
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
    };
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
