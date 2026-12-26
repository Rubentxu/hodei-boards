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
