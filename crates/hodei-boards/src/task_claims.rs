//! Local-profile claim use cases shared by CLI, MCP and the local API
//! (HDB-29 / AG-01), organized by responsibility (HDB-133).
//!
//! Every local surface funnels claim/renew/release/explain through
//! these functions so there is exactly one eligibility
//! implementation per profile. The actor is the declared local
//! principal supplied explicitly by the caller (`--actor`, tool
//! argument, request body); it is never derived from the task
//! assignee, an execution session or a claim reference, and it
//! carries no hosted write authority.
//!
//! # Layering (HDB-133)
//!
//! - `identity` — verified frontier types: source scope, scoped
//!   task identifier, fencing generation, confirmed reservation
//!   (HDB-122).
//! - `authority` — the [`ClaimAuthority`] contract (HDB-113) and
//!   the local claim operations issued through it.
//! - `selection` — pure candidate building and ranking over
//!   plain task/report data: no store access, no I/O, no
//!   instrumentation parameter.
//! - `explain` — the pure explanation core
//!   ([`explain_from_inputs`], `explain_candidates_pure`,
//!   [`select_next_candidates_pure`]) plus the snapshot/collection
//!   adapters that read claim records through an authority.
//! - `planning_view` — immutable planning projections
//!   ([`PlanningView`], HDB-115) and the read-only `next`/`why`
//!   routes derived from them.
//! - `metrics` — the opt-in [`NextInstrumentation`] accumulator.
//!
//! `claim_next` (below) is thin orchestration over those layers:
//! read one snapshot through the authority, run the pure
//! selection over its maps, then confirm through the live
//! authority. Measurement exists only in the explicit
//! `*_with_instrumentation` adapters, which time the pure
//! stages and fold the counts they return; the uninstrumented
//! path never sees an accumulator, so measuring cannot change
//! what is measured (AC1: identical `why`/`next` reasons with
//! and without instrumentation). Confirmation always
//! revalidates under the authority, so a holder change between
//! the snapshot reading and the claim attempt contends instead
//! of granting from stale state (AC2), and the fencing
//! generation refuses older reservations (HDB-122).

use hodei_boards_backlog::claims::{ClaimStoreError, FileClaimStore};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{ClaimError, ClaimRecord, ContextCapsule};
use serde_json::{json, Value};

mod authority;
mod explain;
mod identity;
mod metrics;
mod planning_view;
mod selection;

pub use authority::{
    claim_task, claim_task_scoped, claim_task_with_authority,
    claim_task_with_authority_and_revision, find_task_in, local_principal, release_task,
    renew_task, ClaimAuthority,
};
pub use explain::{
    collect_local_candidates, collect_local_candidates_with_instrumentation, explain_from_inputs,
    explain_task, explain_task_with_authority, explain_task_with_instrumentation, render_why_plain,
    select_next_candidates_pure, why_report_json, WhyReport,
};
pub use identity::{
    present_reservation, ClaimGeneration, ConfirmedReservation, ScopedTaskId, SourceScope,
};
pub use metrics::NextInstrumentation;
pub use planning_view::{
    next_selection_json, preview_next, preview_next_with_instrumentation, why_task, NextSelection,
    PlanningCoverage, PlanningView,
};
pub use selection::{
    build_next_candidates_pure, compare_next_candidates, next_candidate_json, priority_rank,
    rank_next_candidates_pure, NextCandidate,
};

use explain::{
    build_why_reports_with_coverage_counted, build_why_reports_with_coverage_pure, collect_core,
    AttemptSnapshot, SnapshotReadCount,
};
use metrics::{add_elapsed, measure_start};
use selection::{
    build_next_candidates_pure as build_pure, find_authority_task_pure, find_own_held_pure,
    rank_next_candidates_pure as rank_pure,
};

/// Default claim lease when a surface does not state one (one hour).
pub const DEFAULT_CLAIM_TTL_SECS: i64 = 3_600;

/// Current local time for claim surfaces that do not inject one.
#[must_use]
pub fn claim_now() -> i64 {
    hodei_boards_backlog::claims::now_unix()
}

