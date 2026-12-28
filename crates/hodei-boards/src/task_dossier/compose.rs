//! Dossier composition (HDB-192): assembly of the authorized
//! parts through the pure builder and the local dossier
//! coordination that collects those parts via `load`.

use super::load::{
    capsule_local_with_checkpoint, claim_for, collect_executions, decision_inputs,
    decisions_with_known, evidence_for, question_inputs, task_input,
};
use super::{DossierError, DossierParts};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task;
use hodei_boards_core::{build_dossier, ContextCheckpoint, DossierInput, DossierView};

/// Builds the dossier view from authorized parts through the
/// pure composition rules.
#[must_use]
pub fn assemble_dossier(parts: DossierParts) -> DossierView {
    build_dossier(DossierInput {
        task: parts.task,
        capsule: parts.capsule,
        evidence: parts.evidence,
        evidence_known: parts.evidence_known,
        executions: parts.executions,
        executions_known: parts.executions_known,
        missing_request_count: parts.missing_request_count,
        claim: parts.claim,
        claim_known: parts.claim_known,
        questions: parts.questions,
        decisions: parts.decisions,
        decisions_known: parts.decisions_known,
        external_findings: parts.external_findings,
        external_findings_known: parts.external_findings_known,
        cost_access: parts.cost_access,
        may_request: parts.may_request,
        adapter_offers_delivery: parts.adapter_offers_delivery,
        now_unix: parts.now_unix,
    })
}

/// Builds the local-profile dossier of one task by identifier.
/// A missing task answers the uniform `NotFound` before any
/// plane is assembled.
pub async fn dossier_local_async(
    project: &ProjectContext,
    task_id: &str,
    request_ids: &[String],
    now_unix: i64,
) -> Result<DossierView, DossierError> {
    dossier_local_async_with_findings(project, task_id, request_ids, now_unix, Vec::new(), false)
        .await
}

/// Local dossier with caller-supplied external finding
/// references (HDB-48): the findings arrive already parsed as
/// references only and never change any other plane.
#[allow(clippy::too_many_arguments)]
pub async fn dossier_local_async_with_findings(
    project: &ProjectContext,
    task_id: &str,
    request_ids: &[String],
    now_unix: i64,
    external_findings: Vec<hodei_boards_core::ExternalFindingInput>,
    external_findings_known: bool,
) -> Result<DossierView, DossierError> {
    dossier_local_async_with_checkpoint(
        project,
        task_id,
        request_ids,
        now_unix,
        external_findings,
        external_findings_known,
        None,
        hodei_boards_core::DEFAULT_CHECKPOINT_MAX_AGE_SECS,
    )
    .await
}

/// Local dossier whose shared capsule is anchored at an
/// optional confirmed-point checkpoint (HDB-88): a foreign or
/// invalid checkpoint rejects the whole request with the
/// typed checkpoint error, a base that no longer anchors
/// within the age bound yields the builder's full-snapshot
/// resync capsule, and every other plane is collected exactly
/// as in the plain dossier. Reading writes no task byte and
/// creates or moves no claim.
#[allow(clippy::too_many_arguments)]
pub async fn dossier_local_async_with_checkpoint(
    project: &ProjectContext,
    task_id: &str,
    request_ids: &[String],
    now_unix: i64,
    external_findings: Vec<hodei_boards_core::ExternalFindingInput>,
    external_findings_known: bool,
    checkpoint: Option<ContextCheckpoint>,
    max_checkpoint_age_secs: i64,
) -> Result<DossierView, DossierError> {
    let all = task::load_all_tasks(project).map_err(|error| DossierError::Io(error.to_string()))?;
    let task = task::resolve_task_for_view(project, &all, task_id)
        .map_err(|error| DossierError::Io(error.to_string()))?
        .ok_or(DossierError::NotFound)?;
    let capsule = capsule_local_with_checkpoint(
        project,
        &task.id,
        now_unix,
        checkpoint,
        max_checkpoint_age_secs,
    )?;
    let task_in = task_input(project, &task);
    let (all_decisions, decisions_known) = decisions_with_known(project);
    let questions = question_inputs(&task, &all_decisions);
    let decisions = decision_inputs(&task, &all_decisions);
    let (evidence, evidence_known) = evidence_for(project, &task);
    let (claim, claim_known) = claim_for(project, &task);
    let (executions, executions_known, missing) =
        collect_executions(project, &task, request_ids, now_unix).await;
    Ok(assemble_dossier(DossierParts {
        task: task_in,
        capsule,
        evidence,
        evidence_known,
        executions,
        executions_known,
        missing_request_count: missing,
        claim,
        claim_known,
        questions,
        decisions,
        decisions_known,
        external_findings,
        external_findings_known,
        cost_access: hodei_boards_core::CostAccessInput::default(),
        may_request: true,
        adapter_offers_delivery: true,
        now_unix,
    }))
}

/// Synchronous local dossier composition for CLI-style callers.
pub fn dossier_local(
    project: &ProjectContext,
    task_id: &str,
    request_ids: &[String],
    now_unix: i64,
) -> Result<DossierView, DossierError> {
    dossier_local_with_findings(project, task_id, request_ids, now_unix, Vec::new(), false)
}

/// Synchronous local dossier with caller-supplied external
/// finding references (HDB-48) for CLI-style callers.
pub fn dossier_local_with_findings(
    project: &ProjectContext,
    task_id: &str,
    request_ids: &[String],
    now_unix: i64,
    external_findings: Vec<hodei_boards_core::ExternalFindingInput>,
    external_findings_known: bool,
) -> Result<DossierView, DossierError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| DossierError::Io(error.to_string()))?;
    runtime.block_on(dossier_local_async_with_findings(
        project,
        task_id,
        request_ids,
        now_unix,
        external_findings,
        external_findings_known,
    ))
}
