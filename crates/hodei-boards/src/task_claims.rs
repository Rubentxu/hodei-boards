//! Local-profile claim use cases shared by CLI, MCP and the local API
//! (HDB-29 / AG-01).
//!
//! Every local surface funnels claim/renew/release/explain through
//! these functions so there is exactly one eligibility implementation
//! per profile. The actor is the declared local principal supplied
//! explicitly by the caller (`--actor`, tool argument, request body);
//! it is never derived from the task assignee, an execution session or
//! a claim reference, and it carries no hosted write authority.

use std::cmp::Ordering;

use hodei_boards_backlog::claims::{
    eligibility_json, explain_eligibility, now_unix, task_revision, AuthorizationVerdict,
    ClaimLookup, ClaimStoreError, EligibilityInput, EligibilityReport, FileClaimStore,
};
use hodei_boards_backlog::config::priority_options;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    ClaimError, ClaimRecord, ClaimRequest, ClaimToken, ContextCapsule, VerifiedPrincipal,
    PRINCIPAL_LOCAL, PROVIDER_COMPATIBLE_FILE,
};
use serde_json::{json, Value};

/// Default claim lease when a surface does not state one (one hour).
pub const DEFAULT_CLAIM_TTL_SECS: i64 = 3_600;

/// Builds the declared local principal for `actor`.
pub fn local_principal(actor: &str) -> Result<VerifiedPrincipal, ClaimError> {
    VerifiedPrincipal::new(
        actor.trim(),
        PRINCIPAL_LOCAL,
        None,
        PROVIDER_COMPATIBLE_FILE,
    )
}

/// Finds one task in an already-loaded corpus by shared identifier
/// equality, returning a clone with its file path for revision reads.
#[must_use]
pub fn find_task_in(tasks: &[Task], task_id: &str, project: &ProjectContext) -> Option<Task> {
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    tasks
        .iter()
        .find(|candidate| task::task_ids_equal(task_id, &candidate.id, &prefix))
        .cloned()
}

/// Acquires or renews-by-reclaim the claim of `task` for `actor`.
pub fn claim_task(
    project: &ProjectContext,
    task: &Task,
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    store.claim(ClaimRequest {
        scope: task.id.clone(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        principal: local_principal(actor)?,
        lease_ttl_secs,
        now_unix,
        observed_revision: task_revision(task),
        delegation: None,
        delegator_may: false,
    })
}

/// Renews the lease of generation `generation` held by `actor`.
pub fn renew_task(
    project: &ProjectContext,
    task_id: &str,
    actor: &str,
    generation: u64,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    let token = ClaimToken::new(
        task_id,
        PROVIDER_COMPATIBLE_FILE,
        &local_principal(actor)?,
        generation,
    );
    store.renew(&token, lease_ttl_secs, now_unix)
}

/// Releases generation `generation` held by `actor`.
pub fn release_task(
    project: &ProjectContext,
    task_id: &str,
    actor: &str,
    generation: u64,
) -> Result<ClaimRecord, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    let token = ClaimToken::new(
        task_id,
        PROVIDER_COMPATIBLE_FILE,
        &local_principal(actor)?,
        generation,
    );
    store.release(&token)
}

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
    let claim = store.current(&task.id)?;
    let principal = match actor {
        Some(actor) => Some(local_principal(actor)?),
        None => None,
    };
    Ok(explain_eligibility(EligibilityInput {
        task,
        visible_tasks,
        config: &project.config,
        claim: ClaimLookup::Known(claim),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        claim_scope_visibility: store.scope_visibility().to_string(),
        authorization: AuthorizationVerdict::LocalUnverified,
        requesting_principal: principal,
        now_unix,
        current_revision: task_revision(task),
        expose_holder: true,
    }))
}

/// Current local time for claim surfaces that do not inject one.
#[must_use]
pub fn claim_now() -> i64 {
    now_unix()
}