// --- Coordinated next-work selection (HDB-85 / DIST-AG1) ---
//
// `next` composes the existing eligibility explanation with the
// configured priority order and the dependents impact, and reserves
// at most one task through the existing claim primitives. It creates
// no third reservation mechanism and no second operation identity:
// the local profile reserves through `claim_task`, the hosted
// profile through `HostedClaimService::claim_operation`.
//
// Delivery eligibility is always decided against the authoritative
// corpus the caller hands in (freshly loaded tasks plus the live
// claim store), never against a readiness index or any other cached
// projection: `isReady` means dependencies resolved, never free, and
// a stale index can never certify that no blocker exists.

/// Builds next-work candidates from tasks and their eligibility
/// reports (matched by shared identifier equality, first report
/// wins). Tasks without a report are skipped instead of guessed.
///
/// The reports are indexed once by canonical identifier keys
/// (HDB-112), so crossing costs one hash lookup per task instead
/// of a linear scan of the reports per task; the selected report
/// per task is exactly the first one the previous linear scan
/// found, duplicates included.
#[must_use]
pub fn build_next_candidates(
    tasks: &[Task],
    reports: &[hodei_boards_backlog::claims::EligibilityReport],
    config: &hodei_boards_backlog::config::BacklogConfig,
) -> Vec<NextCandidate> {
    build_pure(tasks, reports, config).0
}

/// [`build_next_candidates`] accumulating the report-crossing
/// comparison count and phase timing into `instrumentation`.
/// Selection is identical to the plain variant on identical inputs
/// (HDB-111): the adapter times and folds the pure core's
/// returned counts, it never recomputes a selection.
#[must_use]
pub fn build_next_candidates_with_instrumentation(
    tasks: &[Task],
    reports: &[hodei_boards_backlog::claims::EligibilityReport],
    config: &hodei_boards_backlog::config::BacklogConfig,
    instrumentation: &mut NextInstrumentation,
) -> Vec<NextCandidate> {
    let started = measure_start(true);
    let (candidates, counts) = build_pure(tasks, reports, config);
    instrumentation.report_cross_comparisons += counts.report_cross_comparisons;
    instrumentation.candidates_built += counts.candidates_built;
    add_elapsed(&mut instrumentation.build_candidates_duration, started);
    candidates
}

/// Keeps only eligible candidates and sorts them into delivery
/// order. Eligibility here is the shared report verdict, already
/// decided against the authoritative corpus and the live claim
/// records; baseline readiness alone never qualifies a candidate.
pub fn rank_next_candidates(candidates: Vec<NextCandidate>) -> Vec<NextCandidate> {
    rank_pure(candidates).0
}

/// [`rank_next_candidates`] accumulating the sorting comparison
/// count and phase timing into `instrumentation`. Selection is
/// identical to the plain variant on identical inputs (HDB-111).
pub fn rank_next_candidates_with_instrumentation(
    candidates: Vec<NextCandidate>,
    instrumentation: &mut NextInstrumentation,
) -> Vec<NextCandidate> {
    let started = measure_start(true);
    let (ranked, comparisons) = rank_pure(candidates);
    instrumentation.rank_comparisons += comparisons;
    add_elapsed(&mut instrumentation.rank_duration, started);
    ranked
}

/// Builds one explanation per candidate: eligible tasks first in
/// delivery order, then ineligible tasks in the same reproducible
/// key order, each carrying its rank and the selected next task.
///
/// The pure builder cannot see the universe behind the
/// candidates, so its reports declare
/// [`PlanningCoverage::Partial`] over the candidates received
/// (HDB-115); corpus-backed paths (`why_task`, `preview_next`,
/// `claim_next`, [`PlanningView`]) stamp their declared coverage
/// instead.
#[must_use]
pub fn build_why_reports(candidates: Vec<NextCandidate>) -> Vec<WhyReport> {
    let covered_tasks = candidates.len();
    build_why_reports_with_coverage_pure(candidates, PlanningCoverage::Partial, covered_tasks).0
}

/// [`build_why_reports`] accumulating its sorting comparisons,
/// rank-scan visits and phase timing into `instrumentation`.
/// Selection is identical to the plain variant on identical inputs
/// (HDB-111).
#[must_use]
pub fn build_why_reports_with_instrumentation(
    candidates: Vec<NextCandidate>,
    instrumentation: &mut NextInstrumentation,
) -> Vec<WhyReport> {
    let covered_tasks = candidates.len();
    build_why_reports_with_coverage_counted(
        candidates,
        PlanningCoverage::Partial,
        covered_tasks,
        Some(instrumentation),
    )
}

