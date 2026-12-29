//! HDB-239 (S10): CLI and local HTTP API verification for unified lifecycle
//! impact preview, milestone restore, and irreversible-delete confirmation.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Lifecycle S10 Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-s10-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
        "backlog/milestones",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
        "backlog/archive/docs",
        "backlog/archive/decisions",
        "backlog/archive/milestones",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create dir");
    }
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    root
}

fn write_file(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, content).expect("write file");
}

fn run_cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(root)
        .args(args)
        .output()
        .expect("run hodei-boards CLI")
}

#[test]
fn cli_milestone_archive_and_restore_preserves_task_link() {
    let root = unique_project("ms-restore");
    let add = run_cli(&root, &["milestone", "add", "Release S10"]);
    assert!(add.status.success(), "stderr: {}", String::from_utf8_lossy(&add.stderr));

    write_file(
        &root,
        "backlog/tasks/task-1 - Linked.md",
        "---\nid: TASK-1\ntitle: Linked\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nmilestone: Release S10\n---\n\n## Description\n\nBody.\n",
    );

    let archive = run_cli(&root, &["milestone", "archive", "Release S10"]);
    assert!(archive.status.success(), "stderr: {}", String::from_utf8_lossy(&archive.stderr));
    let archived_files: Vec<_> = fs::read_dir(root.join("backlog/archive/milestones"))
        .expect("read archived milestones")
        .collect();
    assert_eq!(archived_files.len(), 1);

    let restore = run_cli(&root, &["milestone", "restore", "Release S10"]);
    assert!(restore.status.success(), "stderr: {}", String::from_utf8_lossy(&restore.stderr));
    assert!(String::from_utf8_lossy(&restore.stdout).contains("Restored milestone"));
    let active_files: Vec<_> = fs::read_dir(root.join("backlog/milestones"))
        .expect("read active milestones")
        .collect();
    assert_eq!(active_files.len(), 1);
    let task_text = fs::read_to_string(root.join("backlog/tasks/task-1 - Linked.md")).expect("read task");
    assert!(task_text.contains("milestone: Release S10"));
}

#[test]
fn cli_lifecycle_impact_and_confirmed_delete_gate() {
    let root = unique_project("cli-gate");
    write_file(
        &root,
        "backlog/archive/tasks/task-1 - Old.md",
        "---\nid: TASK-1\ntitle: Old\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nOld.\n",
    );
    write_file(
        &root,
        "backlog/tasks/task-2 - Dep.md",
        "---\nid: TASK-2\ntitle: Dep\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nDep.\n",
    );

    let impact_out = run_cli(&root, &["lifecycle", "impact", "task", "TASK-1", "delete", "--json"]);
    assert!(impact_out.status.success(), "stderr: {}", String::from_utf8_lossy(&impact_out.stderr));
    let impact: Value = serde_json::from_slice(&impact_out.stdout).expect("parse impact json");
    assert_eq!(impact["reversible"], false);
    assert_eq!(impact["idPolicy"], "released");
    assert_eq!(impact["linkPolicy"], "cleaned");
    assert_eq!(impact["affectedLinks"], serde_json::json!(["TASK-2"]));

    // Without confirm-effect -> blocked
    let blocked = run_cli(
        &root,
        &["lifecycle", "delete", "task", "TASK-1", "--confirm-target", "TASK-1", "--json"],
    );
    assert!(!blocked.status.success());
    let blocked_json: Value = serde_json::from_slice(&blocked.stderr).expect("parse blocked json");
    assert_eq!(blocked_json["success"], false);
    assert_eq!(blocked_json["impact"]["affectedLinks"], serde_json::json!(["TASK-2"]));
    assert!(root.join("backlog/archive/tasks/task-1 - Old.md").is_file());

    // With wrong target -> blocked
    let wrong = run_cli(
        &root,
        &[
            "lifecycle",
            "delete",
            "task",
            "TASK-1",
            "--confirm-target",
            "TASK-99",
            "--confirm-effect",
            "--json",
        ],
    );
    assert!(!wrong.status.success());
    assert!(root.join("backlog/archive/tasks/task-1 - Old.md").is_file());

    // With matching target and confirm-effect -> succeeds and cleans link
    let ok = run_cli(
        &root,
        &[
            "lifecycle",
            "delete",
            "task",
            "TASK-1",
            "--confirm-target",
            "TASK-1",
            "--confirm-effect",
            "--json",
        ],
    );
    assert!(ok.status.success(), "stderr: {}", String::from_utf8_lossy(&ok.stderr));
    let ok_json: Value = serde_json::from_slice(&ok.stdout).expect("parse ok json");
    assert_eq!(ok_json["success"], true);
    assert_eq!(ok_json["cleanedTaskIds"], serde_json::json!(["TASK-2"]));
    assert!(!root.join("backlog/archive/tasks/task-1 - Old.md").exists());
    let dep_text = fs::read_to_string(root.join("backlog/tasks/task-2 - Dep.md")).expect("read dep");
    assert!(!dep_text.contains("TASK-1"));
}
