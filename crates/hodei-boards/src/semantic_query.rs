//! Bounded semantic explanation shared by UI/API, MCP and CLI
//! (HDB-37 / SEM-01).
//!
//! One focus (a task) plus one observable budget compose the two
//! existing explanations — eligibility (HDB-29 / AG-01) and
//! criterion evidence (HDB-31 / AG-03) — behind a single DTO. This
//! module reimplements neither: it calls
//! [`crate::task_claims::explain_task`] and the evidence report
//! builder, then adds only the bounded work-graph walk, per-cause
//! references/next checks, per-source coverage and explicit
//! partiality. Querying never writes tasks, claims or evidence and
//! never launches executions; a suggestion never reserves.
//!
//! Honesty rules: a stored section that fails answers `unknown`
//! with an explicit cause (never "there is no evidence" by
//! absence), hidden-or-missing dependencies are counted and never
//! named, no section carries server paths, and the DTO never
//! claims a cross-source atomic snapshot.
//!
//! The implementation is split by reason to change into private
//! submodules: `request` (the caller budget request, the composed
//! parts and evidence bundle, and the backlog path derivation),
//! `budget` (the hard caps, defaults and clamping), `projection`
//! (the explanation DTOs, cause mapping, criterion explanation
//! and the bounded graph walk) and `render` (the plain-text form).
//! This module keeps the public facade: it re-exports every item
//! at its original path and coordinates the local-profile
//! composition in `explain_task_semantic`.

mod budget;
mod projection;
mod render;
mod request;

pub use budget::{
    SemanticBudget, DEFAULT_SEMANTIC_DEPTH, DEFAULT_SEMANTIC_NODES, DEFAULT_SEMANTIC_PAGE_SIZE,
    DEFAULT_SEMANTIC_TIME_MS, MAX_SEMANTIC_DEPTH, MAX_SEMANTIC_NODES, MAX_SEMANTIC_PAGE_SIZE,
    MAX_SEMANTIC_TIME_MS,
};
pub use projection::{
    build_semantic_explanation, SemanticArtifact, SemanticCause, SemanticCriterion,
    SemanticEligibility, SemanticEvidence, SemanticExplanation, SemanticGraph, SemanticPagination,
    SemanticRecordSummary, SemanticReference, SemanticRelation, SemanticSection, SemanticSupport,
};
pub use render::render_semantic_plain;
pub use request::{backlog_path_for_task, EvidenceBundle, SemanticBudgetRequest, SemanticParts};

use hodei_boards_backlog::claims::task_revision;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;

/// Local-profile semantic explanation: composes the shared
/// eligibility use case and the shared evidence report for `task`
/// over `visible_tasks`. Section failures become explicit
/// `unknown` sections (sanitized codes, never server paths);
/// this function never writes tasks, claims or evidence.
#[must_use]
pub fn explain_task_semantic(
    project: &ProjectContext,
    task: &Task,
    visible_tasks: &[Task],
    actor: Option<&str>,
    budget: SemanticBudgetRequest,
) -> SemanticExplanation {
    use hodei_boards_backlog::claims::ClaimStoreError;
    use hodei_boards_backlog::evidence::{report_with, EvidenceStoreError, FileEvidenceStore};

    let eligibility = crate::task_claims::explain_task(
        project,
        task,
        visible_tasks,
        actor,
        crate::task_claims::claim_now(),
    )
    .map_err(|error| match error {
        ClaimStoreError::LockTimeout { .. } => "claim-store-timeout".to_string(),
        ClaimStoreError::Claim(_)
        | ClaimStoreError::Io { .. }
        | ClaimStoreError::CheckoutChanged { .. } => "claim-store-unavailable".to_string(),
    });
    let evidence = {
        let store = FileEvidenceStore::for_project(project);
        match store.load(&task.id) {
            Ok(records) => Ok(EvidenceBundle {
                report: report_with(task, &records, &project.root),
                artifact_root: project.root.clone(),
            }),
            Err(error) => Err(match error {
                EvidenceStoreError::LockTimeout { .. } => "evidence-store-timeout".to_string(),
                _ => "evidence-store-unavailable".to_string(),
            }),
        }
    };
    build_semantic_explanation(SemanticParts {
        task,
        visible_tasks,
        config: &project.config,
        task_revision: task_revision(task),
        eligibility,
        evidence,
        eligibility_source: "local-file-claims".to_string(),
        evidence_source: "local-evidence-store".to_string(),
        budget,
    })
}
