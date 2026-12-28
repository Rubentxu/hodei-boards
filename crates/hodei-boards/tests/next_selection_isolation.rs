//! HDB-133 integration: selection, reservation and instrumentation
//! stay isolated behind the `task_claims` facade.
//!
//! Acceptance mapping:
//!
//! - AC1: the same revision returns identical `why` and `next`
//!   reasons with and without instrumentation, and a
//!   [`PlanningView`] built over that revision coincides with
//!   `preview_next` and `why_task` over the same inputs.
//! - AC2: a race between a pinned view and live confirmation
//!   keeps exactly one winner for the contested task, and a
//!   stale-generation reservation fails to renew, release or
//!   confirm a mutation after a newer generation took the task.
//! - AC3: the contention + eligibility + recovery sequence over
//!   one fixture (top candidate held by another actor, blocked
//!   and done tasks never delivered, own reservation recovered
//!   with the same generation, later actors contend for the
//!   remaining eligible task and finally get no-work).
//!
//! These tests exercise only the public facade (`preview_next`,
//! `why_task`, `PlanningView`, `claim_next`, `claim_task_scoped`),
//! so they pin the consumer routes (`next`, `why`, `claim`)
//! independently of how the selection core is organized inside.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_claims::{
    claim_next, claim_next_with_instrumentation, claim_task, claim_task_scoped,
    collect_local_candidates, preview_next, preview_next_with_instrumentation,
    rank_next_candidates, release_task, renew_task, select_next_candidates_pure, why_report_json,
    why_task, NextClaimOutcome, NextInstrumentation, PlanningCoverage, PlanningView,
};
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
        "hodei-boards-hdb133-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Selection Isolation Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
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

