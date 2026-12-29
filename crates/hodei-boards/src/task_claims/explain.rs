//! Eligibility explanation and candidate collection (HDB-133).
//!
//! Pure core: [`explain_from_inputs`] and
//! [`explain_candidates_pure`] turn already-read claim records
//! and task revisions into eligibility reports and candidates
//! with no store access and no instrumentation parameter.
//! [`select_next_candidates_pure`] composes them into the
//! candidate reading `claim_next` used to inline.
//!
//! Adapters: [`AttemptSnapshot`] performs the one initial read
//! per identity through a [`ClaimAuthority`]; the `explain_task`
//! and `collect_local_candidates` families wire snapshot,
//! authority and the opt-in metrics accumulator around the pure
//! core. Snapshot reuse never confirms a claim.

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashMap;

use hodei_boards_backlog::claims::{
    eligibility_json, explain_eligibility, task_revision, AuthorizationVerdict, ClaimLookup,
    ClaimStoreError, EligibilityInput, EligibilityReport, FileClaimStore,
};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{ClaimRecord, VerifiedPrincipal};
use serde_json::{json, Value};

use super::authority::{local_principal, ClaimAuthority};
use super::metrics::{add_elapsed, measure_start, NextInstrumentation};
use super::planning_view::{planning_coverage_json, PlanningCoverage};
use super::selection::{build_next_candidates_pure, compare_next_candidates, NextCandidate};

/// Explains eligibility of `task` over the caller's visible corpus in
/// the local profile. `visible_tasks` is the full local corpus on
/// local surfaces; hosted surfaces use their filtered corpus and the
/// hosted service instead.
pub fn explain_task(
    project: &ProjectContext,
    task: &Task,
    visible_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<EligibilityReport, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    explain_task_with_authority(project, task, visible_tasks, actor, now_unix, &store)
}

/// [`explain_task`] against the selected [`ClaimAuthority`] instead
/// of the project's local file store. The provider and scope
/// visibility in the report are the selected authority's own, and a
/// failed read propagates as an error — never as a free scope and
/// never as a silent retry against the local store.
pub fn explain_task_with_authority(
    project: &ProjectContext,
    task: &Task,
    visible_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    authority: &dyn ClaimAuthority,
) -> Result<EligibilityReport, ClaimStoreError> {
    explain_task_core(
        project,
        task,
        visible_tasks,
        actor,
        now_unix,
        None,
        authority,
        None,
    )
}

/// [`explain_task`] accumulating cost counters and phase timings
/// into `instrumentation`. Selection is identical to the plain
/// variant on identical inputs (HDB-111).
pub fn explain_task_with_instrumentation(
    project: &ProjectContext,
    task: &Task,
    visible_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    instrumentation: &mut NextInstrumentation,
) -> Result<EligibilityReport, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    explain_task_core(
        project,
        task,
        visible_tasks,
        actor,
        now_unix,
        Some(instrumentation),
        &store,
        None,
    )
}

/// Which counter family a snapshot build charges its physical
/// reads to (HDB-114). The opening scan of `claim_next` charges
/// `own_claim_reads`, a collection charges `claim_reads`, and the
/// refreshed no-work pass charges the identified revalidation
/// counters; in every case each identity is read once per build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnapshotReadCount {
    OwnScan,
    ExplainPath,
    Revalidation,
}

/// Initial claim-record and task-revision reads of one attempt,
/// keyed by visible task identifier (HDB-114).
///
/// Built once per attempt (or once per collection) in corpus
/// order: the first read error propagates fail-closed, and a
/// repeated identifier in the corpus reuses its entry instead of
/// being read again. The snapshot feeds selection only — the
/// actor's own-held detection and every eligibility explanation
/// of the attempt — never confirmation, which always revalidates
/// inside [`ClaimAuthority::claim`].
pub(crate) struct AttemptSnapshot {
    pub(crate) claims: HashMap<String, Option<ClaimRecord>>,
    pub(crate) revisions: HashMap<String, Option<String>>,
}