// --- Coordinated next-work selection (HDB-85 / DIST-AG1) ---
//
// `next` composes the existing eligibility explanation with the
// configured priority order and the dependents impact, and reserves
// at most one task through the existing claim primitives. It creates
// no third reservation mechanism and no second operation identity:
// the local profile reserves through [`claim_task`], the hosted
// profile through `HostedClaimService::claim_operation`.
//
// Delivery eligibility is always decided against the authoritative
// corpus the caller hands in (freshly loaded tasks plus the live
// claim store), never against a readiness index or any other cached
// projection: `isReady` means dependencies resolved, never free, and
// a stale index can never certify that no blocker exists.

/// Configured priority rank mirroring the board order: the first
/// configured option ranks highest (`options.len()`), unknown or
/// absent priorities rank `0`.
#[must_use]
pub fn priority_rank(
    priority: Option<&str>,
    config: &hodei_boards_backlog::config::BacklogConfig,
) -> usize {
    let Some(priority) = priority else {
        return 0;
    };
    let normalized = priority.trim().to_lowercase();
    let options = priority_options(config);
    match options.iter().position(|(_, value)| *value == normalized) {
        Some(index) => options.len() - index,
        None => 0,
    }
}

/// One task considered for next work, with its eligibility report
/// computed against the authoritative visible corpus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextCandidate {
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
    /// Shared eligibility report for this task.
    pub eligibility: EligibilityReport,
}

impl NextCandidate {
    /// Ordered, reproducible tie-break keys of this candidate, in
    /// comparison order: eligibility, priority rank, dependents
    /// impact, ordinal and task identifier. Reported verbatim by
    /// `why` so any observer can replay the same ordering.
    #[must_use]
    pub fn tie_break_keys(&self) -> Vec<String> {
        vec![
            format!("eligible={}", self.eligibility.eligible),
            format!("priority-rank={}", self.priority_rank),
            format!("dependents={}", self.dependents_count),
            format!(
                "ordinal={}",
                self.ordinal
                    .map(|ordinal| ordinal.to_string())
                    .unwrap_or_else(|| "-".to_string())
            ),
            format!("task-id={}", self.task_id),
        ]
    }
}

/// Builds next-work candidates from tasks and their eligibility
/// reports (matched by shared identifier equality, first report
/// wins). Tasks without a report are skipped instead of guessed.
#[must_use]
pub fn build_next_candidates(
    tasks: &[Task],
    reports: &[EligibilityReport],
    config: &hodei_boards_backlog::config::BacklogConfig,
) -> Vec<NextCandidate> {
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut candidates = Vec::new();
    for task in tasks {
        let Some(report) = reports
            .iter()
            .find(|report| task::task_ids_equal(&report.task_id, &task.id, &prefix))
        else {
            continue;
        };
        candidates.push(NextCandidate {
            task_id: task.id.clone(),
            title: task.title.clone(),
            priority: task.priority.clone(),
            priority_rank: priority_rank(task.priority.as_deref(), config),
            ordinal: task.ordinal,
            dependents_count: report.dependents_count,
            eligibility: report.clone(),
        });
    }
    candidates
}

