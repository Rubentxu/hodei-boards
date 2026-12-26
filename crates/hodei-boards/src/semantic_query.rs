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

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::time::Instant;

use hodei_boards_backlog::claims::{task_revision, EligibilityReport};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::evidence::artifact_state;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    ArtifactState, CriterionGroup, EvidenceRecord, EvidenceReport, SupportDerivedState,
    PROVIDER_COMPATIBLE_FILE,
};
use serde::Serialize;

/// Hard cap for `maxDepth` (dependency walk depth).
pub const MAX_SEMANTIC_DEPTH: u32 = 5;
/// Hard cap for `maxNodes` (task nodes visited by the walk).
pub const MAX_SEMANTIC_NODES: usize = 200;
/// Hard cap for `maxTimeMs`.
pub const MAX_SEMANTIC_TIME_MS: u64 = 5_000;
/// Hard cap for `pageSize`.
pub const MAX_SEMANTIC_PAGE_SIZE: usize = 50;
/// Default `maxDepth` when the caller does not state one.
pub const DEFAULT_SEMANTIC_DEPTH: u32 = 2;
/// Default `maxNodes` when the caller does not state one.
pub const DEFAULT_SEMANTIC_NODES: usize = 50;
/// Default `maxTimeMs` when the caller does not state one.
pub const DEFAULT_SEMANTIC_TIME_MS: u64 = 1_000;
/// Default `pageSize` when the caller does not state one.
pub const DEFAULT_SEMANTIC_PAGE_SIZE: usize = 20;

/// Caller-requested semantic budget, before clamping.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SemanticBudgetRequest {
    /// Requested dependency-walk depth.
    pub max_depth: Option<u32>,
    /// Requested maximum visited task nodes.
    pub max_nodes: Option<usize>,
    /// Requested wall-clock budget in milliseconds for the walk.
    pub max_time_ms: Option<u64>,
    /// Requested criteria page size.
    pub page_size: Option<usize>,
    /// Requested criteria page offset.
    pub page_offset: Option<usize>,
}

/// Effective budget echoed in the DTO, with clamped field names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticBudget {
    /// Effective maximum walk depth.
    pub max_depth: u32,
    /// Effective maximum visited task nodes.
    pub max_nodes: usize,
    /// Effective walk time budget in milliseconds.
    pub max_time_ms: u64,
    /// Effective criteria page size.
    pub page_size: usize,
    /// Effective criteria page offset.
    pub page_offset: usize,
    /// Requested fields clamped to a hard cap or minimum.
    pub clamped: Vec<&'static str>,
}

fn clamp_budget(request: SemanticBudgetRequest) -> SemanticBudget {
    let mut clamped = Vec::new();
    let mut take = |value: Option<u32>, default: u32, cap: u32, name: &'static str| {
        let value = value.unwrap_or(default);
        let effective = value.min(cap);
        if effective != value {
            clamped.push(name);
        }
        effective
    };
    let max_depth = take(
        request.max_depth,
        DEFAULT_SEMANTIC_DEPTH,
        MAX_SEMANTIC_DEPTH,
        "maxDepth",
    );
    let max_nodes = {
        let value = request.max_nodes.unwrap_or(DEFAULT_SEMANTIC_NODES);
        let effective = value.min(MAX_SEMANTIC_NODES);
        if effective != value {
            clamped.push("maxNodes");
        }
        effective
    };
    let max_time_ms = {
        let value = request.max_time_ms.unwrap_or(DEFAULT_SEMANTIC_TIME_MS);
        let effective = value.min(MAX_SEMANTIC_TIME_MS);
        if effective != value {
            clamped.push("maxTimeMs");
        }
        effective
    };
    let page_size = {
        let value = request.page_size.unwrap_or(DEFAULT_SEMANTIC_PAGE_SIZE);
        let effective = value.clamp(1, MAX_SEMANTIC_PAGE_SIZE);
        if effective != value {
            clamped.push("pageSize");
        }
        effective
    };
    let page_offset = request.page_offset.unwrap_or(0);
    SemanticBudget {
        max_depth,
        max_nodes,
        max_time_ms,
        page_size,
        page_offset,
        clamped,
    }
}

/// One concrete pointer justifying a cause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticReference {
    /// Reference kind: `task`, `criterion`, `evidence-record`,
    /// `hidden-dependency-count`, `claim` or `budget`.
    pub kind: String,
    /// Referenced identifier (never a hidden task identity).
    pub id: String,
}

/// One answer to "why can it not continue" or "what evidence is
/// missing/stale", with its concrete next check when determinable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticCause {
    /// Stable cause code.
    pub code: String,
    /// Pertinent reference justifying the cause.
    pub reference: SemanticReference,
    /// Concrete next check (wait/verify/claim/run/reconcile), when
    /// determinable; `null` otherwise (for example terminal).
    pub next_check: Option<String>,
    /// Epistemic class: `declared`, `observed`, `derived` or
    /// `proposed`.
    pub knowledge_class: String,
    /// Source section identifier.
    pub source: String,
    /// Source revision observed for this cause, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

/// Coverage declaration of one source section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticSection {
    /// Source identifier (for example `local-file-claims`).
    pub source: String,
    /// `complete`, `partial` or `unknown`.
    pub status: String,
    /// Observed task-file revision of this section, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Plain coverage statement (never a server path).
    pub coverage: String,
}

