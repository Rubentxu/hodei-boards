//! HDB-40 (UX-02) integration: a Kanban project works without
//! iterations and arming planning rewrites only extension lines,
//! assignment preserves foreign frontmatter, known extension
//! identity/links, unknown extension fields and body sections,
//! native hierarchy is distinguished from dependencies, circular
//! parent/dependency links are rejected without writes, the
//! iteration view follows configured statuses with unassigned and
//! not-interpreted work declared (and no invented metrics), and
//! the bulk iteration change previews per task with conflicts
//! kept per task and idempotent retries.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str, config: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb40-{tag}-{}-{nanos}-{counter}",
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

const CONFIG_EN: &str = "project_name: \"Planning Work Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n";

const CONFIG_ES: &str = "project_name: \"Planificacion\"\ndefault_status: \"Pendiente\"\nstatuses: [\"Pendiente\", \"En curso\", \"Hecho\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n";

fn write_task(project: &Path, name: &str, content: &str) -> PathBuf {
    let path = project.join("backlog/tasks").join(name);
    fs::write(&path, content).expect("write task fixture");
    path
}

fn task_file(
    id: &str,
    title: &str,
    status: &str,
    assignee_block: &str,
    extra_frontmatter: &str,
    body_extra: &str,
) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\n{assignee_block}created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n{extra_frontmatter}---\n\n## Description\n\nBody of {id}.\n{body_extra}"
    )
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .env("TMPDIR", std::env::temp_dir())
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

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(output.status.success(), "{} {:?}", stderr(&output), args);
    serde_json::from_str(&stdout(&output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(&output)))
}

fn snapshot(project: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let tasks_dir = project.join("backlog/tasks");
    for entry in fs::read_dir(&tasks_dir).expect("read tasks dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "md") {
            out.insert(
                path.strip_prefix(project).expect("relative").to_path_buf(),
                fs::read(&path).expect("read task bytes"),
            );
        }
    }
    out
}

fn lines(content: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(content)
        .lines()
        .map(str::to_string)
        .collect()
}

fn groups_by_key(view: &Value) -> BTreeMap<String, Value> {
    view["groups"]
        .as_array()
        .expect("groups array")
        .iter()
        .map(|group| {
            (
                group["key"].as_str().expect("group key").to_string(),
                group.clone(),
            )
        })
        .collect()
}

fn item_ids(group: &Value) -> Vec<String> {
    group["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|item| item["taskId"].as_str().expect("taskId").to_string())
        .collect()
}

#[path = "planning_work/assign.rs"]
mod assign;
#[path = "planning_work/bulk.rs"]
mod bulk;
#[path = "planning_work/conflicts.rs"]
mod conflicts;
#[path = "planning_work/hierarchy.rs"]
mod hierarchy;
#[path = "planning_work/team_plan.rs"]
mod team_plan;
#[path = "planning_work/views.rs"]
mod views;