/// Reproducible next-work ordering: priority rank descending,
/// dependents impact descending, ordinal ascending (present before
/// absent, mirroring the board order), then task identifier through
/// the shared identifier comparison with a lexical stabilizer.
#[must_use]
pub fn compare_next_candidates(left: &NextCandidate, right: &NextCandidate) -> Ordering {
    right
        .priority_rank
        .cmp(&left.priority_rank)
        .then_with(|| right.dependents_count.cmp(&left.dependents_count))
        .then_with(|| match (left.ordinal, right.ordinal) {
            (Some(left_ordinal), Some(right_ordinal)) => left_ordinal.cmp(&right_ordinal),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| task::compare_task_ids(&left.task_id, &right.task_id))
        .then_with(|| left.task_id.cmp(&right.task_id))
        .then_with(|| left.title.cmp(&right.title))
}

/// Keeps only eligible candidates and sorts them into delivery
/// order. Eligibility here is the shared report verdict, already
/// decided against the authoritative corpus and the live claim
/// records; baseline readiness alone never qualifies a candidate.
pub fn rank_next_candidates(candidates: Vec<NextCandidate>) -> Vec<NextCandidate> {
    let mut ranked: Vec<NextCandidate> = candidates
        .into_iter()
        .filter(|candidate| candidate.eligibility.eligible)
        .collect();
    ranked.sort_by(compare_next_candidates);
    ranked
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
    /// Shared eligibility report behind this explanation.
    pub eligibility: EligibilityReport,
}

/// Builds one explanation per candidate: eligible tasks first in
/// delivery order, then ineligible tasks in the same reproducible
/// key order, each carrying its rank and the selected next task.
#[must_use]
pub fn build_why_reports(candidates: Vec<NextCandidate>) -> Vec<WhyReport> {
    let ranked = rank_next_candidates(candidates.clone());
    let selected_next_task_id = ranked.first().map(|candidate| candidate.task_id.clone());
    let mut ordered = candidates;
    ordered.sort_by(
        |left, right| match (left.eligibility.eligible, right.eligibility.eligible) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => compare_next_candidates(left, right),
        },
    );
    ordered
        .into_iter()
        .map(|candidate| {
            let rank = if candidate.eligibility.eligible {
                ranked
                    .iter()
                    .position(|entry| entry.task_id == candidate.task_id)
                    .map(|index| index + 1)
            } else {
                None
            };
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
                eligibility: candidate.eligibility,
            }
        })
        .collect()
}

