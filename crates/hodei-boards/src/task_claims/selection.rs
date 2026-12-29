//! Pure next-work candidate selection (HDB-133): given tasks and
//! eligibility reports as plain data, build, rank and locate
//! candidates. No store access, no I/O and no instrumentation
//! parameter exists in this module; comparison counts travel
//! back as plain return values for the opt-in metrics adapters
//! in the facade to fold into `NextInstrumentation`.

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashMap;

use hodei_boards_backlog::claims::{eligibility_json, ClaimStoreError, EligibilityReport};
use hodei_boards_backlog::config::{priority_options, BacklogConfig};
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{ClaimRecord, VerifiedPrincipal};
use serde_json::{json, Value};

use super::identity::{ScopedTaskId, SourceScope};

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
    /// Task identifier as written: a source-relative label with no
    /// write authority. Bind it to its source with
    /// [`NextCandidate::scoped_task_id`] before acting on it.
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

    /// Binds this candidate's visible identifier to `source`: the
    /// typed task identity the claim frontier acts on. The plain
    /// `task_id` field stays the source-relative label (selection
    /// and explanations carry no write authority); only a
    /// [`crate::task_claims::ConfirmedReservation`] minted from a confirmed record for
    /// that scoped task can confirm, renew or release.
    pub fn scoped_task_id(&self, source: &SourceScope) -> Result<ScopedTaskId, ClaimStoreError> {
        source.task_id(&self.task_id)
    }
}

/// The two hash keys one identifier is filed under, mirroring
/// [`hodei_boards_backlog::task::ReadinessIndex`]: its bare
/// canonical numeric body (`#1.2`) and its fallback normalized
/// form (`$TASK-1`). Those are exactly the two branches of
/// [`task::task_ids_equal`]: identifiers the numeric branch
/// equates share the numeric key, and identifiers only the
/// fallback string branch equates share the fallback key, so an
/// equal report always sits in a bucket the task lookup visits.
fn report_index_keys(task_id: &str, prefix: &str) -> (Option<String>, String) {
    let numeric = task::numeric_body_key(task_id).map(|body| format!("#{body}"));
    let fallback = format!("${}", task::fallback_id_norm(task_id, prefix));
    (numeric, fallback)
}

/// Ascending union of two report-index buckets (each already in
/// report order): every candidate once, earliest report first, so
/// the confirmation walk below meets reports in the same order
/// the previous linear scan did.
fn merge_report_candidates(
    numeric_bucket: Option<&Vec<usize>>,
    fallback_bucket: Option<&Vec<usize>>,
) -> Vec<usize> {
    match (numeric_bucket, fallback_bucket) {
        (None, None) => Vec::new(),
        (Some(bucket), None) => bucket.clone(),
        (None, Some(bucket)) => bucket.clone(),
        (Some(numeric_bucket), Some(fallback_bucket)) => {
            let mut merged = Vec::with_capacity(numeric_bucket.len() + fallback_bucket.len());
            let (mut numeric_at, mut fallback_at) = (0usize, 0usize);
            while numeric_at < numeric_bucket.len() || fallback_at < fallback_bucket.len() {
                let next = match (
                    numeric_bucket.get(numeric_at),
                    fallback_bucket.get(fallback_at),
                ) {
                    (Some(left), Some(right)) => (*left).min(*right),
                    (Some(left), None) => *left,
                    (None, Some(right)) => *right,
                    (None, None) => break,
                };
                if numeric_bucket.get(numeric_at) == Some(&next) {
                    numeric_at += 1;
                }
                if fallback_bucket.get(fallback_at) == Some(&next) {
                    fallback_at += 1;
                }
                if merged.last() != Some(&next) {
                    merged.push(next);
                }
            }
            merged
        }
    }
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

/// Comparison/built counts of one pure candidate crossing,
/// returned as data for the opt-in metrics adapters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildCounts {
    /// `task_ids_equal` confirmations against indexed reports.
    pub report_cross_comparisons: u64,
    /// Candidates assembled.
    pub candidates_built: u64,
}

