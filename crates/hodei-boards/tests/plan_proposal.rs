//! Versioned multi-task plan proposal journey (HDB-92 /
//! DIST-PLAN1).
//!
//! Criterion 1: simulating creations, edits and dependencies is
//! purely logical — it reports dependency cycles and duplicate
//! candidates against the board while every task byte stays
//! untouched and no physical branch appears. Criterion 2:
//! applying a subset requires dependency closure within the
//! subset (or against the current board) and a still-current
//! base revision; a refusal keeps the stored plan draft intact
//! and reusable. Criterion 3: repeating a confirmation reuses
//! the stored batch (no duplicated creations), and receipts
//! plus pending changes are exposed grouped by source with no
//! global atomicity simulated. HDB-119: simulation and apply
//! share one pure validation over an in-memory board snapshot,
//! so both identify the same operations in dependency order,
//! closure gaps and cycles on the same revision; a revision
//! race after a partial apply stops the conditional effects
//! and preserves prior receipts; and resuming after an
//! interruption past the second operation folds the durable
//! operation receipts instead of duplicating any operation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_changes::{
    apply_plan, local_binding, plan_receipts, simulate_plan, ChangeEdit, FileClaimSource,
    PlanCreateTask, PlanError, PlanItemRequest, CODE_PLAN_CLOSURE, CODE_PLAN_CYCLIC,
    CODE_PLAN_DUPLICATE, CODE_PLAN_STALE_BASE,
};
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::FileProposalStore;
use hodei_boards_backlog::task;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Frozen instant bound into every plan of this journey.
const NOW: i64 = 1_767_225_600;

fn rehearsal_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb92-{tag}-{}-{nanos}-{counter}",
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
        fs::create_dir_all(root.join(dir)).expect("create rehearsal dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Plan Rehearsal\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write rehearsal config");
    root
}

fn write_task_with_dependencies(
    root: &Path,
    id: &str,
    title: &str,
    dependencies: &[&str],
) -> PathBuf {
    let slug = id.to_lowercase();
    let rendered = dependencies
        .iter()
        .map(|dependency| format!("  - {dependency}\n"))
        .collect::<String>();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies:\n{rendered}---\n\n## Description\n\nBody {id}.\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write rehearsal task");
    path
}

/// Byte snapshot of every task file, by file name: the board
/// oracle proving that simulation and refusals mutated nothing.
fn board_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let tasks_dir = root.join("backlog/tasks");
    let mut snapshot = BTreeMap::new();
    for entry in fs::read_dir(&tasks_dir).expect("tasks dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) == Some("md") {
            let name = path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned();
            snapshot.insert(name, fs::read(&path).expect("read task bytes"));
        }
    }
    snapshot
}

fn loaded_tasks(root: &Path) -> Vec<task::Task> {
    let project = ProjectContext::open(root).expect("open rehearsal project");
    task::load_tasks(&project).expect("load rehearsal tasks")
}

fn task_by_title(root: &Path, title: &str) -> Option<task::Task> {
    loaded_tasks(root)
        .into_iter()
        .find(|candidate| candidate.title == title)
}

fn edit_item(source: &str, task_id: &str, edit: ChangeEdit) -> PlanItemRequest {
    PlanItemRequest {
        source: source.to_string(),
        task_id: Some(task_id.to_string()),
        edit: Some(edit),
        create: None,
    }
}

fn create_item(
    source: &str,
    client_ref: &str,
    title: &str,
    dependencies: &[&str],
) -> PlanItemRequest {
    PlanItemRequest {
        source: source.to_string(),
        task_id: None,
        edit: None,
        create: Some(PlanCreateTask {
            client_ref: client_ref.to_string(),
            title: title.to_string(),
            dependencies: dependencies.iter().map(|value| value.to_string()).collect(),
            ..PlanCreateTask::default()
        }),
    }
}

