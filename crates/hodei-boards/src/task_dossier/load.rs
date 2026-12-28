//! Authorized load of one dossier (HDB-192): collection of the
//! already-authorized parts through the owning services.
//! This module only reads; it writes no task byte, creates no
//! claim and re-executes nothing, exactly as the facade
//! documented before the split.

use std::collections::BTreeSet;

use super::DossierError;
use crate::task_context;
use crate::task_execution;
use hodei_boards_backlog::claims::{task_revision, FileClaimStore};
use hodei_boards_backlog::decisions::{linked_promoted_decision, Decision, DecisionStore};
use hodei_boards_backlog::evidence::current_criteria;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    criterion_identity, sha256_hex, ContextBuildError, ContextCapsule, ContextCheckpoint,
    DossierCriterionInput, DossierDecisionInput, DossierExecutionInput, DossierQuestionInput,
    DossierReceiptInput, DossierTaskInput, EvidenceReport,
};

fn file_revision_of(task: &Task) -> String {
    task_revision(task).unwrap_or_else(|| sha256_hex(&task_context::task_file_bytes(task)))
}

/// Hosted identity of one task under a trusted gate scope: a
/// stored portable incarnation joins only when its account and
/// source already belong to that scope (a file identity never
/// widens verified scope, mirroring the portfolio).
#[must_use]
pub fn hosted_identity(
    task: &Task,
    scope: &hodei_boards_core::ExperienceScope,
) -> hodei_boards_core::TaskIdentity {
    let incarnation = {
        let bytes = task_context::task_file_bytes(task);
        let content = String::from_utf8_lossy(&bytes);
        hodei_boards_backlog::extension::parse_extension(&content)
            .document
            .and_then(|document| document.identity)
            .filter(|identity| {
                identity.validate().is_ok()
                    && identity.account == scope.account
                    && identity.source_id == scope.source_id
                    && identity.task_id == task.id
            })
            .and_then(|identity| identity.incarnation)
    };
    hodei_boards_core::TaskIdentity {
        account: scope.account.clone(),
        source_id: scope.source_id.clone(),
        task_id: task.id.clone(),
        incarnation,
    }
}

/// Native task input of one loaded task under an explicit identity.
#[must_use]
pub fn task_input_with_identity(
    project: &ProjectContext,
    task: &Task,
    identity: hodei_boards_core::TaskIdentity,
) -> DossierTaskInput {
    DossierTaskInput {
        identity,
        project_id: task_context::project_identifier(project),
        title: task.title.clone(),
        status: task.status.clone(),
        file_revision: Some(file_revision_of(task)),
        terminal_status: task::terminal_status(&project.config).map(str::to_string),
        criteria: task
            .acceptance_criteria_items
            .iter()
            .map(|item| DossierCriterionInput {
                index: item.index,
                text: item.text.clone(),
                checked: item.checked,
            })
            .collect(),
        created_date: task.created_date.clone(),
        updated_date: task.updated_date.clone(),
        dependencies: task.dependencies.clone(),
    }
}

/// Native task input of one loaded task (local profile identity).
#[must_use]
pub fn task_input(project: &ProjectContext, task: &Task) -> DossierTaskInput {
    task_input_with_identity(
        project,
        task,
        task_execution::resolve_task_identity(project, task),
    )
}

/// Active and archived project decisions of the project. A
/// failure of the active listing declares the dimension unknown;
/// an archived listing failure keeps the active records, like
/// the task views.
#[must_use]
pub fn decisions_with_known(project: &ProjectContext) -> (Vec<Decision>, bool) {
    let store = DecisionStore::from_project(project);
    match store.list_decisions() {
        Ok(mut decisions) => {
            if let Ok(mut archived) = store.list_archived_decisions() {
                decisions.append(&mut archived);
            }
            (decisions, true)
        }
        Err(_) => (Vec::new(), false),
    }
}

/// Question inputs of one loaded task (answer state + links).
/// A question carries a linked decision only when the shared
/// promotion criterion (`linked_promoted_decision`) accepts it
/// over the given active and archived decisions, exactly like
/// the task views: a reused or ambiguous id links nothing.
#[must_use]
pub fn question_inputs(task: &Task, decisions: &[Decision]) -> Vec<DossierQuestionInput> {
    task.questions
        .iter()
        .map(|question| DossierQuestionInput {
            index: question.index,
            created_date: question.created_date.clone(),
            answered: question.answer.is_some(),
            decision_id: if linked_promoted_decision(decisions, &task.id, question).is_ok() {
                question.decision_id.clone()
            } else {
                None
            },
        })
        .collect()
}

/// Linked project decisions of one task: exactly the decisions
/// the shared promotion criterion links to its questions, in
/// question order without duplicates.
#[must_use]
pub fn decision_inputs(task: &Task, decisions: &[Decision]) -> Vec<DossierDecisionInput> {
    let mut seen: BTreeSet<(bool, String)> = BTreeSet::new();
    let mut out = Vec::new();
    for question in &task.questions {
        if let Ok(decision) = linked_promoted_decision(decisions, &task.id, question) {
            if seen.insert((decision.archived, decision.path.clone())) {
                out.push(DossierDecisionInput {
                    id: decision.id.clone(),
                    title: decision.title.clone(),
                    status: decision.status.clone(),
                    date: decision.date.clone(),
                    source_index: decision.source_question.as_ref().map(|source| source.index),
                });
            }
        }
    }
    out
}

