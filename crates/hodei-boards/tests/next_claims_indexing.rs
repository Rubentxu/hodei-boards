//! HDB-112 durable equivalence tests for the indexed report
//! crossing in `build_next_candidates`.
//!
//! The oracle below is the pre-HDB-112 linear scan transcribed
//! from the shared equality alone: for each task, the first
//! report (in slice order) for which `task_ids_equal` holds
//! wins, and a task without such a report is skipped. The
//! indexed implementation must reproduce that winner per task
//! exactly — prefixes, bare/leading-zero/dotted aliases, case,
//! missing reports, duplicate reports (never overwritten: the
//! earliest wins) and shuffled report order included — while
//! its instrumentation counts confirmations, not scans.

use std::collections::HashSet;

use hodei_boards::task_claims::{
    build_next_candidates, build_next_candidates_with_instrumentation, rank_next_candidates,
    NextCandidate, NextInstrumentation,
};
use hodei_boards_backlog::claims::EligibilityReport;
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::task::{task_ids_equal, Task};

fn memory_config(prefix: &str) -> BacklogConfig {
    BacklogConfig {
        statuses: vec!["To Do".to_string(), "Done".to_string()],
        task_prefix: Some(prefix.to_string()),
        ..BacklogConfig::default()
    }
}

fn memory_task(id: &str) -> Task {
    Task {
        id: id.to_string(),
        title: format!("Title {id}"),
        status: "To Do".to_string(),
        priority: Some("medium".to_string()),
        ..Task::default()
    }
}

/// Report whose marker (`dependents_count` + reason) identifies
/// exactly which report won the crossing for a task.
fn memory_report(task_id: &str, marker: usize) -> EligibilityReport {
    EligibilityReport {
        task_id: task_id.to_string(),
        status: "To Do".to_string(),
        is_ready: true,
        is_blocked: false,
        visible_blocking_dependencies: Vec::new(),
        hidden_or_missing_dependencies: 0,
        authorization: "local-unverified".to_string(),
        claim_state: "free".to_string(),
        claim_holder_subject: None,
        claim_generation: None,
        lease_expires_at_unix: None,
        provider: "compatible-file".to_string(),
        claim_scope_visibility: "local".to_string(),
        delegation_supported: false,
        freshness: "unknown".to_string(),
        eligible: true,
        reasons: vec![format!("marker-{marker}")],
        resume_condition: "-".to_string(),
        dependents: Vec::new(),
        dependents_count: marker,
        suggestion_does_not_reserve: true,
    }
}

/// Projection pinning winner selection and candidate order:
/// task order, winning report spelling, and its marker.
type Projection = Vec<(String, String, usize, String)>;

fn project(candidates: &[NextCandidate]) -> Projection {
    candidates
        .iter()
        .map(|candidate| {
            (
                candidate.task_id.clone(),
                candidate.eligibility.task_id.clone(),
                candidate.eligibility.dependents_count,
                candidate.eligibility.reasons.join(","),
            )
        })
        .collect()
}

/// The pre-HDB-112 linear crossing, recomputed from
/// `task_ids_equal` only (first matching report wins).
fn oracle_projection(
    tasks: &[Task],
    reports: &[EligibilityReport],
    config: &BacklogConfig,
) -> Projection {
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut expected = Vec::new();
    for task in tasks {
        for report in reports {
            if task_ids_equal(&report.task_id, &task.id, &prefix) {
                expected.push((
                    task.id.clone(),
                    report.task_id.clone(),
                    report.dependents_count,
                    report.reasons.join(","),
                ));
                break;
            }
        }
    }
    expected
}

/// Indexed output must equal the linear oracle, and the
/// instrumented variant must equal the plain one candidate for
/// candidate.
fn assert_matches_oracle(
    tasks: &[Task],
    reports: &[EligibilityReport],
    config: &BacklogConfig,
) -> Vec<NextCandidate> {
    let plain = build_next_candidates(tasks, reports, config);
    assert_eq!(
        project(&plain),
        oracle_projection(tasks, reports, config),
        "indexed crossing diverged from the linear scan"
    );
    let mut instr = NextInstrumentation::default();
    let instrumented =
        build_next_candidates_with_instrumentation(tasks, reports, config, &mut instr);
    assert_eq!(instrumented, plain);
    plain
}

/// splitmix64: tiny deterministic PRNG for shuffles.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, upper: u64) -> u64 {
        self.next_u64() % upper
    }
}