/// A candidate the claim loop had to skip, with the typed reason
/// in plain words (contention, quarantine, or an adoption that no
/// longer holds the task).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextSkippedCandidate {
    /// Task identifier as written, relative to the source whose
    /// claim loop skipped it. Explanations only: never a handle
    /// that can confirm a mutation.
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
        /// Confirmed reservation that stands despite the failure:
        /// source, task, generation and holder bound together.
        reservation: ConfirmedReservation,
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
        /// Verified reservation minted from `record` for this
        /// call's source: the write-capable handle for the reserved
        /// task (confirm, renew, release). It can never act in
        /// another source, on another task, or at another generation.
        reservation: ConfirmedReservation,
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
    reservation: &ConfirmedReservation,
    lease_expires_at_unix: i64,
    capsule_budget: u32,
    now_unix: i64,
) -> CapsuleDelivery {
    let mut params =
        crate::task_context::ContextRequestParams::new(reservation.task_id().to_string(), now_unix);
    params.budget = capsule_budget;
    match crate::task_context::build_local(project, &params) {
        Ok(capsule) => CapsuleDelivery::Delivered(capsule),
        Err(error) => CapsuleDelivery::Failed {
            reservation: reservation.clone(),
            lease_expires_at_unix,
            error: error.to_string(),
        },
    }
}

fn claim_task_counted(
    authority: &dyn ClaimAuthority,
    task: &Task,
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    observed_revision: Option<String>,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> Result<ClaimRecord, ClaimStoreError> {
    let started = measure_start(instrumentation.is_some());
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.claim_attempts += 1;
    }
    let result = claim_task_with_authority_and_revision(
        authority,
        task,
        actor,
        lease_ttl_secs,
        now_unix,
        observed_revision,
    );
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.claim_attempt_duration, started);
    }
    result
}

fn deliver_capsule_counted(
    project: &ProjectContext,
    reservation: &ConfirmedReservation,
    lease_expires_at_unix: i64,
    capsule_budget: u32,
    now_unix: i64,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> CapsuleDelivery {
    let started = measure_start(instrumentation.is_some());
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.capsule_deliveries += 1;
    }
    let delivery = deliver_capsule(
        project,
        reservation,
        lease_expires_at_unix,
        capsule_budget,
        now_unix,
    );
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.capsule_duration, started);
    }
    delivery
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
///
/// Selection reads are taken once per identity at the start of
/// the attempt (HDB-114): one snapshot feeds the own-held scan,
/// every eligibility explanation and each claim attempt's
/// observed revision. Confirmation stays conditional — every
/// claim attempt revalidates the live record inside the
/// authority, so a holder change after the snapshot read
/// contends and is skipped instead of granting from stale
/// state. Only the explained no-work refresh after an exhausted
/// claim loop reads again, as an identified revalidation.
///
/// Since HDB-133 the candidate reading itself is the pure
/// [`select_next_candidates_pure`] core over the snapshot maps;
/// this function only orchestrates snapshot reads, pure
/// selection, live confirmation and capsule delivery.
pub fn claim_next(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    capsule_budget: u32,
) -> Result<NextClaimOutcome, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    claim_next_with_authority(
        project,
        authority_tasks,
        actor,
        lease_ttl_secs,
        now_unix,
        capsule_budget,
        &store,
    )
}

/// [`claim_next`] reserving through the selected [`ClaimAuthority`]
/// instead of the project's local file store: the own-reservation
/// scan, every eligibility read and every claim attempt go to that
/// one authority. A read or claim failure from it propagates (a
/// contended candidate is still skipped with its reason); the call
/// never falls back to a local file reservation when the selected
/// authority is unavailable.
pub fn claim_next_with_authority(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    capsule_budget: u32,
    authority: &dyn ClaimAuthority,
) -> Result<NextClaimOutcome, ClaimStoreError> {
    claim_next_core(
        project,
        authority_tasks,
        actor,
        lease_ttl_secs,
        now_unix,
        capsule_budget,
        None,
        authority,
    )
}

