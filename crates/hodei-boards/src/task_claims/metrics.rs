//! Opt-in cost counters and phase timings for next-work
//! selection (HDB-111 / HDB-133). This module only defines the
//! caller-owned accumulator; the pure selection core never sees
//! it. Instrumented adapters fold counts and durations returned
//! or measured around pure calls into this type.

use std::time::{Duration, Instant};

/// Opt-in cost counters and phase timings for next-work selection
/// (HDB-111). Instrumentation is off by default: the plain entry
/// points (`explain_task`, `build_next_candidates`,
/// `rank_next_candidates`, `build_why_reports`,
/// `collect_local_candidates`, `preview_next`, `claim_next`) take no
/// instrumentation and never collect, store or emit telemetry. Only
/// the explicit `*_with_instrumentation` variants accumulate into a
/// caller-owned value, so a measurement harness can compare the same
/// selection with and without instrumentation on identical inputs.
///
/// Counting rules, so a later optimisation can be judged against the
/// baseline this type records:
///
/// - Counters increment when the counted operation is attempted, so
///   a failed claim-store read still counts as a read attempt.
/// - Since HDB-114 one `claim_next` attempt (and one collection)
///   reads each identity's claim record and task revision at most
///   once initially: the opening snapshot serves the own-held scan
///   and every eligibility explanation of that attempt. Snapshot
///   hits increment `reused_claim_reads` /
///   `reused_task_revision_reads` instead of the read counters,
///   so reuse is visible rather than hidden. The refined no-work
///   explanation pass after an exhausted claim loop is an
///   identified revalidation: its reads increment
///   `revalidation_claim_reads` /
///   `revalidation_task_revision_reads`, never the initial-read
///   counters. Confirmation inside `ClaimAuthority::claim` always
///   revalidates under the authority's own mutex (counted as a
///   claim attempt, not as an initial read); a reused snapshot
///   never confirms by itself.
/// - Durations accumulate when the timed phase completes; a phase
///   that fails before completing adds no duration.
/// - Phase durations nest where the calls nest (`collect_duration`
///   contains the explain and build phases, `why_duration` contains
///   its internal ranking in the standalone why builder,
///   `explain_duration` contains the claim read, the revision read
///   and the pure eligibility computation). They are reported side
///   by side, never summed naively.
/// - Since HDB-115 `preview_next` and a [`crate::task_claims::PlanningView`] build
///   derive the ranking and the why explanations once from the
///   same candidates, without cloning the candidate set: the
///   shared ranking counts its comparisons once (in
///   `rank_comparisons` / `rank_duration`, not again inside the
///   why phase), and derivations from an already-built view
///   perform no reads and count nothing.
/// - `eligibility_duration` times the pure computation inside the
///   backlog crate (dependency resolution and dependents impact).
///   Comparisons performed inside that crate are not counted here;
///   only comparisons made by this module are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NextInstrumentation {
    /// Eligibility explanations attempted through `explain_task`.
    pub explain_calls: u64,
    /// Claim-store reads (`current`) attempted on the explain path
    /// at collection snapshot build. An explanation served from
    /// the attempt snapshot performs no read and counts under
    /// `reused_claim_reads` instead.
    pub claim_reads: u64,
    /// Claim-store reads attempted by the opening snapshot scan
    /// of `claim_next`, which both locates the actor's own held
    /// reservation and feeds that attempt's eligibility
    /// explanations (HDB-114); each identity is read once there.
    pub own_claim_reads: u64,
    /// Task-revision computations attempted while building an
    /// attempt snapshot (explain path or opening scan); each
    /// reads and hashes the task file when the task carries a
    /// file path. An explanation served from the snapshot counts
    /// under `reused_task_revision_reads` instead.
    pub task_revision_calls: u64,
    /// Explanations served from the attempt snapshot without a
    /// new claim-store read (HDB-114 reuse hits).
    pub reused_claim_reads: u64,
    /// Explanations served from the attempt snapshot without a
    /// new task-revision computation (HDB-114 reuse hits).
    pub reused_task_revision_reads: u64,
    /// Claim-store reads attempted by the identified revalidation
    /// pass that refreshes no-work explanations after the claim
    /// loop is exhausted (HDB-114). These are deliberate second
    /// reads, labelled as revalidation rather than initial reads.
    pub revalidation_claim_reads: u64,
    /// Task-revision computations attempted by that revalidation
    /// pass (HDB-114).
    pub revalidation_task_revision_reads: u64,
    /// Identifier comparisons attempted while crossing tasks with
    /// eligibility reports in `build_next_candidates`. Since HDB-112
    /// the crossing indexes the reports once (see
    /// `build_next_candidates_core`), so this counts only the
    /// `task_ids_equal` confirmations against indexed candidates —
    /// one per candidate bucket entry actually checked, never a
    /// linear scan per task. Index-build key computation and hash
    /// inserts are not comparisons and are not counted here; they
    /// are inside `build_candidates_duration`.
    pub report_cross_comparisons: u64,
    /// Candidates assembled by `build_next_candidates`.
    pub candidates_built: u64,
    /// Candidate comparisons attempted while sorting in
    /// `rank_next_candidates`, including rankings performed inside
    /// `build_why_reports`.
    pub rank_comparisons: u64,
    /// Candidate comparisons attempted by the ordering sort of
    /// `build_why_reports` itself.
    pub why_sort_comparisons: u64,
    /// Candidate visits while locating each eligible candidate's
    /// rank inside `build_why_reports`.
    pub why_rank_scan_visits: u64,
    /// Identifier comparisons attempted while locating authority
    /// tasks or the own-held candidate inside `claim_next`.
    pub authority_lookup_comparisons: u64,
    /// Claim attempts issued by `claim_next`, recovery included.
    pub claim_attempts: u64,
    /// Capsule delivery attempts issued by `claim_next`.
    pub capsule_deliveries: u64,
    /// Time spent in claim-store reads on the explain path.
    pub claim_read_duration: Duration,
    /// Time spent in the opening snapshot scan of `claim_next`,
    /// including its claim-store reads. The snapshot also feeds
    /// the attempt's explanations, so this duration nests those
    /// reads (see the counting rules above).
    pub own_scan_duration: Duration,
    /// Time spent computing task revisions on the explain path.
    pub task_revision_duration: Duration,
    /// Time spent in the pure eligibility computation.
    pub eligibility_duration: Duration,
    /// Total time spent in `explain_task`, sub-phases included.
    pub explain_duration: Duration,
    /// Time spent crossing tasks with reports in
    /// `build_next_candidates`.
    pub build_candidates_duration: Duration,
    /// Time spent filtering and sorting in `rank_next_candidates`.
    pub rank_duration: Duration,
    /// Total time spent in `build_why_reports`, internal ranking
    /// included.
    pub why_duration: Duration,
    /// Total time spent in `collect_local_candidates`.
    pub collect_duration: Duration,
    /// Time spent in claim attempts issued by `claim_next`.
    pub claim_attempt_duration: Duration,
    /// Time spent delivering context capsules after a claim.
    pub capsule_duration: Duration,
}

impl NextInstrumentation {
    /// Total identifier and ordering comparisons counted by this
    /// module: report crossing, ranking, why ordering and authority
    /// lookups.
    #[must_use]
    pub const fn total_comparisons(&self) -> u64 {
        self.report_cross_comparisons
            + self.rank_comparisons
            + self.why_sort_comparisons
            + self.authority_lookup_comparisons
    }

    /// Total physical reads counted by this module: explain-path
    /// claim reads, own-scan claim reads, task-revision
    /// computations and identified revalidation reads. Snapshot
    /// reuse hits (`reused_*`) are not reads and are excluded.
    #[must_use]
    pub const fn total_reads(&self) -> u64 {
        self.claim_reads
            + self.own_claim_reads
            + self.task_revision_calls
            + self.revalidation_claim_reads
            + self.revalidation_task_revision_reads
    }
}

pub(crate) fn measure_start(active: bool) -> Option<Instant> {
    active.then(Instant::now)
}

pub(crate) fn add_elapsed(slot: &mut Duration, started: Option<Instant>) {
    if let Some(started) = started {
        *slot += started.elapsed();
    }
}
