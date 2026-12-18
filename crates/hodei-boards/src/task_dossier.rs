//! Work-dossier use cases shared by CLI and the local API
//! (HDB-42 / UX-04).
//!
//! Every rule (three planes, per-criterion gaps, chronology,
//! intervention tray, controls, handoff) lives in the pure
//! `hodei-boards-core::dossier` module. This adapter only
//! collects already-authorized data through the owning services:
//! the native task file, the AG-02 capsule builder (embedded
//! verbatim, never summarized), the AG-03 evidence report, the
//! INT-01 execution projections over the HST-02 journal, the
//! AG-01 claim record as a reference, and task questions with
//! their linked project decisions. Reading a dossier writes no
//! task byte, creates no claim and re-executes nothing; opening
//! the local journal may create its operational-state database
//! beside the project, exactly like the read-only execution
//! state surface, but no journal record is added by a read.

use std::collections::BTreeSet;

use crate::task_context;
use crate::task_execution;
use hodei_boards_backlog::claims::{task_revision, FileClaimStore};
use hodei_boards_backlog::decisions::{linked_promoted_decision, Decision, DecisionStore};
use hodei_boards_backlog::evidence::current_criteria;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    build_dossier, criterion_identity, sha256_hex, ContextCapsule, DossierCriterionInput,
    DossierDecisionInput, DossierExecutionInput, DossierInput, DossierQuestionInput,
    DossierReceiptInput, DossierTaskInput, DossierView, EvidenceReport,
};

/// Typed failure of a dossier request at the application seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DossierError {
    /// The task does not exist here or is withheld: one uniform
    /// absence, never an existence oracle across scopes.
    NotFound,
    /// An authorized source could not be read (sanitized).
    Io(String),
}

impl std::fmt::Display for DossierError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("task not found"),
            Self::Io(message) => write!(f, "dossier source unavailable: {message}"),
        }
    }
}

impl std::error::Error for DossierError {}

