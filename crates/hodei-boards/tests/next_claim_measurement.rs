//! HDB-111 integration: opt-in instrumentation of next-work
//! selection (`build_next_candidates`, `claim_next` and their
//! sub-phases). The plain entry points take no instrumentation, so
//! production collection stays off; the `*_with_instrumentation`
//! variants must return the identical selection on identical
//! inputs while counting comparisons and reads per phase.
//!
//! Scenarios covered with deterministic fixtures: success,
//! contention (the top candidate pre-reserved by another actor, so
//! selection must read that reservation and deliver the next free
//! task) and resumption (the actor already holds the top
//! reservation, which `claim_next` recovers). A claim-loop skip by
//! racing contended attempt can only occur when another actor
//! claims between collection and the claim attempt; that race is
//! not reproducible in a single-threaded fixture and is therefore
//! not asserted here — the counters record attempts and the
//! outcome records skips whenever it happens.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_claims::{
    build_next_candidates, build_next_candidates_with_instrumentation, build_why_reports,
    build_why_reports_with_instrumentation, claim_next, claim_next_with_instrumentation,
    claim_task, preview_next, preview_next_with_instrumentation, rank_next_candidates,
    rank_next_candidates_with_instrumentation, NextClaimOutcome, NextInstrumentation,
};
use hodei_boards_backlog::claims::{
    explain_eligibility, AuthorizationVerdict, ClaimLookup, EligibilityInput,
};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{load_all_tasks, Task};
use hodei_boards_core::PROVIDER_COMPATIBLE_FILE;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const NOW: i64 = 5_000;
const TTL: i64 = 3_600;

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb111-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Next Measurement Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, deps: &[&str], status: &str, priority: &str) {
    let slug = id.to_lowercase();
    let dep_lines = if deps.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let items: Vec<String> = deps.iter().map(|dep| format!("  - {dep}\n")).collect();
        format!("dependencies:\n{}", items.concat())
    };
    let content = format!(
        "---\nid: {id}\ntitle: Title {id}\nstatus: {status}\npriority: {priority}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{dep_lines}---\n\n## Description\n\nBody {id}.\n"
    );
    fs::write(
        root.join(format!("backlog/tasks/{slug} - Title {id}.md")),
        content,
    )
    .expect("write task");
}

/// Five-task corpus: TASK-2 is selected first (high priority with
/// one dependent), TASK-4 is blocked by TASK-2, TASK-5 is done.
fn measurement_project(tag: &str) -> (PathBuf, ProjectContext, Vec<Task>) {
    let root = unique_project(tag);
    write_task(&root, "TASK-1", &[], "To Do", "low");
    write_task(&root, "TASK-2", &[], "To Do", "high");
    write_task(&root, "TASK-3", &[], "To Do", "medium");
    write_task(&root, "TASK-4", &["TASK-2"], "To Do", "high");
    write_task(&root, "TASK-5", &[], "Done", "low");
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    assert_eq!(tasks.len(), 5);
    (root, project, tasks)
}

/// One-based position of `task_id` in the loaded authority order,
/// or 0 when absent. Count expectations derive from this because
/// the loader order is not part of the contract.
fn position(tasks: &[Task], task_id: &str) -> u64 {
    tasks
        .iter()
        .position(|task| task.id == task_id)
        .map(|index| index as u64 + 1)
        .unwrap_or(0)
}

/// Deletes every claim record, outside any measured tranche. The
/// temp projects are filesystem-only, so records live in the
/// backlog `.locks` directory.
fn reset_claims(root: &Path) {
    let locks = root.join("backlog/.locks");
    if locks.exists() {
        fs::remove_dir_all(&locks).expect("reset claim records");
    }
}

fn task_in<'a>(tasks: &'a [Task], task_id: &str) -> &'a Task {
    tasks
        .iter()
        .find(|task| task.id == task_id)
        .unwrap_or_else(|| panic!("{task_id} in corpus"))
}

/// In-memory config whose initial status is "To Do"; the default
/// config has no statuses and would make every task ineligible.
fn memory_config() -> BacklogConfig {
    BacklogConfig {
        statuses: vec!["To Do".to_string(), "Done".to_string()],
        task_prefix: Some("TASK".to_string()),
        ..BacklogConfig::default()
    }
}

fn memory_task(id: &str, priority: &str) -> Task {
    Task {
        id: id.to_string(),
        title: format!("Title {id}"),
        status: "To Do".to_string(),
        priority: Some(priority.to_string()),
        ..Task::default()
    }
}

fn pure_report(
    task: &Task,
    tasks: &[Task],
    config: &BacklogConfig,
) -> hodei_boards_backlog::claims::EligibilityReport {
    explain_eligibility(EligibilityInput {
        task,
        visible_tasks: tasks,
        config,
        claim: ClaimLookup::Known(None),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        claim_scope_visibility: "local".to_string(),
        authorization: AuthorizationVerdict::LocalUnverified,
        requesting_principal: None,
        now_unix: NOW,
        current_revision: None,
        expose_holder: true,
    })
}

