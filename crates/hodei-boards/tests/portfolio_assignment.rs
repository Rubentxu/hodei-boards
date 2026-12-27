//! HDB-93 (DIST-PLAN2) journey: a pure four-agent assignment
//! simulation over the real portfolio of one project acquires no
//! reservation, warns with file origins when two assigned tasks
//! affect the same file, and never assigns a blocked task. The
//! effective delegation afterwards still goes through the
//! coordinated AG1 claim: it revalidates the live reservation
//! (one task per actor/session, recovered on re-run), and the
//! advisory collision warning neither denies that valid claim
//! nor grants a second actor the held task.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{
    build_portfolio_view, simulate_portfolio_assignment, TaskFileHint, WorkFilter,
};
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb93-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Assignment Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, deps: &[&str], status: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let dep_lines = if deps.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let items: Vec<String> = deps.iter().map(|dep| format!("  - {dep}\n")).collect();
        format!("dependencies:\n{}", items.concat())
    };
    let content = format!(
        "---\nid: {id}\ntitle: Title {id}\nstatus: {status}\npriority: medium\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{dep_lines}---\n\n## Description\n\nBody {id}.\n"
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

fn parse_json(output: &Output) -> Value {
    serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap_or_else(|error| {
        panic!(
            "invalid JSON ({error}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().cast_signed())
        .unwrap_or(0)
}

/// Criteria 1+2 on the real corpus, then criterion 3 through the
/// existing coordinated claim: simulating reserves nothing, the
/// collision warning (predicted vs observed) does not deny
/// alice's effective claim, re-running recovers the same single
/// reservation (revalidated, generation unchanged), and bob
/// never receives alice's task from the warning.
#[test]
fn simulation_acquires_no_reservation_and_warning_neither_grants_nor_denies_effective_claim() {
    let root = unique_project("journey");
    write_task(&root, "TASK-1", &[], "To Do");
    write_task(&root, "TASK-2", &[], "To Do");
    write_task(&root, "TASK-3", &["TASK-1"], "To Do");

    // Build the portfolio over the project exactly as loaded.
    let now = now_unix();
    let source = hodei_boards::portfolio::load_source_input(&root, now);
    let view = build_portfolio_view(&[source], &WorkFilter::default(), now, Some(300));
    assert_eq!(view.total_items, 3, "{view:?}");
    let key_of = |task_id: &str| {
        view.entries
            .iter()
            .find(|entry| entry.task_id == task_id)
            .unwrap_or_else(|| panic!("{task_id} missing in {view:?}"))
            .canonical_key
            .clone()
    };

    let hints = vec![
        TaskFileHint {
            task_key: key_of("TASK-1"),
            predicted_files: vec!["src/shared.rs".to_string()],
            observed_files: Vec::new(),
            known_duration_secs: None,
        },
        TaskFileHint {
            task_key: key_of("TASK-2"),
            predicted_files: Vec::new(),
            observed_files: vec!["src/shared.rs".to_string()],
            known_duration_secs: None,
        },
    ];
    let workers: Vec<String> = ["agent-1", "agent-2", "agent-3", "agent-4"]
        .iter()
        .map(|worker| worker.to_string())
        .collect();
    let simulation = simulate_portfolio_assignment(&view, &workers, &hints).expect("simulation");

    assert_eq!(simulation.reservations_acquired, 0);
    // TASK-3 is blocked by TASK-1 in the view: it is only placed
    // in a later round, never in round 0 alongside its blocker.
    let round_of = |task_id: &str| {
        simulation
            .assignments
            .iter()
            .find(|assignment| assignment.task_id == task_id)
            .unwrap_or_else(|| panic!("{task_id} unassigned in {simulation:?}"))
            .round
    };
    assert_eq!(round_of("TASK-1"), 0);
    assert_eq!(round_of("TASK-2"), 0);
    assert_eq!(round_of("TASK-3"), 1);
    assert!(simulation
        .assignments
        .iter()
        .all(|assignment| !assignment.tie_break_keys.is_empty()
            && !assignment.explanation.is_empty()));
    // No durations were supplied: uncertainty declared, none invented.
    assert_eq!(simulation.duration_status, "unknown");
    assert_eq!(simulation.absent_data, vec!["duration".to_string()]);
    // Same file, origins stated: predicted (plan) vs observed (events).
    assert_eq!(simulation.file_collisions.len(), 1, "{simulation:?}");
    let warning = &simulation.file_collisions[0];
    assert_eq!(warning.file, "src/shared.rs");
    assert!(warning.advisory_only);
    assert_eq!(warning.authority_effect, "none");
    let origin_of = |task_id: &str| {
        warning
            .tasks
            .iter()
            .find(|task| task.task_key == key_of(task_id))
            .unwrap_or_else(|| panic!("{task_id} missing from {warning:?}"))
            .origins
            .clone()
    };
    assert_eq!(origin_of("TASK-1"), vec!["predicted".to_string()]);
    assert_eq!(origin_of("TASK-2"), vec!["observed".to_string()]);

    // Zero reservations acquired, verified against the live store:
    // simulating wrote no claim record for any task.
    let project = ProjectContext::open(&root).expect("open project");
    let store = FileClaimStore::for_project(&project);
    for task_id in ["TASK-1", "TASK-2", "TASK-3"] {
        assert_eq!(
            store.current(task_id).expect("read claim store"),
            None,
            "simulation must not reserve {task_id}"
        );
    }

    // Effective delegation: alice claims next through AG1. TASK-1
    // is in the advisory collision, yet the claim succeeds — the
    // warning does not deny a valid reservation.
    let claimed = run(
        &root,
        &["task", "next", "--claim", "--actor", "alice", "--json"],
    );
    assert!(
        claimed.status.success(),
        "{}",
        String::from_utf8_lossy(&claimed.stderr)
    );
    let claimed = parse_json(&claimed);
    assert_eq!(claimed["outcome"], json!("claimed"), "{claimed}");
    assert_eq!(claimed["recoveredExisting"], json!(false), "{claimed}");
    assert_eq!(claimed["record"]["scope"], json!("TASK-1"), "{claimed}");
    assert_eq!(claimed["record"]["generation"], json!(1), "{claimed}");

    // Re-running for the same actor revalidates and recovers the
    // same reservation: exactly one task per session, generation
    // unchanged, no second task reserved.
    let recovered = run(
        &root,
        &["task", "next", "--claim", "--actor", "alice", "--json"],
    );
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    let recovered = parse_json(&recovered);
    assert_eq!(recovered["outcome"], json!("claimed"), "{recovered}");
    assert_eq!(recovered["recoveredExisting"], json!(true), "{recovered}");
    assert_eq!(recovered["record"]["scope"], json!("TASK-1"), "{recovered}");
    assert_eq!(recovered["record"]["generation"], json!(1), "{recovered}");
    let held = store
        .current("TASK-1")
        .expect("read claim store")
        .expect("alice holds TASK-1");
    assert_eq!(held.holder_subject.as_deref(), Some("alice"));
    assert_eq!(
        store.current("TASK-2").expect("read claim store"),
        None,
        "recovery must not reserve a second task for alice"
    );

    // The warning grants nothing either: bob never receives
    // alice's held task; he gets the other free task.
    let bob = run(
        &root,
        &["task", "next", "--claim", "--actor", "bob", "--json"],
    );
    assert!(
        bob.status.success(),
        "{}",
        String::from_utf8_lossy(&bob.stderr)
    );
    let bob = parse_json(&bob);
    assert_eq!(bob["outcome"], json!("claimed"), "{bob}");
    assert_eq!(bob["record"]["scope"], json!("TASK-2"), "{bob}");
}