/// Evidence report of one task; a store failure degrades to an
/// empty report declared unknown, never to asserted absence.
#[must_use]
pub fn evidence_for(project: &ProjectContext, task: &Task) -> (EvidenceReport, bool) {
    match crate::task_evidence::view(project, task) {
        Ok(report) => (report, true),
        Err(_) => (
            hodei_boards_backlog::evidence::report_with(task, &[], &project.root),
            false,
        ),
    }
}

/// Current claim record of one task as a reference; a store
/// failure declares the dimension unknown.
#[must_use]
pub fn claim_for(
    project: &ProjectContext,
    task: &Task,
) -> (Option<hodei_boards_core::ClaimRecord>, bool) {
    match FileClaimStore::for_project(project).current(&task.id) {
        Ok(record) => (record, true),
        Err(_) => (None, false),
    }
}

/// Shared capsule of one task, verbatim when built. A missing
/// task answers the uniform `NotFound`; any other builder
/// refusal (for example budget) degrades to declared unknown
/// context instead of failing the whole dossier.
pub fn capsule_local(
    project: &ProjectContext,
    task_id: &str,
    now_unix: i64,
) -> Result<Option<ContextCapsule>, DossierError> {
    capsule_local_with_checkpoint(
        project,
        task_id,
        now_unix,
        None,
        hodei_boards_core::DEFAULT_CHECKPOINT_MAX_AGE_SECS,
    )
}

/// Shared capsule anchored at an optional confirmed-point
/// checkpoint (HDB-88). A foreign or invalid checkpoint is a
/// typed rejection, never a silent degradation: the caller
/// must not receive a partial view pretending the base
/// anchored. A base that no longer anchors within the age
/// bound is not an error here — the pure builder marks the
/// capsule with its resync/full-snapshot outcome instead.
/// Other refusals (for example budget) keep the declared
/// unknown degradation of [`capsule_local`].
pub fn capsule_local_with_checkpoint(
    project: &ProjectContext,
    task_id: &str,
    now_unix: i64,
    checkpoint: Option<ContextCheckpoint>,
    max_checkpoint_age_secs: i64,
) -> Result<Option<ContextCapsule>, DossierError> {
    let mut request = task_context::ContextRequestParams::new(task_id, now_unix);
    request.checkpoint = checkpoint;
    request.max_checkpoint_age_secs = max_checkpoint_age_secs;
    match task_context::build_local(project, &request) {
        Ok(capsule) => Ok(Some(capsule)),
        Err(task_context::TaskContextError::NotFound) => Err(DossierError::NotFound),
        Err(task_context::TaskContextError::Build(ContextBuildError::CheckpointRejected(
            rejection,
        ))) => Err(DossierError::CheckpointRejected(rejection)),
        Err(_) => Ok(None),
    }
}

fn execution_belongs(
    identity: &hodei_boards_core::TaskIdentity,
    task: &Task,
    request_identity: &hodei_boards_core::TaskIdentity,
) -> bool {
    request_identity.account == identity.account
        && request_identity.source_id == identity.source_id
        && task_ids_equal(&request_identity.task_id, &task.id)
        && request_identity.incarnation == identity.incarnation
}

fn task_ids_equal(left: &str, right: &str) -> bool {
    task::task_ids_equal(left, right, "task")
}

/// Collects the observed executions of one task from the INT-01
/// journal: explicitly named ids, the deterministic ids of the
/// current criteria when already issued, and pending outbox
/// rows bound to this task. The journal has no by-task listing,
/// so delivered requests of superseded revisions join only when
/// named explicitly (declared limit). Returns the executions,
/// whether the journal was readable, and how many explicitly
/// named ids were not found.
pub async fn collect_executions(
    project: &ProjectContext,
    task: &Task,
    explicit_ids: &[String],
    now_unix: i64,
) -> (Vec<DossierExecutionInput>, bool, usize) {
    let service = match task_execution::open_local(project) {
        Ok(service) => service,
        Err(_) => return (Vec::new(), false, explicit_ids.len()),
    };
    let current = match task_execution::current_binding(project, task) {
        Ok(binding) => binding,
        Err(_) => return (Vec::new(), false, explicit_ids.len()),
    };
    let identity = task_execution::resolve_task_identity(project, task);
    let revision = file_revision_of(task);
    let mut ids: BTreeSet<String> = explicit_ids.iter().cloned().collect();
    for criterion in current_criteria(task) {
        let hash = criterion_identity(&criterion.text);
        let deterministic = task_execution::deterministic_request_id(&identity, &revision, &hash);
        if let Ok(Some(_)) = service.read_request(&deterministic).await {
            ids.insert(deterministic);
        }
    }
    if let Ok(pending) = service.pending_requests().await {
        for id in pending {
            if let Ok(Some(request)) = service.read_request(&id).await {
                if execution_belongs(&identity, task, &request.identity) {
                    ids.insert(id);
                }
            }
        }
    }
    let mut executions = Vec::new();
    let mut found: BTreeSet<String> = BTreeSet::new();
    for id in &ids {
        let Ok(request) = service.read_request(id).await else {
            continue;
        };
        let Some(request) = request else { continue };
        let Ok(projection) = service.projection(id, &current, false, now_unix).await else {
            continue;
        };
        found.insert(id.clone());
        executions.push(DossierExecutionInput {
            request,
            receipts: projection
                .receipts
                .iter()
                .map(|projected| DossierReceiptInput {
                    receipt: projected.receipt.clone(),
                    verdict: projected.verdict.to_string(),
                })
                .collect(),
            delivery_attempts: projection.delivery_attempts,
            unknown_result: projection.unknown_result,
        });
    }
    let missing = explicit_ids
        .iter()
        .filter(|id| !found.contains(id.as_str()))
        .count();
    (executions, true, missing)
}