fn string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn plan_error_code(result: &Result<Value, PlanError>) -> String {
    match result {
        Ok(document) => panic!("expected typed refusal, got success: {document}"),
        Err(error) => error.code(),
    }
}

#[test]
fn simulation_reports_cycle_and_duplicate_without_mutating_board() {
    let root = rehearsal_project("cycle-dup");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    write_task_with_dependencies(&root, "TASK-2", "Beta", &[]);
    write_task_with_dependencies(&root, "TASK-3", "Payments review", &[]);
    let before = board_snapshot(&root);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                dependencies: Some(vec!["TASK-2".to_string()]),
                ..ChangeEdit::default()
            },
        ),
        edit_item(
            "source-a",
            "TASK-2",
            ChangeEdit {
                dependencies: Some(vec!["TASK-1".to_string()]),
                ..ChangeEdit::default()
            },
        ),
        create_item(
            "source-b",
            "new-payments",
            "  payments   REVIEW ",
            &["TASK-1"],
        ),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulation succeeds and reports findings");
    assert_eq!(simulation["mutated"], json!(false));
    assert_eq!(simulation["globalAtomicity"], json!(false));
    let cycles = string_array(&simulation["cycles"]);
    assert!(
        cycles.contains(&"TASK-1".to_string()) && cycles.contains(&"TASK-2".to_string()),
        "joint edit cycle must be reported, got {cycles:?}"
    );
    let duplicates = simulation["duplicateCandidates"]
        .as_array()
        .expect("duplicate candidates array");
    assert!(
        duplicates.iter().any(|entry| {
            entry.get("key").and_then(Value::as_str) == Some("new-payments")
                && entry.get("matchesTaskId").and_then(Value::as_str) == Some("TASK-3")
        }),
        "normalized-title duplicate must be reported, got {duplicates:?}"
    );
    assert_eq!(simulation["impact"]["creates"], json!(1));
    assert_eq!(simulation["impact"]["edits"], json!(2));
    assert_eq!(simulation["impact"]["dependencyEdgesAdded"], json!(3));
    assert_eq!(
        board_snapshot(&root),
        before,
        "simulation mutated the board"
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // Applying a cyclic member refuses before any effect.
    let cyclic = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["TASK-1".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    assert_eq!(plan_error_code(&cyclic), CODE_PLAN_CYCLIC);
    assert_eq!(
        board_snapshot(&root),
        before,
        "cyclic refusal mutated the board"
    );

    // Applying the duplicate create refuses before any effect.
    let duplicate = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-payments".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    assert_eq!(plan_error_code(&duplicate), CODE_PLAN_DUPLICATE);
    assert_eq!(
        board_snapshot(&root),
        before,
        "duplicate refusal mutated the board"
    );

    // The draft survived both refusals and stays consultable.
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("draft receipts");
    assert_eq!(receipts["complete"], json!(false));
    assert_eq!(
        string_array(&receipts["pending"])
            .into_iter()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "TASK-1".to_string(),
            "TASK-2".to_string(),
            "new-payments".to_string()
        ])
    );
}

