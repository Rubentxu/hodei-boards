//! Transfer resume composition (HDB-192): handoff briefing and
//! confirmed-point resume built over the composed dossier.
//! Neither path creates or moves a claim: adoption of the
//! observed reservation is only assessed, never granted.

use super::compose::{dossier_local_async_with_checkpoint, dossier_local_async_with_findings};
use super::DossierError;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{
    build_transfer_briefing, build_transfer_resume, ContextCheckpoint, TransferBriefing,
    TransferResume,
};

/// Builds the transfer handoff of one task (HDB-88): the
/// briefing a second agent recovers without conversational
/// history, plus the full confirmed-point checkpoint document
/// of the capsule built for this view, when one was built —
/// the document a successor hands back as `resume --since`.
/// Reading creates no reservation and re-executes nothing.
pub async fn handoff_local_async(
    project: &ProjectContext,
    task_id: &str,
    now_unix: i64,
) -> Result<(TransferBriefing, Option<ContextCheckpoint>), DossierError> {
    let view =
        dossier_local_async_with_findings(project, task_id, &[], now_unix, Vec::new(), false)
            .await?;
    let checkpoint = view
        .capsule
        .as_ref()
        .map(|capsule| capsule.checkpoint.clone());
    Ok((build_transfer_briefing(&view), checkpoint))
}

/// Synchronous transfer handoff for CLI-style callers.
pub fn handoff_local(
    project: &ProjectContext,
    task_id: &str,
    now_unix: i64,
) -> Result<(TransferBriefing, Option<ContextCheckpoint>), DossierError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| DossierError::Io(error.to_string()))?;
    runtime.block_on(handoff_local_async(project, task_id, now_unix))
}

/// Resumes one task from an optional confirmed point (HDB-88):
/// the dossier is rebuilt with its capsule anchored at
/// `since`, so the outcome carries the incremental delta when
/// the base still anchors, the resync full capsule when it no
/// longer does, and the adoption assessment for `actor`
/// against the reservation as observed now. A foreign or
/// invalid `since` rejects with the typed checkpoint error
/// before any view is returned; recovering context never
/// transfers the reservation.
pub async fn resume_local_async(
    project: &ProjectContext,
    task_id: &str,
    since: Option<ContextCheckpoint>,
    max_checkpoint_age_secs: i64,
    actor: Option<&str>,
    now_unix: i64,
) -> Result<TransferResume, DossierError> {
    let checkpoint_supplied = since.is_some();
    let base_checkpoint_manifest_digest = since
        .as_ref()
        .map(|checkpoint| checkpoint.manifest_digest.clone());
    let view = dossier_local_async_with_checkpoint(
        project,
        task_id,
        &[],
        now_unix,
        Vec::new(),
        false,
        since,
        max_checkpoint_age_secs,
    )
    .await?;
    Ok(build_transfer_resume(
        &view,
        checkpoint_supplied,
        base_checkpoint_manifest_digest,
        actor,
    ))
}

/// Synchronous transfer resume for CLI-style callers.
#[allow(clippy::too_many_arguments)]
pub fn resume_local(
    project: &ProjectContext,
    task_id: &str,
    since: Option<ContextCheckpoint>,
    max_checkpoint_age_secs: i64,
    actor: Option<&str>,
    now_unix: i64,
) -> Result<TransferResume, DossierError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| DossierError::Io(error.to_string()))?;
    runtime.block_on(resume_local_async(
        project,
        task_id,
        since,
        max_checkpoint_age_secs,
        actor,
        now_unix,
    ))
}
