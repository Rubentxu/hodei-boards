//! Integration tests for local project initialization, configuration,
//! discovery and interoperable task reads.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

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
        Self { path }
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

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.path.join(relative)).expect("read project file")
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_in(root: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .args(args)
        .current_dir(root)
        .env_remove("BACKLOG_CWD");
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

const CONFIG: &str = "project_name: \"Project\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: 'vim'\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

#[test]
fn init_without_git_creates_layout_config_and_optional_agents() {
    let project = TempProject::new("init");
    let output = run_in(
        project.path(),
        &[
            "init",
            "Project",
            "--no-git",
            "--defaults",
            "--agent-instructions",
            "claude",
        ],
        &[],
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    for directory in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
        "backlog/milestones",
    ] {
        assert!(
            project.path().join(directory).is_dir(),
            "missing {directory}"
        );
    }
    let config = project.read("backlog/config.yml");
    assert!(config.contains("project_name: \"Project\""));
    assert!(config.contains("filesystem_only: true"));
    assert!(config.contains("auto_commit: false"));
    assert!(config.contains("remote_operations: false"));
    let agents = project.read("CLAUDE.md");
    assert!(agents.contains("<!-- BACKLOG.MD GUIDELINES START -->"));
    assert!(agents.contains("<!-- backlog.md-instructions-version: 1.57.4 -->"));
    assert!(!project.path().join(".git").exists());
}

#[test]
fn init_requires_git_unless_no_git() {
    let project = TempProject::new("no-git");
    let output = run_in(
        project.path(),
        &[
            "init",
            "Project",
            "--defaults",
            "--agent-instructions",
            "none",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).contains("No Git repository found"));
    assert!(stderr(&output).is_empty());
    assert!(!project.path().join("backlog/config.yml").exists());
}

#[test]
fn config_roundtrip_preserves_comments_unknown_keys_and_aliases() {
    let project = TempProject::new("config");
    let fixture = "# top comment\nproject_name: \"Roundtrip\"\nstatuses: [\"To Do\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 40\ndefault_editor: \"nano\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\ncustom_unknown: \"keep me\"\nfilesystemOnly: true\non_status_change: \"echo hi\"\nbacklogDirectory: \"backlog\"\n# trailing comment\n";
    project.write("backlog/config.yml", fixture);
    let output = run_in(
        project.path(),
        &["config", "set", "autoCommit", "true"],
        &[],
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let updated = project.read("backlog/config.yml");
    assert!(updated.contains("# top comment"));
    assert!(updated.contains("custom_unknown: \"keep me\""));
    assert!(updated.contains("filesystem_only: true"));
    assert!(updated.contains("onStatusChange: \"echo hi\""));
    assert!(updated.contains("auto_commit: true"));
    assert!(updated.contains("\n\n# trailing comment\n"));
    let output = run_in(project.path(), &["config", "get", "autoCommit"], &[]);
    assert_eq!(stdout(&output), "true\n");
}

#[test]
fn config_migration_fills_defaults_and_task_prefix() {
    let project = TempProject::new("migration");
    project.write(
        "backlog/config.yml",
        "project_name: \"Tiny\"\nstatuses: [\"To Do\", \"Done\"]\n",
    );
    let output = run_in(project.path(), &["config", "list"], &[]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let config = project.read("backlog/config.yml");
    assert!(config.contains("task_prefix: \"task\""));
    assert!(config.contains("default_port: 6420"));
    assert!(config.contains("date_format: \"yyyy-mm-dd\""));
}

#[test]
fn discovery_supports_hidden_root_config_custom_dir_and_backlog_cwd() {
    let project = TempProject::new("discovery");
    project.write(
        "backlog.config.yml",
        "project_name: \"Root Custom\"\nbacklog_directory: \"work/board\"\n",
    );
    project.write(
        "work/board/config.yml",
        &CONFIG.replace("Project", "Root Custom"),
    );
    project.write(
        "work/board/tasks/task-1 - First.md",
        "---\nid: TASK-1\ntitle: First\nstatus: To Do\ncreated_date: '2025-11-01'\n---\n\nBody.\n",
    );
    fs::create_dir_all(project.path().join("nested/deep")).expect("nested");
    let output = run_in(
        &project.path().join("nested/deep"),
        &["task", "list", "--plain"],
        &[],
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("TASK-1 - First"));
    let output = run_in(
        &project.path().join("nested"),
        &["config", "get", "projectName"],
        &[("BACKLOG_CWD", project.path().to_str().expect("utf8 path"))],
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "Root Custom\n");
    let output = run_in(
        project.path(),
        &["config", "list"],
        &[(
            "BACKLOG_CWD",
            project.path().join("missing").to_str().expect("utf8 path"),
        )],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("Invalid directory from BACKLOG_CWD"));

    let hidden = TempProject::new("hidden");
    hidden.write(
        ".backlog/config.yml",
        &CONFIG.replace("Project", "Hidden Project"),
    );
    hidden.write(
        ".backlog/tasks/task-1 - Hidden.md",
        "---\nid: TASK-1\ntitle: Hidden\nstatus: To Do\ncreated_date: '2025-11-01'\n---\n\nBody.\n",
    );
    let output = run_in(hidden.path(), &["task", "list", "--plain"], &[]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("TASK-1 - Hidden"));
}

#[test]
fn invalid_config_and_missing_project_return_contract_errors() {
    let project = TempProject::new("invalid");
    let output = run_in(project.path(), &["task", "list", "--plain"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("No Backlog.md project found"));
    project.write(
        "backlog/config.yml",
        "project_name: \"Bad\"\nstatuses: notalist\n",
    );
    let output = run_in(project.path(), &["config", "list"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("invalid value for \"statuses\""));
}

#[test]
fn task_read_supports_crlf_legacy_dates_and_json_list_view() {
    let project = TempProject::new("tasks");
    project.write("backlog/config.yml", CONFIG);
    project.write(
        "backlog/tasks/task-1 - Legacy.md",
        "---\r\nid: TASK-1\r\ntitle: Legacy task\r\nstatus: In Progress\r\ncreated_date: 27-11-25\r\nupdated_date: 28/11/25\r\nlabels:\r\n  - legacy\r\npriority: high\r\ntype: bug\r\nproject: core\r\n---\r\n\r\n## Description\r\n\r\nCRLF body.\r\n\r\n## Acceptance Criteria\r\n<!-- AC:BEGIN -->\r\n- [ ] #1 works\r\n- [x] #2 documented\r\n<!-- AC:END -->\r\n",
    );
    let output = run_in(project.path(), &["task", "list", "--json"], &[]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let list = stdout(&output);
    assert!(list.contains("\"kind\": \"task-list\""));
    assert!(list.contains("\"id\": \"TASK-1\""));
    assert!(list.contains("\"createdAt\": \"2025-11-27\""));
    assert!(list.contains("\"updatedAt\": \"2025-11-28\""));
    assert!(list.contains("\"acceptanceCriteriaCompleted\": 1"));

    let output = run_in(project.path(), &["task", "view", "1", "--json"], &[]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let view = stdout(&output);
    assert!(view.contains("\"kind\": \"task-view\""));
    assert!(view.contains("\"text\": \"works\""));
    assert!(view.contains("\"path\": \"backlog/tasks/task-1 - Legacy.md\""));
    assert!(view.contains("\"root\": \"TASK-1\""));
}

#[test]
fn task_reads_folded_block_scalars_and_alias_surface() {
    let project = TempProject::new("block-scalar");
    project.write("backlog/config.yml", CONFIG);
    project.write(
        "backlog/tasks/task-4 - Folded.md",
        "---\nid: TASK-4\ntitle: >-\n  Folded title with\n  two lines\nstatus: To Do\nreferences:\n  - >-\n    https://example.invalid/first\n  - >-\n    https://example.invalid/second\n---\n\n## Description\n\nBody.\n",
    );
    let output = run_in(project.path(), &["task", "list", "--json"], &[]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let list = stdout(&output);
    assert!(list.contains("\"title\": \"Folded title with two lines\""));
    assert!(list.contains("https://example.invalid/second"));
    let output = run_in(project.path(), &["tasks", "TASK-4", "--json"], &[]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("\"kind\": \"task-view\""));
    let output = run_in(project.path(), &["task", "TASK-4", "--plain"], &[]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("Folded title with two lines"));
}

#[test]
fn cli_argument_contract_matches_oracle_errors() {
    let project = TempProject::new("args");
    project.write("backlog/config.yml", CONFIG);
    project.write(
        "backlog/tasks/task-1 - First.md",
        "---\nid: TASK-1\ntitle: First\nstatus: To Do\ncreated_date: '2025-11-01'\n---\n\nBody.\n",
    );
    let output = run_in(project.path(), &["config", "list", "--json"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: unknown option '--json'\nRun with --help to see accepted fields and examples.\n"
    );
    let output = run_in(project.path(), &["task", "list", "extra"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output)
        .contains("error: too many arguments for 'list'. Expected 0 arguments but got 1: extra."));
    let output = run_in(project.path(), &["task", "view"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: missing required argument 'taskId'\nRun with --help to see accepted fields and examples.\n"
    );
    let output = run_in(project.path(), &["task", "list", "--plain", "--json"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "--json cannot be combined with --plain.\n");
    let output = run_in(project.path(), &["task", "list", "--limit", "0"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "--limit must be a positive integer (1 or greater). Try 'backlog task list --help' for options.\n"
    );
    let output = run_in(project.path(), &["task"], &[]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("Usage: hodei-boards task"));
}

#[test]
fn task_view_reports_missing_task_and_invalid_filters() {
    let project = TempProject::new("errors");
    project.write("backlog/config.yml", CONFIG);
    let output = run_in(project.path(), &["task", "view", "9", "--plain"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("Task 9 not found"));
    let output = run_in(
        project.path(),
        &["task", "list", "--priority", "urgent"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("Invalid priority: urgent. Valid values are: High, Medium, Low")
    );
    let output = run_in(project.path(), &["task", "list", "--count", "--json"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("--count cannot be combined with --json"));
}
