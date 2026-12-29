//! Unified lifecycle impact preview and irreversible-delete confirmation.
//!
//! Composes the existing task, draft, document, decision and milestone
//! lifecycle services to expose the real scope, affected links, ID
//! reservation policy, active claim reservation and restore-vs-delete
//! distinction before any destructive or state-changing action runs.

use std::fmt;
use std::str::FromStr;

use crate::claims::FileClaimStore;
use crate::decisions::{decision_ids_equal, DecisionChange, DecisionStore};
use crate::documents::{document_ids_equal, DocumentChange, DocumentKind, DocumentStore};
use crate::milestones::{
    list_active_milestones, list_archived_milestones, remove_milestone, RemoveOutcome, TaskHandling,
};
use crate::mutate::occupied_task_records;
use crate::project::ProjectContext;
use crate::task::{compare_task_ids, task_ids_equal};

use super::draft::{healthy_drafts, view_draft};
use super::reference_patch::{direct_subtasks, without_vacated_links};
use super::{config_task_prefix, delete_task, find_task, LifecycleError, VacatedOutcome};

/// Record kind supported by the unified lifecycle surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleKind {
    /// Active or archived task.
    Task,
    /// Draft record under `backlog/drafts`.
    Draft,
    /// Managed document under `backlog/docs` or `backlog/archive/docs`.
    Doc,
    /// Decision record under `backlog/decisions` or `backlog/archive/decisions`.
    Decision,
    /// Milestone record under `backlog/milestones` or `backlog/archive/milestones`.
    Milestone,
}

impl LifecycleKind {
    /// Stable lowercase wire/CLI identifier for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Draft => "draft",
            Self::Doc => "doc",
            Self::Decision => "decision",
            Self::Milestone => "milestone",
        }
    }
}

impl fmt::Display for LifecycleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LifecycleKind {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "task" | "tasks" => Ok(Self::Task),
            "draft" | "drafts" => Ok(Self::Draft),
            "doc" | "docs" | "document" | "documents" => Ok(Self::Doc),
            "decision" | "decisions" => Ok(Self::Decision),
            "milestone" | "milestones" => Ok(Self::Milestone),
            other => Err(format!(
                "Unknown lifecycle kind '{other}'. Expected one of: task, draft, doc, decision, milestone."
            )),
        }
    }
}

/// Lifecycle transition inspected or confirmed by callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleAction {
    /// Promote a draft to a task with a fresh task ID.
    Promote,
    /// Demote a task to a draft with a fresh draft ID, releasing its task ID.
    Demote,
    /// Move an active record into its archive folder without deleting it.
    Archive,
    /// Move an archived record back to its active folder without rewriting bytes.
    Restore,
    /// Permanently delete an archived record (or remove a milestone).
    Delete,
}

impl LifecycleAction {
    /// Stable lowercase wire/CLI identifier for this action.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Promote => "promote",
            Self::Demote => "demote",
            Self::Archive => "archive",
            Self::Restore => "restore",
            Self::Delete => "delete",
        }
    }
}

impl fmt::Display for LifecycleAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LifecycleAction {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "promote" => Ok(Self::Promote),
            "demote" => Ok(Self::Demote),
            "archive" => Ok(Self::Archive),
            "restore" => Ok(Self::Restore),
            "delete" | "remove" => Ok(Self::Delete),
            other => Err(format!(
                "Unknown lifecycle action '{other}'. Expected one of: promote, demote, archive, restore, delete."
            )),
        }
    }
}

/// What happens to the record identifier during the transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdPolicy {
    /// ID stays reserved so no new record can reuse it.
    Reserved,
    /// ID is vacated and may be reused by a later creation.
    Released,
    /// A new ID is allocated in the target namespace; the old ID is released.
    Reassigned,
    /// ID remains unchanged in its active folder.
    Unchanged,
}

impl IdPolicy {
    /// Stable lowercase wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Released => "released",
            Self::Reassigned => "reassigned",
            Self::Unchanged => "unchanged",
        }
    }
}