/// Five-task corpus: TASK-2 ranks first (high, one dependent),
/// TASK-4 is blocked by TASK-2, TASK-5 is done.
fn fixture_project(tag: &str) -> (PathBuf, ProjectContext, Vec<Task>) {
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

fn claimed_key(outcome: &NextClaimOutcome) -> (String, u64, bool) {
    match outcome {
        NextClaimOutcome::Claimed {
            record,
            recovered_existing,
            ..
        } => (record.scope.clone(), record.generation, *recovered_existing),
        NextClaimOutcome::NoWork { .. } => panic!("expected Claimed, got NoWork: {outcome:?}"),
    }
}

/// AC1: on one unchanged revision, `preview_next` returns the
/// identical selection — candidates, ranked set, why explanations
/// (reasons and tie-break keys included) — with and without
/// instrumentation, and `PlanningView` / `why_task` derivations
/// over the same inputs coincide with it reason by reason.
#[test]
fn why_and_next_reasons_identical_with_and_without_instrumentation() {
    let (root, project, tasks) = fixture_project("ac1");
    reset_claims(&root);

    let plain = preview_next(&project, &tasks, Some("alice"), NOW).expect("plain preview");
    let mut instr = NextInstrumentation::default();
    let instrumented =
        preview_next_with_instrumentation(&project, &tasks, Some("alice"), NOW, &mut instr)
            .expect("instrumented preview");

    assert_eq!(instrumented, plain);
    let plain_json: Vec<_> = plain.explanations.iter().map(why_report_json).collect();
    let instrumented_json: Vec<_> = instrumented
        .explanations
        .iter()
        .map(why_report_json)
        .collect();
    assert_eq!(instrumented_json, plain_json);
    // Reasons themselves, not only their JSON form.
    let reasons = |selection: &hodei_boards::task_claims::NextSelection| {
        selection
            .explanations
            .iter()
            .map(|report| {
                (
                    report.task_id.clone(),
                    report.eligibility.reasons.clone(),
                    report.tie_break_keys.clone(),
                    report.rank,
                    report.selected_next_task_id.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(reasons(&instrumented), reasons(&plain));
    assert!(instr.explain_calls > 0, "instrumentation ran: {instr:?}");

    // The pinned view over the same revision coincides with the
    // preview, and its per-task explanations coincide with the
    // standalone `why` route.
    let view = PlanningView::build(
        &project,
        &tasks,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
    )
    .expect("build view");
    assert_eq!(view.next_selection(), plain);
    for task in [&tasks[0], &tasks[1], &tasks[3]] {
        let from_view = view.why(&task.id).expect("view explains task").clone();
        let standalone =
            why_task(&project, task, &tasks, Some("alice"), NOW).expect("standalone why");
        assert_eq!(from_view, standalone, "why for {}", task.id);
    }

    // And the claim route selects the same candidate with the
    // same reasons and tie-break keys, instrumented or not.
    reset_claims(&root);
    let plain_claim = claim_next(&project, &tasks, "alice", TTL, NOW, 8_192).expect("plain claim");
    reset_claims(&root);
    let mut claim_instr = NextInstrumentation::default();
    let instrumented_claim = claim_next_with_instrumentation(
        &project,
        &tasks,
        "alice",
        TTL,
        NOW,
        8_192,
        &mut claim_instr,
    )
    .expect("instrumented claim");
    assert_eq!(claimed_key(&instrumented_claim), claimed_key(&plain_claim));
    match (&plain_claim, &instrumented_claim) {
        (
            NextClaimOutcome::Claimed {
                candidate: left, ..
            },
            NextClaimOutcome::Claimed {
                candidate: right, ..
            },
        ) => {
            assert_eq!(left, right);
            assert_eq!(
                left.eligibility.reasons,
                plain
                    .selected
                    .expect("preview selected")
                    .eligibility
                    .reasons
            );
        }
        other => panic!("expected two Claimed outcomes, got {other:?}"),
    }
}

/// AC2 (race): a view pinned before a rival claim still explains
/// the old revision, but live confirmation never grants the
/// contested task twice — the loser contends onto the next
/// ranked candidate and the store holds exactly one winner.
#[test]
fn view_to_confirmation_race_keeps_one_winner() {
    let (root, project, tasks) = fixture_project("ac2-race");
    reset_claims(&root);

    let view = PlanningView::build(
        &project,
        &tasks,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
    )
    .expect("build view");
    assert_eq!(
        view.selected().map(|candidate| candidate.task_id.as_str()),
        Some("TASK-2")
    );

    // Bob lands the contested claim between view and confirmation.
    let bob_record = claim_task(&project, task_in(&tasks, "TASK-2"), "bob", TTL, NOW)
        .expect("bob claims TASK-2");

    let alice_outcome =
        claim_next(&project, &tasks, "alice", TTL, NOW, 8_192).expect("alice claim_next");
    assert_eq!(
        claimed_key(&alice_outcome),
        ("TASK-3".to_string(), 1, false)
    );

    // Exactly one winner holds TASK-2: bob, generation untouched
    // by alice's attempt.
    let store = hodei_boards_backlog::claims::FileClaimStore::for_project(&project);
    let current = store
        .current("TASK-2")
        .expect("read TASK-2")
        .expect("TASK-2 held");
    assert_eq!(current.holder_subject.as_deref(), Some("bob"));
    assert_eq!(current.generation, bob_record.generation);
    assert_eq!(
        current.lease_expires_at_unix,
        bob_record.lease_expires_at_unix
    );
}

/// AC2 (stale generation): once a newer generation takes the
/// task, the old reservation refuses renew, release and mutation
/// confirmation without writing.
#[test]
fn stale_generation_fails_after_newer_generation_takes_task() {
    let (root, project, tasks) = fixture_project("ac2-stale");
    reset_claims(&root);
    let task = task_in(&tasks, "TASK-1");

    let alice = claim_task_scoped(&project, task, "alice", TTL, NOW).expect("alice scoped claim");
    let old_generation = alice.generation().get();
    release_task(&project, &alice).expect("alice releases, fencing generation");

    let bob_record = claim_task(&project, task, "bob", TTL, NOW).expect("bob reclaims TASK-1");
    assert!(
        bob_record.generation > old_generation,
        "generation must fence forward: bob {} vs alice {old_generation}",
        bob_record.generation
    );

    assert!(
        renew_task(&project, &alice, TTL, NOW).is_err(),
        "stale renew must fail"
    );
    assert!(
        release_task(&project, &alice).is_err(),
        "stale release must fail"
    );
    let mut mutated = false;
    let confirmed = alice.confirm_mutation(&project, NOW, None, || {
        mutated = true;
    });
    assert!(
        confirmed.is_err(),
        "stale confirmation must fail: {confirmed:?}"
    );
    assert!(!mutated, "stale confirmation must never run the mutation");

    let store = hodei_boards_backlog::claims::FileClaimStore::for_project(&project);
    let current = store
        .current("TASK-1")
        .expect("read TASK-1")
        .expect("TASK-1 held");
    assert_eq!(current.holder_subject.as_deref(), Some("bob"));
    assert_eq!(current.generation, bob_record.generation);
}

/// AC3: contention + eligibility + recovery over one fixture,
/// the before/after oracle for the extraction. Bob holds the
/// top candidate; alice's preview ranks only the free eligible
/// tasks (blocked TASK-4 and done TASK-5 never rank); alice
/// claims TASK-3 and recovers the same generation on rerun;
/// carol then takes the last eligible TASK-1; dave gets no-work.
#[test]
fn contention_eligibility_and_recovery_sequence() {
    let (root, project, tasks) = fixture_project("ac3");
    reset_claims(&root);

    claim_task(&project, task_in(&tasks, "TASK-2"), "bob", TTL, NOW).expect("bob holds TASK-2");

    let preview = preview_next(&project, &tasks, Some("alice"), NOW).expect("alice preview");
    let ranked: Vec<&str> = preview
        .ranked_eligible
        .iter()
        .map(|candidate| candidate.task_id.as_str())
        .collect();
    assert_eq!(ranked, ["TASK-3", "TASK-1"]);
    for report in &preview.explanations {
        match report.task_id.as_str() {
            "TASK-2" | "TASK-4" | "TASK-5" => {
                assert!(!report.eligible, "{} must not be eligible", report.task_id);
                assert_eq!(report.rank, None);
            }
            _ => {}
        }
    }

    let alice_first = claim_next(&project, &tasks, "alice", TTL, NOW, 8_192).expect("alice claim");
    let (scope, generation, recovered) = claimed_key(&alice_first);
    assert_eq!((scope.as_str(), recovered), ("TASK-3", false));

    let alice_second =
        claim_next(&project, &tasks, "alice", TTL, NOW, 8_192).expect("alice recovery");
    assert_eq!(
        claimed_key(&alice_second),
        (scope.clone(), generation, true),
        "recovery must return the same task and generation"
    );

    let carol = claim_next(&project, &tasks, "carol", TTL, NOW, 8_192).expect("carol claim");
    assert_eq!(claimed_key(&carol), ("TASK-1".to_string(), 1, false));

    let dave = claim_next(&project, &tasks, "dave", TTL, NOW, 8_192).expect("dave claim");
    match &dave {
        NextClaimOutcome::NoWork { explanations, .. } => {
            assert_eq!(explanations.len(), 5);
            assert!(explanations.iter().all(|report| !report.eligible));
        }
        other => panic!("expected NoWork for dave, got {other:?}"),
    }
}

/// AC1 (pure core): the extracted pure selection over
/// hand-read snapshot maps returns the identical candidates
/// and reasons as the collecting adapter, is deterministic on
/// repeated calls with the same maps, matches the preview
/// ranking, and reserves nothing by itself.
#[test]
fn pure_selection_matches_collection_and_reserves_nothing() {
    let (root, project, tasks) = fixture_project("pure");
    reset_claims(&root);
    let bob =
        claim_task(&project, task_in(&tasks, "TASK-2"), "bob", TTL, NOW).expect("bob holds TASK-2");

    let store = hodei_boards_backlog::claims::FileClaimStore::for_project(&project);
    let mut claims = std::collections::HashMap::new();
    let mut revisions = std::collections::HashMap::new();
    for task in &tasks {
        claims.insert(
            task.id.clone(),
            store.current(&task.id).expect("read claim record"),
        );
        revisions.insert(
            task.id.clone(),
            hodei_boards_backlog::claims::task_revision(task),
        );
    }
    let visibility = store.scope_visibility().to_string();

    let pure_first = select_next_candidates_pure(
        &project.config,
        &tasks,
        Some("alice"),
        NOW,
        PROVIDER_COMPATIBLE_FILE,
        &visibility,
        &claims,
        &revisions,
    )
    .expect("pure selection");
    let pure_second = select_next_candidates_pure(
        &project.config,
        &tasks,
        Some("alice"),
        NOW,
        PROVIDER_COMPATIBLE_FILE,
        &visibility,
        &claims,
        &revisions,
    )
    .expect("pure selection again");
    assert_eq!(
        pure_second, pure_first,
        "pure selection must be deterministic"
    );

    let collected =
        collect_local_candidates(&project, &tasks, Some("alice"), NOW).expect("collect");
    assert_eq!(collected, pure_first);

    let preview = preview_next(&project, &tasks, Some("alice"), NOW).expect("preview");
    assert_eq!(
        preview.ranked_eligible,
        rank_next_candidates(pure_first.clone())
    );
    let pure_reasons: Vec<Vec<String>> = pure_first
        .iter()
        .map(|candidate| candidate.eligibility.reasons.clone())
        .collect();
    let preview_reasons: Vec<Vec<String>> = preview
        .explanations
        .iter()
        .map(|report| report.eligibility.reasons.clone())
        .collect();
    for reasons in &pure_reasons {
        assert!(
            preview_reasons.contains(reasons),
            "pure reasons must appear verbatim in why: {reasons:?}"
        );
    }

    // Selecting reserved nothing: bob still holds TASK-2 at the
    // same generation and alice holds no record anywhere.
    let held = store
        .current("TASK-2")
        .expect("read TASK-2")
        .expect("TASK-2 held");
    assert_eq!(held.holder_subject.as_deref(), Some("bob"));
    assert_eq!(held.generation, bob.generation);
    assert!(store.current("TASK-3").expect("read TASK-3").is_none());
}
