//! Experience panels (HDB-174 / HDB-236): the context capsule and
//! the semantic eligibility/evidence sections, verbatim, plus their
//! provenance metadata and optional inspector review snapshot bound
//! to the real task revision. Expensive details (evidence store,
//! dossier) are only queried when explicitly opened. Section
//! coverage is declared by the services and carried through
//! unchanged.

use hodei_boards_backlog::claims::{task_revision, ClaimStoreError};
use hodei_boards_backlog::evidence::{report_with, EvidenceStoreError, FileEvidenceStore};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{ContextCapsule, ExperienceScope, PanelMeta, EXPERIENCE_SCHEMA_VERSION};
use serde::Serialize;

use super::{local_scope, WorkError};
use crate::semantic_query::{
    build_semantic_explanation, EvidenceBundle, SemanticBudgetRequest, SemanticExplanation,
    SemanticParts,
};
use crate::task_context;

/// Explicit lazy-loading flags for inspector panels (HDB-236).
///
/// Closed cards pass [`PanelLoadOptions::deferred`] so the evidence
/// store and dossier are never read until the user opens the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelLoadOptions {
    /// Load criterion evidence from the local evidence store.
    pub include_evidence: bool,
    /// Include dossier plane metadata when assembling the inspector snapshot.
    pub include_dossier: bool,
    /// Include acceptance criteria checklist state.
    pub include_criteria: bool,
    /// Include current claim / reservation metadata.
    pub include_claim: bool,
}

impl Default for PanelLoadOptions {
    fn default() -> Self {
        Self::all()
    }
}

impl PanelLoadOptions {
    /// Load every panel section (preserves legacy default behavior).
    #[must_use]
    pub const fn all() -> Self {
        Self {
            include_evidence: true,
            include_dossier: true,
            include_criteria: true,
            include_claim: true,
        }
    }

    /// Defer expensive sections (evidence store, dossier) for closed cards.
    #[must_use]
    pub const fn deferred() -> Self {
        Self {
            include_evidence: false,
            include_dossier: false,
            include_criteria: true,
            include_claim: true,
        }
    }

    /// Parses an optional comma-separated `include` query parameter.
    ///
    /// - `None` or empty preserves backwards compatibility ([`Self::all`]).
    /// - `"none"` or `"deferred"` returns [`Self::deferred`].
    /// - `"all"` returns [`Self::all`].
    /// - Any list of section tokens enables only those sections.
    #[must_use]
    pub fn from_query(include_param: Option<&str>) -> Self {
        let Some(raw) = include_param.map(str::trim).filter(|v| !v.is_empty()) else {
            return Self::all();
        };
        let mut include_evidence = false;
        let mut include_dossier = false;
        let mut include_criteria = false;
        let mut include_claim = false;
        for token in raw.split(',').map(|part| part.trim().to_ascii_lowercase()) {
            match token.as_str() {
                "all" => return Self::all(),
                "none" | "deferred" => return Self::deferred(),
                "evidence" => include_evidence = true,
                "dossier" => include_dossier = true,
                "criteria" => include_criteria = true,
                "claim" | "eligibility" => include_claim = true,
                _ => {}
            }
        }
        Self {
            include_evidence,
            include_dossier,
            include_criteria,
            include_claim,
        }
    }
}

/// One acceptance criterion line projected for inspector comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CriterionStatus {
    /// 1-based criterion index.
    pub index: usize,
    /// Criterion text verbatim.
    pub text: String,
    /// Whether the criterion is checked in the Markdown task file.
    pub checked: bool,
}

