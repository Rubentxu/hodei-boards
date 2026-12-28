//! Integration tests for the portable Hodei extension transport (export/import).
//!
//! The cases are split by responsibility under `extension/`:
//! export (deterministic export, identity resolution and
//! authority filtering/redaction) and import (preserving,
//! idempotent import and fail-closed rejection). The shared
//! fixtures stay in this root module.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Extension Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

const FOREIGN_BLOCK: &str = "approval:\n  origin:\n    app: example-capture\n  state: awaiting\n  # Keep this comment and the written values.\n  version: 1.10\n  checks: [one, 'two']\n  note: |\n    title: text inside a value\n    ---\nreviewed: 2026-02-01\ncode: 007\nratio: 1.10\nvalues: [one, 'two'] # keep flow style\nexternal: &external {ratio: 1.10}\nexternal_copy: *external\n";

const EXTRA_SECTION: &str = "\n## Extra Notes\n\nKeep this section byte for byte.\n";

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-ext-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/tasks")).expect("create tasks dir");
    fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    root
}

fn write_task(project: &Path, name: &str, content: &str) -> PathBuf {
    let path = project.join("backlog/tasks").join(name);
    fs::write(&path, content).expect("write task fixture");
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

fn task_with_extension(identity_incarnation: &str) -> String {
    format!(
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: [@alex]\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n{FOREIGN_BLOCK}hodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: '{identity_incarnation}'\n  links:\n    - relation: 'evidence'\n      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'\n      provenance: 'https://example.invalid/run/1'\n      revision: 'sha256:abc123'\n  planning:\n    team: 'core'\n    iteration: '2026-12'\n---\n\n## Description\n\nOriginal body\n{EXTRA_SECTION}"
    )
}

#[path = "extension/export.rs"]
mod export;
#[path = "extension/import.rs"]
mod import;
