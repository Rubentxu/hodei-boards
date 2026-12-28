//! Integration tests for the HDB-9 task and draft lifecycle:
//! draft cycle, archive/restore, delete cleanup, worktree-aware ID allocation,
//! lock contention, partial-failure receipts and CLI error parity.
//!
//! Split by responsibility under `task_lifecycle/`: `drafts`
//! (draft cycle with promotion/demotion, promotion leaving
//! incoming references untouched, demote partial-cleanup
//! receipts and the draft CLI/JSON error surfaces),
//! `archive` (archiving keeps bytes and restore returns the
//! same record, delete refusing active tasks or parents with
//! subtasks while cleaning links in tasks, archives and
//! drafts, and delete partial-cleanup receipts) and
//! `allocation` (worktree information through the git port
//! reserving task IDs and lock contention failing closed).
//! Promotion and restore are not separate modules: promotion
//! is exercised inside the draft cycle and the dedicated
//! incoming-references case, and restore only inside the
//! archive case, so splitting them further would tear single
//! test bodies apart. The shared fixtures stay in this root
//! module. One Cargo target.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn config(filesystem_only: bool) -> String {
    format!(
        "project_name: \"Lifecycle Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: {filesystem_only}\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n"
    )
}

fn unique_project(tag: &str, filesystem_only: bool) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb9-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), config(filesystem_only)).expect("write config");
    root
}

fn write_file(project: &Path, relative: &str, content: &str) -> PathBuf {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(&path, content).expect("write fixture");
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

fn read(project: &Path, relative: &str) -> String {
    fs::read_to_string(project.join(relative)).expect("read file")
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

#[cfg(unix)]
fn set_dir_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set dir mode");
}

#[cfg(unix)]
fn probe_writable(dir: &Path) -> bool {
    let probe = dir.join(".write-probe");
    match fs::write(&probe, b"x") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[path = "task_lifecycle/allocation.rs"]
mod allocation;
#[path = "task_lifecycle/archive.rs"]
mod archive;
#[path = "task_lifecycle/drafts.rs"]
mod drafts;