/// Eligibility section: the shared AG-01 report plus causes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticEligibility {
    /// Section coverage declaration.
    pub section: SemanticSection,
    /// `eligible`, `not-eligible` or `unknown`.
    pub verdict: String,
    /// Whether work may continue as claimed-by-asker now.
    pub eligible: bool,
    /// Task status as written.
    pub status: String,
    /// Baseline readiness; never means free.
    pub is_ready: Option<bool>,
    /// Baseline blocked flag.
    pub is_blocked: Option<bool>,
    /// Claim dimension (`unknown` when not composed/readable).
    pub claim_state: String,
    /// Authorization dimension label.
    pub authorization: String,
    /// Freshness dimension label.
    pub freshness: String,
    /// Effective claim provider, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Visible blocking dependency IDs.
    pub visible_blocking_dependencies: Vec<String>,
    /// Hidden-or-missing dependency count (never named).
    pub hidden_or_missing_dependencies: usize,
    /// Claim generation, when a record exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_generation: Option<u64>,
    /// Lease expiry (Unix seconds), when a record exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_expires_at_unix: Option<i64>,
    /// Dependent task IDs emitted within budget.
    pub dependents: Vec<String>,
    /// Total dependent count from the shared report.
    pub dependents_total: usize,
    /// Deterministic reason codes from the shared report.
    pub reasons: Vec<String>,
    /// Shared resume condition, when a report exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_condition: Option<String>,
    /// Per-cause explanations with references and next checks.
    pub causes: Vec<SemanticCause>,
}

/// One artifact locator with its state resolved now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticArtifact {
    /// Locator as recorded (reference only, never copied).
    pub locator: String,
    /// `available`, `unavailable` or `unchecked`.
    pub state: String,
}

/// One support record explained against the current text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticSupport {
    /// Evidence record identifier.
    pub record_id: String,
    /// Derived state (`verified`, `declared`, `available`,
    /// `not-available`, `stale`, `not-run`, `blocked`, `failed`).
    pub derived_state: String,
    /// Epistemic class of the record.
    pub knowledge_class: String,
    /// Producer identity string.
    pub producer: String,
    /// Production method string.
    pub method: String,
    /// Execution result, when the record carries one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// Origin kind (`local` or `imported`).
    pub origin: String,
    /// Record ids this record references.
    pub references: Vec<String>,
    /// Artifacts resolved now.
    pub artifacts: Vec<SemanticArtifact>,
    /// Task revision observed at recording time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
}

/// Minimal summary of a non-support evidence record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticRecordSummary {
    /// Evidence record identifier.
    pub record_id: String,
    /// Record kind (`claim`, `evaluation` or `acceptance`).
    pub kind: String,
    /// Epistemic class of the record.
    pub knowledge_class: String,
    /// Record ids this record references.
    pub references: Vec<String>,
    /// Acceptance confirmation presentation, acceptances only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
}

/// One criterion identity explained: what fulfills it, what is
/// missing or stopped applying, and the concrete next check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticCriterion {
    /// Stable criterion identity (SHA-256 of normalized text).
    pub criterion_hash: String,
    /// Criterion text observed (current or newest snapshot).
    pub criterion_text: String,
    /// Current presentation number, when still in the text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_index: Option<u32>,
    /// Whether this identity left the current text (history).
    pub historical: bool,
    /// Aggregate status: a derived support state, `missing` when
    /// no support is recorded, or `verified` when fulfilled.
    pub status: String,
    /// True only when a verified pass support applies now.
    pub fulfilled_by_verified_support: bool,
    /// Support records with derived states and artifacts.
    pub supports: Vec<SemanticSupport>,
    /// Affirmation records bound to this identity.
    pub claims: Vec<SemanticRecordSummary>,
    /// Relevance evaluations bound to this identity.
    pub evaluations: Vec<SemanticRecordSummary>,
    /// Acceptance decisions bound to this identity.
    pub acceptances: Vec<SemanticRecordSummary>,
    /// Why evidence is missing/stale/not verifying, per support.
    pub causes: Vec<SemanticCause>,
}

/// Criteria pagination metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticPagination {
    /// Effective page size.
    pub page_size: usize,
    /// Effective page offset.
    pub page_offset: usize,
    /// Total current criteria, when the section is known.
    pub total_criteria: Option<usize>,
    /// Current criteria returned in this page.
    pub returned_criteria: usize,
    /// More current criteria exist beyond this page.
    pub has_more: bool,
    /// Offset of the next page, when `hasMore`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    /// Historical criterion groups preserved in full.
    pub historical_criteria: usize,
}

/// Evidence section: per-criterion status plus coverage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticEvidence {
    /// Section coverage declaration.
    pub section: SemanticSection,
    /// Current criteria in this page.
    pub criteria: Vec<SemanticCriterion>,
    /// Historical identities no longer in the text.
    pub historical: Vec<SemanticCriterion>,
    /// Pagination over current criteria.
    pub pagination: SemanticPagination,
    /// Section-level causes (for example store unavailable).
    pub causes: Vec<SemanticCause>,
}

/// One typed relation keeping type, source, revision, knowledge
/// class and supports. Same-endpoint relations of different types
/// are never merged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticRelation {
    /// Existing relation type (`task-dependency`,
    /// `eligibility-blocking`, `task-dependent`,
    /// `task-has-criterion`, `evidence-support-for-criterion`,
    /// `evidence-claim-references-support`,
    /// `evidence-evaluation-references-support`,
    /// `evidence-acceptance-references-support`,
    /// `evidence-support-references-record`).
    pub relation_type: String,
    /// Origin node (`task:<id>`, `evidence:<id>`, `criterion:<hash>`).
    pub from_node: String,
    /// Target node, same node spelling.
    pub to_node: String,
    /// Source that declares or derives the relation.
    pub source: String,
    /// Revision observed for the declaring source, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// `declared`, `observed`, `derived` or `proposed`.
    pub knowledge_class: String,
    /// Supporting record ids or artifact locators.
    pub supports: Vec<String>,
}

/// Bounded work-graph section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticGraph {
    /// Section coverage declaration.
    pub section: SemanticSection,
    /// Task nodes visited within budget, sorted.
    pub nodes: Vec<String>,
    /// Typed relations emitted within budget, sorted.
    pub relations: Vec<SemanticRelation>,
    /// Task nodes visited by the dependency walk.
    pub visited_task_nodes: usize,
    /// Hidden-or-missing dependencies met by the walk (counted).
    pub hidden_or_missing_dependencies: usize,
    /// Depth budget stopped an expansion with edges remaining.
    pub truncated_depth: bool,
    /// Node budget stopped a visit with work remaining.
    pub truncated_nodes: bool,
    /// Time budget stopped the walk.
    pub truncated_time: bool,
    /// Budget causes, when any truncation happened.
    pub causes: Vec<SemanticCause>,
}