/// What happens to links referencing the target record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkPolicy {
    /// Existing links remain untouched.
    Preserved,
    /// Dependencies and exact references to the vacated task ID are removed.
    Cleaned,
    /// Linking records are reported but not rewritten automatically.
    ReportedOnly,
    /// Deletion is blocked while direct subtasks exist.
    BlockedBySubtasks,
    /// Milestone removal requires explicit task handling (`clear`, `keep`, or `reassign`).
    TaskHandlingRequired,
}

impl LinkPolicy {
    /// Stable lowercase wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preserved => "preserved",
            Self::Cleaned => "cleaned",
            Self::ReportedOnly => "reported_only",
            Self::BlockedBySubtasks => "blocked_by_subtasks",
            Self::TaskHandlingRequired => "task_handling_required",
        }
    }
}

/// Active or last-known claim reservation attached to a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservationInfo {
    /// Claim scope key (canonical task ID).
    pub scope: String,
    /// Claim status (e.g. `active`, `released`, `expired`).
    pub status: String,
    /// Holder subject when recorded.
    pub holder: Option<String>,
    /// Claim generation counter.
    pub generation: u64,
    /// Lease expiration Unix epoch timestamp in seconds, if any.
    pub lease_expires_at: Option<i64>,
}

/// Explicit confirmation required before an irreversible delete runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteConfirmation {
    /// Target identifier explicitly typed or supplied by the caller.
    pub target_id: String,
    /// Explicit acknowledgement of the irreversible effect shown in `LifecycleImpact`.
    pub confirm_effect: bool,
}

impl DeleteConfirmation {
    /// Validates that the caller confirmed both the exact target ID and the irreversible effect.
    pub fn validate(
        &self,
        impact: &LifecycleImpact,
        project: &ProjectContext,
    ) -> Result<(), LifecycleError> {
        if !self.confirm_effect {
            return Err(LifecycleError::ConfirmationRequired {
                kind: impact.kind.to_string(),
                id: impact.id.clone(),
                reason: "Irreversible delete requires explicit confirmation of its effect (confirm_effect=true).".to_string(),
                policy_summary: impact.policy_summary.clone(),
            });
        }
        let target = self.target_id.trim();
        let matches_target = match impact.kind {
            LifecycleKind::Task | LifecycleKind::Draft => {
                let prefix = match impact.kind {
                    LifecycleKind::Task => config_task_prefix(project),
                    _ => "draft".to_string(),
                };
                !target.is_empty() && task_ids_equal(target, &impact.id, &prefix)
            }
            LifecycleKind::Doc => !target.is_empty() && document_ids_equal(target, &impact.id),
            LifecycleKind::Decision => !target.is_empty() && decision_ids_equal(target, &impact.id),
            LifecycleKind::Milestone => {
                !target.is_empty()
                    && (target.eq_ignore_ascii_case(&impact.id)
                        || target.eq_ignore_ascii_case(&impact.title))
            }
        };
        if !matches_target {
            return Err(LifecycleError::ConfirmationRequired {
                kind: impact.kind.to_string(),
                id: impact.id.clone(),
                reason: format!(
                    "Target confirmation '{}' does not match '{}' ({}). Irreversible delete is blocked.",
                    self.target_id, impact.id, impact.kind
                ),
                policy_summary: impact.policy_summary.clone(),
            });
        }
        if let Some(first_block) = impact.blocking_reasons.first() {
            return Err(LifecycleError::ConfirmationRequired {
                kind: impact.kind.to_string(),
                id: impact.id.clone(),
                reason: first_block.clone(),
                policy_summary: impact.policy_summary.clone(),
            });
        }
        Ok(())
    }
}