/// Canonical equality for the pure crossing: instrumenting
/// `build_next_candidates` must not change a single candidate, and
/// the comparison count must match the hand-derived cross count
/// (first matching report wins; a task without a report has no
/// bucket to confirm). Since HDB-112 the crossing indexes the
/// reports once, so each matched task costs exactly one
/// confirmation and the count no longer depends on report order.
#[test]
fn build_crossing_counts_comparisons_and_preserves_selection() {
    let config = memory_config();
    let tasks = vec![
        memory_task("TASK-1", "low"),
        memory_task("TASK-2", "high"),
        memory_task("TASK-3", "medium"),
        memory_task("TASK-4", "high"),
    ];
    // Reports deliberately reordered, TASK-2 report absent. The
    // indexed crossing (HDB-112) confirms one bucket candidate
    // per matched task and none for the absent one: 3 total.
    let reports = vec![
        pure_report(&tasks[2], &tasks, &config),
        pure_report(&tasks[0], &tasks, &config),
        pure_report(&tasks[3], &tasks, &config),
    ];

    let plain = build_next_candidates(&tasks, &reports, &config);
    let mut instr = NextInstrumentation::default();
    let instrumented =
        build_next_candidates_with_instrumentation(&tasks, &reports, &config, &mut instr);

    assert_eq!(instrumented, plain);
    let ids: Vec<&str> = plain
        .iter()
        .map(|candidate| candidate.task_id.as_str())
        .collect();
    assert_eq!(ids, ["TASK-1", "TASK-3", "TASK-4"]);
    assert_eq!(instr.report_cross_comparisons, 3);
    assert_eq!(instr.candidates_built, 3);
    assert!(instr.build_candidates_duration > std::time::Duration::ZERO);

    // The same candidates arise from naturally ordered reports.
    let natural: Vec<_> = [&tasks[0], &tasks[2], &tasks[3]]
        .iter()
        .map(|task| pure_report(task, &tasks, &config))
        .collect();
    assert_eq!(build_next_candidates(&tasks, &natural, &config), plain);
}

/// Ranking and why explanations are likewise identical with and
/// without instrumentation, with positive comparison counts and a
/// rank-scan visit count fixed by the eligible ranks (1 + 2 + 3).
#[test]
fn rank_and_why_preserve_selection_with_counts() {
    let config = memory_config();
    let tasks = vec![
        memory_task("TASK-1", "low"),
        memory_task("TASK-3", "medium"),
        memory_task("TASK-4", "high"),
    ];
    let reports: Vec<_> = tasks
        .iter()
        .map(|task| pure_report(task, &tasks, &config))
        .collect();
    let candidates = build_next_candidates(&tasks, &reports, &config);
    assert_eq!(candidates.len(), 3);

    let plain_ranked = rank_next_candidates(candidates.clone());
    let mut rank_instr = NextInstrumentation::default();
    let instrumented_ranked =
        rank_next_candidates_with_instrumentation(candidates.clone(), &mut rank_instr);
    assert_eq!(instrumented_ranked, plain_ranked);
    assert!(rank_instr.rank_comparisons > 0, "{rank_instr:?}");
    assert!(rank_instr.rank_duration > std::time::Duration::ZERO);

    let plain_why = build_why_reports(candidates.clone());
    let mut why_instr = NextInstrumentation::default();
    let instrumented_why = build_why_reports_with_instrumentation(candidates, &mut why_instr);
    assert_eq!(instrumented_why, plain_why);
    assert!(why_instr.why_sort_comparisons > 0, "{why_instr:?}");
    assert!(why_instr.rank_comparisons > 0, "{why_instr:?}");
    assert_eq!(why_instr.why_rank_scan_visits, 6);
    let selected: Vec<Option<&str>> = plain_why
        .iter()
        .map(|report| report.selected_next_task_id.as_deref())
        .collect();
    assert!(selected.iter().all(|id| *id == Some("TASK-4")));
}