/// Top-level semantic explanation DTO shared by every surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticExplanation {
    /// DTO schema version.
    pub schema_version: u32,
    /// Focus task identifier.
    pub task_id: String,
    /// Focus task status as written.
    pub status: String,
    /// Observed focus task-file revision (SHA-256), when readable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
    /// Effective budget applied to this answer.
    pub budget: SemanticBudget,
    /// Why work cannot continue, or that it may claim now.
    pub eligibility: SemanticEligibility,
    /// What evidence is missing or stopped applying, per criterion.
    pub evidence: SemanticEvidence,
    /// Bounded typed relations justifying the answer.
    pub graph: SemanticGraph,
    /// True when any section is partial/unknown or truncated.
    pub partial: bool,
    /// The DTO never asserts a cross-source atomic snapshot.
    pub global_atomic_snapshot: bool,
    /// Querying never mutates work.
    pub mutates_work: bool,
    /// A graph suggestion never reserves or authorizes.
    pub suggestion_does_not_reserve: bool,
    /// Concrete next checks in deterministic order, deduplicated.
    pub next_checks: Vec<String>,
}

/// Evidence report plus the root used to resolve its locators.
#[derive(Debug, Clone)]
pub struct EvidenceBundle {
    /// Derived evidence report from the AG-03 builder.
    pub report: EvidenceReport,
    /// Root against which artifact locators resolve now.
    pub artifact_root: PathBuf,
}

/// Composed parts for [`build_semantic_explanation`]. Callers that
/// already hold a shared eligibility report (hosted profile) pass
/// it here; local callers use [`explain_task_semantic`], which
/// composes both shared use cases itself. Errors are sanitized
/// section codes, never server paths.
pub struct SemanticParts<'a> {
    /// Focus task (already visibility-checked by the caller).
    pub task: &'a Task,
    /// Visible corpus (hosted callers pass the filtered corpus).
    pub visible_tasks: &'a [Task],
    /// Project configuration.
    pub config: &'a BacklogConfig,
    /// Observed focus revision, when readable.
    pub task_revision: Option<String>,
    /// Shared eligibility report, or a sanitized section code.
    pub eligibility: Result<EligibilityReport, String>,
    /// Evidence bundle, or a sanitized section code.
    pub evidence: Result<EvidenceBundle, String>,
    /// Eligibility section source identifier.
    pub eligibility_source: String,
    /// Evidence section source identifier.
    pub evidence_source: String,
    /// Requested budget (clamped inside the builder).
    pub budget: SemanticBudgetRequest,
}

fn cause(
    code: &str,
    kind: &str,
    id: String,
    next_check: Option<String>,
    knowledge_class: &str,
    source: &str,
    revision: &Option<String>,
) -> SemanticCause {
    SemanticCause {
        code: code.to_string(),
        reference: SemanticReference {
            kind: kind.to_string(),
            id,
        },
        next_check,
        knowledge_class: knowledge_class.to_string(),
        source: source.to_string(),
        revision: revision.clone(),
    }
}

fn task_cause(
    code: &str,
    task_id: &str,
    next_check: Option<String>,
    knowledge_class: &str,
    source: &str,
    revision: &Option<String>,
) -> SemanticCause {
    cause(
        code,
        "task",
        task_id.to_string(),
        next_check,
        knowledge_class,
        source,
        revision,
    )
}

fn eligibility_causes(
    report: &EligibilityReport,
    source: &str,
    revision: &Option<String>,
    dependents_emitted: usize,
) -> Vec<SemanticCause> {
    let task_id = &report.task_id;
    let resume = report.resume_condition.clone();
    let mut causes = Vec::new();
    for reason in &report.reasons {
        let mapped = match reason.as_str() {
            "terminal-or-archived" => Some(task_cause(
                reason, task_id, None, "derived", source, revision,
            )),
            "blocked-by-dependencies" => {
                let next = if !report.visible_blocking_dependencies.is_empty() {
                    Some(format!(
                        "finish blocking dependencies {} first, then re-query {task_id}",
                        report.visible_blocking_dependencies.join(", ")
                    ))
                } else {
                    Some(resume.clone())
                };
                Some(task_cause(reason, task_id, next, "derived", source, revision))
            }
            "dependencies-resolved" => {
                let next = if report.eligible {
                    Some(format!(
                        "claim {task_id} under a confirmed claim before mutating"
                    ))
                } else {
                    Some(resume.clone())
                };
                Some(task_cause(reason, task_id, next, "derived", source, revision))
            }
            "status-not-initial" => Some(task_cause(
                reason,
                task_id,
                Some(format!(
                    "move {task_id} from status '{}' to its initial status, then re-query",
                    report.status
                )),
                "derived",
                source,
                revision,
            )),
            "hidden-or-missing-dependencies" => Some(cause(
                reason,
                "hidden-dependency-count",
                report.hidden_or_missing_dependencies.to_string(),
                Some(format!(
                    "resolve visibility or restore the {} hidden-or-missing dependency record(s) of {task_id} and re-query; they are counted, not named",
                    report.hidden_or_missing_dependencies
                )),
                "derived",
                source,
                revision,
            )),
            "not-authorized" => Some(task_cause(
                reason,
                task_id,
                Some(format!("obtain write authorization for {task_id}, then re-query")),
                "derived",
                source,
                revision,
            )),
            "local-profile-unverified" => Some(task_cause(
                reason,
                task_id,
                Some(
                    "re-query in a profile with a verified authorization verdict for the authorization dimension"
                        .to_string(),
                ),
                "declared",
                source,
                revision,
            )),
            "authorized" => None,
            "held-by-other" => {
                let next = match report.lease_expires_at_unix {
                    Some(expires) => format!(
                        "wait for the confirmed reservation of {task_id} (generation {}) to be released or expire at unix {expires}, then claim",
                        report.claim_generation.map_or_else(|| "?".to_string(), |g| g.to_string())
                    ),
                    None => resume.clone(),
                };
                Some(task_cause(reason, task_id, Some(next), "derived", source, revision))
            }
            "held-by-you" => Some(task_cause(
                reason,
                task_id,
                Some(format!("confirm the held reservation of {task_id} before mutating")),
                "derived",
                source,
                revision,
            )),
            "no-confirmed-reservation" | "reservation-released" => {
                if report.eligible {
                    Some(task_cause(
                        reason,
                        task_id,
                        Some(format!("claim {task_id} before mutating")),
                        "derived",
                        source,
                        revision,
                    ))
                } else {
                    None
                }
            }
            "lease-expired" => Some(task_cause(
                reason,
                task_id,
                Some(format!("claim {task_id} again under a new generation before mutating")),
                "derived",
                source,
                revision,
            )),
            "quarantined-unresolved-operations" => Some(task_cause(
                reason,
                task_id,
                Some(format!("reconcile unresolved operations for {task_id} before any successor claim")),
                "derived",
                source,
                revision,
            )),
            "reservation-unknown" => Some(task_cause(
                reason,
                task_id,
                Some(format!("compose the effective claim provider for {task_id} and re-query; the reservation is unknown, not free")),
                "derived",
                source,
                revision,
            )),
            "canonical-revision-moved" => Some(task_cause(
                reason,
                task_id,
                Some(format!("re-read the canonical revision of {task_id} and re-claim")),
                "derived",
                source,
                revision,
            )),
            other => Some(task_cause(other, task_id, Some(resume.clone()), "derived", source, revision)),
        };
        if let Some(mapped) = mapped {
            causes.push(mapped);
        }
    }
    if report.dependents_count > dependents_emitted {
        causes.push(task_cause(
            "dependent-budget-truncated",
            task_id,
            Some(format!(
                "re-query {task_id} with a larger maxNodes budget to list all {} dependents",
                report.dependents_count
            )),
            "derived",
            source,
            revision,
        ));
    }
    causes
}