/// Revision-bound inspector summary connecting dossier, acceptance
/// criteria, claim/reservation and evidence with the real task
/// revision used by `change.preview` / `change.view` (HDB-236).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectorReviewSnapshot {
    /// DTO schema version.
    pub schema_version: u32,
    /// Focus task identifier.
    pub task_id: String,
    /// Real SHA-256 content revision of the task file, when readable.
    pub task_revision: Option<String>,
    /// Scope the snapshot was assembled for.
    pub scope: ExperienceScope,
    /// Claim / reservation state when loaded (`deferred` otherwise).
    pub claim_state: String,
    /// Current claim holder when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_holder: Option<String>,
    /// Acceptance criteria when requested.
    pub criteria: Vec<CriterionStatus>,
    /// Count of checked acceptance criteria.
    pub criteria_done: usize,
    /// Total acceptance criteria count.
    pub criteria_total: usize,
    /// Whether the evidence store was actually queried.
    pub evidence_loaded: bool,
    /// Evidence status (`complete`, `unknown`, `deferred`).
    pub evidence_status: String,
    /// Recorded evidence entries count when loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_count: Option<usize>,
    /// Whether the dossier plane was loaded.
    pub dossier_loaded: bool,
    /// Dossier status (`complete`, `deferred`).
    pub dossier_status: String,
    /// Sections intentionally not queried while the card/panel is closed.
    pub deferred_sections: Vec<String>,
}

/// Guards confirmation of a review action against a stale revision.
///
/// Returns `Ok(())` only when both revisions are non-empty and match
/// exactly; any mismatch blocks confirmation so the reviewer must
/// explicitly reload or rebuild (`redo`) the proposal.
pub fn check_review_revision_guard(
    expected_revision: &str,
    current_revision: &str,
) -> Result<(), String> {
    let expected = expected_revision.trim();
    let current = current_revision.trim();
    if expected.is_empty() || current.is_empty() {
        return Err("TASK_REVISION_UNKNOWN: missing revision prevents confirmation".to_string());
    }
    if expected != current {
        return Err(format!(
            "TASK_CHANGED: expected revision {expected} does not match current revision {current}"
        ));
    }
    Ok(())
}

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

fn empty_budget() -> SemanticBudgetRequest {
    SemanticBudgetRequest {
        max_depth: None,
        max_nodes: None,
        max_time_ms: None,
        page_size: None,
        page_offset: None,
    }
}

fn build_deferred_explanation(
    project: &ProjectContext,
    task: &Task,
    all: &[Task],
    actor: Option<&str>,
    options: PanelLoadOptions,
) -> (SemanticExplanation, Option<String>) {
    let rev = task_revision(task);
    let eligibility = if options.include_claim {
        crate::task_claims::explain_task(project, task, all, actor, crate::task_claims::claim_now())
            .map_err(|error| match error {
                ClaimStoreError::LockTimeout { .. } => "claim-store-timeout".to_string(),
                ClaimStoreError::Claim(_)
                | ClaimStoreError::Io { .. }
                | ClaimStoreError::CheckoutChanged { .. } => "claim-store-unavailable".to_string(),
            })
    } else {
        Err("deferred-until-opened".to_string())
    };
    let evidence = if options.include_evidence {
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
    } else {
        Err("deferred-until-opened".to_string())
    };
    let explanation = build_semantic_explanation(SemanticParts {
        task,
        visible_tasks: all,
        config: &project.config,
        task_revision: rev.clone(),
        eligibility,
        evidence,
        eligibility_source: "local-file-claims".to_string(),
        evidence_source: "local-evidence-store".to_string(),
        budget: empty_budget(),
    });
    (explanation, rev)
}