fn shuffled<T: Clone>(items: &[T], seed: u64) -> Vec<T> {
    let mut out = items.to_vec();
    let mut rng = SplitMix64::new(seed);
    let mut index = out.len();
    while index > 1 {
        index -= 1;
        let swap_with = rng.below(index as u64 + 1) as usize;
        out.swap(index, swap_with);
    }
    out
}

fn markers(candidates: &[NextCandidate]) -> Vec<(String, usize)> {
    candidates
        .iter()
        .map(|candidate| {
            (
                candidate.task_id.clone(),
                candidate.eligibility.dependents_count,
            )
        })
        .collect()
}

/// Aliases the linear scan accepts must keep winning after
/// indexing: bare numerics, leading zeros, dotted bodies,
/// foreign prefixes on numeric bodies, and the bare word that
/// only the fallback branch equates to its prefixed task.
#[test]
fn prefixes_and_aliases_match_hand_derived_winners() {
    let config = memory_config("task");
    let tasks = vec![
        memory_task("TASK-1"),
        memory_task("TASK-2"),
        memory_task("JIRA-3"),
        memory_task("TASK-1.2"),
        memory_task("TASK-DEPLOY"),
        memory_task("TASK-4"),
    ];
    // Deliberately shuffled; TASK-4 has no report at all.
    let reports = vec![
        memory_report("deploy", 5),
        memory_report("3", 3),
        memory_report("task-01.002", 12),
        memory_report("1", 1),
        memory_report("task-02", 2),
    ];
    let candidates = assert_matches_oracle(&tasks, &reports, &config);
    assert_eq!(
        markers(&candidates),
        [
            ("TASK-1".to_string(), 1),
            ("TASK-2".to_string(), 2),
            ("JIRA-3".to_string(), 3),
            ("TASK-1.2".to_string(), 12),
            ("TASK-DEPLOY".to_string(), 5),
        ]
    );
}

/// Duplicate reports are never overwritten: whichever equal
/// report comes first in the slice wins, including a
/// numeric-alias report belonging nominally to another prefix
/// (FOO-2 is `task_ids_equal` to TASK-2), exactly as the linear
/// scan behaved.
#[test]
fn duplicates_first_report_wins_in_either_order() {
    let config = memory_config("task");
    let tasks = vec![memory_task("TASK-1"), memory_task("TASK-2")];

    let reports = vec![
        memory_report("TASK-1", 10),
        memory_report("1", 11),
        memory_report("TASK-1", 12),
        memory_report("FOO-2", 20),
        memory_report("TASK-2", 21),
    ];
    let candidates = assert_matches_oracle(&tasks, &reports, &config);
    assert_eq!(
        markers(&candidates),
        [("TASK-1".to_string(), 10), ("TASK-2".to_string(), 20)]
    );

    let reports = vec![
        memory_report("1", 11),
        memory_report("TASK-1", 12),
        memory_report("TASK-1", 10),
        memory_report("TASK-2", 21),
        memory_report("FOO-2", 20),
    ];
    let candidates = assert_matches_oracle(&tasks, &reports, &config);
    assert_eq!(
        markers(&candidates),
        [("TASK-1".to_string(), 11), ("TASK-2".to_string(), 21)]
    );
}

/// A task without a report is skipped, a report for a task
/// outside the corpus creates no candidate (the index is built
/// only from the caller's slices, so no foreign task can be
/// exposed), and empty inputs cross to nothing.
#[test]
fn missing_and_foreign_reports_create_no_candidates() {
    let config = memory_config("TASK");
    let tasks = vec![memory_task("TASK-1"), memory_task("TASK-2")];
    let reports = vec![memory_report("TASK-99", 99), memory_report("2", 2)];
    let candidates = assert_matches_oracle(&tasks, &reports, &config);
    assert_eq!(markers(&candidates), [("TASK-2".to_string(), 2)]);

    assert!(build_next_candidates(&tasks, &[], &config).is_empty());
    assert!(build_next_candidates(&[], &reports, &config).is_empty());
}

/// Ranking tie-breaks are untouched by the crossing: with
/// equal priority and dependents impact, ordinal ascending
/// (present before absent) and then numeric identifier decide,
/// for reports arriving shuffled.
#[test]
fn tie_break_order_unchanged_for_shuffled_reports() {
    let config = memory_config("TASK");
    let mut task2 = memory_task("TASK-2");
    task2.ordinal = None;
    let mut task10 = memory_task("TASK-10");
    task10.ordinal = Some(5);
    let mut task1 = memory_task("TASK-1");
    task1.ordinal = Some(5);
    let mut task3 = memory_task("TASK-3");
    task3.ordinal = Some(1);
    let tasks = vec![task2, task10, task1, task3];
    let reports: Vec<EligibilityReport> = ["TASK-1", "TASK-2", "TASK-3", "TASK-10"]
        .iter()
        .map(|id| memory_report(id, 7))
        .collect();
    let reports = shuffled(&reports, 42);

    let candidates = assert_matches_oracle(&tasks, &reports, &config);
    let ranked = rank_next_candidates(candidates);
    let ids: Vec<&str> = ranked
        .iter()
        .map(|candidate| candidate.task_id.as_str())
        .collect();
    assert_eq!(ids, ["TASK-3", "TASK-1", "TASK-10", "TASK-2"]);
}

