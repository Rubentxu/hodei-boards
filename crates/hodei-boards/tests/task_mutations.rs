//! Integration tests for preserving task creation/editing, identity resolution,
//! lock contention and expected-revision checks.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::locks::{acquire_task_lock, sha256_hex};
use hodei_boards_backlog::{parse_task, ProjectContext};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = r#"project_name: "Mutation Tests"
default_status: "To Do"
statuses: ["To Do", "In Progress", "Done"]
labels: []
date_format: "yyyy-mm-dd"
max_column_width: 20
default_editor: "/usr/bin/msedit"
auto_open_browser: true
default_port: 6420
browser_hostname: "127.0.0.1"
remote_operations: false
auto_commit: false
filesystem_only: true
bypass_git_hooks: false
check_active_branches: false
active_branch_days: 30
task_prefix: "task"
"#;

const TASK_BASE: &str = r#"---
id: TASK-1
title: Original
status: To Do
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
---

## Description

Original description.
"#;

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-{tag}-{}-{nanos}-{counter}",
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

fn command(project: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args);
    command
}

fn run(project: &Path, args: &[&str]) -> Output {
    command(project, args).output().expect("run hodei-boards")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn collect_files(root: &Path) -> BTreeSet<PathBuf> {
    fn visit(base: &Path, current: &Path, found: &mut BTreeSet<PathBuf>) {
        for entry in fs::read_dir(current).expect("read dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                visit(base, &path, found);
            } else if path.is_file() {
                found.insert(path.strip_prefix(base).expect("relative").to_path_buf());
            }
        }
    }
    let mut found = BTreeSet::new();
    visit(root, root, &mut found);
    found
}

#[path = "task_mutations/identity.rs"]
mod identity;
#[path = "task_mutations/labels.rs"]
mod labels;
#[path = "task_mutations/locks.rs"]
mod locks;
#[path = "task_mutations/preservation.rs"]
mod preservation;
#[path = "task_mutations/rename.rs"]
mod rename;
