//! HDB-85 (DIST-AG1) integration: coordinated next-work selection
//! and reservation. Previewing reserves nothing, two racing agents
//! receive distinct tasks or an explained no-work answer, a blocked
//! task is never delivered against a stale readiness index, and a
//! failed capsule delivery recovers the confirmed reservation
//! without reserving another task. Hosted recovery by operation
//! identity lives in `hosted_claims.rs` next to the HDB-78 journey.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_claims::{build_why_reports, preview_next};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{load_all_tasks, ReadinessIndex};
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb85-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Next Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, deps: &[&str], status: &str, priority: &str) -> PathBuf {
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
    let path = root.join(format!("backlog/tasks/{slug} - Title {id}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn parse_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(output)))
}

fn explain(project: &Path, task_id: &str, actor: &str) -> Value {
    let output = run(
        project,
        &["task", "explain", task_id, "--actor", actor, "--json"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    parse_json(&output)
}

/// Criterion 1: previewing `next` reserves nothing; two agents
/// claiming next receive distinct tasks; a third receives an
/// explained no-work answer.
#[test]
fn preview_reserves_nothing_and_two_agents_receive_distinct_tasks() {
    let root = unique_project("distinct");
    write_task(&root, "TASK-1", &[], "To Do", "low");
    write_task(&root, "TASK-2", &[], "To Do", "high");
    write_task(&root, "TASK-3", &["TASK-2"], "To Do", "high");

    // Preview selects the high-priority task with dependents impact
    // but writes no claim at all.
    let preview = run(&root, &["task", "next", "--actor", "alice", "--json"]);
    assert!(preview.status.success(), "{}", stderr(&preview));
    let preview = parse_json(&preview);
    assert_eq!(preview["outcome"], json!("suggested"), "{preview}");
    assert_eq!(preview["reserved"], json!(false), "{preview}");
    assert_eq!(preview["suggestionDoesNotReserve"], json!(true));
    assert_eq!(preview["selected"]["taskId"], json!("TASK-2"), "{preview}");
    assert_eq!(
        preview["selected"]["dependentsCount"],
        json!(1),
        "{preview}"
    );
    let first = explain(&root, "TASK-2", "alice");
    assert_eq!(first["claimState"], json!("free"), "{first}");

    // --claim without an actor refuses and reserves nothing.
    let no_actor = run(&root, &["task", "next", "--claim", "--json"]);
    assert!(!no_actor.status.success(), "{}", stdout(&no_actor));
    assert!(
        stderr(&no_actor).contains("--actor is required"),
        "{}",
        stderr(&no_actor)
    );
    assert_eq!(
        explain(&root, "TASK-2", "alice")["claimState"],
        json!("free")
    );

    // Alice reserves the selected task through next --claim.
    let alice = run(
        &root,
        &["task", "next", "--claim", "--actor", "alice", "--json"],
    );
    assert!(alice.status.success(), "{}", stderr(&alice));
    let alice = parse_json(&alice);
    assert_eq!(alice["outcome"], json!("claimed"), "{alice}");
    assert_eq!(alice["record"]["scope"], json!("TASK-2"), "{alice}");
    assert_eq!(
        alice["capsuleDelivery"]["status"],
        json!("delivered"),
        "{alice}"
    );

    // Bob claiming next receives the other task, never alice's.
    let bob = run(
        &root,
        &["task", "next", "--claim", "--actor", "bob", "--json"],
    );
    assert!(bob.status.success(), "{}", stderr(&bob));
    let bob = parse_json(&bob);
    assert_eq!(bob["record"]["scope"], json!("TASK-1"), "{bob}");

    // Carol gets an explained no-work answer, still exit 0.
    let carol = run(
        &root,
        &["task", "next", "--claim", "--actor", "carol", "--json"],
    );
    assert!(carol.status.success(), "{}", stderr(&carol));
    let carol = parse_json(&carol);
    assert_eq!(carol["outcome"], json!("no-work"), "{carol}");
    assert_eq!(carol["reserved"], json!(false), "{carol}");
    let blocked = carol["explanations"]
        .as_array()
        .expect("explanations")
        .iter()
        .find(|entry| entry["taskId"] == "TASK-3")
        .expect("TASK-3 explanation");
    assert_eq!(blocked["eligible"], json!(false), "{blocked}");
    assert_eq!(
        blocked["eligibility"]["visibleBlockingDependencies"],
        json!(["TASK-2"]),
        "{blocked}"
    );
}

/// Criterion 1 under real concurrency: two agent processes claim
/// next at the same time and receive distinct tasks.
#[test]
fn concurrent_next_claim_processes_receive_distinct_tasks() {
    let root = unique_project("race");
    write_task(&root, "TASK-1", &[], "To Do", "medium");
    write_task(&root, "TASK-2", &[], "To Do", "medium");

    let mut handles = Vec::new();
    for actor in ["alice", "bob"] {
        let project = root.clone();
        handles.push(std::thread::spawn(move || {
            let output = run(
                &project,
                &[
                    "task", "next", "--claim", "--actor", actor, "--ttl", "3600", "--json",
                ],
            );
            (actor, output)
        }));
    }
    let mut claimed_tasks = BTreeSet::new();
    for handle in handles {
        let (actor, output) = handle.join().expect("agent thread");
        assert!(
            output.status.success(),
            "{actor}: {} {}",
            stdout(&output),
            stderr(&output)
        );
        let value = parse_json(&output);
        assert_eq!(value["outcome"], json!("claimed"), "{actor}: {value}");
        claimed_tasks.insert(
            value["record"]["scope"]
                .as_str()
                .expect("scope")
                .to_string(),
        );
    }
    assert_eq!(
        claimed_tasks,
        BTreeSet::from(["TASK-1".to_string(), "TASK-2".to_string()]),
        "racing agents must not share a task"
    );
}

/// Criterion 2: `why` exposes authorized blockers and the
/// reproducible tie-break; a blocked task is never delivered.
#[test]
fn why_exposes_blockers_and_tie_break_and_blocked_is_never_delivered() {
    let root = unique_project("why");
    write_task(&root, "TASK-1", &[], "To Do", "low");
    write_task(&root, "TASK-2", &["TASK-1"], "To Do", "high");
    write_task(&root, "TASK-3", &[], "To Do", "low");

    let why = run(
        &root,
        &["task", "why", "TASK-2", "--actor", "alice", "--json"],
    );
    assert!(why.status.success(), "{}", stderr(&why));
    let why = parse_json(&why);
    assert_eq!(why["taskId"], json!("TASK-2"), "{why}");
    assert_eq!(why["eligible"], json!(false), "{why}");
    assert_eq!(why["rank"], Value::Null, "{why}");
    assert_eq!(why["selectedNextTaskId"], json!("TASK-1"), "{why}");
    assert_eq!(
        why["eligibility"]["visibleBlockingDependencies"],
        json!(["TASK-1"]),
        "{why}"
    );
    assert!(why["eligibility"]["reasons"]
        .as_array()
        .expect("reasons")
        .iter()
        .any(|reason| reason == "blocked-by-dependencies"));
    // Reproducible tie-break keys in comparison order.
    assert_eq!(
        why["tieBreakKeys"],
        json!([
            "eligible=false",
            "priority-rank=3",
            "dependents=0",
            "ordinal=-",
            "task-id=TASK-2"
        ]),
        "{why}"
    );

    // Claiming next delivers the free task, never the blocked one.
    let claimed = run(
        &root,
        &["task", "next", "--claim", "--actor", "alice", "--json"],
    );
    assert!(claimed.status.success(), "{}", stderr(&claimed));
    assert_eq!(parse_json(&claimed)["record"]["scope"], json!("TASK-1"));

    // Plain why names the blocker too.
    let plain = run(&root, &["task", "why", "TASK-2", "--plain"]);
    assert!(plain.status.success(), "{}", stderr(&plain));
    assert!(
        stdout(&plain).contains("Visible blocking dependencies: TASK-1"),
        "{}",
        stdout(&plain)
    );
}

/// Criterion 2 against a stale index: a readiness index built over
/// an older corpus says ready, but selection against the
/// authoritative corpus refuses the now-blocked task.
#[test]
fn stale_readiness_index_never_delivers_a_blocked_task() {
    let root = unique_project("stale");
    write_task(&root, "TASK-1", &[], "Done", "low");
    write_task(&root, "TASK-2", &["TASK-1"], "To Do", "high");
    write_task(&root, "TASK-3", &[], "To Do", "low");

    let project = ProjectContext::open(&root).expect("open project");
    let stale_tasks = load_all_tasks(&project).expect("load stale corpus");
    let index = ReadinessIndex::new(&stale_tasks, &project.config);
    let stale_candidate = stale_tasks
        .iter()
        .find(|task| task.id == "TASK-2")
        .expect("TASK-2 in stale corpus");
    assert!(
        index.readiness(stale_candidate, &project.config).is_ready,
        "stale index believes TASK-2 is ready"
    );

    // Authority moved on: TASK-1 is unfinished again.
    let mut authority_tasks = stale_tasks.clone();
    for task in &mut authority_tasks {
        if task.id == "TASK-1" {
            task.status = "To Do".to_string();
        }
    }
    let selection = preview_next(&project, &authority_tasks, Some("alice"), 5_000)
        .expect("preview against authority");
    let selected_id = selection
        .selected
        .as_ref()
        .map(|candidate| candidate.task_id.clone());
    assert_eq!(selected_id.as_deref(), Some("TASK-1"));
    let why = selection
        .explanations
        .iter()
        .find(|entry| entry.task_id == "TASK-2")
        .expect("TASK-2 explanation");
    assert!(!why.eligible);
    assert_eq!(why.eligibility.visible_blocking_dependencies, ["TASK-1"]);

    // The shared why builder agrees (hosted callers use it too).
    let reports = build_why_reports(
        hodei_boards::task_claims::collect_local_candidates(
            &project,
            &authority_tasks,
            Some("alice"),
            5_000,
        )
        .expect("collect candidates"),
    );
    let rebuilt = reports
        .iter()
        .find(|entry| entry.task_id == "TASK-2")
        .expect("rebuilt TASK-2");
    assert!(!rebuilt.eligible);
    assert_eq!(rebuilt.tie_break_keys[0], "eligible=false");
}

/// Criterion 3 (local profile): when capsule delivery fails after
/// the reservation confirmed, re-running next --claim for the same
/// actor recovers the same task and generation and reserves no
/// other task.
#[test]
fn capsule_failure_recovers_same_reservation_without_reserving_another() {
    let root = unique_project("capsule");
    write_task(&root, "TASK-1", &[], "To Do", "high");
    write_task(&root, "TASK-2", &[], "To Do", "low");

    // A one-byte budget cannot build the capsule: delivery fails,
    // but the reservation confirmed and stands.
    let failed = run(
        &root,
        &[
            "task", "next", "--claim", "--actor", "alice", "--budget", "1", "--json",
        ],
    );
    assert!(
        !failed.status.success(),
        "capsule failure must be signalled: {}",
        stdout(&failed)
    );
    let failed = parse_json(&failed);
    assert_eq!(failed["outcome"], json!("claimed"), "{failed}");
    assert_eq!(failed["record"]["scope"], json!("TASK-1"), "{failed}");
    assert_eq!(failed["record"]["generation"], json!(1), "{failed}");
    assert_eq!(
        failed["capsuleDelivery"]["status"],
        json!("failed"),
        "{failed}"
    );
    assert_eq!(
        failed["capsuleDelivery"]["taskId"],
        json!("TASK-1"),
        "{failed}"
    );
    assert_eq!(
        failed["capsuleDelivery"]["generation"],
        json!(1),
        "{failed}"
    );

    // No second task was reserved by the failed delivery.
    assert_eq!(
        explain(&root, "TASK-2", "alice")["claimState"],
        json!("free")
    );

    // Retry for the same actor recovers the same reservation and
    // now delivers the capsule.
    let recovered = run(
        &root,
        &["task", "next", "--claim", "--actor", "alice", "--json"],
    );
    assert!(recovered.status.success(), "{}", stderr(&recovered));
    let recovered = parse_json(&recovered);
    assert_eq!(recovered["outcome"], json!("claimed"), "{recovered}");
    assert_eq!(recovered["recoveredExisting"], json!(true), "{recovered}");
    assert_eq!(recovered["record"]["scope"], json!("TASK-1"), "{recovered}");
    assert_eq!(recovered["record"]["generation"], json!(1), "{recovered}");
    assert_eq!(
        recovered["capsuleDelivery"]["status"],
        json!("delivered"),
        "{recovered}"
    );
    // TASK-2 is still free for bob: recovery reserved nothing else.
    assert_eq!(explain(&root, "TASK-2", "bob")["claimState"], json!("free"));
    let bob = run(
        &root,
        &["task", "next", "--claim", "--actor", "bob", "--json"],
    );
    assert!(bob.status.success(), "{}", stderr(&bob));
    assert_eq!(parse_json(&bob)["record"]["scope"], json!("TASK-2"));
}

/// HDB-255 AC1: two clients compete for the same single task and
/// exactly one obtains the reservation; `why` explanation,
/// priority, and tie-break keys match `next`, and the task
/// assignee never substitutes for the acting actor. No token is
/// exposed in any view.
#[test]
fn two_clients_compete_for_single_task_and_why_matches_next_revision() {
    let root = unique_project("hdb255-ac1");
    write_task(&root, "TASK-1", &[], "To Do", "high");

    // Preview and why agree on selection, priority, rank, and tie-break.
    let preview = run(&root, &["task", "next", "--actor", "bob", "--json"]);
    assert!(preview.status.success(), "{}", stderr(&preview));
    let preview = parse_json(&preview);
    assert_eq!(preview["outcome"], json!("suggested"), "{preview}");
    assert_eq!(preview["reserved"], json!(false), "{preview}");
    assert_eq!(preview["selected"]["taskId"], json!("TASK-1"), "{preview}");
    assert_eq!(preview["selected"]["priority"], json!("high"), "{preview}");

    let why = run(
        &root,
        &["task", "why", "TASK-1", "--actor", "bob", "--json"],
    );
    assert!(why.status.success(), "{}", stderr(&why));
    let why = parse_json(&why);
    assert_eq!(
        why["selectedNextTaskId"], preview["selected"]["taskId"],
        "{why} vs {preview}"
    );
    assert_eq!(why["priority"], preview["selected"]["priority"], "{why}");
    assert_eq!(
        why["priorityRank"], preview["selected"]["priorityRank"],
        "{why}"
    );
    assert_eq!(
        why["tieBreakKeys"], preview["selected"]["tieBreakKeys"],
        "{why}"
    );
    assert_eq!(why["eligible"], json!(true), "{why}");
    assert_eq!(why["eligibility"]["expiryProvesStop"], json!(false), "{why}");
    assert!(
        !stdout(&run(
            &root,
            &["task", "why", "TASK-1", "--actor", "bob", "--plain"],
        ))
        .contains("token"),
        "plain why must never expose a token"
    );
    assert!(why.get("token").is_none() && why["eligibility"].get("token").is_none());

    // Even though TASK-1 has `assignee: alice`, claiming without
    // an explicit actor fails.
    let missing_actor = run(&root, &["task", "next", "--claim", "--json"]);
    assert!(!missing_actor.status.success());
    assert!(
        stderr(&missing_actor).contains("--actor is required"),
        "{}",
        stderr(&missing_actor)
    );

    // Two clients race for the same single task; exactly one wins.
    let mut handles = Vec::new();
    for actor in ["bob", "carol"] {
        let project = root.clone();
        handles.push(std::thread::spawn(move || {
            let output = run(
                &project,
                &[
                    "task", "next", "--claim", "--actor", actor, "--ttl", "3600", "--json",
                ],
            );
            (actor, output)
        }));
    }

    let mut winners = Vec::new();
    let mut losers = Vec::new();
    for handle in handles {
        let (actor, output) = handle.join().expect("agent thread");
        assert!(
            output.status.success(),
            "{actor}: {} {}",
            stdout(&output),
            stderr(&output)
        );
        let value = parse_json(&output);
        assert!(
            value.get("token").is_none()
                && value
                    .get("record")
                    .and_then(|record| record.get("token"))
                    .is_none(),
            "next --claim must never expose a token: {value}"
        );
        match value["outcome"].as_str() {
            Some("claimed") => winners.push((actor, value)),
            Some("no-work") => losers.push((actor, value)),
            other => panic!("unexpected outcome {other:?} for {actor}: {value}"),
        }
    }

    assert_eq!(winners.len(), 1, "exactly one client must win: {winners:?}");
    assert_eq!(losers.len(), 1, "the other client must get no-work: {losers:?}");

    let (winner_actor, winner_json) = &winners[0];
    assert_eq!(winner_json["reserved"], json!(true), "{winner_json}");
    assert_eq!(winner_json["record"]["scope"], json!("TASK-1"));
    assert_eq!(winner_json["record"]["holderSubject"], json!(winner_actor));
    assert_eq!(winner_json["record"]["generation"], json!(1));
    assert_eq!(winner_json["record"]["expiryProvesStop"], json!(false));
    assert!(winner_json["record"]["leaseExpiresAtUnix"].as_i64().is_some());

    let (_, loser_json) = &losers[0];
    assert_eq!(loser_json["reserved"], json!(false), "{loser_json}");
    let task_explanation = loser_json["explanations"]
        .as_array()
        .expect("explanations")
        .iter()
        .find(|entry| entry["taskId"] == "TASK-1")
        .expect("TASK-1 explanation");
    assert_eq!(task_explanation["eligible"], json!(false), "{task_explanation}");
    assert_eq!(
        task_explanation["eligibility"]["claimState"],
        json!("held-by-other"),
        "{task_explanation}"
    );
    assert_eq!(
        task_explanation["eligibility"]["claimHolderSubject"],
        json!(winner_actor),
        "{task_explanation}"
    );
    assert_eq!(
        task_explanation["eligibility"]["claimGeneration"],
        json!(1),
        "{task_explanation}"
    );
}

/// HDB-255 AC2: renewing or releasing with a stale generation
/// fails without affecting the live holder; expiry never proves
/// the agent stopped; claim views show holder, expiry and
/// generation without revealing any token.
#[test]
fn stale_generation_renew_and_release_fail_and_expiry_does_not_prove_stop() {
    use hodei_boards::task_claims::{
        claim_task_scoped, explain_task, release_task, render_why_plain, renew_task, why_task,
    };
    use hodei_boards_backlog::claims::{
        claim_record_json, eligibility_json, render_eligibility_plain, FileClaimStore,
    };
    use hodei_boards_core::ClaimError;

    let root = unique_project("hdb255-ac2");
    write_task(&root, "TASK-1", &[], "To Do", "high");
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    let task = tasks.iter().find(|entry| entry.id == "TASK-1").expect("TASK-1");
    let store = FileClaimStore::for_project(&project);

    // Alice acquires generation 1 at t=1000 with TTL=60 (expires at t=1060).
    let alice_gen1 = claim_task_scoped(&project, task, "alice", 60, 1_000).expect("alice gen 1");
    assert_eq!(alice_gen1.generation().get(), 1);

    // At t=1060 the lease is expired, which never proves the holder stopped.
    let expired_report =
        explain_task(&project, task, &tasks, Some("bob"), 1_060).expect("expired explain");
    assert_eq!(expired_report.claim_state, "expired");
    assert_eq!(expired_report.claim_holder_subject.as_deref(), Some("alice"));
    assert_eq!(expired_report.claim_generation, Some(1));
    assert_eq!(expired_report.lease_expires_at_unix, Some(1_060));
    let expired_json = eligibility_json(&expired_report);
    assert_eq!(expired_json["expiryProvesStop"], json!(false));
    assert!(expired_json.get("token").is_none());
    let expired_plain = render_eligibility_plain(&expired_report);
    assert!(
        expired_plain.contains("Lease expires at: 1060 (expiry does not prove holder stopped)"),
        "{expired_plain}"
    );
    assert!(!expired_plain.contains("token"));

    let expired_why =
        why_task(&project, task, &tasks, Some("bob"), 1_060).expect("expired why");
    let expired_why_plain = render_why_plain(&expired_why);
    assert!(
        expired_why_plain
            .contains("Claim: expired holder alice generation 1 lease expires at 1060 (expiry does not prove holder stopped)"),
        "{expired_why_plain}"
    );
    assert!(!expired_why_plain.contains("token"));

    // Bob takes over after expiry and receives generation 2.
    let bob_gen2 = claim_task_scoped(&project, task, "bob", 120, 1_060).expect("bob gen 2");
    assert_eq!(bob_gen2.generation().get(), 2);
    let bob_before = store
        .current("TASK-1")
        .expect("read current")
        .expect("bob record exists");
    assert_eq!(bob_before.holder_subject.as_deref(), Some("bob"));
    assert_eq!(bob_before.generation, 2);
    assert_eq!(bob_before.status, "active");

    // Stale generation 1 renew and release must fail with StaleGeneration.
    let renew_err = renew_task(&project, &alice_gen1, 60, 1_070).expect_err("stale renew fails");
    assert!(
        matches!(
            renew_err,
            hodei_boards_backlog::claims::ClaimStoreError::Claim(
                ClaimError::StaleGeneration {
                    current: 2,
                    presented: 1
                }
            )
        ),
        "unexpected renew error: {renew_err:?}"
    );
    let release_err = release_task(&project, &alice_gen1).expect_err("stale release fails");
    assert!(
        matches!(
            release_err,
            hodei_boards_backlog::claims::ClaimStoreError::Claim(
                ClaimError::StaleGeneration {
                    current: 2,
                    presented: 1
                }
            )
        ),
        "unexpected release error: {release_err:?}"
    );

    // Bob's live generation 2 reservation is completely unaffected.
    let bob_after = store
        .current("TASK-1")
        .expect("read current")
        .expect("bob record still exists");
    assert_eq!(bob_after, bob_before);
    let bob_json = claim_record_json(&bob_after, store.scope_visibility());
    assert_eq!(bob_json["holderSubject"], json!("bob"));
    assert_eq!(bob_json["generation"], json!(2));
    assert_eq!(bob_json["leaseExpiresAtUnix"], json!(1_180));
    assert_eq!(bob_json["expiryProvesStop"], json!(false));
    assert!(bob_json.get("token").is_none());

    // CLI renew/release with stale generation 1 also fail and leave bob intact.
    let cli_renew = run(
        &root,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--json",
        ],
    );
    assert!(!cli_renew.status.success(), "{}", stdout(&cli_renew));
    let cli_release = run(
        &root,
        &[
            "task",
            "release",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--json",
        ],
    );
    assert!(!cli_release.status.success(), "{}", stdout(&cli_release));
    let bob_final = store
        .current("TASK-1")
        .expect("read current")
        .expect("bob record still exists after cli attempts");
    assert_eq!(bob_final, bob_before);
}