fn summarize(record: &EvidenceRecord, confirmation: Option<String>) -> SemanticRecordSummary {
    SemanticRecordSummary {
        record_id: record.id.clone(),
        kind: record.kind.as_str().to_string(),
        knowledge_class: record.knowledge_class.as_str().to_string(),
        references: record.references.clone(),
        confirmation,
    }
}

fn aggregate_status(group: &CriterionGroup, historical: bool) -> String {
    if historical {
        return SupportDerivedState::Stale.as_str().to_string();
    }
    if group.fulfilled_by_verified_support {
        return SupportDerivedState::Verified.as_str().to_string();
    }
    if group.supports.is_empty() {
        return "missing".to_string();
    }
    for wanted in [
        SupportDerivedState::Available,
        SupportDerivedState::Declared,
        SupportDerivedState::Failed,
        SupportDerivedState::Blocked,
        SupportDerivedState::NotRun,
        SupportDerivedState::NotAvailable,
        SupportDerivedState::Stale,
        SupportDerivedState::StaleRevision,
        SupportDerivedState::NeedsRevalidation,
    ] {
        if group
            .supports
            .iter()
            .any(|support| support.derived_state == wanted)
        {
            return wanted.as_str().to_string();
        }
    }
    "missing".to_string()
}

fn explain_criterion(
    group: &CriterionGroup,
    historical: bool,
    task_id: &str,
    source: &str,
    revision: &Option<String>,
    artifact_root: &std::path::Path,
) -> SemanticCriterion {
    let hash = &group.criterion_hash;
    let mut causes = Vec::new();
    if historical {
        causes.push(cause(
            "evidence-stale",
            "criterion",
            hash.clone(),
            Some(format!(
                "record new support bound to the current criterion text of {task_id}; historical evidence for {hash} is preserved and not reassigned"
            )),
            "derived",
            source,
            revision,
        ));
    } else if group.supports.is_empty() {
        causes.push(cause(
            "evidence-missing",
            "criterion",
            hash.clone(),
            Some(format!(
                "record support evidence for criterion {hash} of {task_id} (executed or honestly declared) and re-query"
            )),
            "derived",
            source,
            revision,
        ));
    }
    let mut supports = Vec::with_capacity(group.supports.len());
    for support in &group.supports {
        let record = &support.record;
        let state = support.derived_state;
        let artifacts: Vec<SemanticArtifact> = record
            .artifacts
            .iter()
            .map(|locator| {
                let resolved = artifact_state(artifact_root, locator);
                SemanticArtifact {
                    locator: locator.clone(),
                    state: match resolved {
                        ArtifactState::Available => "available".to_string(),
                        ArtifactState::Unavailable => "unavailable".to_string(),
                        ArtifactState::Unchecked => "unchecked".to_string(),
                    },
                }
            })
            .collect();
        let knowledge = record.knowledge_class.as_str();
        let ref_cause = |code: &str, next: String| {
            cause(
                code,
                "evidence-record",
                record.id.clone(),
                Some(next),
                knowledge,
                source,
                revision,
            )
        };
        match state {
            SupportDerivedState::Verified | SupportDerivedState::Stale => {}
            SupportDerivedState::StaleRevision => causes.push(ref_cause(
                "support-stale-revision",
                format!(
                    "re-run support {} against the current task and code revisions for criterion {hash}; the stale-revision support accredits nothing current",
                    record.id
                ),
            )),
            SupportDerivedState::NeedsRevalidation => causes.push(ref_cause(
                "support-needs-revalidation",
                format!(
                    "re-run support {} against the rewritten code revision for criterion {hash}; the needs-revalidation support accredits nothing current",
                    record.id
                ),
            )),
            SupportDerivedState::Declared => causes.push(ref_cause(
                "support-declared-not-verified",
                format!(
                    "execute support {} locally or keep it declared; only a verified pass fulfills criterion {hash}",
                    record.id
                ),
            )),
            SupportDerivedState::Available => causes.push(ref_cause(
                "support-available-not-verified",
                format!(
                    "verify support {} by local execution or re-evaluation; availability alone does not fulfill criterion {hash}",
                    record.id
                ),
            )),
            SupportDerivedState::NotAvailable => {
                let missing: Vec<String> = artifacts
                    .iter()
                    .filter(|artifact| artifact.state == "unavailable")
                    .map(|artifact| artifact.locator.clone())
                    .collect();
                let where_text = if missing.is_empty() {
                    "its artifact".to_string()
                } else {
                    format!("artifact(s) {}", missing.join(", "))
                };
                causes.push(ref_cause(
                    "support-artifact-unavailable",
                    format!(
                        "restore {where_text} in its owning source or re-run support {} for criterion {hash}; other supports, if any, are unaffected",
                        record.id
                    ),
                ));
            }
            SupportDerivedState::Failed => causes.push(ref_cause(
                "support-failed",
                format!("fix the cause and re-run support {} for criterion {hash}", record.id),
            )),
            SupportDerivedState::NotRun => causes.push(ref_cause(
                "support-not-run",
                format!("run support {} for criterion {hash} and re-query", record.id),
            )),
            SupportDerivedState::Blocked => causes.push(ref_cause(
                "support-blocked",
                format!("unblock and run support {} for criterion {hash}", record.id),
            )),
        }
        supports.push(SemanticSupport {
            record_id: record.id.clone(),
            derived_state: state.as_str().to_string(),
            knowledge_class: knowledge.to_string(),
            producer: record.producer.clone(),
            method: record.method.clone(),
            result: record.result.map(|result| result.as_str().to_string()),
            origin: record.origin.as_str().to_string(),
            references: record.references.clone(),
            artifacts,
            task_revision: record.task_revision.clone(),
        });
    }
    SemanticCriterion {
        criterion_hash: hash.clone(),
        criterion_text: group.criterion_text.clone(),
        current_index: group.current_index,
        historical,
        status: aggregate_status(group, historical),
        fulfilled_by_verified_support: group.fulfilled_by_verified_support,
        supports,
        claims: group
            .claims
            .iter()
            .map(|record| summarize(record, None))
            .collect(),
        evaluations: group
            .evaluations
            .iter()
            .map(|record| summarize(record, None))
            .collect(),
        acceptances: group
            .acceptances
            .iter()
            .map(|view| summarize(&view.record, Some(view.confirmation.as_str().to_string())))
            .collect(),
        causes,
    }
}