impl AttemptSnapshot {
    pub(crate) fn build(
        tasks: &[Task],
        authority: &dyn ClaimAuthority,
        count_as: SnapshotReadCount,
        mut instrumentation: Option<&mut NextInstrumentation>,
    ) -> Result<Self, ClaimStoreError> {
        let mut snapshot = Self {
            claims: HashMap::new(),
            revisions: HashMap::new(),
        };
        for task in tasks {
            if snapshot.claims.contains_key(&task.id) {
                continue;
            }
            let read_started = measure_start(instrumentation.is_some());
            if let Some(instr) = instrumentation.as_deref_mut() {
                match count_as {
                    SnapshotReadCount::OwnScan => instr.own_claim_reads += 1,
                    SnapshotReadCount::ExplainPath => instr.claim_reads += 1,
                    SnapshotReadCount::Revalidation => instr.revalidation_claim_reads += 1,
                }
            }
            let claim_result = authority.current(&task.id);
            if let Some(instr) = instrumentation.as_deref_mut() {
                add_elapsed(&mut instr.claim_read_duration, read_started);
            }
            let claim = claim_result?;
            let revision_started = measure_start(instrumentation.is_some());
            if let Some(instr) = instrumentation.as_deref_mut() {
                match count_as {
                    SnapshotReadCount::OwnScan | SnapshotReadCount::ExplainPath => {
                        instr.task_revision_calls += 1;
                    }
                    SnapshotReadCount::Revalidation => {
                        instr.revalidation_task_revision_reads += 1;
                    }
                }
            }
            let revision = task_revision(task);
            if let Some(instr) = instrumentation.as_deref_mut() {
                add_elapsed(&mut instr.task_revision_duration, revision_started);
            }
            snapshot.claims.insert(task.id.clone(), claim);
            snapshot.revisions.insert(task.id.clone(), revision);
        }
        Ok(snapshot)
    }

    /// Snapshot pair (record, revision) of `task`, when the
    /// snapshot holds this identity.
    fn entry(&self, task: &Task) -> Option<(Option<ClaimRecord>, Option<String>)> {
        Some((
            self.claims.get(&task.id)?.clone(),
            self.revisions.get(&task.id).cloned().unwrap_or_default(),
        ))
    }

    /// Snapshot-observed revision of `task` for its claim
    /// attempt. A task outside the snapshot corpus (impossible
    /// inside `claim_next`, whose tasks all come from the
    /// snapshot corpus) falls back to computing it fresh.
    pub(crate) fn observed_revision(&self, task: &Task) -> Option<String> {
        self.revisions
            .get(&task.id)
            .cloned()
            .unwrap_or_else(|| task_revision(task))
    }
}

/// Comparison/read counts of one pure explanation stage,
/// returned as data for the opt-in metrics adapters to fold
/// into [`NextInstrumentation`]. The plain path discards them;
/// computing them touches no external state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ExplainCounts {
    /// Explanations computed (one per task).
    pub explain_calls: u64,
    /// Task explanations served from snapshot entries.
    pub reused_claim_reads: u64,
    /// Task explanations served from snapshot revisions.
    pub reused_task_revision_reads: u64,
}

/// Pure eligibility computation for one task from already-read
/// inputs: the claim record (or its absence), the current task
/// revision, the requesting principal and the authority's
/// declared provider and scope visibility. No store access, no
/// file I/O and no instrumentation happen here, so identical
/// inputs always yield the identical report.
#[must_use]
pub fn explain_from_inputs(
    config: &BacklogConfig,
    task: &Task,
    visible_tasks: &[Task],
    claim: Option<ClaimRecord>,
    current_revision: Option<String>,
    requesting_principal: Option<&VerifiedPrincipal>,
    provider: &str,
    claim_scope_visibility: &str,
    now_unix: i64,
) -> EligibilityReport {
    explain_eligibility(EligibilityInput {
        task,
        visible_tasks,
        config,
        claim: ClaimLookup::Known(claim),
        provider: provider.to_string(),
        claim_scope_visibility: claim_scope_visibility.to_string(),
        authorization: AuthorizationVerdict::LocalUnverified,
        requesting_principal: requesting_principal.cloned(),
        now_unix,
        current_revision,
        expose_holder: true,
    })
}

