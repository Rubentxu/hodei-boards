//! Experience panels (HDB-174): the context capsule and the
//! semantic eligibility/evidence sections, verbatim, plus their
//! provenance metadata. Section coverage is declared by the
//! services and carried through unchanged.

use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task;
use hodei_boards_core::{ContextCapsule, ExperienceScope, PanelMeta, EXPERIENCE_SCHEMA_VERSION};
use serde::Serialize;

use super::{local_scope, WorkError};
use crate::semantic_query::{SemanticBudgetRequest, SemanticExplanation};
use crate::task_context;

/// Context panel: the shared AG-02 capsule verbatim plus its
/// provenance metadata. No editorial summary is derived here.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPanel {
    /// Provenance, coverage and revision of the capsule source.
    pub meta: PanelMeta,
    /// The same versioned capsule DTO agents receive.
    pub capsule: ContextCapsule,
}

/// Eligibility panel: the shared SEM-01 eligibility section
/// verbatim (AG-01 composed) plus provenance metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EligibilityPanel {
    /// Provenance, coverage and revision of the source.
    pub meta: PanelMeta,
    /// Semantic eligibility section as computed by the service.
    pub section: crate::semantic_query::SemanticEligibility,
}

/// Evidence panel: the shared SEM-01 evidence section verbatim
/// (AG-03 composed) plus provenance metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidencePanel {
    /// Provenance, coverage and revision of the source.
    pub meta: PanelMeta,
    /// Semantic evidence section as computed by the service.
    pub section: crate::semantic_query::SemanticEvidence,
}

/// The three shell panels of one task, assembled from the same
/// services every other surface consumes.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperiencePanels {
    /// DTO schema version.
    pub schema_version: u32,
    /// Focus task identifier.
    pub task_id: String,
    /// Scope the panels were assembled for.
    pub scope: ExperienceScope,
    /// Context capsule panel.
    pub context: ContextPanel,
    /// Eligibility panel (freshness is its `freshness` dimension).
    pub eligibility: EligibilityPanel,
    /// Evidence panel.
    pub evidence: EvidencePanel,
}

fn section_meta(section: &crate::semantic_query::SemanticSection) -> PanelMeta {
    PanelMeta {
        source: section.source.clone(),
        status: section.status.clone(),
        revision: section.revision.clone(),
        coverage: section.coverage.clone(),
    }
}

/// Builds the panels from an already-authorized capsule and
/// semantic explanation; provenance and coverage come from the
/// services' own section declarations and capsule manifest.
#[must_use]
pub fn build_panels(
    scope: ExperienceScope,
    capsule: ContextCapsule,
    explanation: SemanticExplanation,
) -> ExperiencePanels {
    let context_meta = PanelMeta {
        source: "context-capsule".to_string(),
        status: "complete".to_string(),
        revision: Some(capsule.manifest.digest()),
        coverage: format!(
            "context capsule over {} source(s); omissions are declared inside the capsule",
            capsule.manifest.sources.len()
        ),
    };
    let task_id = explanation.task_id.clone();
    ExperiencePanels {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        task_id,
        scope,
        context: ContextPanel {
            meta: context_meta,
            capsule,
        },
        eligibility: EligibilityPanel {
            meta: section_meta(&explanation.eligibility.section),
            section: explanation.eligibility,
        },
        evidence: EvidencePanel {
            meta: section_meta(&explanation.evidence.section),
            section: explanation.evidence,
        },
    }
}

/// Builds the panels of one task in the local profile from the
/// shared capsule builder and semantic explanation. A task that
/// does not exist answers the uniform `NotFound`.
pub fn panels_local(
    project: &ProjectContext,
    task_id: &str,
    actor: Option<&str>,
) -> Result<ExperiencePanels, WorkError> {
    let request = task_context::ContextRequestParams::new(task_id, crate::task_claims::claim_now());
    let capsule = task_context::build_local(project, &request).map_err(|error| match error {
        task_context::TaskContextError::NotFound => WorkError::NotFound,
        task_context::TaskContextError::Io(message) => WorkError::Io(message),
        task_context::TaskContextError::Build(build_error) => {
            WorkError::Invalid(build_error.to_string())
        }
    })?;
    let all = task::load_all_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let task = task::resolve_task_for_view(project, &all, task_id)
        .map_err(|error| WorkError::Io(error.to_string()))?
        .ok_or(WorkError::NotFound)?;
    let explanation = crate::semantic_query::explain_task_semantic(
        project,
        &task,
        &all,
        actor,
        SemanticBudgetRequest {
            max_depth: None,
            max_nodes: None,
            max_time_ms: None,
            page_size: None,
            page_offset: None,
        },
    );
    Ok(build_panels(local_scope(project), capsule, explanation))
}