/// `preview_next` on a live project: identical selection with and
/// without instrumentation, one claim read and one revision read
/// per task at snapshot build, one snapshot reuse hit per task
/// in its explanation (HDB-114), and one indexed-crossing
/// confirmation per task (5; before HDB-112 reported in authority
/// order the linear scan counted the triangular 15).
#[test]
fn preview_preserves_selection_and_counts_reads() {
    let (_root, project, tasks) = measurement_project("preview");

    let plain = preview_next(&project, &tasks, Some("alice"), NOW).expect("plain preview");
    let mut instr = NextInstrumentation::default();
    let instrumented =
        preview_next_with_instrumentation(&project, &tasks, Some("alice"), NOW, &mut instr)
            .expect("instrumented preview");

    assert_eq!(instrumented, plain);
    assert_eq!(
        plain
            .selected
            .as_ref()
            .map(|candidate| candidate.task_id.as_str()),
        Some("TASK-2")
    );
    let ranked: Vec<&str> = plain
        .ranked_eligible
        .iter()
        .map(|candidate| candidate.task_id.as_str())
        .collect();
    assert_eq!(ranked, ["TASK-2", "TASK-3", "TASK-1"]);

    assert_eq!(instr.explain_calls, 5);
    assert_eq!(instr.claim_reads, 5);
    assert_eq!(instr.task_revision_calls, 5);
    assert_eq!(instr.reused_claim_reads, 5);
    assert_eq!(instr.reused_task_revision_reads, 5);
    assert_eq!(instr.revalidation_claim_reads, 0);
    assert_eq!(instr.revalidation_task_revision_reads, 0);
    assert_eq!(instr.own_claim_reads, 0);
    assert_eq!(instr.claim_attempts, 0);
    assert_eq!(instr.report_cross_comparisons, 5);
    assert_eq!(instr.candidates_built, 5);
    assert_eq!(instr.why_rank_scan_visits, 6);
    assert!(instr.rank_comparisons > 0);
    assert!(instr.why_sort_comparisons > 0);
    assert!(instr.claim_read_duration > std::time::Duration::ZERO);
    assert!(instr.task_revision_duration > std::time::Duration::ZERO);
    assert!(instr.eligibility_duration > std::time::Duration::ZERO);
    assert!(instr.collect_duration > std::time::Duration::ZERO);
    assert_eq!(instr.total_reads(), 10);
}

/// Stable projection of a claim outcome for plain-vs-instrumented
/// equality: scope, generation, holder, lease, recovered flag,
/// capsule delivery kind and skipped identities with reasons.
fn outcome_key(
    outcome: &NextClaimOutcome,
) -> (
    String,
    u64,
    Option<String>,
    i64,
    bool,
    String,
    Vec<(String, String)>,
) {
    match outcome {
        NextClaimOutcome::Claimed {
            record,
            reservation,
            candidate,
            skipped,
            recovered_existing,
            capsule,
        } => {
            // The typed reservation must bind exactly the confirmed
            // record: same visible task, generation and holder.
            assert_eq!(reservation.task_id(), record.scope);
            assert_eq!(reservation.generation().get(), record.generation);
            assert_eq!(
                reservation.holder().subject,
                record.holder_subject.clone().unwrap_or_default()
            );
            (
                record.scope.clone(),
                record.generation,
                record.holder_subject.clone(),
                record.lease_expires_at_unix,
                *recovered_existing,
                format!(
                    "{}:{}",
                    candidate.task_id,
                    match capsule {
                        hodei_boards::task_claims::CapsuleDelivery::Delivered(_) => "delivered",
                        hodei_boards::task_claims::CapsuleDelivery::Failed { .. } => "failed",
                    }
                ),
                skipped
                    .iter()
                    .map(|entry| (entry.task_id.clone(), entry.reason.clone()))
                    .collect(),
            )
        }
        NextClaimOutcome::NoWork { skipped, .. } => (
            "<no-work>".to_string(),
            0,
            None,
            0,
            false,
            "<no-work>".to_string(),
            skipped
                .iter()
                .map(|entry| (entry.task_id.clone(), entry.reason.clone()))
                .collect(),
        ),
    }
}

fn preclaim(project: &ProjectContext, tasks: &[Task], task_id: &str, actor: &str) -> u64 {
    let task = task_in(tasks, task_id);
    claim_task(project, task, actor, TTL, NOW)
        .unwrap_or_else(|error| panic!("pre-claim {task_id} for {actor}: {error}"))
        .generation
}