/// Pure explanation stage of candidate collection: one
/// eligibility report per task of `authority_tasks`, computed
/// from the snapshot maps (`claims` / `revisions` keyed by
/// visible task identifier, as read by [`AttemptSnapshot`]).
/// A task missing from a map reads as no record / no revision;
/// internal callers always pass a snapshot built over the same
/// corpus, so every identity is present. The actor principal
/// is validated once, before any report is computed.
pub(crate) fn explain_candidates_pure(
    config: &BacklogConfig,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    provider: &str,
    claim_scope_visibility: &str,
    claims: &HashMap<String, Option<ClaimRecord>>,
    revisions: &HashMap<String, Option<String>>,
) -> Result<(Vec<EligibilityReport>, ExplainCounts), ClaimStoreError> {
    let principal = match actor {
        Some(actor) => Some(local_principal(actor)?),
        None => None,
    };
    let mut counts = ExplainCounts::default();
    let mut reports = Vec::with_capacity(authority_tasks.len());
    for task in authority_tasks {
        counts.explain_calls += 1;
        counts.reused_claim_reads += 1;
        counts.reused_task_revision_reads += 1;
        let claim = claims.get(&task.id).cloned().unwrap_or_default();
        let revision = revisions.get(&task.id).cloned().unwrap_or_default();
        reports.push(explain_from_inputs(
            config,
            task,
            authority_tasks,
            claim,
            revision,
            principal.as_ref(),
            provider,
            claim_scope_visibility,
            now_unix,
        ));
    }
    Ok((reports, counts))
}

/// Pure candidate selection over already-read claim data
/// (HDB-133): explains every task of `authority_tasks` from
/// the snapshot maps and crosses the reports into candidates,
/// with no authority call, no I/O and no instrumentation.
/// Identical inputs always return identical candidates and
/// reasons; measuring this selection is only possible through
/// the explicit adapters, which cannot alter its outcome.
pub fn select_next_candidates_pure(
    config: &BacklogConfig,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    provider: &str,
    claim_scope_visibility: &str,
    claims: &HashMap<String, Option<ClaimRecord>>,
    revisions: &HashMap<String, Option<String>>,
) -> Result<Vec<NextCandidate>, ClaimStoreError> {
    let (reports, _counts) = explain_candidates_pure(
        config,
        authority_tasks,
        actor,
        now_unix,
        provider,
        claim_scope_visibility,
        claims,
        revisions,
    )?;
    let (candidates, _build_counts) = build_next_candidates_pure(authority_tasks, &reports, config);
    Ok(candidates)
}

fn explain_task_core(
    project: &ProjectContext,
    task: &Task,
    visible_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    mut instrumentation: Option<&mut NextInstrumentation>,
    authority: &dyn ClaimAuthority,
    snapshot: Option<&AttemptSnapshot>,
) -> Result<EligibilityReport, ClaimStoreError> {
    let total_started = measure_start(instrumentation.is_some());
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.explain_calls += 1;
    }
    // A snapshot entry serves both reads without touching the
    // store or the task file again (HDB-114); the miss path is
    // the standalone explain, which reads exactly as before.
    let snapshot_entry = snapshot.and_then(|snapshot| snapshot.entry(task));
    let claim = match &snapshot_entry {
        Some(entry) => {
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.reused_claim_reads += 1;
            }
            entry.0.clone()
        }
        None => {
            let read_started = measure_start(instrumentation.is_some());
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.claim_reads += 1;
            }
            let claim_result = authority.current(&task.id);
            if let Some(instr) = instrumentation.as_deref_mut() {
                add_elapsed(&mut instr.claim_read_duration, read_started);
            }
            claim_result?
        }
    };
    let principal = match actor {
        Some(actor) => Some(local_principal(actor)?),
        None => None,
    };
    let current_revision = match &snapshot_entry {
        Some(entry) => {
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.reused_task_revision_reads += 1;
            }
            entry.1.clone()
        }
        None => {
            let revision_started = measure_start(instrumentation.is_some());
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.task_revision_calls += 1;
            }
            let computed = task_revision(task);
            if let Some(instr) = instrumentation.as_deref_mut() {
                add_elapsed(&mut instr.task_revision_duration, revision_started);
            }
            computed
        }
    };
    let eligibility_started = measure_start(instrumentation.is_some());
    let report = explain_from_inputs(
        &project.config,
        task,
        visible_tasks,
        claim,
        current_revision,
        principal.as_ref(),
        authority.provider(),
        authority.scope_visibility(),
        now_unix,
    );
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.eligibility_duration, eligibility_started);
        add_elapsed(&mut instr.explain_duration, total_started);
    }
    Ok(report)
}