/// Identifier universe mixing prefixes, bare bodies, dotted
/// bodies, leading zeros, case variants and non-numeric words.
/// Every spelling serves as both a task and a report, so the
/// oracle comparison hunts any equal pair the two index keys
/// would fail to file together (a false negative the
/// confirmation step could never repair).
fn id_universe() -> Vec<String> {
    let prefixes = ["TASK", "task", "JIRA", "Foo", ""];
    let bodies = [
        "1", "01", "001", "2", "10", "0", "00", "1.2", "01.02", "1.20", "ABC", "abc", "A1", "1A",
    ];
    let mut seen: HashSet<String> = HashSet::new();
    let mut universe = Vec::new();
    let mut push = |id: String| {
        if seen.insert(id.clone()) {
            universe.push(id);
        }
    };
    for prefix in prefixes {
        for body in bodies {
            if prefix.is_empty() {
                push(body.to_string());
            } else {
                push(format!("{prefix}-{body}"));
            }
        }
    }
    for extra in ["TASK-1-2", "1-2", "custom", "CUSTOM", "TASK-0.0", "0.0"] {
        push(extra.to_string());
    }
    universe
}

#[test]
fn generated_corpus_matches_linear_scan_under_shuffles() {
    let universe = id_universe();
    let tasks: Vec<Task> = universe.iter().map(|id| memory_task(id)).collect();
    let base_reports: Vec<EligibilityReport> = universe
        .iter()
        .enumerate()
        .map(|(marker, id)| memory_report(id, marker))
        .collect();

    for prefix in ["task", "custom"] {
        let config = memory_config(prefix);
        for seed in [1u64, 7, 42, 111_111, 2_026] {
            let reports = shuffled(&base_reports, seed);
            assert_matches_oracle(&tasks, &reports, &config);
        }
        let reversed: Vec<EligibilityReport> = base_reports.iter().rev().cloned().collect();
        assert_matches_oracle(&tasks, &reversed, &config);

        // Every report duplicated (second copy with offset
        // markers): the first copy must still win everywhere.
        let mut doubled: Vec<EligibilityReport> = shuffled(&base_reports, 99);
        let second_copy: Vec<EligibilityReport> = doubled
            .iter()
            .enumerate()
            .map(|(offset, report)| {
                let mut copy = report.clone();
                copy.dependents_count = 1_000 + offset;
                copy.reasons = vec![format!("marker-{}", 1_000 + offset)];
                copy
            })
            .collect();
        doubled.extend(second_copy);
        assert_matches_oracle(&tasks, &doubled, &config);
    }
}

/// Criterion 3 at test scale: with unique reports the crossing
/// confirms exactly once per task — N, not the triangular
/// N(N+1)/2 of the linear scan (5050 at N=100, 500500 at
/// N=1000) — in order and shuffled alike.
#[test]
fn crossing_confirmations_grow_linearly_with_n() {
    for size in [100usize, 1_000] {
        let config = memory_config("TASK");
        let tasks: Vec<Task> = (1..=size)
            .map(|i| memory_task(&format!("TASK-{i}")))
            .collect();
        let reports: Vec<EligibilityReport> = tasks
            .iter()
            .enumerate()
            .map(|(marker, task)| memory_report(&task.id, marker))
            .collect();

        for candidate_reports in [&reports, &shuffled(&reports, 111_111)] {
            let mut instr = NextInstrumentation::default();
            let candidates = build_next_candidates_with_instrumentation(
                &tasks,
                candidate_reports,
                &config,
                &mut instr,
            );
            assert_eq!(candidates.len(), size, "size {size}");
            assert_eq!(
                instr.report_cross_comparisons, size as u64,
                "size {size}: indexed crossing must confirm once per task"
            );
            assert_eq!(instr.candidates_built, size as u64, "size {size}");
            assert_eq!(
                project(&candidates),
                oracle_projection(&tasks, candidate_reports, &config)
            );
        }
    }
}