/// `claim_next` in the success, contention and resumption
/// scenarios: plain and instrumented runs on the same reset
/// fixture produce the identical outcome, with scenario-specific
/// read and comparison counts.
#[test]
fn claim_next_scenarios_preserve_outcome_and_count() {
    let (root, project, tasks) = measurement_project("claim");

    // Success: alice holds nothing, claims the top-ranked TASK-2.
    reset_claims(&root);
    let plain = claim_next(&project, &tasks, "alice", TTL, NOW, 8_192).expect("plain claim");
    reset_claims(&root);
    let mut instr = NextInstrumentation::default();
    let instrumented =
        claim_next_with_instrumentation(&project, &tasks, "alice", TTL, NOW, 8_192, &mut instr)
            .expect("instrumented claim");
    assert_eq!(outcome_key(&instrumented), outcome_key(&plain));
    assert_eq!(outcome_key(&plain).0, "TASK-2");
    // HDB-114: the opening snapshot reads each identity once
    // (own_claim_reads) and feeds every explanation as a reuse
    // hit, so the explain path performs no second read.
    assert_eq!(instr.own_claim_reads, 5);
    assert_eq!(instr.explain_calls, 5);
    assert_eq!(instr.claim_reads, 0);
    assert_eq!(instr.task_revision_calls, 5);
    assert_eq!(instr.reused_claim_reads, 5);
    assert_eq!(instr.reused_task_revision_reads, 5);
    assert_eq!(instr.revalidation_claim_reads, 0);
    assert_eq!(instr.revalidation_task_revision_reads, 0);
    assert_eq!(instr.total_reads(), 10);
    assert_eq!(instr.report_cross_comparisons, 5);
    assert_eq!(instr.claim_attempts, 1);
    assert_eq!(instr.capsule_deliveries, 1);
    assert_eq!(
        instr.authority_lookup_comparisons,
        position(&tasks, "TASK-2")
    );
    assert!(instr.own_scan_duration > std::time::Duration::ZERO);
    assert!(instr.claim_attempt_duration > std::time::Duration::ZERO);
    assert!(instr.capsule_duration > std::time::Duration::ZERO);

    // Contention: bob pre-holds the top candidate; alice's
    // collection reads that reservation, ranks TASK-2 ineligible
    // and she claims TASK-3 with a single attempt.
    reset_claims(&root);
    preclaim(&project, &tasks, "TASK-2", "bob");
    let plain = claim_next(&project, &tasks, "alice", TTL, NOW, 8_192).expect("plain claim");
    reset_claims(&root);
    preclaim(&project, &tasks, "TASK-2", "bob");
    let mut instr = NextInstrumentation::default();
    let instrumented =
        claim_next_with_instrumentation(&project, &tasks, "alice", TTL, NOW, 8_192, &mut instr)
            .expect("instrumented claim");
    assert_eq!(outcome_key(&instrumented), outcome_key(&plain));
    assert_eq!(outcome_key(&plain).0, "TASK-3");
    assert_eq!(instr.own_claim_reads, 5);
    assert_eq!(instr.claim_reads, 0);
    assert_eq!(instr.reused_claim_reads, 5);
    assert_eq!(instr.reused_task_revision_reads, 5);
    assert_eq!(instr.report_cross_comparisons, 5);
    assert_eq!(instr.claim_attempts, 1);
    assert_eq!(instr.capsule_deliveries, 1);
    assert_eq!(
        instr.authority_lookup_comparisons,
        position(&tasks, "TASK-3")
    );

    // Resumption: alice already holds TASK-2; the opening
    // snapshot reads every identity once (HDB-114) and locates
    // the held reservation in corpus order, recovery renews the
    // same generation and both authority lookups (candidate,
    // then task) scan to it.
    reset_claims(&root);
    let held_generation = preclaim(&project, &tasks, "TASK-2", "alice");
    let plain = claim_next(&project, &tasks, "alice", TTL, NOW, 8_192).expect("plain claim");
    reset_claims(&root);
    let held_generation_again = preclaim(&project, &tasks, "TASK-2", "alice");
    assert_eq!(held_generation_again, held_generation);
    let mut instr = NextInstrumentation::default();
    let instrumented =
        claim_next_with_instrumentation(&project, &tasks, "alice", TTL, NOW, 8_192, &mut instr)
            .expect("instrumented claim");
    assert_eq!(outcome_key(&instrumented), outcome_key(&plain));
    let key = outcome_key(&plain);
    assert_eq!(key.0, "TASK-2");
    assert_eq!(key.1, held_generation);
    assert!(key.4, "reservation must be recovered, not newly claimed");
    assert_eq!(instr.own_claim_reads, 5);
    assert_eq!(instr.claim_reads, 0);
    assert_eq!(instr.reused_claim_reads, 5);
    assert_eq!(instr.reused_task_revision_reads, 5);
    assert_eq!(instr.report_cross_comparisons, 5);
    assert_eq!(instr.claim_attempts, 1);
    assert_eq!(instr.capsule_deliveries, 1);
    assert_eq!(
        instr.authority_lookup_comparisons,
        2 * position(&tasks, "TASK-2")
    );
}

/// Fail-closed: an empty actor is a typed error before any phase
/// runs, and the caller-owned counters stay at zero rather than
/// recording a phantom selection.
#[test]
fn claim_next_instrumented_rejects_empty_actor_without_counting() {
    let (root, project, tasks) = measurement_project("empty-actor");
    reset_claims(&root);
    let mut instr = NextInstrumentation::default();
    let result =
        claim_next_with_instrumentation(&project, &tasks, "  ", TTL, NOW, 8_192, &mut instr);
    assert!(result.is_err(), "{result:?}");
    assert_eq!(instr, NextInstrumentation::default());
}