/// [`claim_next`] accumulating the own-scan reads, collection
/// sub-phases, authority-lookup comparisons, claim attempts and
/// capsule deliveries into `instrumentation`. Outcome is identical
/// to the plain variant on identical inputs (HDB-111).
pub fn claim_next_with_instrumentation(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    capsule_budget: u32,
    instrumentation: &mut NextInstrumentation,
) -> Result<NextClaimOutcome, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    claim_next_core(
        project,
        authority_tasks,
        actor,
        lease_ttl_secs,
        now_unix,
        capsule_budget,
        Some(instrumentation),
        &store,
    )
}

fn claim_next_core(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    capsule_budget: u32,
    mut instrumentation: Option<&mut NextInstrumentation>,
    authority: &dyn ClaimAuthority,
) -> Result<NextClaimOutcome, ClaimStoreError> {
    // Validate the actor before any counted phase, so a refused
    // attempt leaves a caller-owned accumulator at zero.
    let principal = local_principal(actor)?;
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    // The one source this call may reserve in (HDB-122): every
    // confirmed record below is minted into a reservation bound to
    // it, so the outcome can never act in another source. Pure
    // binding from the opened project; no store read is added.
    let source = SourceScope::from_project(project);
    // One initial read per identity for the whole attempt
    // (HDB-114): this snapshot both locates the actor's own held
    // reservation and feeds the pure selection below. A read
    // failure propagates fail-closed before any explanation.
    let own_scan_started = measure_start(instrumentation.is_some());
    let snapshot = AttemptSnapshot::build(
        authority_tasks,
        authority,
        SnapshotReadCount::OwnScan,
        instrumentation.as_deref_mut(),
    )?;
    let own_held = find_own_held_pure(authority_tasks, &snapshot.claims, &principal, now_unix);
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.own_scan_duration, own_scan_started);
    }
    // Pure candidate reading over the snapshot maps (HDB-133):
    // identical candidates and reasons whether or not the
    // adapter above counted the snapshot reads.
    let candidates = collect_core(
        project,
        authority_tasks,
        Some(actor),
        now_unix,
        instrumentation.as_deref_mut(),
        authority,
        Some(&snapshot),
        SnapshotReadCount::ExplainPath,
    )?;
    if let Some(record) = own_held {
        let mut matched_candidate: Option<&NextCandidate> = None;
        let mut comparisons = 0u64;
        for candidate in &candidates {
            comparisons += 1;
            if task::task_ids_equal(&candidate.task_id, &record.scope, &prefix) {
                matched_candidate = Some(candidate);
                break;
            }
        }
        if let Some(instr) = instrumentation.as_deref_mut() {
            instr.authority_lookup_comparisons += comparisons;
        }
        match matched_candidate {
            Some(candidate) if candidate.eligibility.eligible => {
                let (task_opt, comparisons) =
                    find_authority_task_pure(authority_tasks, &record.scope, &prefix);
                if let Some(instr) = instrumentation.as_deref_mut() {
                    instr.authority_lookup_comparisons += comparisons;
                }
                let task = task_opt
                    .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))?;
                let confirmed = claim_task_counted(
                    authority,
                    task,
                    actor,
                    lease_ttl_secs,
                    now_unix,
                    snapshot.observed_revision(task),
                    instrumentation.as_deref_mut(),
                )?;
                let reservation = ConfirmedReservation::from_record(&source, &confirmed)?;
                let capsule = deliver_capsule_counted(
                    project,
                    &reservation,
                    confirmed.lease_expires_at_unix,
                    capsule_budget,
                    now_unix,
                    instrumentation.as_deref_mut(),
                );
                return Ok(NextClaimOutcome::Claimed {
                    record: confirmed,
                    reservation,
                    candidate: candidate.clone(),
                    skipped: Vec::new(),
                    recovered_existing: true,
                    capsule,
                });
            }
            _ => {
                return Ok(NextClaimOutcome::NoWork {
                    explanations: build_why_reports_with_coverage_counted(
                        candidates,
                        PlanningCoverage::Complete,
                        authority_tasks.len(),
                        instrumentation.as_deref_mut(),
                    ),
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
    let rank_started = measure_start(instrumentation.is_some());
    let (ranked, rank_comparisons) = rank_pure(candidates);
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.rank_comparisons += rank_comparisons;
        add_elapsed(&mut instr.rank_duration, rank_started);
    }
    let mut skipped: Vec<NextSkippedCandidate> = Vec::new();
    for candidate in &ranked {
        let (task_opt, comparisons) =
            find_authority_task_pure(authority_tasks, &candidate.task_id, &prefix);
        if let Some(instr) = instrumentation.as_deref_mut() {
            instr.authority_lookup_comparisons += comparisons;
        }
        let Some(task) = task_opt else {
            skipped.push(NextSkippedCandidate {
                task_id: candidate.task_id.clone(),
                reason: "task left the authoritative corpus before the claim".to_string(),
            });
            continue;
        };
        match claim_task_counted(
            authority,
            task,
            actor,
            lease_ttl_secs,
            now_unix,
            snapshot.observed_revision(task),
            instrumentation.as_deref_mut(),
        ) {
            Ok(record) => {
                let reservation = ConfirmedReservation::from_record(&source, &record)?;
                let capsule = deliver_capsule_counted(
                    project,
                    &reservation,
                    record.lease_expires_at_unix,
                    capsule_budget,
                    now_unix,
                    instrumentation.as_deref_mut(),
                );
                return Ok(NextClaimOutcome::Claimed {
                    record,
                    reservation,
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
    // Identified revalidation (HDB-114): the claim loop is
    // exhausted, so the no-work explanations are refreshed
    // against live state — a holder that changed mid-attempt
    // must show its new contention, not the snapshot's stale
    // verdict. These second reads charge the revalidation
    // counters, never the initial-read ones.
    let refreshed = collect_core(
        project,
        authority_tasks,
        Some(actor),
        now_unix,
        instrumentation.as_deref_mut(),
        authority,
        None,
        SnapshotReadCount::Revalidation,
    )?;
    Ok(NextClaimOutcome::NoWork {
        explanations: build_why_reports_with_coverage_counted(
            refreshed,
            PlanningCoverage::Complete,
            authority_tasks.len(),
            instrumentation.as_deref_mut(),
        ),
        skipped,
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
            reservation,
            lease_expires_at_unix,
            error,
        } => json!({
            "status": "failed",
            "taskId": reservation.task_id(),
            "generation": reservation.generation().get(),
            "holderSubject": reservation.holder().subject,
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
            reservation: _,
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
            reservation: _,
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
                    reservation,
                    lease_expires_at_unix,
                    error,
                } => {
                    out.push_str(&format!(
                        "Capsule delivery failed for {} generation {} holder {} lease expires at {}: {}\n",
                        reservation.task_id(),
                        reservation.generation(),
                        reservation.holder().subject,
                        lease_expires_at_unix,
                        error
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

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_backlog::claims::ClaimStoreError;
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::ConfigLocation;
    use hodei_boards_core::PROVIDER_HOSTED_SQL;
    use hodei_boards_core::{ClaimError, ClaimRecord, PRINCIPAL_LOCAL, PROVIDER_COMPATIBLE_FILE};
    use hodei_hrn::Hrn;
    use std::path::{Path, PathBuf};

    fn synthesized_project(backlog_path: PathBuf) -> ProjectContext {
        let root = backlog_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        ProjectContext {
            root: root.clone(),
            backlog_dir_name: "backlog".to_string(),
            backlog_path,
            config_path: root.join("backlog/config.yml"),
            config_source: ConfigLocation::Folder,
            config: BacklogConfig::default(),
            config_written: false,
            checkout: None,
        }
    }

    fn record(scope: &str, provider: &str, generation: u64) -> ClaimRecord {
        ClaimRecord {
            scope: scope.to_string(),
            provider: provider.to_string(),
            status: "active".to_string(),
            holder_subject: Some("alice".to_string()),
            holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
            holder_account: None,
            generation,
            lease_expires_at_unix: 4_600,
            observed_revision: None,
            quarantined: false,
            unresolved_operations: 0,
            session_id: None,
        }
    }

    #[test]
    fn generation_construction_refuses_zero() {
        assert_eq!(ClaimGeneration::new(0), None);
        assert_eq!(ClaimGeneration::new(1).map(|g| g.get()), Some(1));
        assert_eq!(
            ClaimGeneration::from_record(&record("TASK-1", PROVIDER_COMPATIBLE_FILE, 0)),
            None
        );
    }

    #[test]
    fn task_binding_refuses_malformed_visible_ids() {
        let source =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        assert!(matches!(
            source.task_id(""),
            Err(ClaimStoreError::Claim(ClaimError::InvalidInput("task id")))
        ));
        assert!(source.task_id("TASK\n1").is_err());
        assert!(source.task_id(&"x".repeat(513)).is_err());
        assert!(source.task_id("TASK-1").is_ok());
    }

    #[test]
    fn same_short_id_in_two_sources_is_two_tasks() {
        let source_a =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        let source_b =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-b/backlog")));
        let reopened_a =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        assert_eq!(source_a, reopened_a);
        assert_ne!(source_a, source_b);
        let task_a = source_a.task_id("TASK-1").expect("bind in a");
        let task_b = source_b.task_id("TASK-1").expect("bind in b");
        assert_eq!(task_a.task_id(), task_b.task_id(), "same visible label");
        assert_ne!(task_a, task_b, "distinct qualified identity");
    }

    #[test]
    fn reservation_minting_refuses_mismatched_record_parts() {
        let source =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        // Wrong provider: a hosted record never mints a local reservation.
        let hosted = record("TASK-1", PROVIDER_HOSTED_SQL, 1);
        assert!(matches!(
            ConfirmedReservation::from_record(&source, &hosted),
            Err(ClaimStoreError::Claim(ClaimError::InvalidInput(
                "reservation provider"
            )))
        ));
        // Corrupt generation 0.
        let zero = record("TASK-1", PROVIDER_COMPATIBLE_FILE, 0);
        assert!(ConfirmedReservation::from_record(&source, &zero).is_err());
        // Released tombstone shape without a holder cannot mint.
        let mut holderless = record("TASK-1", PROVIDER_COMPATIBLE_FILE, 1);
        holderless.holder_subject = None;
        assert!(ConfirmedReservation::from_record(&source, &holderless).is_err());
        // A sound record mints the bound reservation and its token.
        let sound = record("TASK-1", PROVIDER_COMPATIBLE_FILE, 3);
        let reservation = ConfirmedReservation::from_record(&source, &sound).expect("mint");
        assert_eq!(reservation.task_id(), "TASK-1");
        assert_eq!(reservation.generation().get(), 3);
        assert_eq!(reservation.holder().subject, "alice");
        let token = reservation.token();
        assert_eq!(token.scope, "TASK-1");
        assert_eq!(token.generation, 3);
    }

    #[test]
    fn global_id_bridge_distinguishes_sources_and_refuses_non_sources() {
        use hodei_boards_core::{HRN_BACKLOG_SOURCE_TYPE, HRN_PROJECT_TYPE, HRN_SERVICE};
        let source_a =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        let source_b =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-b/backlog")));
        let task_a = source_a.task_id("TASK-1").expect("bind in a");
        let task_b = source_b.task_id("TASK-1").expect("bind in b");
        let hrn_a = Hrn::new(
            "hodei",
            HRN_SERVICE,
            "global",
            "acme",
            HRN_BACKLOG_SOURCE_TYPE,
            "src-a",
        )
        .expect("source a hrn");
        let hrn_b = Hrn::new(
            "hodei",
            HRN_SERVICE,
            "global",
            "acme",
            HRN_BACKLOG_SOURCE_TYPE,
            "src-b",
        )
        .expect("source b hrn");
        let global_a = task_a.global_id(hrn_a).expect("global a");
        let global_b = task_b.global_id(hrn_b).expect("global b");
        assert_ne!(global_a, global_b);
        assert_eq!(global_a.visible_id(), "TASK-1");
        let project_hrn = Hrn::new(
            "hodei",
            HRN_SERVICE,
            "global",
            "acme",
            HRN_PROJECT_TYPE,
            "src-a",
        )
        .expect("project hrn");
        assert!(
            task_a.global_id(project_hrn).is_err(),
            "a project HRN is not a source"
        );
    }
}