/// JSON form of one next-work candidate.
#[must_use]
pub fn next_candidate_json(candidate: &NextCandidate) -> Value {
    json!({
        "taskId": candidate.task_id,
        "title": candidate.title,
        "priority": candidate.priority,
        "priorityRank": candidate.priority_rank,
        "ordinal": candidate.ordinal,
        "dependentsCount": candidate.dependents_count,
        "tieBreakKeys": candidate.tie_break_keys(),
        "eligibility": eligibility_json(&candidate.eligibility),
    })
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
    out.push_str(&format!(
        "Tie-break: {}\n",
        report.tie_break_keys.join(", ")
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
/// other cached projection is never consulted here.
pub fn collect_local_candidates(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<Vec<NextCandidate>, ClaimStoreError> {
    let mut reports = Vec::with_capacity(authority_tasks.len());
    for task in authority_tasks {
        reports.push(explain_task(
            project,
            task,
            authority_tasks,
            actor,
            now_unix,
        )?);
    }
    Ok(build_next_candidates(
        authority_tasks,
        &reports,
        &project.config,
    ))
}

/// Explains why `task` is or is not next work, over the
/// authoritative corpus. Ordering inputs (priority, impact,
/// ordinal, identifier) and the selected next task ride along so
/// the tie-break can be replayed by any observer.
pub fn why_task(
    project: &ProjectContext,
    task: &Task,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<WhyReport, ClaimStoreError> {
    let candidates = collect_local_candidates(project, authority_tasks, actor, now_unix)?;
    let reports = build_why_reports(candidates);
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    reports
        .into_iter()
        .find(|report| task::task_ids_equal(&report.task_id, &task.id, &prefix))
        .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))
}

/// Read-only next-work selection: the ranked eligible candidates
/// plus one why explanation per authority task. Selecting never
/// writes a claim; `suggestionDoesNotReserve` stays true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextSelection {
    /// First eligible candidate, when one exists.
    pub selected: Option<NextCandidate>,
    /// Every eligible candidate in delivery order.
    pub ranked_eligible: Vec<NextCandidate>,
    /// Why explanation per authority task, eligible first.
    pub explanations: Vec<WhyReport>,
}

/// Previews the next task without reserving anything.
pub fn preview_next(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<NextSelection, ClaimStoreError> {
    let candidates = collect_local_candidates(project, authority_tasks, actor, now_unix)?;
    let ranked_eligible = rank_next_candidates(candidates.clone());
    let selected = ranked_eligible.first().cloned();
    Ok(NextSelection {
        selected,
        ranked_eligible,
        explanations: build_why_reports(candidates),
    })
}

/// A candidate the claim loop had to skip, with the typed reason
/// in plain words (contention, quarantine, or an adoption that no
/// longer holds the task).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextSkippedCandidate {
    /// Task identifier as written.
    pub task_id: String,
    /// Why the claim loop did not reserve this task.
    pub reason: String,
}

/// Outcome of attempting to deliver the context capsule after a
/// reservation confirmed. A failed delivery never releases or
/// replaces the reservation: its record is the recovery handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapsuleDelivery {
    /// The bounded capsule was built for the reserved task.
    Delivered(ContextCapsule),
    /// Building the capsule failed; the confirmed reservation
    /// named here is recovered by re-running the same claim for
    /// the same actor, which returns this task and generation
    /// instead of reserving another one.
    Failed {
        /// Reserved task identifier.
        task_id: String,
        /// Confirmed claim generation.
        generation: u64,
        /// Confirmed claim holder subject.
        holder_subject: String,
        /// Lease expiry as Unix seconds.
        lease_expires_at_unix: i64,
        /// Typed delivery failure in plain words.
        error: String,
    },
}

/// Outcome of reserving the next task for one actor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextClaimOutcome {
    /// Exactly one task was reserved (or the actor's own confirmed
    /// reservation was recovered) and its context delivery was
    /// attempted. `recovered_existing` is true when the actor
    /// already held the reservation and no new claim was minted.
    Claimed {
        /// Confirmed claim record of the reserved task.
        record: ClaimRecord,
        /// Candidate as selected before the claim attempt.
        candidate: NextCandidate,
        /// Candidates skipped by contention before this one.
        skipped: Vec<NextSkippedCandidate>,
        /// Whether this returned the actor's existing reservation.
        recovered_existing: bool,
        /// Bounded capsule delivery attempt for the reserved task.
        capsule: CapsuleDelivery,
    },
    /// No task could be reserved: every authority task carries a
    /// why explanation and contention skips are listed. The actor
    /// holds no new reservation from this call.
    NoWork {
        /// Why explanation per authority task, eligible first.
        explanations: Vec<WhyReport>,
        /// Candidates skipped by contention during the loop.
        skipped: Vec<NextSkippedCandidate>,
    },
}

fn deliver_capsule(
    project: &ProjectContext,
    record: &ClaimRecord,
    capsule_budget: u32,
    now_unix: i64,
) -> CapsuleDelivery {
    let mut params = crate::task_context::ContextRequestParams::new(record.scope.clone(), now_unix);
    params.budget = capsule_budget;
    match crate::task_context::build_local(project, &params) {
        Ok(capsule) => CapsuleDelivery::Delivered(capsule),
        Err(error) => CapsuleDelivery::Failed {
            task_id: record.scope.clone(),
            generation: record.generation,
            holder_subject: record.holder_subject.clone().unwrap_or_default(),
            lease_expires_at_unix: record.lease_expires_at_unix,
            error: error.to_string(),
        },
    }
}

fn find_authority_task<'a>(tasks: &'a [Task], task_id: &str, prefix: &str) -> Option<&'a Task> {
    tasks
        .iter()
        .find(|candidate| task::task_ids_equal(task_id, &candidate.id, prefix))
}