/// Pure crossing of tasks with eligibility reports (HDB-112
/// indexing, HDB-133 purity): reports are indexed once by
/// canonical identifier keys, so crossing costs one hash lookup
/// per task; the selected report per task is exactly the first
/// one the previous linear scan found, duplicates included.
/// Tasks without a report are skipped instead of guessed. No
/// instrumentation parameter exists here; counts return as data.
pub fn build_next_candidates_pure(
    tasks: &[Task],
    reports: &[EligibilityReport],
    config: &BacklogConfig,
) -> (Vec<NextCandidate>, BuildCounts) {
    let mut counts = BuildCounts::default();
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    // Index the reports once (HDB-112). Buckets keep every report
    // in slice order — duplicates are never overwritten — and the
    // index is built only from the caller's slices, so it cannot
    // mix in another source's reports or expose a task that is
    // not in `tasks` (DT-11 authority stays with the caller,
    // which passes only its authoritative corpus here).
    let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
    for (position, report) in reports.iter().enumerate() {
        let (numeric_key, fallback_key) = report_index_keys(&report.task_id, &prefix);
        if let Some(numeric_key) = numeric_key {
            by_key.entry(numeric_key).or_default().push(position);
        }
        by_key.entry(fallback_key).or_default().push(position);
    }
    let mut candidates = Vec::new();
    for task in tasks {
        let (numeric_key, fallback_key) = report_index_keys(&task.id, &prefix);
        let numeric_bucket = numeric_key.as_deref().and_then(|key| by_key.get(key));
        let fallback_bucket = by_key.get(fallback_key.as_str());
        let candidate_positions = merge_report_candidates(numeric_bucket, fallback_bucket);
        // Confirm with the shared equality, earliest candidate
        // first: the winner is the first report the linear scan
        // would have found, and bucket-mates that merely share a
        // key (aliases of a different task) never win.
        let mut matched: Option<&EligibilityReport> = None;
        for position in candidate_positions {
            let report = &reports[position];
            counts.report_cross_comparisons += 1;
            if task::task_ids_equal(&report.task_id, &task.id, &prefix) {
                matched = Some(report);
                break;
            }
        }
        let Some(report) = matched else {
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
        counts.candidates_built += 1;
    }
    (candidates, counts)
}

/// Pure ranking: keeps only eligible candidates and sorts them
/// into delivery order. Returns the comparison count as data;
/// the plain path discards it.
pub fn rank_next_candidates_pure(candidates: Vec<NextCandidate>) -> (Vec<NextCandidate>, u64) {
    let comparisons = Cell::new(0u64);
    let mut ranked: Vec<NextCandidate> = candidates
        .into_iter()
        .filter(|candidate| candidate.eligibility.eligible)
        .collect();
    ranked.sort_by(|left, right| {
        comparisons.set(comparisons.get() + 1);
        compare_next_candidates(left, right)
    });
    (ranked, comparisons.get())
}

/// Pure authority-corpus lookup by shared identifier equality:
/// the matching task and the number of comparisons attempted,
/// as data for the metrics adapters.
pub(crate) fn find_authority_task_pure<'a>(
    tasks: &'a [Task],
    task_id: &str,
    prefix: &str,
) -> (Option<&'a Task>, u64) {
    let mut comparisons = 0u64;
    for candidate in tasks {
        comparisons += 1;
        if task::task_ids_equal(task_id, &candidate.id, prefix) {
            return (Some(candidate), comparisons);
        }
    }
    (None, comparisons)
}

/// Pure own-held scan over snapshot claim records (HDB-114):
/// the actor's first active, unexpired reservation in corpus
/// order, exactly the predicate the previous inline scan used.
/// Reads only the snapshot maps; confirmation still happens
/// exclusively through the live authority.
pub(crate) fn find_own_held_pure(
    tasks: &[Task],
    claims: &HashMap<String, Option<ClaimRecord>>,
    principal: &VerifiedPrincipal,
    now_unix: i64,
) -> Option<ClaimRecord> {
    for task in tasks {
        if let Some(Some(record)) = claims.get(&task.id) {
            if record.holder_matches(principal)
                && record.status == "active"
                && now_unix < record.lease_expires_at_unix
            {
                return Some(record.clone());
            }
        }
    }
    None
}