impl SemanticBudgetRequest {
    /// Builds a request from signed surface values; negative or
    /// absent values fall back to defaults inside the builder.
    #[must_use]
    pub fn from_i64s(
        max_depth: Option<i64>,
        max_nodes: Option<i64>,
        max_time_ms: Option<i64>,
        page_size: Option<i64>,
        page_offset: Option<i64>,
    ) -> Self {
        fn non_negative(value: Option<i64>) -> Option<u64> {
            value.filter(|value| *value >= 0).map(|value| value as u64)
        }
        Self {
            max_depth: non_negative(max_depth).map(|value| value.min(u64::from(u32::MAX)) as u32),
            max_nodes: non_negative(max_nodes).map(|value| value as usize),
            max_time_ms: non_negative(max_time_ms),
            page_size: non_negative(page_size).map(|value| value as usize),
            page_offset: non_negative(page_offset).map(|value| value as usize),
        }
    }
}

/// Derives the backlog directory of a task from its file path
/// (`<backlog>/tasks/<file>.md`, archived variants included).
/// Returns `None` when the layout does not match.
#[must_use]
pub fn backlog_path_for_task(task: &Task) -> Option<PathBuf> {
    let file = task.file_path.as_deref()?;
    for ancestor in file.ancestors() {
        if ancestor.file_name().is_some_and(|name| name == "tasks") {
            let parent = ancestor.parent()?;
            if parent.file_name().is_some_and(|name| name == "archive") {
                return parent.parent().map(std::path::Path::to_path_buf);
            }
            return Some(parent.to_path_buf());
        }
    }
    None
}

struct WalkOutcome {
    visited: BTreeSet<String>,
    relations: Vec<SemanticRelation>,
    dependents_emitted: Vec<String>,
    hidden_or_missing: usize,
    truncated_depth: bool,
    truncated_nodes: bool,
    truncated_time: bool,
}

fn time_exhausted(started: Instant, budget: &SemanticBudget) -> bool {
    budget.max_time_ms == 0
        || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX) > budget.max_time_ms
}

fn find_visible<'a>(visible: &'a [Task], id: &str, prefix: &str) -> Option<&'a Task> {
    let matches: Vec<&Task> = visible
        .iter()
        .filter(|candidate| task::task_ids_equal(id, &candidate.id, prefix))
        .collect();
    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