/// Complete pre-flight report describing scope, ID/link policy and blockers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleImpact {
    /// Record kind.
    pub kind: LifecycleKind,
    /// Canonical record identifier.
    pub id: String,
    /// Record title or milestone name.
    pub title: String,
    /// Inspected action.
    pub action: LifecycleAction,
    /// Whether the record is currently archived.
    pub archived: bool,
    /// Whether the transition can be undone without data loss.
    pub reversible: bool,
    /// Human-readable scope summary (what folder/store changes).
    pub scope: String,
    /// Current path of the record, when known.
    pub source_path: Option<String>,
    /// Target path of the record (or `None` when permanently deleted).
    pub destination_path: Option<String>,
    /// Policy applied to the record ID.
    pub id_policy: IdPolicy,
    /// Policy applied to incoming/outgoing links.
    pub link_policy: LinkPolicy,
    /// IDs of records linking to or assigned to the target.
    pub affected_links: Vec<String>,
    /// Direct subtasks (for task records only).
    pub subtasks: Vec<String>,
    /// Active claim reservation (for task records only).
    pub reservation: Option<ReservationInfo>,
    /// Concrete reasons why the action cannot currently proceed.
    pub blocking_reasons: Vec<String>,
    /// Plain explanation contrasting restore (reversible) vs delete (irreversible).
    pub restore_vs_delete_note: String,
    /// Summary of the real policy that applies before acting.
    pub policy_summary: String,
}

/// Inspects the real lifecycle impact and policy for any supported record kind.
pub fn inspect_lifecycle(
    project: &ProjectContext,
    kind: LifecycleKind,
    requested_id: &str,
    action: LifecycleAction,
) -> Result<LifecycleImpact, LifecycleError> {
    match kind {
        LifecycleKind::Task => inspect_task(project, requested_id, action),
        LifecycleKind::Draft => inspect_draft(project, requested_id, action),
        LifecycleKind::Doc => inspect_doc(project, requested_id, action),
        LifecycleKind::Decision => inspect_decision(project, requested_id, action),
        LifecycleKind::Milestone => inspect_milestone(project, requested_id, action),
    }
}

/// Permanently deletes an archived task only after validating destination and effect confirmation.
pub fn delete_task_confirmed(
    project: &ProjectContext,
    requested: &str,
    confirmation: &DeleteConfirmation,
) -> Result<VacatedOutcome, LifecycleError> {
    let impact = inspect_task(project, requested, LifecycleAction::Delete)?;
    confirmation.validate(&impact, project)?;
    delete_task(project, &impact.id)
}

/// Permanently deletes an archived document only after validating destination and effect confirmation.
pub fn delete_document_confirmed(
    project: &ProjectContext,
    requested: &str,
    confirmation: &DeleteConfirmation,
) -> Result<Option<DocumentChange>, LifecycleError> {
    let impact = inspect_doc(project, requested, LifecycleAction::Delete)?;
    confirmation.validate(&impact, project)?;
    DocumentStore::from_project(project)
        .delete_document(&impact.id)
        .map_err(|error| LifecycleError::Validation(error.to_string()))
}

/// Permanently deletes an archived decision only after validating destination and effect confirmation.
pub fn delete_decision_confirmed(
    project: &ProjectContext,
    requested: &str,
    confirmation: &DeleteConfirmation,
) -> Result<Option<DecisionChange>, LifecycleError> {
    let impact = inspect_decision(project, requested, LifecycleAction::Delete)?;
    confirmation.validate(&impact, project)?;
    DecisionStore::from_project(project)
        .delete_decision(&impact.id)
        .map_err(|error| LifecycleError::Validation(error.to_string()))
}

/// Removes a milestone only after validating destination and effect confirmation.
pub fn remove_milestone_confirmed(
    project: &ProjectContext,
    requested: &str,
    handling: TaskHandling,
    reassign_to: Option<&str>,
    confirmation: &DeleteConfirmation,
) -> Result<RemoveOutcome, LifecycleError> {
    let impact = inspect_milestone(project, requested, LifecycleAction::Delete)?;
    let mut non_handling_impact = impact.clone();
    non_handling_impact.blocking_reasons.clear();
    confirmation.validate(&non_handling_impact, project)?;
    remove_milestone(project, &impact.id, handling, reassign_to)
        .map_err(|error| LifecycleError::Validation(error.to_string()))
}

