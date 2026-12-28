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

#[path = "plan_proposal/apply.rs"]
mod apply;
#[path = "plan_proposal/resume.rs"]
mod resume;
#[path = "plan_proposal/simulation.rs"]
mod simulation;