fn walk_graph(
    parts_task: &Task,
    visible: &[Task],
    config: &BacklogConfig,
    budget: &SemanticBudget,
    report: Option<&EligibilityReport>,
    eligibility_source: &str,
    focus_revision: &Option<String>,
) -> WalkOutcome {
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut outcome = WalkOutcome {
        visited: BTreeSet::new(),
        relations: Vec::new(),
        dependents_emitted: Vec::new(),
        hidden_or_missing: 0,
        truncated_depth: false,
        truncated_nodes: false,
        truncated_time: false,
    };
    if budget.max_nodes == 0 {
        outcome.truncated_nodes = true;
        return outcome;
    }
    let started = Instant::now();
    outcome.visited.insert(parts_task.id.clone());
    let mut queue: VecDeque<(String, u32)> = VecDeque::new();
    queue.push_back((parts_task.id.clone(), 0));
    'walk: while let Some((current_id, depth)) = queue.pop_front() {
        if time_exhausted(started, budget) {
            outcome.truncated_time = true;
            break;
        }
        let Some(current) = find_visible(visible, &current_id, &prefix)
            .or_else(|| visible.iter().find(|candidate| candidate.id == current_id))
        else {
            continue;
        };
        // Resolve dependencies once; hidden ones are counted only.
        let mut resolved: Vec<String> = Vec::new();
        let mut has_unresolved = false;
        for dependency in &current.dependencies {
            match find_visible(visible, dependency, &prefix) {
                Some(found) => {
                    if !resolved.contains(&found.id) {
                        resolved.push(found.id.clone());
                    }
                }
                None => {
                    outcome.hidden_or_missing += 1;
                    has_unresolved = true;
                }
            }
        }
        resolved.sort_by(|left, right| task::compare_task_ids(left, right));
        if depth >= budget.max_depth {
            if !resolved.is_empty() || has_unresolved {
                outcome.truncated_depth = true;
            }
            continue;
        }
        if current.dependencies.is_empty() {
            continue;
        }
        for dependency_id in resolved {
            if time_exhausted(started, budget) {
                outcome.truncated_time = true;
                break 'walk;
            }
            outcome.relations.push(SemanticRelation {
                relation_type: "task-dependency".to_string(),
                from_node: format!("task:{current_id}"),
                to_node: format!("task:{dependency_id}"),
                source: "task-file".to_string(),
                revision: task_revision(current),
                knowledge_class: "declared".to_string(),
                supports: Vec::new(),
            });
            if !outcome.visited.contains(&dependency_id) {
                if outcome.visited.len() >= budget.max_nodes {
                    outcome.truncated_nodes = true;
                    continue;
                }
                outcome.visited.insert(dependency_id.clone());
                queue.push_back((dependency_id, depth + 1));
            }
        }
    }
    if let Some(report) = report {
        for dependent_id in &report.dependents {
            if time_exhausted(started, budget) {
                outcome.truncated_time = true;
                break;
            }
            outcome.relations.push(SemanticRelation {
                relation_type: "task-dependent".to_string(),
                from_node: format!("task:{}", parts_task.id),
                to_node: format!("task:{dependent_id}"),
                source: eligibility_source.to_string(),
                revision: focus_revision.clone(),
                knowledge_class: "derived".to_string(),
                supports: Vec::new(),
            });
            outcome.dependents_emitted.push(dependent_id.clone());
            if !outcome.visited.contains(dependent_id) {
                if outcome.visited.len() >= budget.max_nodes {
                    outcome.truncated_nodes = true;
                    // The relation above stays visible; drop this
                    // dependent from the emitted list to keep the
                    // emitted count honest about listing.
                    outcome.dependents_emitted.pop();
                    outcome.relations.pop();
                    break;
                }
                outcome.visited.insert(dependent_id.clone());
            }
        }
    }
    outcome
}