/// Reserves exactly one task for `actor`: the first ranked eligible
/// candidate whose live claim store still admits the claim.
///
/// Contended or quarantined candidates are skipped with their
/// reason recorded, so two racing agents receive distinct tasks or
/// an explained no-work answer. When the actor already holds an
/// active reservation, that reservation is recovered instead: the
/// same task and generation come back (renewed by reclaim) and no
/// other task is reserved, which is how a failed capsule delivery
/// is retried. If the held task is no longer eligible, the call
/// refuses to reserve a second task and explains why.
pub fn claim_next(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    capsule_budget: u32,
) -> Result<NextClaimOutcome, ClaimStoreError> {
    let principal = local_principal(actor)?;
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let store = FileClaimStore::for_project(project);
    let mut own_held: Option<ClaimRecord> = None;
    for task in authority_tasks {
        if let Some(record) = store.current(&task.id)? {
            if record.holder_matches(&principal)
                && record.status == "active"
                && now_unix < record.lease_expires_at_unix
            {
                own_held = Some(record);
                break;
            }
        }
    }
    let candidates = collect_local_candidates(project, authority_tasks, Some(actor), now_unix)?;
    if let Some(record) = own_held {
        let candidate = candidates
            .iter()
            .find(|candidate| task::task_ids_equal(&candidate.task_id, &record.scope, &prefix));
        match candidate {
            Some(candidate) if candidate.eligibility.eligible => {
                let task = find_authority_task(authority_tasks, &record.scope, &prefix)
                    .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))?;
                let confirmed = claim_task(project, task, actor, lease_ttl_secs, now_unix)?;
                let capsule = deliver_capsule(project, &confirmed, capsule_budget, now_unix);
                return Ok(NextClaimOutcome::Claimed {
                    record: confirmed,
                    candidate: candidate.clone(),
                    skipped: Vec::new(),
                    recovered_existing: true,
                    capsule,
                });
            }
            _ => {
                return Ok(NextClaimOutcome::NoWork {
                    explanations: build_why_reports(candidates),
                    skipped: vec![NextSkippedCandidate {
                        task_id: record.scope.clone(),
                        reason: "actor already holds this reservation, but it is no longer\
                                 eligible; refusing to reserve a second task"
                            .to_string(),
                    }],
                });
            }
        }
    }
    let ranked = rank_next_candidates(candidates);
    let mut skipped: Vec<NextSkippedCandidate> = Vec::new();
    for candidate in &ranked {
        let Some(task) = find_authority_task(authority_tasks, &candidate.task_id, &prefix) else {
            skipped.push(NextSkippedCandidate {
                task_id: candidate.task_id.clone(),
                reason: "task left the authoritative corpus before the claim".to_string(),
            });
            continue;
        };
        match claim_task(project, task, actor, lease_ttl_secs, now_unix) {
            Ok(record) => {
                let capsule = deliver_capsule(project, &record, capsule_budget, now_unix);
                return Ok(NextClaimOutcome::Claimed {
                    record,
                    candidate: candidate.clone(),
                    skipped,
                    recovered_existing: false,
                    capsule,
                });
            }
            Err(ClaimStoreError::Claim(
                error @ (ClaimError::Contended { .. } | ClaimError::Quarantined { .. }),
            )) => {
                skipped.push(NextSkippedCandidate {
                    task_id: candidate.task_id.clone(),
                    reason: error.to_string(),
                });
            }
            Err(error) => return Err(error),
        }
    }
    let refreshed = collect_local_candidates(project, authority_tasks, Some(actor), now_unix)?;
    Ok(NextClaimOutcome::NoWork {
        explanations: build_why_reports(refreshed),
        skipped,
    })
}

/// JSON form of a read-only next selection. `reserved` is always
/// false here: previewing selects, it never reserves.
#[must_use]
pub fn next_selection_json(selection: &NextSelection) -> Value {
    json!({
        "outcome": if selection.selected.is_some() { "suggested" } else { "no-work" },
        "reserved": false,
        "suggestionDoesNotReserve": true,
        "selected": selection.selected.as_ref().map(next_candidate_json),
        "rankedEligible": selection.ranked_eligible.iter().map(next_candidate_json).collect::<Vec<_>>(),
        "explanations": selection.explanations.iter().map(why_report_json).collect::<Vec<_>>(),
    })
}