/// Already-authorized parts of one dossier. The hosted gate
/// assembles these from its visibility-filtered corpus (with no
/// execution provider composed, declared unknown); the local
/// profile collects them from the owning services.
#[derive(Debug, Clone)]
pub struct DossierParts {
    /// Native task input.
    pub task: DossierTaskInput,
    /// Shared capsule verbatim, when built.
    pub capsule: Option<ContextCapsule>,
    /// Shared evidence report.
    pub evidence: EvidenceReport,
    /// Whether the evidence report was actually read.
    pub evidence_known: bool,
    /// Observed executions bound to the task.
    pub executions: Vec<DossierExecutionInput>,
    /// Whether the execution journal was readable.
    pub executions_known: bool,
    /// Explicitly requested missing execution ids (count).
    pub missing_request_count: usize,
    /// Current claim record as reference only.
    pub claim: Option<hodei_boards_core::ClaimRecord>,
    /// Whether the claim store was actually read.
    pub claim_known: bool,
    /// Task questions (answer state and links).
    pub questions: Vec<DossierQuestionInput>,
    /// Linked project decisions.
    pub decisions: Vec<DossierDecisionInput>,
    /// Whether the decision store was actually read.
    pub decisions_known: bool,
    /// External finding references read from caller-supplied
    /// producer documents (HDB-48), already parsed as
    /// references only.
    pub external_findings: Vec<hodei_boards_core::ExternalFindingInput>,
    /// Whether a findings document was actually read.
    pub external_findings_known: bool,
    /// Caller authorization over each operational-cost source
    /// (HDB-51): the hosted gate declares the execution journal
    /// not visible; the local profile declares every source
    /// visible. A withheld source reaches the pure builder only
    /// as this declaration, never as data.
    pub cost_access: hodei_boards_core::CostAccessInput,
    /// Whether the caller may emit executions here.
    pub may_request: bool,
    /// Whether a delivery adapter is composed here.
    pub adapter_offers_delivery: bool,
    /// Observation instant, Unix seconds.
    pub now_unix: i64,
}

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
    let request = task_context::ContextRequestParams::new(task_id, now_unix);
    match task_context::build_local(project, &request) {
        Ok(capsule) => Ok(Some(capsule)),
        Err(task_context::TaskContextError::NotFound) => Err(DossierError::NotFound),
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
    let all = task::load_all_tasks(project).map_err(|error| DossierError::Io(error.to_string()))?;
    let task = task::resolve_task_for_view(project, &all, task_id)
        .map_err(|error| DossierError::Io(error.to_string()))?
        .ok_or(DossierError::NotFound)?;
    let capsule = capsule_local(project, &task.id, now_unix)?;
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

/// Plain-text form of a dossier: the three planes with their
/// sources, then criteria gaps, chronology, interventions,
/// controls and handoff. The evidence plane reuses the shared
/// AG-03 plain renderer verbatim; nothing is summarized again.
#[must_use]
pub fn render_plain(view: &DossierView) -> String {
    let mut out = format!("Dossier for {} (read-only projection)\n", view.task_id);
    let native = &view.native;
    out.push_str(&format!(
        "Native (source {}/{}/{} file-revision {}):\n  [{}] {} link {}\n",
        native.source.account,
        native.source.source_id,
        native.source.project_id.as_deref().unwrap_or("-"),
        native.source.file_revision.as_deref().unwrap_or("unknown"),
        native.status,
        native.title,
        native.deep_link
    ));
    for criterion in &native.criteria {
        out.push_str(&format!(
            "  criterion #{} [{}] {}{}\n",
            criterion.index,
            criterion.hash,
            criterion.text,
            if criterion.checked { " (checked)" } else { "" }
        ));
    }
    out.push_str("Observed execution/coordination:\n");
    if view.observed.executions.is_empty() {
        out.push_str(&format!(
            "  executions: none observed (journal {})\n",
            if view.observed.executions_known {
                "readable"
            } else {
                "unknown"
            }
        ));
    }
    for execution in &view.observed.executions {
        out.push_str(&format!(
            "  request {} route={} phase={} attempts={}/{}\n",
            execution.request_id,
            execution.route,
            execution.phase,
            execution.delivery_attempts,
            execution.max_deliveries
        ));
        for receipt in &execution.receipts {
            out.push_str(&format!(
                "    receipt {} seq={} {}/{} result={} run={}\n",
                receipt.receipt_id,
                receipt.sequence,
                receipt.kind,
                receipt.verdict,
                receipt.result.as_deref().unwrap_or("-"),
                receipt.run_id.as_deref().unwrap_or("-")
            ));
        }
    }
    match &view.observed.claim {
        Some(claim) => out.push_str(&format!(
            "  claim: holder={} provider={} generation={} lease={} (expires {}) unresolved={}\n",
            claim.holder_subject.as_deref().unwrap_or("-"),
            claim.provider,
            claim.generation,
            claim.lease_state,
            claim.lease_expires_at_unix,
            claim.unresolved_operations
        )),
        None => out.push_str(&format!(
            "  claim: none observed (store {})\n",
            if view.observed.claim_known {
                "readable"
            } else {
                "unknown"
            }
        )),
    }
    for question in &view.observed.questions {
        out.push_str(&format!(
            "  question #{} {} decision={}\n",
            question.index,
            if question.answered {
                "answered"
            } else {
                "open"
            },
            question.decision_id.as_deref().unwrap_or("-")
        ));
    }
    for decision in &view.observed.decisions {
        out.push_str(&format!(
            "  decision {} [{}] {}\n",
            decision.id, decision.status, decision.title
        ));
    }
    if view.observed.external_findings.is_empty() {
        out.push_str(&format!(
            "  external findings: none referenced (document {})\n",
            if view.coverage.external_findings_status == "unknown" {
                "unknown"
            } else {
                "readable"
            }
        ));
    }
    for finding in &view.observed.external_findings {
        let anchor = format!(
            "{}{} symbol={} hash={}",
            finding.anchor_file.as_deref().unwrap_or("-"),
            finding
                .anchor_line
                .map(|line| format!(":{line}"))
                .unwrap_or_default(),
            finding.anchor_symbol.as_deref().unwrap_or("-"),
            finding.anchor_hash.as_deref().unwrap_or("-")
        );
        out.push_str(&format!(
            "  finding {} producer={} anchor={} status={} resolution={} resolves-to={}\n",
            finding.finding_id,
            finding.producer,
            anchor,
            finding.status,
            finding.resolution,
            finding.resolves_to.as_deref().unwrap_or("-")
        ));
    }
    out.push_str("Evidence/acceptance:\n");
    out.push_str(&hodei_boards_backlog::evidence::render_report_plain(
        &view.evidence,
    ));
    out.push('\n');
    out.push_str("Criteria:\n");
    for criterion in &view.criteria {
        let candidate = match (&criterion.execution_candidate, &criterion.support_candidate) {
            (Some(execution), _) => format!(
                "execution-result {} run={}",
                execution.receipt_id.as_deref().unwrap_or("-"),
                execution.run_id.as_deref().unwrap_or("-")
            ),
            (None, Some(support)) => format!(
                "evidence-support {} ({})",
                support.record_id.as_deref().unwrap_or("-"),
                support.derived_state.as_deref().unwrap_or("-")
            ),
            (None, None) => "none".to_string(),
        };
        out.push_str(&format!(
            "  [{}] {} candidate={} fulfilled={}\n",
            criterion.criterion_hash,
            if criterion.historical {
                "historical"
            } else {
                "current"
            },
            candidate,
            criterion.fulfilled_by_verified_support
        ));
        for gap in &criterion.gaps {
            out.push_str(&format!(
                "    gap {} ({}): {}{}\n",
                gap.code,
                gap.reference_id,
                gap.explanation,
                gap.next_check
                    .as_ref()
                    .map(|next| format!(" next: {next}"))
                    .unwrap_or_default()
            ));
        }
        for decision in &criterion.review_decisions {
            out.push_str(&format!(
                "    review {} {} producer={} verdict={} confirmation={}\n",
                decision.kind,
                decision.record_id,
                decision.producer,
                decision.verdict.as_deref().unwrap_or("-"),
                decision.confirmation.as_deref().unwrap_or("-")
            ));
        }
    }
    out.push_str("Chronology:\n");
    for entry in &view.chronology {
        out.push_str(&format!(
            "  {} {} [{}] rev={} {}\n",
            entry
                .at_unix
                .map(|at| at.to_string())
                .unwrap_or_else(|| entry.at_label.clone().unwrap_or_else(|| "-".to_string())),
            entry.kind,
            entry.source,
            entry.revision.as_deref().unwrap_or("-"),
            entry.summary
        ));
    }
    out.push_str("Interventions:\n");
    if view.interventions.is_empty() {
        out.push_str("  none\n");
    }
    for intervention in &view.interventions {
        out.push_str(&format!(
            "  [{}] {} cause={} next={} flow={}\n",
            intervention.kind,
            intervention.id,
            intervention.cause,
            intervention.next_action,
            intervention.resolution_flow
        ));
    }
    out.push_str("Controls:\n");
    for entry in &view.controls {
        out.push_str(&format!(
            "  {} available={} state={} reason={}{}\n",
            entry.id,
            entry.available,
            entry.state,
            entry.reason,
            entry
                .next_action
                .as_ref()
                .map(|next| format!(" next: {next}"))
                .unwrap_or_default()
        ));
    }
    out.push_str("Handoff:\n");
    out.push_str(&format!(
        "  checkpoint={} candidates={:?} fulfilling={:?} pending={:?} unknown={:?} reconcile-first={} creates-reservation={} reexecutes={}\n",
        view.handoff
            .capsule
            .as_ref()
            .map(|capsule| capsule.capsule_id.clone())
            .unwrap_or_else(|| "-".to_string()),
        view.handoff.candidate_receipt_ids,
        view.handoff.fulfilling_record_ids,
        view.handoff.pending_request_ids,
        view.handoff.unknown_result_request_ids,
        view.handoff.reconcile_before_successor,
        view.handoff.creates_reservation,
        view.handoff.reexecutes_work
    ));
    if let Some(next) = &view.handoff.next_check {
        out.push_str(&format!("  next-check: {next}\n"));
    }
    out.push_str("Operational cost (derived at read time; no cost ledger is created):\n");
    out.push_str(&render_operational_cost_plain(&view.operational_cost));
    out.push_str(&format!(
        "Coverage: capsule={} evidence={} executions={} claims={} decisions={} external-findings={} operational-cost={} withheld={}\n",
        view.coverage.capsule_status,
        view.coverage.evidence_status,
        view.coverage.executions_status,
        view.coverage.claims_status,
        view.coverage.decisions_status,
        view.coverage.external_findings_status,
        view.coverage.operational_cost_status,
        view.coverage.withheld_executions
    ));
    out
}

fn cost_metric_plain(metric: &hodei_boards_core::CostMetric) -> String {
    match metric.seconds {
        Some(seconds) => format!("{seconds}s"),
        None => format!(
            "{} ({})",
            metric.status,
            metric.cause.as_deref().unwrap_or("no cause recorded")
        ),
    }
}

/// Plain-text form of the operational-cost projection
/// (HDB-51): per source, the labeled metrics the source
/// actually recorded; unknown and not-visible values render
/// as their declaration with cause, never as zero.
#[must_use]
pub fn render_operational_cost_plain(cost: &hodei_boards_core::OperationalCost) -> String {
    use hodei_boards_core::CostSum;
    fn sum_plain(sum: &CostSum) -> String {
        format!(
            "{} (included={} excluded={})",
            cost_metric_plain(&sum.metric),
            sum.included,
            sum.excluded
        )
    }
    let mut out = String::new();
    let executions = &cost.executions;
    out.push_str(&format!(
        "  executions [{}]: count={} wall-clock={} waiting={} accumulated-observed={} recorded-duration={}\n",
        executions.status,
        executions
            .execution_count
            .map(|count| count.to_string())
            .unwrap_or_else(|| executions.status.clone()),
        cost_metric_plain(&executions.wall_clock_seconds),
        sum_plain(&executions.waiting_seconds),
        sum_plain(&executions.accumulated_observed_seconds),
        cost_metric_plain(&executions.recorded_duration_seconds)
    ));
    if let Some(cause) = &executions.cause {
        out.push_str(&format!("    executions cause: {cause}\n"));
    }
    for entry in &executions.entries {
        out.push_str(&format!(
            "    request {} attempts={} receipts={} waiting={} observed-execution={} wall-span={} open-age={}\n",
            entry.request_id,
            entry.delivery_attempts,
            entry.receipt_count,
            cost_metric_plain(&entry.waiting_seconds),
            cost_metric_plain(&entry.observed_execution_seconds),
            cost_metric_plain(&entry.wall_span_seconds),
            cost_metric_plain(&entry.open_age_seconds)
        ));
    }
    let evidence = &cost.evidence;
    out.push_str(&format!(
        "  evidence [{}]: supports={} evaluations={} acceptances={} claims={} wall-clock={} accumulated={}\n",
        evidence.status,
        evidence
            .support_count
            .map(|count| count.to_string())
            .unwrap_or_else(|| evidence.status.clone()),
        evidence.evaluation_count.map_or_else(
            || evidence.status.clone(),
            |count| count.to_string()
        ),
        evidence.acceptance_count.map_or_else(
            || evidence.status.clone(),
            |count| count.to_string()
        ),
        evidence
            .claim_count
            .map(|count| count.to_string())
            .unwrap_or_else(|| evidence.status.clone()),
        cost_metric_plain(&evidence.wall_clock_seconds),
        cost_metric_plain(&evidence.accumulated_seconds)
    ));
    if let Some(cause) = &evidence.cause {
        out.push_str(&format!("    evidence cause: {cause}\n"));
    }
    out.push_str(&format!(
        "  operation-journal [{}]: wall-clock={} accumulated={} cause: {}\n",
        cost.operation_journal.status,
        cost_metric_plain(&cost.operation_journal.wall_clock_seconds),
        cost_metric_plain(&cost.operation_journal.accumulated_seconds),
        cost.operation_journal.cause
    ));
    out.push_str(&format!(
        "  work-experience [{}]: held={}",
        cost.work_experience.status,
        cost_metric_plain(&cost.work_experience.held_seconds)
    ));
    if let Some(cause) = &cost.work_experience.cause {
        out.push_str(&format!(" cause: {cause}"));
    }
    out.push_str(&format!(
        "\n  union wall-clock={} creates-cost-ledger={}\n",
        cost_metric_plain(&cost.wall_clock_seconds),
        cost.creates_cost_ledger
    ));
    out
}