/// Builds the shared semantic explanation DTO from composed parts.
/// Deterministic for the same inputs: no wall-clock or measured
/// duration enters the DTO, so UI/API and MCP answers are identical
/// for the same focus, revisions, budget and authorized context.
#[must_use]
pub fn build_semantic_explanation(parts: SemanticParts<'_>) -> SemanticExplanation {
    let task = parts.task;
    let budget = clamp_budget(parts.budget);
    let focus_revision = parts.task_revision.clone();
    let report_ref = parts.eligibility.as_ref().ok();
    let walk = walk_graph(
        task,
        parts.visible_tasks,
        parts.config,
        &budget,
        report_ref,
        &parts.eligibility_source,
        &focus_revision,
    );

    // Eligibility section.
    let eligibility = match &parts.eligibility {
        Ok(report) => {
            let truncated_dependents =
                report.dependents_count > walk.dependents_emitted.len();
            let (status, coverage) = if truncated_dependents {
                (
                    "partial".to_string(),
                    format!(
                        "answered by {}; dependent listing truncated by the node budget",
                        parts.eligibility_source
                    ),
                )
            } else {
                (
                    "complete".to_string(),
                    format!(
                        "complete from {} for the visible corpus",
                        parts.eligibility_source
                    ),
                )
            };
            SemanticEligibility {
                section: SemanticSection {
                    source: parts.eligibility_source.clone(),
                    status,
                    revision: focus_revision.clone(),
                    coverage,
                },
                verdict: if report.eligible {
                    "eligible".to_string()
                } else {
                    "not-eligible".to_string()
                },
                eligible: report.eligible,
                status: report.status.clone(),
                is_ready: Some(report.is_ready),
                is_blocked: Some(report.is_blocked),
                claim_state: report.claim_state.clone(),
                authorization: report.authorization.clone(),
                freshness: report.freshness.clone(),
                provider: Some(report.provider.clone()),
                visible_blocking_dependencies: report.visible_blocking_dependencies.clone(),
                hidden_or_missing_dependencies: report.hidden_or_missing_dependencies,
                claim_generation: report.claim_generation,
                lease_expires_at_unix: report.lease_expires_at_unix,
                dependents: walk.dependents_emitted.clone(),
                dependents_total: report.dependents_count,
                reasons: report.reasons.clone(),
                resume_condition: Some(report.resume_condition.clone()),
                causes: eligibility_causes(
                    report,
                    &parts.eligibility_source,
                    &focus_revision,
                    walk.dependents_emitted.len(),
                ),
            }
        }
        Err(code) => SemanticEligibility {
            section: SemanticSection {
                source: parts.eligibility_source.clone(),
                status: "unknown".to_string(),
                revision: focus_revision.clone(),
                coverage: format!(
                    "unknown: {code}; eligibility and reservation are not proved absent"
                ),
            },
            verdict: "unknown".to_string(),
            eligible: false,
            status: task.status.clone(),
            is_ready: None,
            is_blocked: None,
            claim_state: "unknown".to_string(),
            authorization: "unknown".to_string(),
            freshness: "unknown".to_string(),
            provider: Some(PROVIDER_COMPATIBLE_FILE.to_string()),
            visible_blocking_dependencies: Vec::new(),
            hidden_or_missing_dependencies: 0,
            claim_generation: None,
            lease_expires_at_unix: None,
            dependents: Vec::new(),
            dependents_total: 0,
            reasons: Vec::new(),
            resume_condition: None,
            causes: vec![task_cause(
                "reservation-unknown",
                &task.id,
                Some(format!(
                    "repair or compose the claim provider for {} ({code}) and re-query; the reservation is unknown, not free",
                    task.id
                )),
                "derived",
                &parts.eligibility_source,
                &focus_revision,
            )],
        },
    };

    // Evidence section.
    let (evidence, explained_page, explained_historical) = match &parts.evidence {
        Ok(bundle) => {
            let total = bundle.report.criteria.len();
            let start = budget.page_offset.min(total);
            let end = (start + budget.page_size).min(total);
            let page: Vec<SemanticCriterion> = bundle.report.criteria[start..end]
                .iter()
                .map(|group| {
                    explain_criterion(
                        group,
                        false,
                        &task.id,
                        &parts.evidence_source,
                        &focus_revision,
                        &bundle.artifact_root,
                    )
                })
                .collect();
            let historical: Vec<SemanticCriterion> = bundle
                .report
                .historical
                .iter()
                .map(|group| {
                    explain_criterion(
                        group,
                        true,
                        &task.id,
                        &parts.evidence_source,
                        &focus_revision,
                        &bundle.artifact_root,
                    )
                })
                .collect();
            let has_more = end < total;
            let section_status = "complete".to_string();
            let evidence = SemanticEvidence {
                section: SemanticSection {
                    source: parts.evidence_source.clone(),
                    status: section_status,
                    revision: bundle
                        .report
                        .task_revision
                        .clone()
                        .or_else(|| focus_revision.clone()),
                    coverage: format!(
                        "complete from {} for this task (absence of support is proved only within this complete section)",
                        parts.evidence_source
                    ),
                },
                criteria: page.clone(),
                historical: historical.clone(),
                pagination: SemanticPagination {
                    page_size: budget.page_size,
                    page_offset: budget.page_offset,
                    total_criteria: Some(total),
                    returned_criteria: page.len(),
                    has_more,
                    next_offset: if has_more { Some(end) } else { None },
                    historical_criteria: historical.len(),
                },
                causes: Vec::new(),
            };
            (evidence, page, historical)
        }
        Err(code) => {
            let evidence = SemanticEvidence {
                section: SemanticSection {
                    source: parts.evidence_source.clone(),
                    status: "unknown".to_string(),
                    revision: focus_revision.clone(),
                    coverage: format!(
                        "unknown: {code}; absence of evidence is not proved"
                    ),
                },
                criteria: Vec::new(),
                historical: Vec::new(),
                pagination: SemanticPagination {
                    page_size: budget.page_size,
                    page_offset: budget.page_offset,
                    total_criteria: None,
                    returned_criteria: 0,
                    has_more: false,
                    next_offset: None,
                    historical_criteria: 0,
                },
                causes: vec![task_cause(
                    code,
                    &task.id,
                    Some(format!(
                        "restore the evidence store for {} ({code}) and re-query; unknown evidence is not absent evidence",
                        task.id
                    )),
                    "derived",
                    &parts.evidence_source,
                    &focus_revision,
                )],
            };
            (evidence, Vec::new(), Vec::new())
        }
    };

    // Graph assembly: walk relations, derived blocking relations
    // (same endpoints, different type — never merged), then the
    // evidence relations of the explained criteria.
    let mut relations = walk.relations;
    if let Ok(report) = &parts.eligibility {
        for blocking_id in &report.visible_blocking_dependencies {
            relations.push(SemanticRelation {
                relation_type: "eligibility-blocking".to_string(),
                from_node: format!("task:{}", task.id),
                to_node: format!("task:{blocking_id}"),
                source: parts.eligibility_source.clone(),
                revision: focus_revision.clone(),
                knowledge_class: "derived".to_string(),
                supports: Vec::new(),
            });
        }
    }
    for criterion in explained_page.iter().chain(explained_historical.iter()) {
        let criterion_node = format!("criterion:{}", criterion.criterion_hash);
        relations.push(SemanticRelation {
            relation_type: "task-has-criterion".to_string(),
            from_node: format!("task:{}", task.id),
            to_node: criterion_node.clone(),
            source: "task-file".to_string(),
            revision: focus_revision.clone(),
            knowledge_class: "declared".to_string(),
            supports: Vec::new(),
        });
        for support in &criterion.supports {
            relations.push(SemanticRelation {
                relation_type: "evidence-support-for-criterion".to_string(),
                from_node: format!("evidence:{}", support.record_id),
                to_node: criterion_node.clone(),
                source: parts.evidence_source.clone(),
                revision: support
                    .task_revision
                    .clone()
                    .or_else(|| focus_revision.clone()),
                knowledge_class: support.knowledge_class.clone(),
                supports: support
                    .artifacts
                    .iter()
                    .map(|artifact| artifact.locator.clone())
                    .collect(),
            });
            for reference in &support.references {
                relations.push(SemanticRelation {
                    relation_type: "evidence-support-references-record".to_string(),
                    from_node: format!("evidence:{}", support.record_id),
                    to_node: format!("evidence:{reference}"),
                    source: parts.evidence_source.clone(),
                    revision: support.task_revision.clone(),
                    knowledge_class: support.knowledge_class.clone(),
                    supports: vec![reference.clone()],
                });
            }
        }
        for (summary, relation_type) in criterion
            .claims
            .iter()
            .map(|record| (record, "evidence-claim-references-support"))
            .chain(
                criterion
                    .evaluations
                    .iter()
                    .map(|record| (record, "evidence-evaluation-references-support")),
            )
            .chain(
                criterion
                    .acceptances
                    .iter()
                    .map(|record| (record, "evidence-acceptance-references-support")),
            )
        {
            for reference in &summary.references {
                relations.push(SemanticRelation {
                    relation_type: relation_type.to_string(),
                    from_node: format!("evidence:{}", summary.record_id),
                    to_node: format!("evidence:{reference}"),
                    source: parts.evidence_source.clone(),
                    revision: focus_revision.clone(),
                    knowledge_class: summary.knowledge_class.clone(),
                    supports: vec![reference.clone()],
                });
            }
        }
    }
    relations.sort_by(|left, right| {
        left.relation_type
            .cmp(&right.relation_type)
            .then_with(|| left.from_node.cmp(&right.from_node))
            .then_with(|| left.to_node.cmp(&right.to_node))
            .then_with(|| left.knowledge_class.cmp(&right.knowledge_class))
    });
    relations.dedup();

    let mut graph_causes = Vec::new();
    if walk.truncated_depth {
        graph_causes.push(cause(
            "depth-budget-exhausted",
            "budget",
            format!("maxDepth:{}", budget.max_depth),
            Some(format!(
                "re-query {} with a larger maxDepth budget to expand its dependency chain",
                task.id
            )),
            "derived",
            "task-file",
            &focus_revision,
        ));
    }
    if walk.truncated_nodes {
        graph_causes.push(cause(
            "node-budget-exhausted",
            "budget",
            format!("maxNodes:{}", budget.max_nodes),
            Some(format!(
                "re-query {} with a larger maxNodes budget; unvisited nodes are truncated, not absent",
                task.id
            )),
            "derived",
            "task-file",
            &focus_revision,
        ));
    }
    if walk.truncated_time {
        graph_causes.push(cause(
            "time-budget-exhausted",
            "budget",
            format!("maxTimeMs:{}", budget.max_time_ms),
            Some(format!(
                "re-query {} with a larger maxTimeMs budget; unexplored edges are not proved absent",
                task.id
            )),
            "derived",
            "task-file",
            &focus_revision,
        ));
    }
    let graph_truncated = walk.truncated_depth || walk.truncated_nodes || walk.truncated_time;
    let graph = SemanticGraph {
        section: SemanticSection {
            source: "task-file".to_string(),
            status: if graph_truncated || walk.hidden_or_missing > 0 {
                "partial".to_string()
            } else {
                "complete".to_string()
            },
            revision: focus_revision.clone(),
            coverage: if graph_truncated {
                "bounded walk truncated by budget; missing edges are not proved absent".to_string()
            } else if walk.hidden_or_missing > 0 {
                format!(
                    "complete for the visible corpus; {} hidden-or-missing dependencies counted, not named",
                    walk.hidden_or_missing
                )
            } else {
                "complete for the visible corpus within budget".to_string()
            },
        },
        nodes: walk.visited.iter().cloned().collect(),
        relations,
        visited_task_nodes: walk.visited.len(),
        hidden_or_missing_dependencies: walk.hidden_or_missing,
        truncated_depth: walk.truncated_depth,
        truncated_nodes: walk.truncated_nodes,
        truncated_time: walk.truncated_time,
        causes: graph_causes,
    };

    let partial = eligibility.section.status != "complete"
        || evidence.section.status != "complete"
        || graph.section.status != "complete"
        || evidence.pagination.has_more;
    let mut next_checks: Vec<String> = Vec::new();
    let mut push_check = |check: &Option<String>| {
        if let Some(check) = check {
            if !next_checks.contains(check) {
                next_checks.push(check.clone());
            }
        }
    };
    for item in eligibility.causes.iter() {
        push_check(&item.next_check);
    }
    for item in evidence.causes.iter() {
        push_check(&item.next_check);
    }
    for criterion in explained_page.iter().chain(explained_historical.iter()) {
        for item in &criterion.causes {
            push_check(&item.next_check);
        }
    }
    for item in &graph.causes {
        push_check(&item.next_check);
    }

    SemanticExplanation {
        schema_version: 1,
        task_id: task.id.clone(),
        status: task.status.clone(),
        task_revision: focus_revision,
        budget,
        eligibility,
        evidence,
        graph,
        partial,
        global_atomic_snapshot: false,
        mutates_work: false,
        suggestion_does_not_reserve: true,
        next_checks,
    }
}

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