/// JSON form of a capsule delivery attempt.
#[must_use]
pub fn capsule_delivery_json(delivery: &CapsuleDelivery) -> Value {
    match delivery {
        CapsuleDelivery::Delivered(capsule) => json!({
            "status": "delivered",
            "capsule": serde_json::to_value(capsule).unwrap_or(Value::Null),
        }),
        CapsuleDelivery::Failed {
            task_id,
            generation,
            holder_subject,
            lease_expires_at_unix,
            error,
        } => json!({
            "status": "failed",
            "taskId": task_id,
            "generation": generation,
            "holderSubject": holder_subject,
            "leaseExpiresAtUnix": lease_expires_at_unix,
            "error": error,
            "recovery": "re-run next --claim for the same actor to recover this reservation",
        }),
    }
}

/// JSON form of one skipped candidate.
#[must_use]
pub fn skipped_candidate_json(skipped: &NextSkippedCandidate) -> Value {
    json!({ "taskId": skipped.task_id, "reason": skipped.reason })
}

/// JSON form of a next-claim outcome.
#[must_use]
pub fn next_claim_outcome_json(outcome: &NextClaimOutcome) -> Value {
    match outcome {
        NextClaimOutcome::Claimed {
            record,
            candidate,
            skipped,
            recovered_existing,
            capsule,
        } => json!({
            "outcome": "claimed",
            "reserved": true,
            "recoveredExisting": recovered_existing,
            "record": hodei_boards_backlog::claims::claim_record_json(
                record,
                &candidate.eligibility.claim_scope_visibility,
            ),
            "candidate": next_candidate_json(candidate),
            "skipped": skipped.iter().map(skipped_candidate_json).collect::<Vec<_>>(),
            "capsuleDelivery": capsule_delivery_json(capsule),
        }),
        NextClaimOutcome::NoWork {
            explanations,
            skipped,
        } => json!({
            "outcome": "no-work",
            "reserved": false,
            "explanations": explanations.iter().map(why_report_json).collect::<Vec<_>>(),
            "skipped": skipped.iter().map(skipped_candidate_json).collect::<Vec<_>>(),
        }),
    }
}

/// Plain-text form of a next-claim outcome.
#[must_use]
pub fn render_next_claim_plain(outcome: &NextClaimOutcome) -> String {
    match outcome {
        NextClaimOutcome::Claimed {
            record,
            candidate,
            skipped,
            recovered_existing,
            capsule,
        } => {
            let mut out = format!(
                "{} {} generation {} holder {} lease expires at {}\n",
                if *recovered_existing {
                    "Recovered"
                } else {
                    "Claimed"
                },
                record.scope,
                record.generation,
                record.holder_subject.as_deref().unwrap_or("-"),
                record.lease_expires_at_unix
            );
            out.push_str(&format!(
                "Tie-break: {}\n",
                candidate.tie_break_keys().join(", ")
            ));
            for entry in skipped {
                out.push_str(&format!("Skipped {}: {}\n", entry.task_id, entry.reason));
            }
            match capsule {
                CapsuleDelivery::Delivered(capsule) => {
                    out.push_str(&crate::task_context::render_plain(capsule));
                }
                CapsuleDelivery::Failed {
                    task_id,
                    generation,
                    holder_subject,
                    lease_expires_at_unix,
                    error,
                } => {
                    out.push_str(&format!(
                        "Capsule delivery failed for {} generation {} holder {} lease expires at {}: {}\n",
                        task_id, generation, holder_subject, lease_expires_at_unix, error
                    ));
                    out.push_str(
                        "Recovery: re-run next --claim for the same actor to recover this reservation.\n",
                    );
                }
            }
            out
        }
        NextClaimOutcome::NoWork {
            explanations,
            skipped,
        } => {
            let mut out = String::from("No work available.\n");
            for entry in skipped {
                out.push_str(&format!("Skipped {}: {}\n", entry.task_id, entry.reason));
            }
            for explanation in explanations {
                out.push_str(&render_why_plain(explanation));
                out.push('\n');
            }
            out
        }
    }
}