#[test]
fn subset_requires_closure_then_applies_idempotently_with_receipts_by_source() {
    let root = rehearsal_project("closure-idem");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Alpha followup", &[]),
        create_item("source-b", "new-b", "Beta followup", &["new-a"]),
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha v2".to_string()),
                ..ChangeEdit::default()
            },
        ),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate closure plan");
    assert_eq!(string_array(&simulation["cycles"]), Vec::<String>::new());
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // new-b without its new-a dependency inside the subset refuses.
    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DependencyClosure { missing }) => {
            assert_eq!(missing, &vec!["new-a".to_string()]);
        }
        other => panic!("expected closure refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_CLOSURE);
    assert_eq!(
        loaded_tasks(&root).len(),
        1,
        "closure refusal created a task"
    );

    // The closed subset applies; the draft survived the refusal.
    let applied = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string(), "new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply closed subset");
    assert_eq!(applied["receipt"]["confirmed"], json!(2));
    assert_eq!(applied["globalAtomicity"], json!(false));
    let new_a = task_by_title(&root, "Alpha followup").expect("new-a created");
    let new_b = task_by_title(&root, "Beta followup").expect("new-b created");
    assert!(
        new_b.dependencies.contains(&new_a.id),
        "new-b must depend on the real id of new-a, got {:?}",
        new_b.dependencies
    );
    let first_operations: Vec<String> = applied["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|entry| {
            entry
                .get("operationId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();

    // Repeating the same confirmation creates nothing twice.
    let repeated = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string(), "new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("repeat confirmation");
    let repeated_operations: Vec<String> = repeated["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|entry| {
            entry
                .get("operationId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    assert_eq!(repeated_operations, first_operations);
    assert_eq!(repeated["receipt"]["confirmed"], json!(2));
    assert_eq!(loaded_tasks(&root).len(), 3, "repeat duplicated a creation");

    // The remaining edit applies on the same stored draft.
    let edited = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["TASK-1".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply remaining edit");
    assert_eq!(edited["receipt"]["confirmed"], json!(1));
    assert_eq!(
        task_by_title(&root, "Alpha v2").expect("edited task").id,
        "TASK-1"
    );

    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("plan receipts");
    assert_eq!(receipts["complete"], json!(true));
    assert_eq!(string_array(&receipts["pending"]), Vec::<String>::new());
    assert_eq!(receipts["receipts"].as_array().expect("receipts").len(), 3);
    let sources: Vec<String> = receipts["bySource"]
        .as_array()
        .expect("by source")
        .iter()
        .filter_map(|entry| {
            entry
                .get("source")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        sources,
        vec!["source-a".to_string(), "source-b".to_string()]
    );
}

#[test]
fn stale_base_rejected_and_draft_reusable_after_restore() {
    let root = rehearsal_project("stale-base");
    let path = write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let original_bytes = fs::read(&path).expect("read original bytes");
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![edit_item(
        "source-a",
        "TASK-1",
        ChangeEdit {
            title: Some("Alpha v2".to_string()),
            ..ChangeEdit::default()
        },
    )];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate stale-base plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // Another writer moves the targeted task after simulation.
    edit_task(
        &project,
        "TASK-1",
        EditTaskInput {
            description: Some("Intervening body.".to_string()),
            ..EditTaskInput::default()
        },
    )
    .expect("intervening edit");
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    match &refused {
        Err(PlanError::StaleBase { keys }) => {
            assert_eq!(keys, &vec!["TASK-1".to_string()]);
        }
        other => panic!("expected stale-base refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_STALE_BASE);
    assert_eq!(
        task_by_title(&root, "Alpha")
            .expect("task is still the intervening one")
            .description,
        "Intervening body."
    );

    // The refusal preserved the draft: still pending, still loadable.
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("draft preserved");
    assert_eq!(
        string_array(&receipts["pending"]),
        vec!["TASK-1".to_string()]
    );
    assert_eq!(receipts["complete"], json!(false));

    // Restoring the simulated bytes makes the same draft applicable.
    fs::write(&path, &original_bytes).expect("restore simulated bytes");
    let applied = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["TASK-1".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("draft reusable after restore");
    assert_eq!(applied["receipt"]["confirmed"], json!(1));
    assert!(task_by_title(&root, "Alpha v2").is_some());
}

#[test]
fn receipts_and_pending_by_source_after_partial_apply() {
    let root = rehearsal_project("by-source");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Alpha followup", &[]),
        create_item("source-b", "new-b", "Beta followup", &["new-a"]),
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha v2".to_string()),
                ..ChangeEdit::default()
            },
        ),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate by-source plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // Apply only source-a's edit: source-b stays fully pending.
    apply_plan(
        &project,
        &plan_id,
        &binding,
        &["TASK-1".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply source-a edit");

    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("partial receipts");
    assert_eq!(receipts["globalAtomicity"], json!(false));
    assert_eq!(receipts["complete"], json!(false));
    let by_source = receipts["bySource"].as_array().expect("by source");
    let source_a = by_source
        .iter()
        .find(|entry| entry.get("source").and_then(Value::as_str) == Some("source-a"))
        .expect("source-a group");
    let source_b = by_source
        .iter()
        .find(|entry| entry.get("source").and_then(Value::as_str) == Some("source-b"))
        .expect("source-b group");
    assert_eq!(
        string_array(&source_a["pending"]),
        vec!["new-a".to_string()],
        "source-a pending holds only its unapplied creation"
    );
    assert_eq!(
        string_array(&source_b["pending"]),
        vec!["new-b".to_string()],
        "source-b pending holds its whole origin"
    );
    let edited_entry = source_a["items"]
        .as_array()
        .expect("source-a items")
        .iter()
        .find(|entry| entry.get("key").and_then(Value::as_str) == Some("TASK-1"))
        .expect("edited entry");
    assert_eq!(edited_entry["status"], json!("confirmed"));
    assert!(
        edited_entry["receipt"].is_object(),
        "confirmed entry must carry its receipt"
    );
    assert_eq!(
        string_array(&receipts["pending"])
            .into_iter()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["new-a".to_string(), "new-b".to_string()])
    );

    // Applying source-a's creation advances only that source.
    apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply source-a creation");
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("receipts after");
    let by_source = receipts["bySource"].as_array().expect("by source");
    let source_b = by_source
        .iter()
        .find(|entry| entry.get("source").and_then(Value::as_str) == Some("source-b"))
        .expect("source-b group");
    assert_eq!(
        string_array(&source_b["pending"]),
        vec!["new-b".to_string()]
    );
    assert_eq!(
        string_array(&receipts["pending"]),
        vec!["new-b".to_string()]
    );
}

#[test]
fn reversed_chain_applies_head_first() {
    let root = rehearsal_project("reversed-chain");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-c", "Chain C", &["new-b"]),
        create_item("source-a", "new-b", "Chain B", &["new-a"]),
        create_item("source-a", "new-a", "Chain A", &[]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate reversed chain");
    assert_eq!(string_array(&simulation["cycles"]), Vec::<String>::new());
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply reversed chain");
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec![
            "new-a".to_string(),
            "new-b".to_string(),
            "new-c".to_string()
        ],
        "reversed chain must execute head-first"
    );
    let chain_b = task_by_title(&root, "Chain B").expect("chain B created");
    let chain_c = task_by_title(&root, "Chain C").expect("chain C created");
    assert!(chain_c.dependencies.contains(&chain_b.id));
    assert!(chain_b
        .dependencies
        .contains(&task_by_title(&root, "Chain A").expect("chain A created").id));
}

#[test]
fn diamond_applies_in_sweep_tie_break_order() {
    let root = rehearsal_project("diamond");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-d", "Diamond D", &["new-b", "new-c"]),
        create_item("source-a", "new-c", "Diamond C", &["new-a"]),
        create_item("source-a", "new-b", "Diamond B", &["new-a"]),
        create_item("source-a", "new-a", "Diamond A", &[]),
    ];
    let simulation =
        simulate_plan(&project, &binding, &items, &claims, NOW, None).expect("simulate diamond");
    assert_eq!(string_array(&simulation["cycles"]), Vec::<String>::new());
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply diamond");
    // The former sweep order for pending [d, c, b, a] emits a in
    // the first pass, then c and b in pending position order.
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec![
            "new-a".to_string(),
            "new-c".to_string(),
            "new-b".to_string(),
            "new-d".to_string()
        ]
    );
    let diamond_d = task_by_title(&root, "Diamond D").expect("diamond D created");
    let mut deps = diamond_d.dependencies.clone();
    deps.sort();
    let mut expected = vec![
        task_by_title(&root, "Diamond B").expect("B").id,
        task_by_title(&root, "Diamond C").expect("C").id,
    ];
    expected.sort();
    assert_eq!(deps, expected);
}

#[test]
fn creation_cycle_refuses_before_effects() {
    let root = rehearsal_project("creation-cycle");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let before = board_snapshot(&root);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Cycle A", &["new-b"]),
        create_item("source-a", "new-b", "Cycle B", &["new-a"]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulation reports the cycle");
    let cycles = string_array(&simulation["cycles"]);
    assert!(
        cycles.contains(&"new-a".to_string()) && cycles.contains(&"new-b".to_string()),
        "both cycle members must be reported, got {cycles:?}"
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    assert_eq!(plan_error_code(&refused), CODE_PLAN_CYCLIC);
    assert_eq!(
        board_snapshot(&root),
        before,
        "cycle refusal mutated the board"
    );
    assert_eq!(loaded_tasks(&root).len(), 1);
}

#[test]
fn omitted_dependency_refuses_then_applied_dependency_closes() {
    let root = rehearsal_project("omitted-node");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Omitted A", &[]),
        create_item("source-a", "new-b", "Omitted B", &["new-a"]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate omitted plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // A selected key that does not exist in the plan is invalid.
    let ghost = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["ghost".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &ghost {
        Err(PlanError::Invalid(message)) => {
            assert!(message.contains("unknown plan key ghost"), "got {message}");
        }
        other => panic!("expected invalid-selection refusal, got {other:?}"),
    }

    // Omitting the dependency from the subset refuses closure.
    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DependencyClosure { missing }) => {
            assert_eq!(missing, &vec!["new-a".to_string()]);
        }
        other => panic!("expected closure refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_CLOSURE);
    assert!(task_by_title(&root, "Omitted B").is_none());

    // Once applied, the omitted node closes the subset instead
    // of blocking its ordering.
    apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply omitted dependency first");
    let applied = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("applied dependency closes the subset");
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec!["new-b".to_string()]
    );
    assert!(task_by_title(&root, "Omitted B").is_some());
}

#[test]
fn external_dependencies_close_against_board_or_refuse_unknown() {
    let root = rehearsal_project("external-deps");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-ext", "External follower", &["TASK-1"]),
        create_item("source-a", "new-unknown", "Unknown follower", &["TASK-99"]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulation reports unknown references");
    let unknown = simulation["unknownDependencies"]
        .as_array()
        .expect("unknown dependencies array");
    assert!(
        unknown.iter().any(|entry| {
            entry.get("key").and_then(Value::as_str) == Some("new-unknown")
                && entry.get("reference").and_then(Value::as_str) == Some("TASK-99")
        }),
        "unknown external reference must be reported, got {unknown:?}"
    );
    assert!(
        !unknown
            .iter()
            .any(|entry| entry.get("key").and_then(Value::as_str) == Some("new-ext")),
        "board dependency is not unknown, got {unknown:?}"
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-unknown".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DependencyClosure { missing }) => {
            assert_eq!(missing, &vec!["TASK-99".to_string()]);
        }
        other => panic!("expected closure refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_CLOSURE);
    assert!(task_by_title(&root, "Unknown follower").is_none());

    let applied = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-ext".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("board dependency closes externally");
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec!["new-ext".to_string()]
    );
    let created = task_by_title(&root, "External follower").expect("external follower created");
    assert_eq!(created.dependencies, vec!["TASK-1".to_string()]);
}

#[test]
fn simulation_and_apply_agree_on_operations_closure_and_cycles() {
    // Operations and dependency order on the same revision:
    // the simulation fixes `orderedKeys`; apply executes
    // exactly that order as `appliedNow` over the same keys.
    let root = rehearsal_project("agree-order");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-c", "Chain C", &["new-b"]),
        create_item("source-a", "new-b", "Chain B", &["new-a"]),
        create_item("source-a", "new-a", "Chain A", &[]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate reversed chain");
    let simulated_keys: BTreeSet<String> = simulation["items"]
        .as_array()
        .expect("simulated items")
        .iter()
        .filter_map(|entry| entry.get("key").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert_eq!(
        simulated_keys,
        BTreeSet::from([
            "new-a".to_string(),
            "new-b".to_string(),
            "new-c".to_string()
        ])
    );
    assert_eq!(
        string_array(&simulation["orderedKeys"]),
        vec![
            "new-a".to_string(),
            "new-b".to_string(),
            "new-c".to_string()
        ]
    );
    assert_eq!(
        string_array(&simulation["unorderedKeys"]),
        Vec::<String>::new()
    );
    assert_eq!(
        string_array(&simulation["missingDependencies"]),
        Vec::<String>::new()
    );
    assert_eq!(string_array(&simulation["cycles"]), Vec::<String>::new());
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply reversed chain");
    assert_eq!(
        string_array(&applied["appliedNow"]),
        string_array(&simulation["orderedKeys"]),
        "apply must execute the order simulation identified"
    );
    let applied_keys: BTreeSet<String> = applied["items"]
        .as_array()
        .expect("applied items")
        .iter()
        .filter_map(|entry| entry.get("key").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert_eq!(applied_keys, simulated_keys);

    // Cycles on the same revision: simulation reports the
    // cycle members and apply refuses with the same keys.
    let root = rehearsal_project("agree-cycles");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    write_task_with_dependencies(&root, "TASK-2", "Beta", &[]);
    let before = board_snapshot(&root);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                dependencies: Some(vec!["TASK-2".to_string()]),
                ..ChangeEdit::default()
            },
        ),
        edit_item(
            "source-a",
            "TASK-2",
            ChangeEdit {
                dependencies: Some(vec!["TASK-1".to_string()]),
                ..ChangeEdit::default()
            },
        ),
    ];
    let simulation =
        simulate_plan(&project, &binding, &items, &claims, NOW, None).expect("simulate cycle");
    let simulated_cycles: BTreeSet<String> =
        string_array(&simulation["cycles"]).into_iter().collect();
    assert_eq!(
        simulated_cycles,
        BTreeSet::from(["TASK-1".to_string(), "TASK-2".to_string()])
    );
    assert_eq!(
        string_array(&simulation["orderedKeys"]),
        Vec::<String>::new()
    );
    assert_eq!(
        string_array(&simulation["unorderedKeys"])
            .into_iter()
            .collect::<BTreeSet<_>>(),
        simulated_cycles
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    match &refused {
        Err(PlanError::CyclicDependencies { keys }) => {
            assert_eq!(
                keys.iter().cloned().collect::<BTreeSet<_>>(),
                simulated_cycles,
                "apply must refuse with the cycles simulation identified"
            );
        }
        other => panic!("expected cyclic refusal, got {other:?}"),
    }
    assert_eq!(
        board_snapshot(&root),
        before,
        "cycle refusal mutated the board"
    );

    // Closure on the same revision: simulation reports the
    // missing reference and apply refuses with the same key.
    let root = rehearsal_project("agree-closure");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![create_item(
        "source-a",
        "new-unknown",
        "Unknown follower",
        &["TASK-99"],
    )];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate unknown dependency");
    assert_eq!(
        string_array(&simulation["missingDependencies"]),
        vec!["TASK-99".to_string()]
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-unknown".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DependencyClosure { missing }) => {
            assert_eq!(
                missing,
                &vec!["TASK-99".to_string()],
                "apply must refuse with the closure gap simulation identified"
            );
        }
        other => panic!("expected closure refusal, got {other:?}"),
    }
    assert!(task_by_title(&root, "Unknown follower").is_none());
}

#[test]
fn sibling_duplicate_creations_refuse_together() {
    let root = rehearsal_project("sibling-duplicate");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let before = board_snapshot(&root);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Same Title", &[]),
        create_item("source-a", "new-b", "  same   TITLE ", &[]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulation flags both siblings");
    let flags: Vec<bool> = simulation["items"]
        .as_array()
        .expect("simulated items")
        .iter()
        .map(|entry| entry["duplicateCandidate"] == json!(true))
        .collect();
    assert_eq!(flags, vec![true, true]);
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    // Applying both together refuses with both keys, exactly
    // the identification the simulation reported.
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    match &refused {
        Err(PlanError::DuplicateCandidate { keys }) => {
            assert_eq!(keys, &vec!["new-a".to_string(), "new-b".to_string()]);
        }
        other => panic!("expected duplicate refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_DUPLICATE);
    assert_eq!(
        board_snapshot(&root),
        before,
        "duplicate refusal created a task"
    );
    // A single sibling still applies; the other then refuses
    // against the title now present on the board.
    apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply one sibling");
    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DuplicateCandidate { keys }) => {
            assert_eq!(keys, &vec!["new-b".to_string()]);
        }
        other => panic!("expected board duplicate refusal, got {other:?}"),
    }
    assert_eq!(loaded_tasks(&root).len(), 2);
}

#[test]
fn race_after_partial_apply_preserves_prior_receipts() {
    let root = rehearsal_project("race-receipts");
    let task_one_path = write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    write_task_with_dependencies(&root, "TASK-2", "Beta", &[]);
    let original_bytes = fs::read(&task_one_path).expect("read original bytes");
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Race A", &[]),
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha v2".to_string()),
                ..ChangeEdit::default()
            },
        ),
        edit_item(
            "source-a",
            "TASK-2",
            ChangeEdit {
                title: Some("Beta v2".to_string()),
                ..ChangeEdit::default()
            },
        ),
    ];
    let simulation =
        simulate_plan(&project, &binding, &items, &claims, NOW, None).expect("simulate race plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let first = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply first operation");
    assert_eq!(first["receipt"]["confirmed"], json!(1));
    let first_operation = first["items"][0]["operationId"]
        .as_str()
        .expect("first operation id")
        .to_string();

    // A race after validation: another writer moves TASK-1.
    edit_task(
        &project,
        "TASK-1",
        EditTaskInput {
            description: Some("Intervening body.".to_string()),
            ..EditTaskInput::default()
        },
    )
    .expect("intervening edit");
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    match &refused {
        Err(PlanError::StaleBase { keys }) => {
            assert_eq!(keys, &vec!["TASK-1".to_string()]);
        }
        other => panic!("expected stale-base refusal, got {other:?}"),
    }
    // The conditional effects stopped: TASK-2 kept its title
    // and the intervening body is untouched.
    assert_eq!(
        task_by_title(&root, "Beta")
            .expect("TASK-2 unchanged")
            .title,
        "Beta"
    );
    assert_eq!(
        task_by_title(&root, "Alpha")
            .expect("intervening task")
            .description,
        "Intervening body."
    );
    // Prior receipts are conserved, not disguised as success
    // for the refused subset.
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("receipts");
    assert_eq!(receipts["complete"], json!(false));
    assert_eq!(
        string_array(&receipts["pending"]),
        vec!["TASK-1".to_string(), "TASK-2".to_string()]
    );
    let recorded = receipts["receipts"].as_array().expect("recorded receipts");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["operationId"], json!(first_operation));
    assert_eq!(recorded[0]["state"], json!("confirmed"));

    // Restoring the simulated bytes makes the draft applicable
    // again, reusing the first receipt instead of duplicating.
    fs::write(&task_one_path, &original_bytes).expect("restore simulated bytes");
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply after restore");
    assert_eq!(applied["receipt"]["confirmed"], json!(3));
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec!["TASK-1".to_string(), "TASK-2".to_string()]
    );
    assert_eq!(
        loaded_tasks(&root).len(),
        3,
        "resume duplicated the creation"
    );
    assert!(task_by_title(&root, "Race A").is_some());
    assert!(task_by_title(&root, "Alpha v2").is_some());
    assert!(task_by_title(&root, "Beta v2").is_some());
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("final receipts");
    assert_eq!(receipts["complete"], json!(true));
    assert_eq!(string_array(&receipts["pending"]), Vec::<String>::new());
}

#[test]
fn resume_after_interruption_after_second_operation_without_duplicates() {
    let root = rehearsal_project("resume-crash");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Resume A", &[]),
        create_item("source-a", "new-b", "Resume B", &["new-a"]),
        create_item("source-a", "new-c", "Resume C", &["new-b"]),
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha v2".to_string()),
                ..ChangeEdit::default()
            },
        ),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate resume plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // First two operations in dependency order complete and
    // persist their operation receipts.
    let first = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string(), "new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply first two operations");
    assert_eq!(
        string_array(&first["appliedNow"]),
        vec!["new-a".to_string(), "new-b".to_string()]
    );
    let first_operations: BTreeMap<String, String> = first["items"]
        .as_array()
        .expect("first items")
        .iter()
        .filter_map(|entry| {
            Some((
                entry.get("key")?.as_str()?.to_string(),
                entry.get("operationId")?.as_str()?.to_string(),
            ))
        })
        .collect();
    assert_eq!(loaded_tasks(&root).len(), 3);

    // Interruption after the second operation: the durable
    // operation receipts exist, but the interrupted
    // confirmation never landed its final plan save, so the
    // stored applied ledger is stale. Reproduce that exact
    // durable state by reverting only the ledger; receipts
    // and created tasks stay as the interruption left them.
    let store = FileProposalStore::for_project(&project);
    let mut document = store
        .load_plan(&plan_id)
        .expect("load stored plan")
        .expect("stored plan document");
    assert!(document["applied"].get("new-a").is_some());
    assert!(document["applied"].get("new-b").is_some());
    document["applied"] = json!({});
    store
        .save_plan(&plan_id, &document)
        .expect("save stale ledger");

    // Resuming folds the durable receipts before validating:
    // neither gate (duplicate title, stale base) may refuse
    // work already applied, and no operation repeats.
    let resumed = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("resume after interruption");
    assert_eq!(
        string_array(&resumed["appliedNow"]),
        vec!["new-c".to_string(), "TASK-1".to_string()]
    );
    assert_eq!(resumed["receipt"]["confirmed"], json!(4));
    for entry in resumed["items"].as_array().expect("resumed items") {
        let key = entry["key"].as_str().expect("resumed key");
        assert_eq!(entry["receipt"]["state"], json!("confirmed"));
        if let Some(operation) = first_operations.get(key) {
            assert_eq!(
                entry["operationId"].as_str(),
                Some(operation.as_str()),
                "resumed {key} must reuse its durable operation"
            );
        }
    }
    assert_eq!(loaded_tasks(&root).len(), 4, "resume duplicated a creation");
    let resume_b = task_by_title(&root, "Resume B").expect("Resume B created once");
    let resume_c = task_by_title(&root, "Resume C").expect("Resume C created");
    assert!(resume_c.dependencies.contains(&resume_b.id));
    assert!(task_by_title(&root, "Alpha v2").is_some());

    // Repeating the confirmation afterwards repeats nothing.
    let repeated = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("repeat confirmation after resume");
    assert_eq!(string_array(&repeated["appliedNow"]), Vec::<String>::new());
    assert_eq!(loaded_tasks(&root).len(), 4);
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("final receipts");
    assert_eq!(receipts["complete"], json!(true));
    assert_eq!(receipts["receipts"].as_array().expect("receipts").len(), 4);
}