fn inspect_task(
    project: &ProjectContext,
    requested_id: &str,
    action: LifecycleAction,
) -> Result<LifecycleImpact, LifecycleError> {
    let task = find_task(project, requested_id)?;
    let prefix = config_task_prefix(project);
    let tasks = occupied_task_records(project)?;
    let drafts = healthy_drafts(project)?;
    let subtasks = direct_subtasks(&task, &tasks, &drafts, &prefix);
    let mut affected_links: Vec<String> = Vec::new();
    for other in &tasks {
        if !task_ids_equal(&other.id, &task.id, &prefix)
            && without_vacated_links(other, &task.id, &prefix).is_some()
        {
            affected_links.push(other.id.clone());
        }
    }
    for (_, canonical_id, draft) in &drafts {
        if without_vacated_links(draft, &task.id, &prefix).is_some() {
            affected_links.push(canonical_id.clone());
        }
    }
    affected_links.sort_by(|left, right| compare_task_ids(left, right));
    affected_links.dedup();

    let reservation = FileClaimStore::for_project(project)
        .current(&task.id)
        .ok()
        .flatten()
        .filter(|claim| claim.status == "active")
        .map(|claim| ReservationInfo {
            scope: claim.scope,
            status: claim.status,
            holder: claim.holder_subject,
            generation: claim.generation,
            lease_expires_at: Some(claim.lease_expires_at_unix),
        });

    let source_path = task.file_path.as_ref().map(|p| p.display().to_string());
    let file_name = task
        .file_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();

    let mut blocking_reasons = Vec::new();
    let (reversible, scope, destination_path, id_policy, link_policy, policy_summary) = match action
    {
        LifecycleAction::Archive => {
            if task.archived {
                blocking_reasons.push(format!(
                    "Task {} is already archived and read-only.",
                    task.id
                ));
            }
            let dest = project.archived_tasks_dir().join(&file_name);
            (
                true,
                "Move task file from backlog/tasks to backlog/archive/tasks (reversible)".to_string(),
                Some(dest.display().to_string()),
                IdPolicy::Reserved,
                LinkPolicy::Preserved,
                format!(
                    "Archive keeps {} reserved, preserves all bytes and keeps {} linked record(s) untouched.",
                    task.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Restore => {
            if !task.archived {
                blocking_reasons.push(format!(
                    "Task {} is not archived. It is already on the board.",
                    task.id
                ));
            }
            let dest = project.tasks_dir().join(&file_name);
            if dest.exists() {
                blocking_reasons.push(format!(
                    "Task {} cannot be restored: backlog/tasks/{file_name} already exists.",
                    task.id
                ));
            }
            (
                true,
                "Move task file from backlog/archive/tasks back to backlog/tasks (reversible)"
                    .to_string(),
                Some(dest.display().to_string()),
                IdPolicy::Unchanged,
                LinkPolicy::Preserved,
                format!(
                    "Restore returns {} to the board unchanged with all {} link(s) preserved.",
                    task.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Demote => {
            if task.archived {
                blocking_reasons.push(format!(
                    "Task {} is archived and read-only. Restore it first before demoting.",
                    task.id
                ));
            }
            let claim_note = reservation
                .as_ref()
                .map(|r| {
                    format!(
                        " Active claim held by {} (generation {}) exists.",
                        r.holder.as_deref().unwrap_or("unknown"),
                        r.generation
                    )
                })
                .unwrap_or_default();
            (
                true,
                "Move active task to backlog/drafts under a fresh draft ID and release its task ID"
                    .to_string(),
                Some(project.drafts_dir().display().to_string()),
                IdPolicy::Reassigned,
                LinkPolicy::Cleaned,
                format!(
                    "Demote releases {} for reuse, assigns a new DRAFT-* ID and removes {} incoming link(s).{claim_note}",
                    task.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Delete => {
            if !task.archived {
                blocking_reasons.push(format!(
                    "Task {} is not archived. A task must be archived before it can be deleted.",
                    task.id
                ));
            }
            if !subtasks.is_empty() {
                blocking_reasons.push(format!(
                    "Task {} cannot be deleted while its subtasks exist: {}.",
                    task.id,
                    subtasks.join(", ")
                ));
            }
            if let Some(claim) = &reservation {
                blocking_reasons.push(format!(
                    "Task {} has an active reservation held by {} (generation {}). Release the claim before deleting.",
                    task.id,
                    claim.holder.as_deref().unwrap_or("unknown"),
                    claim.generation
                ));
            }
            let link_policy = if !subtasks.is_empty() {
                LinkPolicy::BlockedBySubtasks
            } else {
                LinkPolicy::Cleaned
            };
            let claim_note = reservation
                .as_ref()
                .map(|r| {
                    format!(
                        " Active reservation held by {} (generation {}) blocks deletion until released.",
                        r.holder.as_deref().unwrap_or("unknown"),
                        r.generation
                    )
                })
                .unwrap_or_default();
            (
                false,
                "Permanently delete archived task file from backlog/archive/tasks (irreversible)"
                    .to_string(),
                None,
                IdPolicy::Released,
                link_policy,
                format!(
                    "Delete is irreversible, releases {} for reuse and removes {} incoming link(s).{claim_note}",
                    task.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Promote => {
            blocking_reasons.push(format!(
                "Task {} is already a task; only drafts can be promoted.",
                task.id
            ));
            (
                false,
                "Not applicable to tasks".to_string(),
                None,
                IdPolicy::Unchanged,
                LinkPolicy::Preserved,
                "Promote only applies to drafts.".to_string(),
            )
        }
    };

    Ok(LifecycleImpact {
        kind: LifecycleKind::Task,
        id: task.id,
        title: task.title,
        action,
        archived: task.archived,
        reversible,
        scope,
        source_path,
        destination_path,
        id_policy,
        link_policy,
        affected_links,
        subtasks,
        reservation,
        blocking_reasons,
        restore_vs_delete_note:
            "Restore moves the archived file back to backlog/tasks with bytes and ID intact. Delete removes the file permanently, releases the ID and cleans incoming dependencies/references."
                .to_string(),
        policy_summary,
    })
}

fn inspect_draft(
    project: &ProjectContext,
    requested_id: &str,
    action: LifecycleAction,
) -> Result<LifecycleImpact, LifecycleError> {
    let draft = view_draft(project, requested_id)?;
    let source_path = draft.file_path.as_ref().map(|p| p.display().to_string());
    let file_name = draft
        .file_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let mut blocking_reasons = Vec::new();
    let (reversible, scope, destination_path, id_policy, link_policy, policy_summary) = match action
    {
        LifecycleAction::Promote => (
            true,
            "Promote draft to backlog/tasks under a fresh task ID".to_string(),
            Some(project.tasks_dir().display().to_string()),
            IdPolicy::Reassigned,
            LinkPolicy::Preserved,
            format!(
                "Promote assigns a new task ID to {}, removes the draft file and preserves metadata/sections.",
                draft.id
            ),
        ),
        LifecycleAction::Archive => (
            true,
            "Move draft file from backlog/drafts to backlog/archive/drafts (reversible)"
                .to_string(),
            Some(project.archived_drafts_dir().join(&file_name).display().to_string()),
            IdPolicy::Reserved,
            LinkPolicy::Preserved,
            format!(
                "Archive moves {} to backlog/archive/drafts without rewriting its bytes.",
                draft.id
            ),
        ),
        other => {
            blocking_reasons.push(format!(
                "Action '{other}' is not supported directly on draft {}. Use promote or archive.",
                draft.id
            ));
            (
                false,
                format!("Unsupported action '{other}' for drafts"),
                None,
                IdPolicy::Unchanged,
                LinkPolicy::Preserved,
                format!("Drafts support promote and archive; '{other}' is blocked."),
            )
        }
    };
    Ok(LifecycleImpact {
        kind: LifecycleKind::Draft,
        id: draft.id,
        title: draft.title,
        action,
        archived: false,
        reversible,
        scope,
        source_path,
        destination_path,
        id_policy,
        link_policy,
        affected_links: Vec::new(),
        subtasks: Vec::new(),
        reservation: None,
        blocking_reasons,
        restore_vs_delete_note:
            "Drafts can be promoted into active tasks or archived without rewriting bytes."
                .to_string(),
        policy_summary,
    })
}

fn inspect_doc(
    project: &ProjectContext,
    requested_id: &str,
    action: LifecycleAction,
) -> Result<LifecycleImpact, LifecycleError> {
    let store = DocumentStore::from_project(project);
    let doc = store
        .get_document(requested_id, None)
        .map_err(|error| LifecycleError::Validation(error.to_string()))?
        .filter(|document| document.kind == DocumentKind::Managed)
        .ok_or_else(|| LifecycleError::Validation(format!("Document {requested_id} not found.")))?;
    let affected_links = store.linking_record_ids(&doc);
    let source_path = Some(store.file_path(&doc).display().to_string());
    let mut moved = doc.clone();
    let mut blocking_reasons = Vec::new();
    let (reversible, scope, destination_path, id_policy, link_policy, policy_summary) = match action
    {
        LifecycleAction::Archive => {
            if doc.archived {
                blocking_reasons.push(format!("Document {} is already archived.", doc.id));
            }
            moved.archived = true;
            let dest = store.file_path(&moved);
            (
                true,
                "Move managed document from backlog/docs to backlog/archive/docs (reversible)"
                    .to_string(),
                Some(dest.display().to_string()),
                IdPolicy::Reserved,
                LinkPolicy::Preserved,
                format!(
                    "Archive preserves {} bytes and keeps ID reserved. {} record(s) list it in documentation.",
                    doc.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Restore => {
            if !doc.archived {
                blocking_reasons.push(format!(
                    "Document {} is not archived. It is already in backlog/docs.",
                    doc.id
                ));
            }
            moved.archived = false;
            let dest = store.file_path(&moved);
            (
                true,
                "Move archived document back to its exact relative path under backlog/docs (reversible)"
                    .to_string(),
                Some(dest.display().to_string()),
                IdPolicy::Unchanged,
                LinkPolicy::Preserved,
                format!(
                    "Restore returns {} to backlog/docs unchanged with {} linked record(s).",
                    doc.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Delete => {
            if !doc.archived {
                blocking_reasons.push(format!(
                    "Document {} is not archived. A document must be archived before it can be deleted.",
                    doc.id
                ));
            }
            (
                false,
                "Permanently delete archived document file from backlog/archive/docs (irreversible)"
                    .to_string(),
                None,
                IdPolicy::Released,
                LinkPolicy::ReportedOnly,
                format!(
                    "Delete is irreversible, releases {} for reuse and reports {} record(s) listing it in documentation without rewriting them.",
                    doc.id,
                    affected_links.len()
                ),
            )
        }
        other => {
            blocking_reasons.push(format!(
                "Action '{other}' is not supported for documents."
            ));
            (
                false,
                format!("Unsupported action '{other}' for documents"),
                None,
                IdPolicy::Unchanged,
                LinkPolicy::Preserved,
                format!("Documents support archive, restore and delete; '{other}' is blocked."),
            )
        }
    };
    Ok(LifecycleImpact {
        kind: LifecycleKind::Doc,
        id: doc.id,
        title: doc.title,
        action,
        archived: doc.archived,
        reversible,
        scope,
        source_path,
        destination_path,
        id_policy,
        link_policy,
        affected_links,
        subtasks: Vec::new(),
        reservation: None,
        blocking_reasons,
        restore_vs_delete_note:
            "Restore returns the document to its exact relative path under backlog/docs. Delete removes it permanently, releases its ID and reports referencing tasks without rewriting them."
                .to_string(),
        policy_summary,
    })
}

fn inspect_decision(
    project: &ProjectContext,
    requested_id: &str,
    action: LifecycleAction,
) -> Result<LifecycleImpact, LifecycleError> {
    let store = DecisionStore::from_project(project);
    let decision = store
        .get_decision(requested_id)
        .map_err(|error| LifecycleError::Validation(error.to_string()))?
        .ok_or_else(|| LifecycleError::Validation(format!("Decision {requested_id} not found.")))?;
    let affected_links = store.linking_record_ids(&decision);
    let source_path = Some(store.file_path(&decision).display().to_string());
    let mut moved = decision.clone();
    let mut blocking_reasons = Vec::new();
    let (reversible, scope, destination_path, id_policy, link_policy, policy_summary) = match action
    {
        LifecycleAction::Archive => {
            if decision.archived {
                blocking_reasons.push(format!("Decision {} is already archived.", decision.id));
            }
            moved.archived = true;
            let dest = store.file_path(&moved);
            (
                true,
                "Move decision from backlog/decisions to backlog/archive/decisions (reversible)"
                    .to_string(),
                Some(dest.display().to_string()),
                IdPolicy::Reserved,
                LinkPolicy::Preserved,
                format!(
                    "Archive preserves {} bytes and keeps ID reserved. {} record(s) list it in documentation.",
                    decision.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Restore => {
            if !decision.archived {
                blocking_reasons.push(format!(
                    "Decision {} is not archived. It is already in backlog/decisions.",
                    decision.id
                ));
            }
            moved.archived = false;
            let dest = store.file_path(&moved);
            (
                true,
                "Move archived decision back to backlog/decisions (reversible)".to_string(),
                Some(dest.display().to_string()),
                IdPolicy::Unchanged,
                LinkPolicy::Preserved,
                format!(
                    "Restore returns {} to backlog/decisions unchanged with {} linked record(s).",
                    decision.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Delete => {
            if !decision.archived {
                blocking_reasons.push(format!(
                    "Decision {} is not archived. A decision must be archived before it can be deleted.",
                    decision.id
                ));
            }
            (
                false,
                "Permanently delete archived decision file from backlog/archive/decisions (irreversible)"
                    .to_string(),
                None,
                IdPolicy::Released,
                LinkPolicy::ReportedOnly,
                format!(
                    "Delete is irreversible, releases {} for reuse and reports {} record(s) listing it in documentation without rewriting them.",
                    decision.id,
                    affected_links.len()
                ),
            )
        }
        other => {
            blocking_reasons.push(format!(
                "Action '{other}' is not supported for decisions."
            ));
            (
                false,
                format!("Unsupported action '{other}' for decisions"),
                None,
                IdPolicy::Unchanged,
                LinkPolicy::Preserved,
                format!("Decisions support archive, restore and delete; '{other}' is blocked."),
            )
        }
    };
    Ok(LifecycleImpact {
        kind: LifecycleKind::Decision,
        id: decision.id,
        title: decision.title,
        action,
        archived: decision.archived,
        reversible,
        scope,
        source_path,
        destination_path,
        id_policy,
        link_policy,
        affected_links,
        subtasks: Vec::new(),
        reservation: None,
        blocking_reasons,
        restore_vs_delete_note:
            "Restore returns the decision to backlog/decisions unchanged. Delete removes it permanently, releases its ID and reports referencing tasks without rewriting them."
                .to_string(),
        policy_summary,
    })
}

fn inspect_milestone(
    project: &ProjectContext,
    requested_id: &str,
    action: LifecycleAction,
) -> Result<LifecycleImpact, LifecycleError> {
    let active = list_active_milestones(project);
    let archived = list_archived_milestones(project);
    let needle = requested_id.trim();
    let milestone = active
        .iter()
        .chain(archived.iter())
        .find(|m| m.id.eq_ignore_ascii_case(needle) || m.title.eq_ignore_ascii_case(needle))
        .cloned()
        .ok_or_else(|| {
            LifecycleError::Validation(format!("Milestone \"{requested_id}\" not found."))
        })?;
    let mut affected_links: Vec<String> = occupied_task_records(project)?
        .into_iter()
        .filter(|task| {
            task.milestone.as_deref().is_some_and(|value| {
                value.eq_ignore_ascii_case(&milestone.id)
                    || value.eq_ignore_ascii_case(&milestone.title)
            })
        })
        .map(|task| task.id)
        .collect();
    affected_links.sort_by(|left, right| compare_task_ids(left, right));
    affected_links.dedup();

    let source_path = Some(milestone.file_path.display().to_string());
    let mut blocking_reasons = Vec::new();
    let (reversible, scope, destination_path, id_policy, link_policy, policy_summary) = match action
    {
        LifecycleAction::Archive => {
            if milestone.archived {
                blocking_reasons.push(format!("Milestone {} is already archived.", milestone.id));
            }
            let dest = project
                .backlog_path
                .join("archive")
                .join("milestones")
                .join(&milestone.file_name);
            (
                true,
                "Move milestone file to backlog/archive/milestones without touching tasks (reversible)"
                    .to_string(),
                Some(dest.display().to_string()),
                IdPolicy::Reserved,
                LinkPolicy::Preserved,
                format!(
                    "Archive moves {} to archive/milestones and leaves {} assigned task(s) untouched.",
                    milestone.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Restore => {
            if !milestone.archived {
                blocking_reasons.push(format!(
                    "Milestone {} is not archived, so there is nothing to restore.",
                    milestone.id
                ));
            }
            let dest = project
                .backlog_path
                .join("milestones")
                .join(&milestone.file_name);
            (
                true,
                "Move archived milestone file back to backlog/milestones without touching tasks (reversible)"
                    .to_string(),
                Some(dest.display().to_string()),
                IdPolicy::Unchanged,
                LinkPolicy::Preserved,
                format!(
                    "Restore returns {} to backlog/milestones unchanged and preserves {} task reference(s).",
                    milestone.id,
                    affected_links.len()
                ),
            )
        }
        LifecycleAction::Delete => {
            if !affected_links.is_empty() {
                blocking_reasons.push(format!(
                    "Milestone {} is assigned to {} task(s). Choose task handling (clear, keep or reassign) before removing.",
                    milestone.id,
                    affected_links.len()
                ));
            }
            (
                false,
                "Remove milestone file permanently and apply explicit task handling (irreversible)"
                    .to_string(),
                None,
                IdPolicy::Released,
                LinkPolicy::TaskHandlingRequired,
                format!(
                    "Remove is irreversible for {} and requires explicit task handling (clear, keep or reassign) for {} task(s).",
                    milestone.id,
                    affected_links.len()
                ),
            )
        }
        other => {
            blocking_reasons.push(format!(
                "Action '{other}' is not supported for milestones."
            ));
            (
                false,
                format!("Unsupported action '{other}' for milestones"),
                None,
                IdPolicy::Unchanged,
                LinkPolicy::Preserved,
                format!("Milestones support archive, restore and remove/delete; '{other}' is blocked."),
            )
        }
    };
    Ok(LifecycleImpact {
        kind: LifecycleKind::Milestone,
        id: milestone.id,
        title: milestone.title,
        action,
        archived: milestone.archived,
        reversible,
        scope,
        source_path,
        destination_path,
        id_policy,
        link_policy,
        affected_links,
        subtasks: Vec::new(),
        reservation: None,
        blocking_reasons,
        restore_vs_delete_note:
            "Restore moves the archived milestone back without rewriting tasks. Remove/delete is irreversible and applies explicit task handling (clear, keep or reassign)."
                .to_string(),
        policy_summary,
    })
}
