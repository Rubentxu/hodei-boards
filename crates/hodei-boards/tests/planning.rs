//! Integration tests for HDB-11 planning behavior: readiness and dependency
//! graph, subtasks/ordering/windows, configuration in another language,
//! milestone file management and due-date handling.
//!
//! The cases are split by responsibility under `planning/`:
//! dependencies (readiness, dependency graph and the filtered ready
//! list), ordering (subtask ordering, windows and the non-English
//! configuration) and milestones (milestone lifecycle and due-date
//! handling). The shared fixtures stay in this root module.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn config_english() -> &'static str {
    "project_name: \"Planning Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n"
}

fn config_spanish() -> &'static str {
    "project_name: \"Planificacion\"\ndefault_status: \"Pendiente\"\nstatuses: [\"Pendiente\", \"En curso\", \"Hecho\"]\nlabels: []\npriorities: [\"Alta\", \"Media\", \"Baja\"]\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n"
}

fn unique_project(tag: &str, config: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb11-{tag}-{}-{nanos}-{counter}",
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
    fs::write(root.join("backlog/config.yml"), config).expect("write config");
    root
}

fn write_file(project: &Path, relative: &str, content: &str) {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(&path, content).expect("write fixture");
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

fn parse_json(output: &Output) -> serde_json::Value {
    serde_json::from_str(&stdout(output)).unwrap_or_else(|error| {
        panic!("invalid JSON ({error}): {}", stdout(output));
    })
}

fn seed_graph(project: &Path) {
    let created = "created_date: '2026-01-01T00:00:00Z'";
    let task = |id: &str, title: &str, fields: &str| {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\n{created}\nlabels: []\ndependencies: {deps}\n{fields}---\n\n## Description\n\n{title} body.\n",
            status = "To Do",
            deps = "[]",
        )
    };
    write_file(
        project,
        "backlog/tasks/task-1 - Parent Epic.md",
        &task(
            "TASK-1",
            "Parent Epic",
            "priority: high\nordinal: 2\nmilestone: m-0\n",
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-2 - Second Child.md",
        &task(
            "TASK-2",
            "Second Child",
            "priority: low\nordinal: 1\nparent_task_id: TASK-1\nmilestone: m-0\n",
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-3 - First Child.md",
        &format!(
            "---\nid: TASK-3\ntitle: First Child\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-4\npriority: high\nordinal: 3\nparent_task_id: TASK-1\nmilestone: Release Two\n---\n\n## Description\n\nFirst Child body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-4 - Completed Foundation.md",
        &format!(
            "---\nid: TASK-4\ntitle: Completed Foundation\nstatus: Done\nassignee: []\n{created}\nlabels: []\ndependencies: []\npriority: medium\nordinal: 5\nmilestone: m-1\n---\n\n## Description\n\nDone body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-5 - Ready Root.md",
        &format!(
            "---\nid: TASK-5\ntitle: Ready Root\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-4\npriority: low\nordinal: 10\nmilestone: m-1\n---\n\n## Description\n\nReady body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-6 - Pending Dependency.md",
        &format!(
            "---\nid: TASK-6\ntitle: Pending Dependency\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-5\npriority: medium\nordinal: 4\nmilestone: m-1\n---\n\n## Description\n\nPending body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-7 - Missing Dependency.md",
        &format!(
            "---\nid: TASK-7\ntitle: Missing Dependency\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-99\npriority: high\nordinal: 6\nmilestone: Release One\n---\n\n## Description\n\nMissing body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-8 - Archived Terminal Dependent.md",
        &format!(
            "---\nid: TASK-8\ntitle: Archived Terminal Dependent\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-10\npriority: low\nordinal: 7\n---\n\n## Description\n\nTerminal body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-9 - Archived Open Dependent.md",
        &format!(
            "---\nid: TASK-9\ntitle: Archived Open Dependent\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-11\npriority: medium\nordinal: 8\n---\n\n## Description\n\nOpen body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-12 - Cycle Alpha.md",
        &format!(
            "---\nid: TASK-12\ntitle: Cycle Alpha\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-13\npriority: medium\nordinal: 11\n---\n\n## Description\n\nCycle body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-13 - Cycle Beta.md",
        &format!(
            "---\nid: TASK-13\ntitle: Cycle Beta\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-12\npriority: medium\nordinal: 12\n---\n\n## Description\n\nCycle body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-14 - In Progress Work.md",
        &format!(
            "---\nid: TASK-14\ntitle: In Progress Work\nstatus: In Progress\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-4\npriority: low\nordinal: 9\n---\n\n## Description\n\nStarted body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-15 - Done Terminal.md",
        &format!(
            "---\nid: TASK-15\ntitle: Done Terminal\nstatus: Done\nassignee: []\n{created}\nlabels: []\ndependencies: []\npriority: medium\nordinal: 13\nmilestone: m-1\n---\n\n## Description\n\nDone body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-16 - Filtered Ready.md",
        &format!(
            "---\nid: TASK-16\ntitle: Filtered Ready\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-15\npriority: high\nordinal: 14\nmilestone: m-0\n---\n\n## Description\n\nFiltered body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-17 - Filtered Blocked.md",
        &format!(
            "---\nid: TASK-17\ntitle: Filtered Blocked\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-6\npriority: low\nordinal: 15\nmilestone: m-0\n---\n\n## Description\n\nFiltered blocked body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-18 - Mixed Blockers.md",
        &format!(
            "---\nid: TASK-18\ntitle: Mixed Blockers\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-5\n  - TASK-99\npriority: medium\nordinal: 16\nmilestone: m-0\n---\n\n## Description\n\nMixed body.\n"
        ),
    );
    write_file(
        project,
        "backlog/archive/tasks/task-10 - Archived Done.md",
        &format!(
            "---\nid: TASK-10\ntitle: Archived Done\nstatus: Done\nassignee: []\n{created}\nlabels: []\ndependencies: []\n---\n\n## Description\n\nArchived done body.\n"
        ),
    );
    write_file(
        project,
        "backlog/archive/tasks/task-11 - Archived Open.md",
        &format!(
            "---\nid: TASK-11\ntitle: Archived Open\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies: []\n---\n\n## Description\n\nArchived open body.\n"
        ),
    );
    write_file(
        project,
        "backlog/milestones/m-0 - Release One.md",
        "---\nid: m-0\ntitle: \"Release One\"\ndue_date: \"2026-06-30\"\n---\n\nMilestone: Release One\n",
    );
    write_file(
        project,
        "backlog/milestones/m-1 - Release Two.md",
        "---\nid: m-1\ntitle: \"Release Two\"\n---\n\nMilestone: Release Two\n",
    );
    write_file(
        project,
        "backlog/archive/milestones/m-2 - Legacy.md",
        "---\nid: m-2\ntitle: \"Legacy\"\ndue_date: \"2025-12-31\"\n---\n\nMilestone: Legacy\n",
    );
}

#[path = "planning/dependencies.rs"]
mod dependencies;
#[path = "planning/milestones.rs"]
mod milestones;
#[path = "planning/ordering.rs"]
mod ordering;