/// Explanation of why one task is, or is not, the next delivered
/// work. Visible blockers are named only when the caller's corpus
/// shows them; hidden or missing dependencies stay counted, never
/// named, exactly as the shared eligibility report decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhyReport {
    /// Task identifier as written.
    pub task_id: String,
    /// Task title.
    pub title: String,
    /// Normalized priority value, when present.
    pub priority: Option<String>,
    /// Configured priority rank (higher is earlier).
    pub priority_rank: usize,
    /// Board ordering ordinal, when present.
    pub ordinal: Option<i64>,
    /// Transitive dependents impact over the visible corpus.
    pub dependents_count: usize,
    /// Whether the task may be delivered now.
    pub eligible: bool,
    /// One-based position among eligible tasks, when eligible.
    pub rank: Option<usize>,
    /// First eligible task in delivery order, when one exists.
    pub selected_next_task_id: Option<String>,
    /// Ordered reproducible tie-break keys of this task.
    pub tie_break_keys: Vec<String>,
    /// Coverage declared by the query that built this report.
    pub coverage: PlanningCoverage,
    /// Tasks the building corpus covered (the declared corpus
    /// size, not a claim about tasks outside it).
    pub covered_tasks: usize,
    /// Shared eligibility report behind this explanation.
    pub eligibility: EligibilityReport,
}

/// Comparison counts of the pure why derivations, returned as
/// data for the opt-in metrics adapters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WhyCounts {
    /// Comparisons of the internal eligible ranking.
    pub rank_comparisons: u64,
    /// Comparisons of the why ordering sort itself.
    pub why_sort_comparisons: u64,
    /// Ranked-identifier visits while locating ranks.
    pub why_rank_scan_visits: u64,
}

/// Eligible candidates in delivery order, as references into
/// `candidates` (HDB-115): sorting references with the shared
/// comparator yields the same order and the same comparison
/// sequence as sorting owned clones, without cloning any
/// eligibility report. Returns the comparison count as data.
pub(crate) fn ranked_eligible_refs_pure<'a>(
    candidates: &'a [NextCandidate],
) -> (Vec<&'a NextCandidate>, u64) {
    let comparisons = Cell::new(0u64);
    let mut eligible: Vec<&NextCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.eligibility.eligible)
        .collect();
    eligible.sort_by(|left, right| {
        comparisons.set(comparisons.get() + 1);
        compare_next_candidates(left, right)
    });
    (eligible, comparisons.get())
}

/// Why reports over `candidates` given the already-ranked
/// eligible task identifiers: eligible first in delivery order,
/// ranks located by scanning the ranked identifiers exactly as
/// the previous owned ranking scan did (duplicates share the
/// first matching rank), eligibility reports moved, never
/// cloned. Returns the comparison/visit counts as data.
pub(crate) fn why_reports_from_ranked_pure(
    mut candidates: Vec<NextCandidate>,
    ranked_task_ids: &[String],
    coverage: PlanningCoverage,
    covered_tasks: usize,
) -> (Vec<WhyReport>, WhyCounts) {
    let mut counts = WhyCounts::default();
    let selected_next_task_id = ranked_task_ids.first().cloned();
    candidates.sort_by(|left, right| {
        counts.why_sort_comparisons += 1;
        match (left.eligibility.eligible, right.eligibility.eligible) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => compare_next_candidates(left, right),
        }
    });
    let reports = candidates
        .into_iter()
        .map(|candidate| {
            let mut rank = None;
            if candidate.eligibility.eligible {
                for (index, entry) in ranked_task_ids.iter().enumerate() {
                    counts.why_rank_scan_visits += 1;
                    if *entry == candidate.task_id {
                        rank = Some(index + 1);
                        break;
                    }
                }
            }
            WhyReport {
                task_id: candidate.task_id.clone(),
                title: candidate.title.clone(),
                priority: candidate.priority.clone(),
                priority_rank: candidate.priority_rank,
                ordinal: candidate.ordinal,
                dependents_count: candidate.dependents_count,
                eligible: candidate.eligibility.eligible,
                rank,
                selected_next_task_id: selected_next_task_id.clone(),
                tie_break_keys: candidate.tie_break_keys(),
                coverage,
                covered_tasks,
                eligibility: candidate.eligibility,
            }
        })
        .collect();
    (reports, counts)
}