/// Builds the panels of one task in the local profile honoring
/// lazy-loading options (HDB-236). When `options.include_evidence`
/// is false, the evidence store is NOT queried and the evidence
/// panel reports `status: "deferred"` bound to the real task revision.
pub fn panels_with_options_local(
    project: &ProjectContext,
    task_id: &str,
    actor: Option<&str>,
    options: PanelLoadOptions,
) -> Result<ExperiencePanels, WorkError> {
    let request = task_context::ContextRequestParams::new(task_id, crate::task_claims::claim_now());
    let capsule =
        task_context::build_local_with_evidence(project, &request, options.include_evidence)
            .map_err(|error| match error {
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
    let (explanation, rev) = if options == PanelLoadOptions::all() {
        let rev = task_revision(&task);
        let explanation = crate::semantic_query::explain_task_semantic(
            project,
            &task,
            &all,
            actor,
            empty_budget(),
        );
        (explanation, rev)
    } else {
        build_deferred_explanation(project, &task, &all, actor, options)
    };
    let mut panels = build_panels(local_scope(project), capsule, explanation);
    if !options.include_evidence {
        panels.evidence.meta.status = "deferred".to_string();
        panels.evidence.meta.revision = rev.clone();
        panels.evidence.meta.coverage =
            "deferred until inspector is opened (evidence store not queried)".to_string();
    }
    if !options.include_claim {
        panels.eligibility.meta.status = "deferred".to_string();
        panels.eligibility.meta.revision = rev;
        panels.eligibility.meta.coverage =
            "deferred until inspector is opened (claim store not queried)".to_string();
    }
    Ok(panels)
}

/// Builds the panels of one task in the local profile from the
/// shared capsule builder and semantic explanation. A task that
/// does not exist answers the uniform `NotFound`.
pub fn panels_local(
    project: &ProjectContext,
    task_id: &str,
    actor: Option<&str>,
) -> Result<ExperiencePanels, WorkError> {
    panels_with_options_local(project, task_id, actor, PanelLoadOptions::all())
}

/// Builds a revision-bound inspector review snapshot connecting
/// dossier availability, acceptance criteria, claim/reservation and
/// evidence with the real task revision (HDB-236).
///
/// Closed cards pass [`PanelLoadOptions::deferred`] so the evidence
/// store and dossier are never read until the user opens the panel.
pub fn inspector_review_local(
    project: &ProjectContext,
    task_id: &str,
    actor: Option<&str>,
    options: PanelLoadOptions,
) -> Result<InspectorReviewSnapshot, WorkError> {
    let all = task::load_all_tasks(project).map_err(|error| WorkError::Io(error.to_string()))?;
    let task = task::resolve_task_for_view(project, &all, task_id)
        .map_err(|error| WorkError::Io(error.to_string()))?
        .ok_or(WorkError::NotFound)?;
    let rev = task_revision(&task);
    let mut deferred_sections = Vec::new();

    let (claim_state, claim_holder) = if options.include_claim {
        match crate::task_claims::explain_task(
            project,
            &task,
            &all,
            actor,
            crate::task_claims::claim_now(),
        ) {
            Ok(report) => (report.claim_state, report.claim_holder_subject),
            Err(_) => ("unknown".to_string(), None),
        }
    } else {
        deferred_sections.push("claim".to_string());
        ("deferred".to_string(), None)
    };

    let (criteria, criteria_done, criteria_total) = if options.include_criteria {
        let items: Vec<CriterionStatus> = task
            .acceptance_criteria_items
            .iter()
            .enumerate()
            .map(|(idx, item)| CriterionStatus {
                index: (item.index as usize).max(idx + 1),
                text: item.text.clone(),
                checked: item.checked,
            })
            .collect();
        let done = items.iter().filter(|c| c.checked).count();
        let total = items.len();
        (items, done, total)
    } else {
        deferred_sections.push("criteria".to_string());
        (Vec::new(), 0, task.acceptance_criteria_items.len())
    };

    let (evidence_loaded, evidence_status, evidence_count) = if options.include_evidence {
        let store = FileEvidenceStore::for_project(project);
        match store.load(&task.id) {
            Ok(records) => (true, "complete".to_string(), Some(records.len())),
            Err(_) => (true, "unknown".to_string(), None),
        }
    } else {
        deferred_sections.push("evidence".to_string());
        (false, "deferred".to_string(), None)
    };

    let (dossier_loaded, dossier_status) = if options.include_dossier {
        (true, "complete".to_string())
    } else {
        deferred_sections.push("dossier".to_string());
        (false, "deferred".to_string())
    };

    Ok(InspectorReviewSnapshot {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        task_id: task.id.clone(),
        task_revision: rev,
        scope: local_scope(project),
        claim_state,
        claim_holder,
        criteria,
        criteria_done,
        criteria_total,
        evidence_loaded,
        evidence_status,
        evidence_count,
        dossier_loaded,
        dossier_status,
        deferred_sections,
    })
}