/// Plain-text form of a semantic explanation.
#[must_use]
pub fn render_semantic_plain(explanation: &SemanticExplanation) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Task {} ({}) revision {}\n",
        explanation.task_id,
        explanation.status,
        explanation.task_revision.as_deref().unwrap_or("-")
    ));
    out.push_str(&format!(
        "Partial: {} (global atomic snapshot: {})\n",
        explanation.partial, explanation.global_atomic_snapshot
    ));
    let eligibility = &explanation.eligibility;
    out.push_str(&format!(
        "Eligibility: {} (section {}, claim {}, authorization {}, freshness {})\n",
        eligibility.verdict,
        eligibility.section.status,
        eligibility.claim_state,
        eligibility.authorization,
        eligibility.freshness
    ));
    for item in &eligibility.causes {
        out.push_str(&format!(
            "- {} [{}:{}]{} \u{2192} {}\n",
            item.code,
            item.reference.kind,
            item.reference.id,
            match &item.next_check {
                Some(_) => "",
                None => " (no next check)",
            },
            item.next_check.as_deref().unwrap_or("-")
        ));
    }
    for criterion in explanation
        .evidence
        .criteria
        .iter()
        .chain(explanation.evidence.historical.iter())
    {
        out.push_str(&format!(
            "Criterion {} [{}]{}: {}\n",
            criterion.criterion_hash,
            criterion.status,
            if criterion.historical {
                " (historical)"
            } else {
                ""
            },
            criterion.criterion_text
        ));
        for item in &criterion.causes {
            out.push_str(&format!(
                "- {} [{}:{}] \u{2192} {}\n",
                item.code,
                item.reference.kind,
                item.reference.id,
                item.next_check.as_deref().unwrap_or("-")
            ));
        }
    }
    if explanation.evidence.section.status != "complete" {
        out.push_str(&format!(
            "Evidence section: {} ({})\n",
            explanation.evidence.section.status, explanation.evidence.section.coverage
        ));
    }
    out.push_str(&format!(
        "Graph: {} nodes, {} relations (section {})\n",
        explanation.graph.visited_task_nodes,
        explanation.graph.relations.len(),
        explanation.graph.section.status
    ));
    for item in &explanation.graph.causes {
        out.push_str(&format!(
            "- {} [{}:{}] \u{2192} {}\n",
            item.code,
            item.reference.kind,
            item.reference.id,
            item.next_check.as_deref().unwrap_or("-")
        ));
    }
    out
}