/// Why reports with declared coverage over `candidates`,
/// ranking once internally. Pure: counts return as data.
pub(crate) fn build_why_reports_with_coverage_pure(
    candidates: Vec<NextCandidate>,
    coverage: PlanningCoverage,
    covered_tasks: usize,
) -> (Vec<WhyReport>, WhyCounts) {
    let (eligible_refs, rank_comparisons) = ranked_eligible_refs_pure(&candidates);
    let ranked_task_ids: Vec<String> = eligible_refs
        .iter()
        .map(|candidate| candidate.task_id.clone())
        .collect();
    let (reports, mut counts) =
        why_reports_from_ranked_pure(candidates, &ranked_task_ids, coverage, covered_tasks);
    counts.rank_comparisons = rank_comparisons;
    (reports, counts)
}

/// Derives the ranked eligible set, the selection and the why
/// explanations from one candidate set (HDB-115): the ranking
/// is computed once over references and shared by both outputs,
/// so no candidate set is cloned for ranking and the
/// explanations move the original eligibility reports. Pure:
/// counts return as data.
pub(crate) fn derive_ranked_and_why_pure(
    candidates: Vec<NextCandidate>,
    coverage: PlanningCoverage,
    covered_tasks: usize,
) -> (
    (Option<NextCandidate>, Vec<NextCandidate>, Vec<WhyReport>),
    WhyCounts,
) {
    let (eligible_refs, rank_comparisons) = ranked_eligible_refs_pure(&candidates);
    let ranked_task_ids: Vec<String> = eligible_refs
        .iter()
        .map(|candidate| candidate.task_id.clone())
        .collect();
    let ranked_eligible: Vec<NextCandidate> = eligible_refs.into_iter().cloned().collect();
    let selected = ranked_eligible.first().cloned();
    let (explanations, mut counts) =
        why_reports_from_ranked_pure(candidates, &ranked_task_ids, coverage, covered_tasks);
    counts.rank_comparisons = rank_comparisons;
    ((selected, ranked_eligible, explanations), counts)
}

/// [`derive_ranked_and_why_pure`] folding its counts and phase
/// timings into `instrumentation` when one is supplied. This
/// adapter is the only place the derivation is measured; the
/// pure core above never sees the accumulator.
pub(crate) fn derive_ranked_and_why_counted(
    candidates: Vec<NextCandidate>,
    coverage: PlanningCoverage,
    covered_tasks: usize,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> (Option<NextCandidate>, Vec<NextCandidate>, Vec<WhyReport>) {
    if instrumentation.is_none() {
        let (derived, _counts) = derive_ranked_and_why_pure(candidates, coverage, covered_tasks);
        return derived;
    }
    let rank_started = measure_start(true);
    let (eligible_refs, rank_comparisons) = ranked_eligible_refs_pure(&candidates);
    let ranked_task_ids: Vec<String> = eligible_refs
        .iter()
        .map(|candidate| candidate.task_id.clone())
        .collect();
    let ranked_eligible: Vec<NextCandidate> = eligible_refs.into_iter().cloned().collect();
    let selected = ranked_eligible.first().cloned();
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.rank_comparisons += rank_comparisons;
        add_elapsed(&mut instr.rank_duration, rank_started);
    }
    let why_started = measure_start(true);
    let (explanations, counts) =
        why_reports_from_ranked_pure(candidates, &ranked_task_ids, coverage, covered_tasks);
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.why_sort_comparisons += counts.why_sort_comparisons;
        instr.why_rank_scan_visits += counts.why_rank_scan_visits;
        add_elapsed(&mut instr.why_duration, why_started);
    }
    (selected, ranked_eligible, explanations)
}

