//! Integration tests for `doctor --metrics` (HDB-370, AC4).
//!
//! The command prints board-index measurements (corpus size, cold
//! build, cache hits/misses, warm p50/p95, RSS, budgets) with no
//! task content, exits 0 within budget and 1 over budget.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Metrics Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

struct TempProject {
    path: PathBuf,
}

impl TempProject {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("hodei-boards-{label}-{nanos}-{unique}"));
        fs::create_dir_all(&path).expect("create temp dir");
        let project = Self { path };
        project.write("backlog/config.yml", CONFIG);
        for directory in [
            "backlog/tasks",
            "backlog/docs",
            "backlog/decisions",
            "backlog/drafts",
            "backlog/archive/tasks",
            "backlog/completed",
        ] {
            fs::create_dir_all(project.path.join(directory)).expect("create project directory");
        }
        project
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, relative: &str, content: &str) {
        let target = self.path.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(target, content).expect("write fixture file");
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn task_text(id: &str, title: &str, status: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: [ana]\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\npriority: medium\n---\n\n## Description\n\n{title} body marker DO-NOT-PRINT.\n"
    )
}

fn run_metrics(root: &Path, extra_env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .args(["doctor", "--metrics"])
        .current_dir(root)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
        .env_remove("HODEI_BOARDS_BUDGET_MAX_ENTRIES");
    for (name, value) in extra_env {
        command.env(name, value);
    }
    command.output().expect("run hodei-boards doctor --metrics")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

#[test]
fn doctor_metrics_reports_measurements_without_content() {
    let project = TempProject::new("doctor-metrics");
    project.write(
        "backlog/tasks/task-1 - One.md",
        &task_text("TASK-1", "MetricsSecretTitle", "To Do"),
    );
    project.write(
        "backlog/tasks/task-2 - Two.md",
        &task_text("TASK-2", "Second", "Done"),
    );
    let output = run_metrics(project.path(), &[]);
    let text = stdout(&output);
    assert!(output.status.success(), "exit within budget: {text}");
    assert!(text.contains("corpus.entries: 2"), "{text}");
    assert!(text.contains("corpus.active: 2"), "{text}");
    assert!(text.contains("cache.entries_scanned:"), "{text}");
    assert!(text.contains("latency.board_cards_p95_ms:"), "{text}");
    assert!(text.contains("latency.history_tasks_p95_ms:"), "{text}");
    assert!(text.contains("budget.max_corpus_entries: 300000"), "{text}");
    assert!(text.contains("verdict: WITHIN_BUDGET"), "{text}");
    assert!(!text.contains("MetricsSecretTitle"), "no task content: {text}");
    assert!(!text.contains("DO-NOT-PRINT"), "no task body: {text}");
    assert!(!text.contains("TASK-1"), "no task ids: {text}");
}

#[test]
fn doctor_metrics_over_corpus_budget_exits_one() {
    let project = TempProject::new("doctor-metrics-budget");
    project.write(
        "backlog/tasks/task-1 - One.md",
        &task_text("TASK-1", "One", "To Do"),
    );
    project.write(
        "backlog/tasks/task-2 - Two.md",
        &task_text("TASK-2", "Two", "To Do"),
    );
    let output = run_metrics(
        project.path(),
        &[("HODEI_BOARDS_BUDGET_MAX_ENTRIES", "1")],
    );
    let text = stdout(&output);
    assert!(!output.status.success(), "over-budget corpus must exit 1: {text}");
    assert!(text.contains("budget.exceeded: true"), "{text}");
    assert!(text.contains("budget.kind: corpus_entries"), "{text}");
    assert!(text.contains("verdict: BUDGET_EXCEEDED"), "{text}");
}