/// JSON form of one why explanation.
#[must_use]
pub fn why_report_json(report: &WhyReport) -> Value {
    json!({
        "taskId": report.task_id,
        "title": report.title,
        "priority": report.priority,
        "priorityRank": report.priority_rank,
        "ordinal": report.ordinal,
        "dependentsCount": report.dependents_count,
        "eligible": report.eligible,
        "rank": report.rank,
        "selectedNextTaskId": report.selected_next_task_id,
        "coverage": planning_coverage_json(report.coverage, report.covered_tasks),
        "tieBreakKeys": report.tie_break_keys,
        "eligibility": eligibility_json(&report.eligibility),
    })
}

/// Plain-text form of one why explanation.
#[must_use]
pub fn render_why_plain(report: &WhyReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("Task {} ({})\n", report.task_id, report.title));
    out.push_str(&format!(
        "Eligible: {} rank: {}\n",
        report.eligible,
        report
            .rank
            .map(|rank| rank.to_string())
            .unwrap_or_else(|| "-".to_string())
    ));
    out.push_str(&format!(
        "Selected next: {}\n",
        report.selected_next_task_id.as_deref().unwrap_or("-")
    ));
    if report.coverage.is_complete() {
        out.push_str(&format!(
            "Coverage: complete over {} tasks\n",
            report.covered_tasks
        ));
    } else {
        out.push_str(&format!(
            "Coverage: partial over {} covered tasks (not the whole visible corpus)\n",
            report.covered_tasks
        ));
    }
    out.push_str(&format!(
        "Tie-break: {}\n",
        report.tie_break_keys.join(", ")
    ));
    let generation = report
        .eligibility
        .claim_generation
        .map(|value| value.to_string())
        .unwrap_or_else(|| "-".to_string());
    let holder = report
        .eligibility
        .claim_holder_subject
        .as_deref()
        .unwrap_or("-");
    let lease = match report.eligibility.lease_expires_at_unix {
        Some(expires) if report.eligibility.claim_state == "expired" => {
            format!("{expires} (expiry does not prove holder stopped)")
        }
        Some(expires) => expires.to_string(),
        None => "-".to_string(),
    };
    out.push_str(&format!(
        "Claim: {} holder {} generation {} lease expires at {}\n",
        report.eligibility.claim_state, holder, generation, lease
    ));
    out.push_str(&format!(
        "Visible blocking dependencies: {}\n",
        if report.eligibility.visible_blocking_dependencies.is_empty() {
            "-".to_string()
        } else {
            report.eligibility.visible_blocking_dependencies.join(", ")
        }
    ));
    out.push_str(&format!(
        "Hidden or missing dependencies: {}\n",
        report.eligibility.hidden_or_missing_dependencies
    ));
    out.push_str(&format!(
        "Reasons: {}\n",
        report.eligibility.reasons.join(", ")
    ));
    out.push_str(&format!(
        "Resume: {}\n",
        report.eligibility.resume_condition
    ));
    out
}

/// Collects local candidates by explaining every task of the
/// authoritative corpus against the live claim store. The corpus
/// must be freshly loaded by the caller; a readiness index or any
/// other cached projection is never consulted here. Each
/// identity's claim record and revision are read once for the
/// collection and reused by its explanation (HDB-114); the
/// snapshot is attempt-local and never confirms a claim.
pub fn collect_local_candidates(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<Vec<NextCandidate>, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    collect_core(
        project,
        authority_tasks,
        actor,
        now_unix,
        None,
        &store,
        None,
        SnapshotReadCount::ExplainPath,
    )
}

/// [`collect_local_candidates`] accumulating explain-path reads,
/// pure eligibility time and report-crossing comparisons into
/// `instrumentation`. Selection is identical to the plain variant
/// on identical inputs (HDB-111).
pub fn collect_local_candidates_with_instrumentation(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    instrumentation: &mut NextInstrumentation,
) -> Result<Vec<NextCandidate>, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    collect_core(
        project,
        authority_tasks,
        actor,
        now_unix,
        Some(instrumentation),
        &store,
        None,
        SnapshotReadCount::ExplainPath,
    )
}

pub(crate) fn collect_core(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    mut instrumentation: Option<&mut NextInstrumentation>,
    authority: &dyn ClaimAuthority,
    snapshot: Option<&AttemptSnapshot>,
    read_count: SnapshotReadCount,
) -> Result<Vec<NextCandidate>, ClaimStoreError> {
    let started = measure_start(instrumentation.is_some());
    // One initial read per identity for the whole collection
    // (HDB-114): a caller-supplied attempt snapshot is reused as
    // is; otherwise this collection builds its own, charging the
    // reads to `read_count` (explain path, or the identified
    // revalidation family for the refreshed no-work pass).
    let owned_snapshot;
    let snapshot = match snapshot {
        Some(snapshot) => snapshot,
        None => {
            owned_snapshot = AttemptSnapshot::build(
                authority_tasks,
                authority,
                read_count,
                instrumentation.as_deref_mut(),
            )?;
            &owned_snapshot
        }
    };
    // Pure stages over the snapshot maps (HDB-133): the same
    // computation runs with or without instrumentation; the
    // adapter only times the stages and folds their returned
    // counts when an accumulator was supplied.
    let explain_started = measure_start(instrumentation.is_some());
    let (reports, explain_counts) = explain_candidates_pure(
        &project.config,
        authority_tasks,
        actor,
        now_unix,
        authority.provider(),
        authority.scope_visibility(),
        &snapshot.claims,
        &snapshot.revisions,
    )?;
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.explain_calls += explain_counts.explain_calls;
        instr.reused_claim_reads += explain_counts.reused_claim_reads;
        instr.reused_task_revision_reads += explain_counts.reused_task_revision_reads;
        add_elapsed(&mut instr.eligibility_duration, explain_started);
        add_elapsed(&mut instr.explain_duration, explain_started);
    }
    let build_started = measure_start(instrumentation.is_some());
    let (candidates, build_counts) =
        build_next_candidates_pure(authority_tasks, &reports, &project.config);
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.report_cross_comparisons += build_counts.report_cross_comparisons;
        instr.candidates_built += build_counts.candidates_built;
        add_elapsed(&mut instr.build_candidates_duration, build_started);
        add_elapsed(&mut instr.collect_duration, started);
    }
    Ok(candidates)
}

/// [`build_why_reports_with_coverage_pure`] folding its counts
/// and phase timings into `instrumentation` when supplied:
/// the internal ranking charges `rank_duration`, the whole
/// derivation charges `why_duration` (HDB-111 counting rules).
pub(crate) fn build_why_reports_with_coverage_counted(
    candidates: Vec<NextCandidate>,
    coverage: PlanningCoverage,
    covered_tasks: usize,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> Vec<WhyReport> {
    let total_started = measure_start(instrumentation.is_some());
    let rank_started = measure_start(instrumentation.is_some());
    let (eligible_refs, rank_comparisons) = ranked_eligible_refs_pure(&candidates);
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.rank_comparisons += rank_comparisons;
        add_elapsed(&mut instr.rank_duration, rank_started);
    }
    let ranked_task_ids: Vec<String> = eligible_refs
        .iter()
        .map(|candidate| candidate.task_id.clone())
        .collect();
    let (reports, counts) =
        why_reports_from_ranked_pure(candidates, &ranked_task_ids, coverage, covered_tasks);
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.why_sort_comparisons += counts.why_sort_comparisons;
        instr.why_rank_scan_visits += counts.why_rank_scan_visits;
        add_elapsed(&mut instr.why_duration, total_started);
    }
    reports
}
